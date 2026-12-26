//! Loopback fake issuer and a temporary `SYNAPS_BASE_DIR`; nothing here
//! reaches the network or the real store.

use std::collections::{BTreeMap, VecDeque};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serial_test::serial;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Notify;

use super::*;

const USERCODE: &str = "/api/accounts/deviceauth/usercode";
const POLL: &str = "/api/accounts/deviceauth/token";
const EXCHANGE: &str = "/oauth/token";

const USER_CODE: &str = "WXYZ-98765";
const DEVICE_AUTH_ID: &str = "dev-auth-SECRET";
const AUTH_CODE: &str = "authz-SECRET";
const VERIFIER: &str = "verifier-SECRET";
const ACCOUNT: &str = "acct-SECRET";
const REFRESH: &str = "refresh-SECRET";

#[derive(Clone)]
enum Reply {
    Send(u16, String),
    /// Close the connection without an answer.
    Drop,
    /// Answer only once notified.
    Held(Arc<Notify>, u16, String),
}

/// Scripted replies per path (the last one repeats) and every request seen.
#[derive(Default)]
struct Issuer {
    script: Mutex<BTreeMap<&'static str, VecDeque<Reply>>>,
    seen: Mutex<Vec<(String, String)>>,
    url: Mutex<String>,
}

impl Issuer {
    async fn start() -> Arc<Self> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let issuer = Arc::new(Self::default());
        *issuer.url.lock().unwrap() = format!("http://{}", listener.local_addr().unwrap());
        let served = issuer.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(served.clone().serve(stream));
            }
        });
        issuer
    }

    /// A fake that walks the whole flow: waiting once, then a grant.
    async fn happy() -> Arc<Self> {
        let issuer = Self::start().await;
        issuer.on(USERCODE, vec![Reply::Send(200, usercode_body(json!("1")))]);
        issuer.on(
            POLL,
            vec![
                Reply::Send(403, "{}".into()),
                Reply::Send(200, grant_body()),
            ],
        );
        issuer.on(EXCHANGE, vec![Reply::Send(200, token_body())]);
        issuer
    }

    fn on(&self, path: &'static str, replies: Vec<Reply>) {
        self.script.lock().unwrap().insert(path, replies.into());
    }

    fn url(&self) -> String {
        self.url.lock().unwrap().clone()
    }

    fn bodies(&self, path: &str) -> Vec<String> {
        let seen = self.seen.lock().unwrap();
        seen.iter()
            .filter(|(p, _)| p == path)
            .map(|(_, body)| body.clone())
            .collect()
    }

    fn count(&self, path: &str) -> usize {
        self.bodies(path).len()
    }

    fn requests(&self) -> usize {
        self.seen.lock().unwrap().len()
    }

    async fn serve(self: Arc<Self>, mut stream: tokio::net::TcpStream) {
        let mut raw = Vec::new();
        let (path, body) = loop {
            let mut chunk = [0u8; 4096];
            match stream.read(&mut chunk).await {
                Ok(0) | Err(_) => return,
                Ok(n) => raw.extend_from_slice(&chunk[..n]),
            }
            let text = String::from_utf8_lossy(&raw);
            let Some((head, body)) = text.split_once("\r\n\r\n") else {
                continue;
            };
            let length = head
                .lines()
                .filter_map(|l| l.split_once(':'))
                .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                .and_then(|(_, v)| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if body.len() >= length {
                let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
                break (path, body.to_string());
            }
        };
        let reply = {
            let mut script = self.script.lock().unwrap();
            script.get_mut(path.as_str()).and_then(|queue| {
                if queue.len() > 1 {
                    queue.pop_front()
                } else {
                    queue.front().cloned()
                }
            })
        };
        self.seen.lock().unwrap().push((path, body));
        let (status, body) = match reply {
            Some(Reply::Send(status, body)) => (status, body),
            Some(Reply::Held(gate, status, body)) => {
                gate.notified().await;
                (status, body)
            }
            Some(Reply::Drop) | None => return,
        };
        // A 3xx body names where it points.
        let location = if (300..400).contains(&status) {
            format!("Location: {body}\r\n")
        } else {
            String::new()
        };
        let response = format!(
            "HTTP/1.1 {status} X\r\n{location}Content-Type: application/json\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(response.as_bytes()).await;
        let _ = stream.shutdown().await;
    }
}

fn usercode_body(interval: Value) -> String {
    json!({ "device_auth_id": DEVICE_AUTH_ID, "user_code": USER_CODE, "interval": interval })
        .to_string()
}

fn grant_body() -> String {
    json!({
        "authorization_code": AUTH_CODE,
        "code_challenge": "challenge",
        "code_verifier": VERIFIER,
    })
    .to_string()
}

fn access_token() -> String {
    let claims = json!({ "https://api.openai.com/auth": { "chatgpt_account_id": ACCOUNT } });
    format!("h.{}.s", URL_SAFE_NO_PAD.encode(claims.to_string()))
}

fn token_body() -> String {
    json!({ "access_token": access_token(), "refresh_token": REFRESH, "expires_in": 3600 })
        .to_string()
}

/// A temporary store holding another provider's sign-in.
struct Store {
    dir: tempfile::TempDir,
    previous: Option<std::ffi::OsString>,
}

const OTHERS: &str = r#"{"anthropic":{"type":"oauth","refresh":"r","access":"a","expires":1,"extra":{"keep":true}}}"#;

impl Store {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let previous = std::env::var_os("SYNAPS_BASE_DIR");
        std::env::set_var("SYNAPS_BASE_DIR", dir.path());
        std::fs::write(dir.path().join("auth.json"), OTHERS).unwrap();
        Self { dir, previous }
    }

    fn text(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("auth.json")).unwrap()
    }

    fn json(&self) -> Value {
        serde_json::from_str(&self.text()).unwrap()
    }

    fn untouched(&self) -> bool {
        self.text() == OTHERS
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        match self.previous.take() {
            Some(v) => std::env::set_var("SYNAPS_BASE_DIR", v),
            None => std::env::remove_var("SYNAPS_BASE_DIR"),
        }
    }
}

