//! `synaps-agent-sdk` against the daemon it talks to. The SDK mirrors the
//! protocol instead of depending on the engine (`crates/synaps-sdk/src/wire.rs`),
//! so this is what keeps the two together: a change to the protocol that the
//! SDK can't follow fails here, in the same PR.
#![cfg(unix)]

#[path = "support/phase2/mod.rs"]
mod phase2;

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use agent_core::core::stream_types::TurnOutcome;
use agent_engine::daemon::{Daemon, DaemonOpts};
use agent_engine::session::socket_transport::SocketTransport;
use agent_engine::session::wire as real;
use agent_engine::session::{
    AttachMode, ClientId, ClientInput, EndReason, HistoryMode, PromptKind, PromptRequest, SessionCommand, SessionId, TurnTrigger,
};
use agent_engine::{EngineHost, HostOpts};
use phase2::{spawn_stub, HomeGuard, Script, ANTHROPIC_SSE, ANTHROPIC_SSE_PREFIX};
use serial_test::serial;
use synaps_sdk::wire as sdk;
use synaps_sdk::{Event, Synaps};

// ── the two sides read each other ───────────────────────────────────────────

fn to_daemon(frame: sdk::ClientFrame) -> real::ClientFrame {
    let line = sdk::encode(&frame).unwrap();
    real::decode_line(line.trim_end()).unwrap_or_else(|e| panic!("the daemon can't read {line}: {e}"))
}

fn to_sdk(frame: real::DaemonFrame) -> sdk::DaemonFrame {
    let line = real::encode_line(&frame).unwrap();
    sdk::decode(line.as_bytes()).unwrap_or_else(|e| panic!("the SDK can't read {line}: {e}"))
}

fn event(event: real::WireSessionEvent) -> sdk::SessionEvent {
    let frame = real::DaemonFrame::Event(real::WireEnvelope {
        session_id: SessionId("s".into()),
        seq: 1,
        ts: chrono::Utc::now(),
        event,
    });
    match to_sdk(frame) {
        sdk::DaemonFrame::Event { session_id, event } if session_id == "s" => event,
        other => panic!("not that event: {other:?}"),
    }
}

fn stream(event_: real::WireStreamEvent) -> sdk::StreamEvent {
    match event(real::WireSessionEvent::Stream { event: event_ }) {
        sdk::SessionEvent::Stream { event } => event,
        other => panic!("not a stream event: {other:?}"),
    }
}

#[test]
fn the_daemon_reads_what_the_sdk_sends() {
    assert_eq!(sdk::PROTOCOL_VERSION, real::PROTOCOL_VERSION);
    assert_eq!(sdk::MAX_FRAME_BYTES, real::DAEMON_MAX_FRAME_BYTES);
    assert!(real::daemon_features().iter().any(|f| f == sdk::FEATURE_OWNED_SESSIONS));

    let hello = to_daemon(sdk::ClientFrame::Hello(sdk::Hello {
        protocol_version: sdk::PROTOCOL_VERSION,
        client: sdk::ClientMeta {
            kind: "attach",
            instance: "i".into(),
            history: "digest",
            tail_items: 1,
            capabilities: sdk::Capabilities { owner_reason_input: true, owner_gone: true },
            name: "sdk",
        },
        cwd: "/tmp".into(),
        client_version: "sdk".into(),
        env: vec![("PATH".into(), "/usr/bin".into())],
    }));
    let real::ClientFrame::Hello(hello) = hello else { panic!("not a hello") };
    assert_eq!((hello.client.history, hello.client.tail_items), (HistoryMode::Digest, 1));
    assert!(hello.client.capabilities.owner_gone && hello.client.capabilities.owner_reason_input);
    assert_eq!(hello.client.name.as_deref(), Some("sdk"));

    let create = to_daemon(sdk::ClientFrame::Attach(sdk::Attach::Create {
        config: sdk::SessionConfig {
            cwd: "/tmp".into(),
            env: Vec::new(),
            client_input: "exclusive",
            model_override: Some("m".into()),
        },
        mode: "mirror",
        owned: sdk::Owned {},
    }));
    let real::ClientFrame::Attach(real::Attach::Create { config, mode, owned }) = create else { panic!("not a create") };
    assert_eq!(owned, Some(real::OwnedCreate { forward_secrets: None }));
    assert_eq!(mode, AttachMode::Mirror);
    assert_eq!(config.client_input, Some(ClientInput::Exclusive));
    assert_eq!(config.continue_session, None, "a new session, not the latest one");
    assert_eq!(config.env, Some(Vec::new()), "empty isn't the same as left out");
    assert_eq!(config.model_override.as_deref(), Some("m"));
    assert!(config.persist && !config.auto_approve_confirms);

    let cmd = |cmd| match to_daemon(sdk::ClientFrame::Cmd { session_id: "s".into(), cmd }) {
        real::ClientFrame::Cmd { cmd, .. } => cmd,
        _ => panic!("not a command"),
    };
    assert!(matches!(cmd(sdk::Command::Submit { text: "hi".into() }), SessionCommand::Submit { text, .. } if text == "hi"));
    assert!(matches!(cmd(sdk::Command::Cancel), SessionCommand::Cancel));
    let answer = cmd(sdk::Command::Answer { prompt_id: 7, value: None });
    assert!(matches!(answer, SessionCommand::Answer { prompt_id: 7, value: None }));
    assert!(matches!(to_daemon(sdk::ClientFrame::Bye), real::ClientFrame::Bye));
}

