//! Default-on xai-auth Responses routing. Only the random UUID goes on the wire;
//! the broker's visible selector is for local change detection, not key material.

use crate::auth::AccountSelector;
use crate::session::types::SessionEnv;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

const SWITCH: &str = "SYNAPS_XAI_CACHE_AFFINITY";

// Default on; keep treating explicit values other than `1` as disabled.
fn enabled_for(env: Option<&SessionEnv>) -> bool {
    match env {
        // A daemon session's snapshot is authoritative, even when empty.
        Some(vars) => vars
            .iter()
            .rev()
            .find(|(k, _)| k == SWITCH)
            .is_none_or(|(_, v)| v == "1"),
        None => std::env::var_os(SWITCH).is_none_or(|v| v == "1"),
    }
}

// No Debug or serialization. Cloned for rounds and same-conversation drivers,
// never shared by independent runtimes. Off has no allocation or selector lookup.
#[derive(Clone, Default)]
pub(super) struct Affinity(Option<Arc<Mutex<Option<Binding>>>>);

struct Binding {
    selector: AccountSelector,
    key: Uuid,
}

impl Affinity {
    pub(super) fn from_env(env: Option<&SessionEnv>) -> Self {
        Self(enabled_for(env).then(Arc::default))
    }

    pub(super) fn enabled(&self) -> bool {
        self.0.is_some()
    }

    pub(super) fn fresh(&self) -> Self {
        Self(self.0.as_ref().map(|_| Arc::default()))
    }

    pub(super) fn set_env(&mut self, env: Option<&SessionEnv>) {
        let on = enabled_for(env);
        if on != self.enabled() {
            self.0 = on.then(Arc::default);
        }
    }

    /// In-place for a committed rollover: the next round and the owner of
    /// the driver turn must both see the new window, even after cancellation.
    pub(super) fn reset(&self) {
        if let Some(slot) = &self.0 {
            *slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        }
    }