fn login_for(issuer: &Issuer) -> CodeLogin {
    CodeLogin::for_tests(
        &issuer.url(),
        Duration::from_millis(2),
        Duration::from_secs(20),
    )
}

async fn eventually(what: &str, check: impl Fn() -> bool) {
    for _ in 0..2000 {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("timed out waiting for {what}");
}

async fn finished(login: &CodeLogin, id: &str) -> CodeLoginStatus {
    eventually("a finished sign-in", || {
        !login.status(id).unwrap().state.is_running()
    })
    .await;
    login.status(id).unwrap()
}

#[tokio::test]
#[serial]
async fn happy_path_saves_the_sign_in_and_keeps_other_entries() {
    let store = Store::new();
    let issuer = Issuer::happy().await;
    let held = Arc::new(Notify::new());
    issuer.on(
        POLL,
        vec![
            Reply::Held(held.clone(), 403, "{}".into()),
            Reply::Send(200, grant_body()),
        ],
    );
    let login = login_for(&issuer);

    let started = login.start();
    assert_eq!(started.state, CodeLoginState::Starting);
    let id = started.login_id.clone();
    assert_eq!(
        started.to_json(),
        json!({ "login_id": id, "provider": "openai-codex", "state": "starting" })
    );

    eventually("the first poll", || issuer.count(POLL) == 1).await;
    let before_ms = crate::epoch_millis();
    let pending = login.status(&id).unwrap().to_json();
    let expires = pending["expires_at_ms"].as_u64().unwrap();
    assert!(
        expires > before_ms && expires <= before_ms + 20_000,
        "{expires}"
    );
    assert_eq!(
        pending,
        json!({
            "login_id": id,
            "provider": "openai-codex",
            "state": "pending",
            "user_code": USER_CODE,
            "verification_url": format!("{}/codex/device", issuer.url()),
            "expires_at_ms": expires,
        })
    );
    assert!(store.untouched());

    held.notify_one();
    assert_eq!(
        finished(&login, &id).await.to_json(),
        json!({ "login_id": id, "provider": "openai-codex", "state": "signed_in" })
    );

    let json_body =
        |path: &str| -> Value { serde_json::from_str(&issuer.bodies(path)[0]).unwrap() };
    assert_eq!(json_body(USERCODE), json!({ "client_id": CLIENT_ID }));
    assert_eq!(
        json_body(POLL),
        json!({ "device_auth_id": DEVICE_AUTH_ID, "user_code": USER_CODE })
    );
    let form: BTreeMap<String, String> =
        url::form_urlencoded::parse(issuer.bodies(EXCHANGE)[0].as_bytes())
            .into_owned()
            .collect();
    let redirect = format!("{}/deviceauth/callback", issuer.url());
    let expected = [
        ("grant_type", "authorization_code"),
        ("client_id", CLIENT_ID),
        ("code", AUTH_CODE),
        ("code_verifier", VERIFIER),
        ("redirect_uri", redirect.as_str()),
    ];
    assert_eq!(
        form,
        expected
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    );
    assert_eq!(issuer.count(EXCHANGE), 1);

    let saved = store.json();
    let others: Value = serde_json::from_str(OTHERS).unwrap();
    assert_eq!(saved["anthropic"], others["anthropic"]);
    assert_eq!(saved["openai-codex"]["type"], "oauth");
    assert_eq!(saved["openai-codex"]["refresh"], REFRESH);
    assert_eq!(saved["openai-codex"]["access"], access_token());
    assert_eq!(saved["openai-codex"]["accountId"], ACCOUNT);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = std::fs::metadata(store.dir.path().join("auth.json")).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    }
}