#[test]
fn the_sdk_reads_what_the_daemon_sends() {
    use real::{WireLlmEvent as Llm, WireSessionEvent as Ev, WireSessionStreamEvent as Turn, WireStreamEvent as Stream};

    let started = event(Ev::TurnStarted { turn_baseline: 1, trigger: TurnTrigger::User, user_text: Some("hi".into()) });
    assert!(matches!(started, sdk::SessionEvent::TurnStarted { trigger } if trigger == "user"));
    let request = PromptRequest {
        id: 7,
        kind: PromptKind::Confirm,
        title: "t".into(),
        prompt: "p".into(),
        raised_at: chrono::Utc::now(),
        confirm_scope: None,
    };
    assert!(matches!(event(Ev::Prompt { request }), sdk::SessionEvent::Prompt { request } if request.id == 7));
    assert!(matches!(event(Ev::Idle), sdk::SessionEvent::Idle));
    assert!(matches!(event(Ev::Aborted { context_saved: true }), sdk::SessionEvent::Aborted {}));
    let refused = event(Ev::Refused { client: ClientId(1), command: "submit".into(), reason: "no".into() });
    assert!(matches!(refused, sdk::SessionEvent::Refused { command, reason } if command == "submit" && reason == "no"));
    let refused = event(Ev::AttachRefused { message: "no".into() });
    assert!(matches!(refused, sdk::SessionEvent::AttachRefused { message } if message == "no"));
    let ended = event(Ev::Ended { reason: EndReason::HostShutdown });
    assert!(matches!(ended, sdk::SessionEvent::Ended { reason } if reason == "host_shutdown"));
    let reloading = event(Ev::Reloading { generation: 1, retry_after_ms: 1 });
    assert!(matches!(reloading, sdk::SessionEvent::Reloading {}));
    assert!(matches!(event(Ev::SystemNotice { text: "x".into() }), sdk::SessionEvent::Unknown));

    let text = stream(Stream::Llm(Llm::Text { text: "a\n\"ü".into() }));
    assert!(matches!(text, sdk::StreamEvent::Llm(sdk::LlmEvent::Text { text }) if text == "a\n\"ü"));
    assert!(matches!(stream(Stream::Llm(Llm::ResponseStart)), sdk::StreamEvent::Llm(sdk::LlmEvent::ResponseStart)));
    assert!(matches!(stream(Stream::Llm(Llm::ResponseReset)), sdk::StreamEvent::Llm(sdk::LlmEvent::ResponseReset)));
    // Thinking is not part of the answer.
    let thinking = stream(Stream::Llm(Llm::Thinking { text: "x".into() }));
    assert!(matches!(thinking, sdk::StreamEvent::Llm(sdk::LlmEvent::Unknown)));

    let usage = stream(Stream::Session(Turn::Usage {
        input_tokens: 1,
        output_tokens: 2,
        cache_read_input_tokens: 3,
        cache_creation_input_tokens: 4,
        cache_creation_5m: None,
        cache_creation_1h: None,
        model: None,
    }));
    assert!(matches!(
        usage,
        sdk::StreamEvent::Session(sdk::TurnEvent::Usage {
            input_tokens: 1,
            output_tokens: 2,
            cache_read_input_tokens: 3,
            cache_creation_input_tokens: 4,
        })
    ));
    assert!(matches!(stream(Stream::Session(Turn::Done)), sdk::StreamEvent::Session(sdk::TurnEvent::Done)));
    let failed = stream(Stream::Session(Turn::Error { message: "no".into(), outcome: TurnOutcome::Canceled }));
    assert!(matches!(failed, sdk::StreamEvent::Session(sdk::TurnEvent::Error { message }) if message == "no"));

    for (reason, reads) in [
        (Some(real::ByeReason::Reloading { generation: 1, retry_after_ms: 1 }), Some("Reloading")),
        (Some(real::ByeReason::Shutdown), Some("Shutdown")),
        (Some(real::ByeReason::Detached), Some("Detached")),
        (Some(real::ByeReason::OwnerLagged { dropped: 1 }), Some("OwnerLagged")),
        (None, None),
    ] {
        let sdk::DaemonFrame::Bye { reason } = to_sdk(real::DaemonFrame::Bye { reason }) else { panic!("not a bye") };
        assert_eq!(reason.map(|r| format!("{r:?}")).as_deref(), reads);
    }
    let refused = to_sdk(real::DaemonFrame::Refused { reason: real::RefuseReason::Protocol, message: "no".into() });
    assert!(matches!(refused, sdk::DaemonFrame::Refused { message } if message == "no"));
    let error = to_sdk(real::DaemonFrame::Error { session_id: None, message: "no".into() });
    assert!(matches!(error, sdk::DaemonFrame::Error { message } if message == "no"));
}

