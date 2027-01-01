//! Same event history, same admission rule, three real transports against loopback.
use super::*;
use crate::runtime::{
    budget::{TurnBudget, TurnRole},
    continuation::{archive_store, restore_window, ContinuationState, SharedContinuation},
    openai::{catalog::ExecutionRole, CODEX_TEST_ENDPOINT},
    TurnCompletion,
};
use agent_core::config::ContextManagementMode;

const CLAUDE: &str = "claude-sonnet-4-6";
const CODEX: &str = "openai-codex/gpt-6.3-astra";
const GROK: &str = "xai-auth/grok-latest";
const RESPONSES: &str = concat!(
    "data: {\"type\":\"response.output_text.delta\",\"delta\":\"done\"}\n\n",
    "data: {\"type\":\"response.completed\",\"response\":{}}\n\n",
);

fn history() -> Vec<SharedMessage> {
    let mut messages = vec![Arc::new(
        json!({"role":"user", "content":"Standing constraint: no publishing"}),
    )];
    for i in 0..80 {
        messages.push(Arc::new(json!({"role":"user", "content":format!("<event>batch {i}: {}</event>", "x".repeat(4_000))})));
        messages.push(Arc::new(json!({"role":"assistant", "content":"done"})));
    }
    messages.push(Arc::new(
        json!({"role":"user", "content":"<event>process ledger 81-99</event>"}),
    ));
    messages
}

async fn fixture(
    model: &str,
) -> (
    StreamSession,
    mpsc::UnboundedReceiver<StreamEvent>,
    Arc<AtomicUsize>,
    String,
) {
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let (path, reply) = match model {
        CLAUDE => ("/v1/messages", SSE_END_TURN),
        CODEX => ("/codex/responses", RESPONSES),
        GROK => ("/proxy", RESPONSES),
        _ => unreachable!(),
    };
    let app = Router::new().route(
        path,
        post(move |body: bytes::Bytes| async move {
            counter.fetch_add(1, Ordering::SeqCst);
            let body = std::str::from_utf8(&body).unwrap();
            assert!(body.contains("process ledger 81-99"));
            assert!(body.contains("Standing constraint"));
            ([("content-type", "text/event-stream")], reply)
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let (tx, rx) = mpsc::unbounded_channel();
    let mut s = harness_session(
        url.clone(),
        probe_registry(),
        tx,
        crate::tools::shell::SessionManager::new(crate::tools::shell::ShellConfig::default()),
        Arc::new(crate::extensions::hooks::HookBus::new()),
        fresh_tool_session(),
        Default::default(),
        false,
        model,
    );
    if model == GROK {
        s.options.credential_source = crate::auth::CredentialSource::Remote {
            endpoint: url.clone(),
            machine_token: "fixture-only".into(),
        };
    }
    if model == CODEX {
        s.reasoning_level = agent_core::reasoning::ReasoningLevel::Medium;
    }
    s.turn_completion = TurnCompletion::for_event();
    s.turn_budget = TurnBudget::for_role(TurnRole::Event);
    s.turn_budget.max_provider_rounds = Some(1);
    s.context_window = 1_000_000;
    s.env = Some(vec![("SYNAPS_EVENT_IDLE_ROLLOVER".into(), "1".into())].into());
    {
        let mut state = s.continuation.lock().unwrap();
        state.config.mode = ContextManagementMode::Auto;
        state.note = "pending: close the day once".into();
        state.event_idle.completed();
        state.event_idle.elapse_gap();
    }
    (s, rx, calls, url)
}

#[tokio::test]
#[serial_test::serial(synaps_base_dir)]
async fn idle_events_share_one_durable_rollover_before_the_first_send() {
    let _base = crate::test_env::BaseDirGuard::new();
    let _offline = crate::test_env::OfflineProviderEnv::new();
    for model in [CLAUDE, CODEX, GROK] {
        let (s, mut rx, calls, url) = fixture(model).await;
        let completion = s.turn_completion.clone();
        let binding = s.memory_backend.clone();
        let source = history();
        let before = crate::runtime::context::estimate_history(&source);
        let run = CODEX_TEST_ENDPOINT.scope(url, StreamMethods::run_stream_internal(s, source));
        let observe = async {
            let mut heads = Vec::new();
            while let Some(event) = rx.recv().await {
                match event {
                    StreamEvent::Session(SessionEvent::ContextHeadCheckpoint {
                        messages,
                        receipt,
                        ..
                    }) => {
                        assert_eq!(calls.load(Ordering::SeqCst), 0);
                        heads.push(messages);
                        receipt.complete(Ok(()));
                    }
                    StreamEvent::Session(SessionEvent::Error(e)) => panic!("{model}: {e:?}"),
                    _ => {}
                }
            }
            heads
        };
        let (result, heads) = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            tokio::join!(run, observe)
        })
        .await
        .unwrap();
        result.unwrap();
        assert!(completion.completed());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(heads.len(), 1);
        let head = &heads[0];
        assert!(crate::runtime::context::estimate_history(head) < before / 2);
        assert!(head[0]["content"]
            .as_str()
            .unwrap()
            .contains("close the day once"));
        let restored: SharedContinuation = Arc::new(Mutex::new(ContinuationState::default()));
        restore_window(head, &restored, &binding);
        let state = restored.lock().unwrap();
        assert_eq!(state.window, 2);
        let id = state.latest_archive.as_deref().unwrap();
        let old = archive_store().unwrap().fetch(id, 0, 4).unwrap();
        assert!(old.iter().any(|m| m["content"]
            .as_str()
            .is_some_and(|s| s.contains("batch 0:"))));
    }
}

#[tokio::test]
#[serial_test::serial(synaps_base_dir)]
async fn idle_events_require_host_trigger_opt_in_and_durable_ack() {
    let _base = crate::test_env::BaseDirGuard::new();
    let _offline = crate::test_env::OfflineProviderEnv::new();
    for case in [
        "typed",
        "worker",
        "opt-out",
        "short-gap",
        "reset",
        "save-failed",
    ] {
        let (mut s, mut rx, calls, _) = fixture(CLAUDE).await;
        let continuation = s.continuation.clone();
        match case {
            "typed" => s.turn_completion = TurnCompletion::new(),
            "worker" => s.options.codex_request_role = ExecutionRole::Worker,
            "opt-out" => s.env = Some(Vec::new().into()),
            "short-gap" => continuation.lock().unwrap().event_idle.completed(),
            "reset" => continuation.lock().unwrap().event_idle = Default::default(),
            _ => {}
        }
        let run = StreamMethods::run_stream_internal(s, history());
        let reject = async {
            while let Some(event) = rx.recv().await {
                if let StreamEvent::Session(SessionEvent::ContextHeadCheckpoint {
                    receipt, ..
                }) = event
                {
                    assert_eq!(case, "save-failed");
                    receipt.complete(Err(std::io::Error::other("fixture: disk full")));
                }
            }
        };
        let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            tokio::join!(run, reject)
        })
        .await
        .unwrap();
        let failed = case == "save-failed";
        assert_eq!(result.is_err(), failed, "{case}");
        assert_eq!(calls.load(Ordering::SeqCst), usize::from(!failed), "{case}");
        let state = continuation.lock().unwrap();
        assert_eq!(state.window, 1);
        assert_eq!(state.durability_blocked, failed);
    }
}