#[test]
fn interval_accepts_a_string_or_a_number_within_bounds() {
    for (given, want) in [
        (json!("7"), 7),
        (json!(" 7 "), 7),
        (json!(7), 7),
        (json!("0"), 1),
        (json!(0), 1),
        (json!("600"), 30),
        (json!("soon"), 5),
        (json!(-3), 5),
        (json!(null), 5),
    ] {
        assert_eq!(interval_secs(Some(&given)), want, "{given}");
    }
    assert_eq!(interval_secs(None), 5);
}

#[tokio::test]
#[serial]
async fn numeric_interval_and_usercode_alias_are_understood() {
    let _store = Store::new();
    let issuer = Issuer::happy().await;
    let body = json!({ "device_auth_id": DEVICE_AUTH_ID, "usercode": USER_CODE, "interval": 2 });
    issuer.on(USERCODE, vec![Reply::Send(200, body.to_string())]);
    let login = login_for(&issuer);
    let id = login.start().login_id;
    assert_eq!(finished(&login, &id).await.state, CodeLoginState::SignedIn);
    let poll: Value = serde_json::from_str(&issuer.bodies(POLL)[0]).unwrap();
    assert_eq!(poll["user_code"], USER_CODE);
}

#[tokio::test]
#[serial]
async fn passing_failures_while_polling_do_not_end_the_sign_in() {
    let store = Store::new();
    let issuer = Issuer::happy().await;
    issuer.on(
        POLL,
        vec![
            Reply::Send(500, "oops".into()),
            Reply::Drop,
            Reply::Send(429, "{}".into()),
            Reply::Send(503, "".into()),
            Reply::Send(404, "{}".into()),
            Reply::Send(200, grant_body()),
        ],
    );
    let login = login_for(&issuer);
    let id = login.start().login_id;
    assert_eq!(finished(&login, &id).await.state, CodeLoginState::SignedIn);
    assert_eq!(issuer.count(POLL), 6);
    assert_eq!(store.json()["openai-codex"]["refresh"], REFRESH);
}

#[tokio::test]
#[serial]
async fn a_code_that_is_never_entered_expires() {
    let store = Store::new();
    let issuer = Issuer::happy().await;
    issuer.on(POLL, vec![Reply::Send(403, "{}".into())]);
    let login = CodeLogin::for_tests(
        &issuer.url(),
        Duration::from_millis(2),
        Duration::from_millis(150),
    );
    let id = login.start().login_id;
    assert_eq!(finished(&login, &id).await.state, CodeLoginState::Expired);
    assert!(issuer.count(POLL) > 1);
    assert_eq!(issuer.count(EXCHANGE), 0);
    assert!(store.untouched());
}

#[tokio::test]
#[serial]
async fn an_unanswered_poll_expires_at_the_deadline() {
    let _store = Store::new();
    let issuer = Issuer::happy().await;
    issuer.on(POLL, vec![Reply::Held(Arc::default(), 403, "{}".into())]);
    let login = CodeLogin::for_tests(
        &issuer.url(),
        Duration::from_millis(2),
        Duration::from_millis(150),
    );
    let id = login.start().login_id;
    assert_eq!(finished(&login, &id).await.state, CodeLoginState::Expired);
}