// ── a real daemon, a stubbed model ──────────────────────────────────────────

/// `Welcome`, `Attached`, the turn's own order and the session's end are the
/// daemon's to say, so they are checked by talking to one.
async fn daemon(guard: &HomeGuard, script: Script) -> (Daemon, Arc<std::sync::atomic::AtomicUsize>) {
    let (url, hits, _bodies) = spawn_stub(script).await;
    std::env::set_var("SYNAPS_ANTHROPIC_BASE_URL", &url);
    let host: Arc<EngineHost> = EngineHost::boot_and_install(HostOpts {
        profile: None,
        no_extensions: true,
        mcp_discovery: agent_engine::McpDiscovery::Inline,
    })
    .await
    .expect("host boot");
    let opts = DaemonOpts { runtime_dir: Some(guard.base_dir().join("run")), ..Default::default() };
    (Daemon::start(host, opts).await.expect("daemon start"), hits)
}

async fn stop(d: Daemon) {
    SocketTransport::shutdown(&d.paths.sock, false).await.unwrap();
    within("the daemon to stop", d.wait()).await;
}

async fn within<T>(what: &str, work: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), work).await.unwrap_or_else(|_| panic!("waited too long for {what}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn hi_and_an_answer() {
    let guard = HomeGuard::new();
    let (d, hits) = daemon(&guard, Script::Sse(ANTHROPIC_SSE)).await;
    let synaps = within("the daemon", Synaps::connect_socket(&d.paths.sock)).await.unwrap();
    let chat = synaps.new_session(guard.home.path()).model("claude-sonnet-4-5").open();
    let chat = within("the session", chat).await.unwrap();
    // Twice: the session is free again after `Done`.
    for turn in 1..=2 {
        let mut reply = within("the turn", chat.send("hi")).await.unwrap();
        let mut text = String::new();
        let usage = loop {
            match within("an event", reply.next()).await.expect("a last event").unwrap() {
                Event::Text(more) => text.push_str(&more),
                Event::Done(usage) => break usage,
                other => panic!("{other:?}"),
            }
        };
        assert_eq!((text.as_str(), usage.output_tokens), ("hi", 1));
        assert!(usage.input_tokens > 0);
        assert_eq!(reply.next().await, None);
        assert_eq!(hits.load(Ordering::SeqCst), turn, "one request per message");
    }
    within("the goodbye", chat.close()).await.unwrap();
    within("the session to end with its app", async {
        while !SocketTransport::sessions(&d.paths.sock).await.unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    stop(d).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn dropping_a_reply_frees_the_session() {
    let guard = HomeGuard::new();
    let (d, hits) = daemon(&guard, Script::Endless(ANTHROPIC_SSE_PREFIX)).await;
    let synaps = within("the daemon", Synaps::connect_socket(&d.paths.sock)).await.unwrap();
    let chat = synaps.new_session(guard.home.path()).model("claude-sonnet-4-5").open();
    let chat = within("the session", chat).await.unwrap();
    for turn in 1..=2 {
        let mut reply = within("the session to be free", async {
            loop {
                match chat.send("hi").await {
                    Err(synaps_sdk::Error::Busy) => tokio::time::sleep(Duration::from_millis(20)).await,
                    other => break other,
                }
            }
        })
        .await
        .unwrap();
        // The model never stops by itself.
        assert!(matches!(within("text", reply.next()).await, Some(Ok(Event::Text(_)))));
        assert_eq!(hits.load(Ordering::SeqCst), turn);
        drop(reply);
    }
    within("the goodbye", chat.close()).await.unwrap();
    stop(d).await;
}
