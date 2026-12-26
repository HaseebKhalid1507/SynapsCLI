//! Code sign-in (device code flow) for `openai-codex`: the person enters a
//! short code on another device while this process polls for the result.
//!
//! No answer, log line or `Debug` output carries a token, device-auth id,
//! authorization code or verifier; the user code appears only in the status
//! of a pending sign-in.

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use futures::FutureExt;
use reqwest::{Client, StatusCode};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::time::Instant;

use super::kimi_code::{read_body_capped, KimiAuthError, MAX_RESPONSE_BODY_BYTES};
use super::openai_codex::{credentials_from_token, token_request_at, CLIENT_ID};
use super::OAuthCredentials;

pub const PROVIDER: &str = "openai-codex";
const ISSUER: &str = "https://auth.openai.com";
/// How long the issuer accepts a user code.
const LIFETIME: Duration = Duration::from_secs(15 * 60);
const DEFAULT_INTERVAL_SECS: u64 = 5;
const MAX_INTERVAL_SECS: u64 = 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeLoginFailure {
    /// The issuer could not be reached or gave no usable answer.
    Unavailable,
    /// The issuer refused the request.
    Rejected,
    ExchangeFailed,
    SaveFailed,
}

impl CodeLoginFailure {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unavailable => "unavailable",
            Self::Rejected => "rejected",
            Self::ExchangeFailed => "exchange_failed",
            Self::SaveFailed => "save_failed",
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub enum CodeLoginState {
    Starting,
    Pending {
        user_code: String,
        verification_url: String,
        expires_at_ms: u64,
    },
    SignedIn,
    Expired,
    Cancelled,
    Failed(CodeLoginFailure),
}

impl CodeLoginState {
    fn name(&self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Pending { .. } => "pending",
            Self::SignedIn => "signed_in",
            Self::Expired => "expired",
            Self::Cancelled => "cancelled",
            Self::Failed(_) => "failed",
        }
    }

    fn is_running(&self) -> bool {
        matches!(self, Self::Starting | Self::Pending { .. })
    }
}

