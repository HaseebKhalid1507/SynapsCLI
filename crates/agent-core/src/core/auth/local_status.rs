//! Non-secret local login status (`SessionQuery::AuthStatus`).
//!
//! A daemon client needs to answer "is a local login present and usable for
//! provider X?" WITHOUT ever receiving the credential. This module
//! reads the local `auth.json` entry for one provider and reports booleans and
//! the access-token expiry instant only.
//!
//! INVARIANT (pinned by tests): the returned value never contains the access
//! token, the refresh token, a static API key, or the account id. It carries
//! no path either (the base dir can name the local user).

use std::path::Path;

/// What kind of local credential a provider entry holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalCredentialKind {
    OAuth,
    ApiKey,
}

/// The non-secret status of one provider's local login.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalAuthStatus {
    pub provider: String,
    /// An entry exists for this provider in the local store.
    pub present: bool,
    pub kind: Option<LocalCredentialKind>,
    /// OAuth only: a refresh token is stored, so Synaps can renew the access
    /// token itself. Always true for an API key (nothing to refresh).
    pub refreshable: bool,
    /// OAuth only: the stored access token is past its (5-minute-margin) expiry.
    pub access_expired: bool,
    /// OAuth only: the stored expiry, epoch milliseconds.
    pub expires_at_ms: Option<u64>,
    /// The entry exists but could not be parsed.
    pub unreadable: bool,
}

impl LocalAuthStatus {
    fn absent(provider: &str) -> Self {
        Self {
            provider: provider.to_string(),
            present: false,
            kind: None,
            refreshable: false,
            access_expired: false,
            expires_at_ms: None,
            unreadable: false,
        }
    }

    /// Summary verdict: `ok` (usable: an API key, a refreshable OAuth login or
    /// an unexpired access token), `missing`, `expired` (access expired and no
    /// refresh token) or `unreadable`. A provider can still reject a
    /// refreshable login (revoked at the provider); only a real request proves
    /// that, so `ok` means "Synaps has what it needs to try".
    pub fn verdict(&self) -> &'static str {
        if self.unreadable {
            return "unreadable";
        }
        if !self.present {
            return "missing";
        }
        if self.kind == Some(LocalCredentialKind::OAuth) && self.access_expired && !self.refreshable
        {
            return "expired";
        }
        "ok"
    }

    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "provider": self.provider,
            "source": "local",
            "present": self.present,
            "kind": self.kind.map(|k| match k {
                LocalCredentialKind::OAuth => "oauth",
                LocalCredentialKind::ApiKey => "api_key",
            }),
            "refreshable": self.refreshable,
            "access_expired": self.access_expired,
            "expires_at_ms": self.expires_at_ms,
            "verdict": self.verdict(),
        })
    }
}

/// Status for `provider` from the auth file at `path`, judged at `now_ms`.
/// Never fails: a missing file is `missing`, a malformed one `unreadable`.
pub fn local_auth_status_at(path: &Path, provider: &str, now_ms: u64) -> LocalAuthStatus {
    let mut out = LocalAuthStatus::absent(provider);
    if provider.trim().is_empty() || !path.exists() {
        return out;
    }
    let value: serde_json::Value = match std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
    {
        Some(v) => v,
        None => {
            out.unreadable = true;
            return out;
        }
    };
    let Some(entry) = value.get(provider) else {
        return out;
    };
    out.present = true;
    let ty = entry.get("type").and_then(|t| t.as_str()).unwrap_or("");
    if ty == "api_key" {
        let has_key = entry
            .get("key")
            .and_then(|k| k.as_str())
            .map(|k| !k.is_empty())
            .unwrap_or(false);
        if !has_key {
            out.present = false;
            return out;
        }
        out.kind = Some(LocalCredentialKind::ApiKey);
        out.refreshable = true;
        return out;
    }
    let access = entry.get("access").and_then(|a| a.as_str()).unwrap_or("");
    let refresh = entry.get("refresh").and_then(|r| r.as_str()).unwrap_or("");
    let expires = entry.get("expires").and_then(|e| e.as_u64());
    if access.is_empty() && refresh.is_empty() {
        out.present = false;
        return out;
    }
    out.kind = Some(LocalCredentialKind::OAuth);
    out.refreshable = !refresh.is_empty();
    out.expires_at_ms = expires;
    out.access_expired = access.is_empty() || expires.map(|e| now_ms >= e).unwrap_or(true);
    out
}