#[tokio::test]
#[serial]
async fn refusals_end_the_sign_in_with_a_reason() {
    use CodeLoginFailure as Why;
    let store = Store::new();
    for (path, status, want) in [
        (USERCODE, 401, Why::Rejected),
        (USERCODE, 404, Why::Unavailable),
        (USERCODE, 429, Why::Unavailable),
        (USERCODE, 500, Why::Unavailable),
        (USERCODE, 200, Why::Unavailable), // not the expected body
        (POLL, 400, Why::Rejected),
        (POLL, 401, Why::Rejected),
        (POLL, 200, Why::Unavailable),
        (EXCHANGE, 400, Why::ExchangeFailed),
        (EXCHANGE, 200, Why::ExchangeFailed),
    ] {
        let issuer = Issuer::happy().await;
        issuer.on(path, vec![Reply::Send(status, "{}".into())]);
        let login = login_for(&issuer);
        let id = login.start().login_id;
        let done = finished(&login, &id).await;
        assert_eq!(done.state, CodeLoginState::Failed(want), "{path} {status}");
        assert_eq!(
            done.to_json(),
            json!({
                "login_id": id,
                "provider": "openai-codex",
                "state": "failed",
                "reason": want.as_str(),
            })
        );
        assert_eq!(issuer.count(path), 1, "{path} {status}");
    }
    assert!(store.untouched());
}

#[tokio::test]
#[serial]
async fn redirects_are_not_followed() {
    let _store = Store::new();
    for path in [USERCODE, POLL, EXCHANGE] {
        let elsewhere = Issuer::happy().await;
        let issuer = Issuer::happy().await;
        let target = format!("{}{path}", elsewhere.url());
        issuer.on(path, vec![Reply::Send(307, target)]);
        let login = login_for(&issuer);
        let id = login.start().login_id;
        let done = finished(&login, &id).await;
        assert!(matches!(done.state, CodeLoginState::Failed(_)), "{path}");
        assert_eq!(elsewhere.requests(), 0, "{path}");
    }
}