/// Name (and failure reason) only: never the user code.
impl fmt::Debug for CodeLoginState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())?;
        if let Self::Failed(reason) = self {
            write!(f, "({})", reason.as_str())?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeLoginStatus {
    pub login_id: String,
    pub state: CodeLoginState,
}

impl CodeLoginStatus {
    pub fn to_json(&self) -> Value {
        let mut out = json!({
            "login_id": self.login_id,
            "provider": PROVIDER,
            "state": self.state.name(),
        });
        match &self.state {
            CodeLoginState::Pending {
                user_code,
                verification_url,
                expires_at_ms,
            } => {
                out["user_code"] = json!(user_code);
                out["verification_url"] = json!(verification_url);
                out["expires_at_ms"] = json!(expires_at_ms);
            }
            CodeLoginState::Failed(reason) => out["reason"] = json!(reason.as_str()),
            _ => {}
        }
        out
    }
}

#[derive(Debug)]
struct Attempt {
    status: CodeLoginStatus,
    /// The one-time exchange has been claimed: too late to cancel.
    exchanging: bool,
}

/// One code sign-in at a time. Clones share it, and a running sign-in outlives
/// whoever asked for it. Held in memory only.
#[derive(Debug, Clone)]
pub struct CodeLogin {
    issuer: Arc<str>,
    /// Length of one second of the poll interval (shorter in tests).
    second: Duration,
    lifetime: Duration,
    current: Arc<Mutex<Option<Attempt>>>,
}

impl Default for CodeLogin {
    fn default() -> Self {
        Self::with(ISSUER, Duration::from_secs(1), LIFETIME)
    }
}

impl CodeLogin {
    fn with(issuer: &str, second: Duration, lifetime: Duration) -> Self {
        Self {
            issuer: issuer.trim_end_matches('/').into(),
            second,
            lifetime,
            current: Arc::default(),
        }
    }

    /// Test seam: a loopback fake issuer and short timings.
    #[doc(hidden)]
    pub fn for_tests(issuer: &str, second: Duration, lifetime: Duration) -> Self {
        assert!(
            super::usage::is_loopback_url(issuer),
            "a test issuer must be a loopback URL"
        );
        Self::with(issuer, second, lifetime)
    }

    fn lock(&self) -> MutexGuard<'_, Option<Attempt>> {
        self.current.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Start a sign-in, or return the running one; either way the answer says
    /// `starting`. Never waits on the network. Needs a tokio runtime.
    pub fn start(&self) -> CodeLoginStatus {
        let mut current = self.lock();
        let running = current.as_ref().filter(|a| a.status.state.is_running());
        let login_id = match running {
            Some(attempt) => attempt.status.login_id.clone(),
            None => {
                let login_id = uuid::Uuid::new_v4().to_string();
                *current = Some(Attempt {
                    status: CodeLoginStatus {
                        login_id: login_id.clone(),
                        state: CodeLoginState::Starting,
                    },
                    exchanging: false,
                });
                let (this, id) = (self.clone(), login_id.clone());
                tokio::spawn(async move { this.drive(&id).await });
                login_id
            }
        };
        CodeLoginStatus {
            login_id,
            state: CodeLoginState::Starting,
        }
    }

    /// A sign-in is starting or pending.
    pub fn is_running(&self) -> bool {
        let current = self.lock();
        current
            .as_ref()
            .is_some_and(|a| a.status.state.is_running())
    }

    /// `None`: no such sign-in (never started here, or replaced since).
    pub fn status(&self, login_id: &str) -> Option<CodeLoginStatus> {
        self.lock()
            .as_ref()
            .filter(|a| a.status.login_id == login_id)
            .map(|a| a.status.clone())
    }

    /// Cancel a running sign-in. A finished one is left as it is, and so is one
    /// whose exchange is under way: that reports its real result.
    pub fn cancel(&self, login_id: &str) -> Option<CodeLoginStatus> {
        let mut current = self.lock();
        let attempt = current.as_mut().filter(|a| a.status.login_id == login_id)?;
        if attempt.status.state.is_running() && !attempt.exchanging {
            attempt.status.state = CodeLoginState::Cancelled;
            tracing::info!(login_id, "openai-codex code sign-in cancelled");
        }
        Some(attempt.status.clone())
    }

    /// Apply `change` if `login_id` is still the running sign-in.
    fn advance(&self, login_id: &str, change: impl FnOnce(&mut Attempt)) -> bool {
        let mut current = self.lock();
        let running = current
            .as_mut()
            .filter(|a| a.status.login_id == login_id && a.status.state.is_running());
        running.map(change).is_some()
    }

    async fn drive(&self, login_id: &str) {
        // A panic must not leave the sign-in "running" for good.
        let outcome = std::panic::AssertUnwindSafe(self.run(login_id))
            .catch_unwind()
            .await
            .unwrap_or(CodeLoginState::Failed(CodeLoginFailure::Unavailable));
        let label = format!("{outcome:?}");
        if self.advance(login_id, |a| a.status.state = outcome) {
            tracing::info!(login_id, outcome = %label, "openai-codex code sign-in finished");
        }
    }

    /// The whole flow. The returned state is dropped if the sign-in was
    /// cancelled meanwhile.
    async fn run(&self, login_id: &str) -> CodeLoginState {
        use CodeLoginFailure as Why;
        use CodeLoginState as State;

        // Do not ask the person to enter a code that could not be saved.
        if store_is_inherited() {
            return State::Failed(Why::SaveFailed);
        }
        let Ok(http) = http_client() else {
            return State::Failed(Why::Unavailable);
        };
        let code = match self.request_user_code(&http).await {
            Ok(code) => code,
            Err(why) => return State::Failed(why),
        };
        let deadline = Instant::now() + self.lifetime;
        let pending = State::Pending {
            user_code: code.user_code.clone(),
            verification_url: format!("{}/codex/device", self.issuer),
            expires_at_ms: crate::epoch_millis() + self.lifetime.as_millis() as u64,
        };
        if !self.advance(login_id, |a| a.status.state = pending) {
            return State::Cancelled;
        }

        let interval = self.second * interval_secs(code.interval.as_ref());
        let grant = loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return State::Expired;
            }
            match tokio::time::timeout(left, self.poll(&http, &code)).await {
                Err(_) => return State::Expired,
                Ok(Ok(Some(grant))) => break grant,
                Ok(Ok(None)) => {}
                Ok(Err(why)) => return State::Failed(why),
            }
            let left = deadline.saturating_duration_since(Instant::now());
            tokio::time::sleep(interval.min(left)).await;
            if !self.advance(login_id, |_| {}) {
                return State::Cancelled;
            }
        };

        // The guard against cancel: it either happened before this claim (the
        // one-time code is never sent) or is too late to apply.
        if !self.advance(login_id, |a| a.exchanging = true) {
            return State::Cancelled;
        }
        let redirect_uri = format!("{}/deviceauth/callback", self.issuer);
        let params = [
            ("grant_type", "authorization_code"),
            ("client_id", CLIENT_ID),
            ("code", grant.authorization_code.as_str()),
            ("code_verifier", grant.code_verifier.as_str()),
            ("redirect_uri", redirect_uri.as_str()),
        ];
        let url = format!("{}/oauth/token", self.issuer);
        let Ok(token) = token_request_at(&http, &url, &params).await else {
            return State::Failed(Why::ExchangeFailed);
        };
        let Ok(creds) = credentials_from_token(token) else {
            return State::Failed(Why::ExchangeFailed);
        };
        match tokio::task::spawn_blocking(move || save(&creds)).await {
            Ok(true) => State::SignedIn,
            _ => State::Failed(Why::SaveFailed),
        }
    }

    async fn request_user_code(&self, http: &Client) -> Result<UserCode, CodeLoginFailure> {
        use CodeLoginFailure as Why;
        let url = format!("{}/api/accounts/deviceauth/usercode", self.issuer);
        let response = http
            .post(url)
            .json(&json!({ "client_id": CLIENT_ID }))
            .send()
            .await
            .map_err(|_| Why::Unavailable)?;
        let status = response.status();
        // 404: the issuer does not offer code sign-in.
        if status.is_client_error()
            && !matches!(
                status,
                StatusCode::NOT_FOUND | StatusCode::TOO_MANY_REQUESTS
            )
        {
            return Err(Why::Rejected);
        }
        if !status.is_success() {
            return Err(Why::Unavailable);
        }
        let body = read_body_capped(response, MAX_RESPONSE_BODY_BYTES)
            .await
            .map_err(|_| Why::Unavailable)?;
        serde_json::from_str(&body).map_err(|_| Why::Unavailable)
    }

    /// One poll. `Ok(None)`: still waiting, or a passing failure; ask again.
    async fn poll(
        &self,
        http: &Client,
        code: &UserCode,
    ) -> Result<Option<Grant>, CodeLoginFailure> {
        use CodeLoginFailure as Why;
        let url = format!("{}/api/accounts/deviceauth/token", self.issuer);
        let body = json!({
            "device_auth_id": code.device_auth_id,
            "user_code": code.user_code,
        });
        let Ok(response) = http.post(url).json(&body).send().await else {
            return Ok(None);
        };
        let status = response.status();
        if matches!(
            status,
            StatusCode::FORBIDDEN | StatusCode::NOT_FOUND | StatusCode::TOO_MANY_REQUESTS
        ) || status.is_server_error()
        {
            return Ok(None);
        }
        if status.is_client_error() {
            return Err(Why::Rejected);
        }
        if !status.is_success() {
            return Err(Why::Unavailable);
        }
        match read_body_capped(response, MAX_RESPONSE_BODY_BYTES).await {
            Ok(text) => serde_json::from_str(&text)
                .map(Some)
                .map_err(|_| Why::Unavailable),
            Err(KimiAuthError::Transport) => Ok(None),
            Err(_) => Err(Why::Unavailable),
        }
    }
}