    pub(super) fn key(&self, selector: &AccountSelector) -> Option<String> {
        let slot = self.0.as_ref()?;
        let mut current = slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if current.as_ref().is_some_and(|b| &b.selector != selector) {
            *current = None;
        }
        let binding = current.get_or_insert_with(|| Binding {
            selector: selector.clone(),
            key: Uuid::new_v4(),
        });
        Some(binding.key.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::openai::catalog::CodexRequestRole;
    use crate::Runtime;

    const MODEL: &str = "xai-auth/grok-4.5";

    fn runtime() -> Runtime {
        let mut rt = Runtime::new_headless();
        rt.set_model(MODEL.into());
        rt.set_env(Some(vec![]));
        rt.begin_conversation(Some("example".into()));
        rt
    }

    #[test]
    #[serial_test::serial(synaps_base_dir)]
    fn default_on_with_session_snapshot_taking_precedence() {
        use crate::test_env::EnvVarGuard;
        let _unset = EnvVarGuard::remove(SWITCH);
        assert!(Affinity::from_env(None).enabled());
        let _off = EnvVarGuard::set(SWITCH, "0");
        assert!(!Affinity::from_env(None).enabled());
        assert!(Affinity::from_env(Some(&SessionEnv::new())).enabled());
        let _on = EnvVarGuard::set(SWITCH, "1");
        assert!(Affinity::from_env(None).enabled());
        let (vars, stripped) =
            crate::session::types::strip_client_env([(SWITCH.into(), "0".into())]);
        assert!(stripped.is_empty());
        assert!(!Affinity::from_env(Some(&vars)).enabled());
    }

    #[test]
    fn session_opt_out_drops_the_previous_key() {
        let mut rt = runtime();
        let slot = AccountSelector::parse("default").unwrap();
        let key = |rt: &Runtime| {
            rt.effective_trace_context()
                .xai_affinity
                .key(&slot)
                .unwrap()
        };
        let original = key(&rt);
        assert_eq!(original, key(&rt));
        assert!(!rt.trace_context().xai_affinity.enabled());
        rt.set_env(Some(vec![(SWITCH.into(), "1".into())]));
        assert_eq!(original, key(&rt));
        for value in ["0", "", "false", "yes", "not-a-key"] {
            rt.set_env(Some(vec![(SWITCH.into(), value.into())]));
            assert!(!rt.effective_trace_context().xai_affinity.enabled());
        }
        rt.set_env(Some(vec![]));
        assert_ne!(original, key(&rt));
    }

    #[tokio::test]
    async fn conversation_clear_reload_rollover_and_binding_boundaries() {
        let mut rt = runtime();
        let default = AccountSelector::parse("default").unwrap();
        let key = |rt: &Runtime| {
            rt.effective_trace_context()
                .xai_affinity
                .key(&default)
                .unwrap()
        };
        let mut previous = key(&rt);
        let mut rotated = |rt: &Runtime| {
            let next = key(rt);
            assert_ne!(previous, next);
            assert_eq!(next, key(rt));
            previous = next;
        };
        rt.begin_conversation(Some("example".into())); // explicit resume of same id
        rotated(&rt);
        rt.set_session_id(Some("successor".into()));
        rotated(&rt);
        rt.reset_context_continuation("successor", &[]);
        rotated(&rt);
        let mut conversation = crate::engine::session::ConversationState::new(crate::Session::new(
            MODEL, "adaptive", None,
        ));
        conversation.clear(&rt).await; // empty: no journal write
        rotated(&rt);
        let turn = rt.effective_trace_context();
        turn.xai_affinity.reset(); // committed window, also seen by next turn
        rotated(&rt);
        assert_eq!(turn.xai_affinity.key(&default).unwrap(), key(&rt));
        rt.set_model("xai-auth/grok-4.6".into());
        rotated(&rt);
        rt.set_model("openai-codex/gpt-5.6-sol".into());
        assert!(!rt.effective_trace_context().xai_affinity.enabled());
        rt.set_model(MODEL.into());
        rotated(&rt);
        let other = AccountSelector::parse("other").unwrap();
        let named = rt
            .effective_trace_context()
            .xai_affinity
            .key(&other)
            .unwrap();
        assert_ne!(named, key(&rt));
        rotated(&rt);
        // The headless fixture isn't OAuth-managed; no broker or I/O on reload.
        assert!(rt.reload_auth().await.is_err());
        rotated(&rt);
        let context = agent_core::prompt::SelectionContext::new(
            agent_core::prompt::QualifiedModelId::parse(MODEL).unwrap(),
            None,
        )
        .unwrap();
        rt.apply_prompt_stack(agent_core::prompt::PromptStack::new(vec![], context).unwrap())
            .unwrap();
        rotated(&rt);
        let restored = runtime();
        assert_ne!(key(&rt), key(&restored));
    }

    #[tokio::test]
    async fn driver_preparation_and_stream_share_the_lane_but_workers_do_not() {
        use crate::extensions::session_driver::{prepare, Proposal, Selection};
        let mut owner = runtime();
        let slot = AccountSelector::parse("default").unwrap();
        let key = |rt: &Runtime| {
            rt.effective_trace_context()
                .xai_affinity
                .key(&slot)
                .unwrap()
        };
        let first = key(&owner);
        for model in [MODEL, MODEL, "xai-auth/grok-4.6"] {
            let proposal = Proposal {
                selection: Selection {
                    model: model.into(),
                    effort: "adaptive".into(),
                },
                prompt: "tick".into(),
                delay: std::time::Duration::from_secs(2),
                notice: String::new(),
            };
            let mut candidate = prepare(&owner.clone(), &proposal, &[]).await.unwrap();
            candidate.inherit_driver_affinity(&owner);
            owner = candidate;
            let mut stream = owner.clone();
            stream.share_ttl_latches(&owner);
            assert_eq!(key(&stream), key(&owner));
            assert_eq!(key(&stream) == first, model == MODEL);
            let mut worker = owner.clone();
            worker.set_codex_request_role(CodexRequestRole::Worker);
            worker.set_tool_env(owner.env.clone());
            let worker_key = key(&worker);
            assert_ne!(worker_key, key(&owner));
            assert_ne!(worker_key, key(&worker.clone()));
            assert_eq!(worker_key, key(&worker));
        }
    }
}