#[tokio::test]
#[serial]
async fn an_oversized_answer_is_refused() {
    let _store = Store::new();
    let issuer = Issuer::happy().await;
    let huge = json!({
        "device_auth_id": "d",
        "user_code": "c",
        "pad": "x".repeat(MAX_RESPONSE_BODY_BYTES),
    });
    issuer.on(USERCODE, vec![Reply::Send(200, huge.to_string())]);
    let login = login_for(&issuer);
    let id = login.start().login_id;
    assert_eq!(
        finished(&login, &id).await.state,
        CodeLoginState::Failed(CodeLoginFailure::Unavailable)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial]
async fn racing_starts_share_one_sign_in() {
    let _store = Store::new();
    let issuer = Issuer::happy().await;
    let held = Arc::new(Notify::new());
    issuer.on(
        USERCODE,
        vec![Reply::Held(held.clone(), 200, usercode_body(json!("1")))],
    );
    let login = login_for(&issuer);
    let barrier = Arc::new(tokio::sync::Barrier::new(16));
    let starts: Vec<_> = (0..16)
        .map(|_| {
            let (login, barrier) = (login.clone(), barrier.clone());
            tokio::spawn(async move {
                barrier.wait().await;
                login.start()
            })
        })
        .collect();
    let mut ids = std::collections::BTreeSet::new();
    for start in starts {
        ids.insert(start.await.unwrap().login_id);
    }
    assert_eq!(ids.len(), 1);
    let id = ids.pop_first().unwrap();

    // While pending, a second start answers as the first did.
    held.notify_one();
    eventually("pending or later", || {
        login.status(&id).unwrap().state != CodeLoginState::Starting
    })
    .await;
    finished(&login, &id).await;
    assert_eq!(issuer.count(USERCODE), 1);
    assert_eq!(issuer.count(EXCHANGE), 1);
}

#[tokio::test]
#[serial]
async fn a_second_start_returns_the_pending_sign_in_and_a_later_one_replaces_it() {
    let _store = Store::new();
    let issuer = Issuer::happy().await;
    issuer.on(POLL, vec![Reply::Send(403, "{}".into())]);
    let login = login_for(&issuer);
    let id = login.start().login_id;
    eventually("pending", || issuer.count(POLL) > 0).await;

    let again = login.start();
    assert_eq!(again.login_id, id);
    assert_eq!(again.state, CodeLoginState::Starting);
    assert_eq!(issuer.count(USERCODE), 1);

    login.cancel(&id);
    let next = login.start().login_id;
    assert_ne!(next, id);
    assert!(login.status(&id).is_none());
    assert!(login.cancel(&id).is_none());
    assert!(login.status("nope").is_none());
    login.cancel(&next);
}

#[tokio::test]
#[serial]
async fn cancel_while_waiting_stops_polling() {
    let store = Store::new();
    let issuer = Issuer::happy().await;
    issuer.on(POLL, vec![Reply::Send(403, "{}".into())]);
    let login = login_for(&issuer);
    let id = login.start().login_id;
    eventually("polling", || issuer.count(POLL) > 0).await;

    let cancelled = login.cancel(&id).unwrap();
    assert_eq!(
        cancelled.to_json(),
        json!({ "login_id": id, "provider": "openai-codex", "state": "cancelled" })
    );
    // One poll may already be on its way.
    tokio::time::sleep(Duration::from_millis(50)).await;
    let polls = issuer.count(POLL);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(issuer.count(POLL), polls);
    assert_eq!(login.status(&id).unwrap().state, CodeLoginState::Cancelled);
    assert_eq!(issuer.count(EXCHANGE), 0);
    assert!(store.untouched());
}

/// The grant arrives after the cancel: the one-time code is never sent.
#[tokio::test]
#[serial]
async fn a_cancelled_sign_in_never_writes() {
    let store = Store::new();
    let issuer = Issuer::happy().await;
    let held = Arc::new(Notify::new());
    issuer.on(POLL, vec![Reply::Held(held.clone(), 200, grant_body())]);
    let login = login_for(&issuer);
    let id = login.start().login_id;
    eventually("the poll", || issuer.count(POLL) == 1).await;

    assert_eq!(login.cancel(&id).unwrap().state, CodeLoginState::Cancelled);
    held.notify_one();
    tokio::time::sleep(Duration::from_millis(200)).await;

    assert_eq!(issuer.count(EXCHANGE), 0);
    assert!(store.untouched());
    assert_eq!(login.status(&id).unwrap().state, CodeLoginState::Cancelled);
}

#[tokio::test]
#[serial]
async fn cancel_during_the_exchange_reports_the_real_result() {
    let store = Store::new();
    let issuer = Issuer::happy().await;
    let held = Arc::new(Notify::new());
    issuer.on(EXCHANGE, vec![Reply::Held(held.clone(), 200, token_body())]);
    let login = login_for(&issuer);
    let id = login.start().login_id;
    eventually("the exchange", || issuer.count(EXCHANGE) == 1).await;

    assert!(matches!(
        login.cancel(&id).unwrap().state,
        CodeLoginState::Pending { .. }
    ));
    assert_eq!(login.start().login_id, id);
    held.notify_one();
    assert_eq!(finished(&login, &id).await.state, CodeLoginState::SignedIn);
    assert_eq!(store.json()["openai-codex"]["refresh"], REFRESH);
    // A finished sign-in is left as it is.
    assert_eq!(login.cancel(&id).unwrap().state, CodeLoginState::SignedIn);
}

#[tokio::test]
#[serial]
async fn a_failed_exchange_is_not_retried() {
    let store = Store::new();
    for reply in [Reply::Send(500, "{}".into()), Reply::Drop] {
        let issuer = Issuer::happy().await;
        issuer.on(EXCHANGE, vec![reply, Reply::Send(200, token_body())]);
        let login = login_for(&issuer);
        let id = login.start().login_id;
        assert_eq!(
            finished(&login, &id).await.state,
            CodeLoginState::Failed(CodeLoginFailure::ExchangeFailed)
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(issuer.count(EXCHANGE), 1);
    }
    assert!(store.untouched());
}

#[tokio::test]
#[serial]
async fn a_store_that_cannot_be_written_reports_save_failed() {
    let store = Store::new();
    let path = store.dir.path().join("auth.json");
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    let issuer = Issuer::happy().await;
    let login = login_for(&issuer);
    let id = login.start().login_id;
    assert_eq!(
        finished(&login, &id).await.state,
        CodeLoginState::Failed(CodeLoginFailure::SaveFailed)
    );
}

#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Logs {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
#[serial]
async fn no_secret_reaches_debug_output_answers_or_logs() {
    let store = Store::new();
    let logs = Logs::default();
    let writer = logs.clone();
    let _guard = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish(),
    );
    // Both fakes echo every secret back in the error they end with.
    let echo = json!({
        "error": "invalid_grant",
        "echo": [DEVICE_AUTH_ID, USER_CODE, AUTH_CODE, VERIFIER, REFRESH],
    })
    .to_string();
    let mut shown = Vec::new();
    for path in [POLL, EXCHANGE] {
        let issuer = Issuer::happy().await;
        let held = Arc::new(Notify::new());
        let waiting = Reply::Held(held.clone(), 403, "{}".into());
        let answer = if path == POLL {
            vec![waiting, Reply::Send(400, echo.clone())]
        } else {
            vec![waiting, Reply::Send(200, grant_body())]
        };
        issuer.on(POLL, answer);
        if path == EXCHANGE {
            issuer.on(EXCHANGE, vec![Reply::Send(400, echo.clone())]);
        }
        let login = login_for(&issuer);
        let id = login.start().login_id;
        eventually("the poll", || issuer.count(POLL) == 1).await;
        let pending = login.status(&id).unwrap();
        shown.push(format!("{pending:?} {login:?}"));
        held.notify_one();
        let done = finished(&login, &id).await;
        shown.push(format!("{done:?} {login:?} {}", done.to_json()));
    }
    let code: UserCode = serde_json::from_str(&usercode_body(json!("1"))).unwrap();
    let grant: Grant = serde_json::from_str(&grant_body()).unwrap();
    shown.push(format!("{code:?} {grant:?}"));
    let response =
        json!({ "access_token": access_token(), "refresh_token": REFRESH, "expires_in": 1 });
    let response: crate::auth::openai_codex::CodexTokenResponse =
        serde_json::from_value(response).unwrap();
    shown.push(format!("{response:?}"));
    shown.push(format!("{:?}", credentials_from_token(response).unwrap()));

    // A successful one, for the log lines of that path.
    let issuer = Issuer::happy().await;
    let login = login_for(&issuer);
    let id = login.start().login_id;
    let done = finished(&login, &id).await;
    shown.push(format!("{done:?} {login:?} {}", done.to_json()));
    assert_eq!(store.json()["openai-codex"]["refresh"], REFRESH);

    let logs = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    assert!(
        logs.contains("code sign-in finished"),
        "nothing captured: {logs}"
    );
    shown.push(logs);
    let text = shown.join("\n");
    let token = access_token();
    let path = store.dir.path().to_string_lossy().into_owned();
    for secret in [
        USER_CODE,
        DEVICE_AUTH_ID,
        AUTH_CODE,
        VERIFIER,
        ACCOUNT,
        REFRESH,
        token.as_str(),
        path.as_str(),
    ] {
        assert!(!text.contains(secret), "{secret} leaked in:\n{text}");
    }
}

#[tokio::test]
#[serial]
async fn the_saved_sign_in_is_renewed_through_the_broker() {
    use crate::auth::broker::{CredentialBroker, LocalBroker};
    use crate::auth::{CredentialRef, OAuthProviderId};

    let store = Store::new();
    let issuer = Issuer::happy().await;
    let renewed = format!("{}x", access_token());
    let body = |access: &str, refresh: &str, expires_in: u64| {
        let body =
            json!({ "access_token": access, "refresh_token": refresh, "expires_in": expires_in });
        Reply::Send(200, body.to_string())
    };
    // The sign-in saves a token that has already run out.
    issuer.on(
        EXCHANGE,
        vec![
            body(&access_token(), REFRESH, 0),
            body(&renewed, "refresh-2", 3600),
        ],
    );
    let login = login_for(&issuer);
    let id = login.start().login_id;
    assert_eq!(finished(&login, &id).await.state, CodeLoginState::SignedIn);

    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let broker = LocalBroker::new(http)
        .with_openai_codex_token_url_for_tests(format!("{}{EXCHANGE}", issuer.url()));
    let cred = CredentialRef::default_for(OAuthProviderId::OpenAiCodex);
    let vended = broker.access_token_for(&cred).await.unwrap();

    assert_eq!(vended.token, renewed);
    assert!(issuer.bodies(EXCHANGE)[1].contains("grant_type=refresh_token"));
    assert_eq!(store.json()["openai-codex"]["refresh"], "refresh-2");
}

#[test]
fn every_failure_reason_has_its_contract_name() {
    use CodeLoginFailure as Why;
    for (why, reason) in [
        (Why::Unavailable, "unavailable"),
        (Why::Rejected, "rejected"),
        (Why::ExchangeFailed, "exchange_failed"),
        (Why::SaveFailed, "save_failed"),
    ] {
        let status = CodeLoginStatus {
            login_id: "id-1".into(),
            state: CodeLoginState::Failed(why),
        };
        assert_eq!(
            status.to_json(),
            json!({ "login_id": "id-1", "provider": "openai-codex", "state": "failed", "reason": reason })
        );
    }
}