/// Status for `provider` from this process's active `auth.json`
/// (`SYNAPS_BASE_DIR` / profile aware, the same file `synaps login` writes).
pub fn local_auth_status(provider: &str) -> LocalAuthStatus {
    local_auth_status_at(
        &super::storage::auth_file_path(),
        provider,
        super::now_millis(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const ACCESS: &str = "acc-SECRET-0123456789";
    const REFRESH: &str = "ref-SECRET-9876543210";
    const KEY: &str = "sk-SECRET-key-abcdef";

    fn write(dir: &tempfile::TempDir, body: serde_json::Value) -> std::path::PathBuf {
        let p = dir.path().join("auth.json");
        std::fs::write(&p, serde_json::to_string(&body).unwrap()).unwrap();
        p
    }

    fn assert_no_secret(v: &serde_json::Value) {
        let s = v.to_string();
        for secret in [ACCESS, REFRESH, KEY, "acct-123", "auth.json"] {
            assert!(!s.contains(secret), "status leaked {secret}: {s}");
        }
    }

    #[test]
    fn missing_file_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let s = local_auth_status_at(&dir.path().join("auth.json"), "openai-codex", 10);
        assert_eq!(s.verdict(), "missing");
        assert!(!s.present);
    }

    #[test]
    fn provider_absent_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let p = write(
            &dir,
            serde_json::json!({"anthropic": {"type":"oauth","access":ACCESS,"refresh":REFRESH,"expires": 100}}),
        );
        assert_eq!(
            local_auth_status_at(&p, "openai-codex", 10).verdict(),
            "missing"
        );
    }

    #[test]
    fn refreshable_oauth_is_ok_even_when_access_expired() {
        let dir = tempfile::tempdir().unwrap();
        let p = write(
            &dir,
            serde_json::json!({"openai-codex": {"type":"oauth","access":ACCESS,"refresh":REFRESH,"expires": 100,"accountId":"acct-123"}}),
        );
        let s = local_auth_status_at(&p, "openai-codex", 200);
        assert_eq!(s.verdict(), "ok");
        assert!(s.access_expired && s.refreshable);
        assert_eq!(s.expires_at_ms, Some(100));
        assert_no_secret(&s.to_json());
    }

    #[test]
    fn expired_access_without_refresh_is_expired() {
        let dir = tempfile::tempdir().unwrap();
        let p = write(
            &dir,
            serde_json::json!({"openai-codex": {"type":"oauth","access":ACCESS,"refresh":"","expires": 100}}),
        );
        let s = local_auth_status_at(&p, "openai-codex", 200);
        assert_eq!(s.verdict(), "expired");
        assert_no_secret(&s.to_json());
    }

    #[test]
    fn unexpired_access_without_refresh_is_ok() {
        let dir = tempfile::tempdir().unwrap();
        let p = write(
            &dir,
            serde_json::json!({"openai-codex": {"type":"oauth","access":ACCESS,"refresh":"","expires": 1000}}),
        );
        assert_eq!(
            local_auth_status_at(&p, "openai-codex", 200).verdict(),
            "ok"
        );
    }

    #[test]
    fn api_key_is_ok_and_never_echoed() {
        let dir = tempfile::tempdir().unwrap();
        let p = write(
            &dir,
            serde_json::json!({"openai": {"type":"api_key","key":KEY}}),
        );
        let s = local_auth_status_at(&p, "openai", 0);
        assert_eq!(s.verdict(), "ok");
        assert_eq!(s.to_json()["kind"], "api_key");
        assert_no_secret(&s.to_json());
    }

    #[test]
    fn empty_api_key_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let p = write(
            &dir,
            serde_json::json!({"openai": {"type":"api_key","key":""}}),
        );
        assert_eq!(local_auth_status_at(&p, "openai", 0).verdict(), "missing");
    }

    #[test]
    fn malformed_file_is_unreadable() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("auth.json");
        std::fs::write(&p, "{not json").unwrap();
        assert_eq!(
            local_auth_status_at(&p, "openai-codex", 0).verdict(),
            "unreadable"
        );
    }

    #[test]
    fn json_shape_is_stable() {
        let dir = tempfile::tempdir().unwrap();
        let p = write(
            &dir,
            serde_json::json!({"openai-codex": {"type":"oauth","access":ACCESS,"refresh":REFRESH,"expires": 500}}),
        );
        let v = local_auth_status_at(&p, "openai-codex", 100).to_json();
        assert_eq!(v["source"], "local");
        assert_eq!(v["present"], true);
        assert_eq!(v["kind"], "oauth");
        assert_eq!(v["access_expired"], false);
        assert_eq!(v["verdict"], "ok");
        let mut keys: Vec<_> = v.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(
            keys,
            [
                "access_expired",
                "expires_at_ms",
                "kind",
                "present",
                "provider",
                "refreshable",
                "source",
                "verdict"
            ]
        );
    }
}
