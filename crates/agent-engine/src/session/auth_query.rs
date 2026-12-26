//! `SessionQuery::AuthStatus` and the code sign-in queries. Answered live or
//! parked: nothing here waits or needs the session woken.

use serde_json::{json, Value};

use super::actor::SessionActor;
use super::{ClientId, SessionQuery};
use crate::auth::codex_code_login::{CodeLoginStatus, PROVIDER};

fn refusal(why: &str) -> Value {
    json!({ "error": why })
}

impl SessionActor {
    pub(super) fn auth_answer(&self, from: Option<ClientId>, query: &SessionQuery) -> Value {
        // Watching an owned session allows reading, not starting or stopping.
        let watcher = from.is_some_and(|c| self.watches_owned(c));
        let login = self.host.code_login();
        let known = |status: Option<CodeLoginStatus>| {
            status.map_or_else(|| refusal("unknown_login"), |s| s.to_json())
        };
        match query {
            SessionQuery::AuthStatus { provider } if self.runtime.is_live() => {
                self.runtime.auth_status_json(provider)
            }
            SessionQuery::AuthStatus { provider } => crate::runtime::auth_status_for_source(
                &self.host.config().auth.credential_source(),
                provider,
            ),
            SessionQuery::AuthLoginStart { .. } | SessionQuery::AuthLoginCancel { .. }
                if watcher =>
            {
                refusal("not_owner")
            }
            SessionQuery::AuthLoginStart { provider } if provider != PROVIDER => {
                refusal("unsupported_provider")
            }
            SessionQuery::AuthLoginStart { .. } if self.signs_in_remotely() => {
                refusal("remote_source")
            }
            SessionQuery::AuthLoginStart { .. } => login.start().to_json(),
            SessionQuery::AuthLoginStatus { login_id } => known(login.status(login_id)),
            SessionQuery::AuthLoginCancel { login_id } => known(login.cancel(login_id)),
            _ => Value::Null,
        }
    }

    /// A broker serves this session, or would serve a new one.
    fn signs_in_remotely(&self) -> bool {
        (self.runtime.is_live() && self.runtime.uses_remote_credentials())
            || self.host.config().auth.credential_source().is_remote()
    }
}