fn http_client() -> reqwest::Result<Client> {
    Client::builder()
        .tls_built_in_webpki_certs(true)
        .tls_built_in_native_certs(true)
        // Codes and verifiers are never replayed to wherever a 3xx points.
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .user_agent(concat!("SynapsCLI/", env!("CARGO_PKG_VERSION")))
        .build()
}

#[derive(Deserialize)]
struct UserCode {
    device_auth_id: String,
    #[serde(alias = "usercode")]
    user_code: String,
    #[serde(default)]
    interval: Option<Value>,
}

impl fmt::Debug for UserCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("UserCode([REDACTED])")
    }
}

#[derive(Deserialize)]
struct Grant {
    authorization_code: String,
    code_verifier: String,
}

impl fmt::Debug for Grant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Grant([REDACTED])")
    }
}

/// The issuer sends a string; a number is accepted too.
fn interval_secs(value: Option<&Value>) -> u32 {
    let secs = match value {
        Some(Value::String(s)) => s.trim().parse().ok(),
        Some(other) => other.as_u64(),
        None => None,
    };
    secs.map_or(DEFAULT_INTERVAL_SECS, |s: u64| {
        s.clamp(1, MAX_INTERVAL_SECS)
    }) as u32
}

/// The active profile reads another profile's auth.json: writing its own would
/// hide every inherited sign-in, so it is refused (as `synaps login` does).
fn store_is_inherited() -> bool {
    let read = super::auth_file_path();
    read != crate::config::resolve_write_path("auth.json") && read.exists()
}

fn save(creds: &OAuthCredentials) -> bool {
    !store_is_inherited() && super::save_provider_auth(PROVIDER, creds).is_ok()
}

#[cfg(test)]
#[path = "codex_code_login_tests.rs"]
mod tests;
