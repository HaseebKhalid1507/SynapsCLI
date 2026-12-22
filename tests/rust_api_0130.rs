//! Compile the 0.13.0 client API as an external crate. These must remain
//! literals and exhaustive patterns: `..` would hide a source break.
use agent_engine::daemon::DaemonOpts;
use agent_engine::runtime::openai::catalog::is_gpt_6_2_model;
use agent_engine::runtime::trace::openai::StreamAttempt;
use agent_engine::session::socket_transport::Pong;
use agent_engine::session::wire::{DaemonFrame, Welcome};
use agent_engine::session::{AttachMode, Audience, ClientKind, ClientMeta, SessionCommand};

#[test]
fn pre_patch_callers_do_not_need_new_fields_or_arguments() {
    let cmd = SessionCommand::Attach {
        client: ClientMeta::new(ClientKind::Tui),
        mode: AttachMode::Mirror,
        owner: None,
    };
    let SessionCommand::Attach { client, mode, owner } = cmd else { unreachable!() };
    assert_eq!(client.kind, ClientKind::Tui);
    assert_eq!(mode, AttachMode::Mirror);
    assert!(owner.is_none());
    let classify = |a: Audience| match a {
        Audience::All => 0,
        Audience::Client(_) => 1,
        Audience::Host => 2,
        Audience::Shared { reply_to: _ } => 3,
    };
    assert_eq!(classify(Audience::Host), 2);
    let _opts = DaemonOpts {
        socket: None, profile: None, idle_exit: None, allow_legacy_mcp: false,
        runtime_dir: None, factory: None,
    };
    let welcome = Welcome {
        protocol_version: 3, daemon_version: "0.13.0".into(), pid: 42, profile: None,
        sessions: vec![], progressive_tool_disclosure: false, generation: 1,
        daemon_build: String::new(), features: vec![], boot_id: String::new(),
    };
    let frame = DaemonFrame::Pong { pid: welcome.pid, uptime_s: 3, sessions: 0 };
    let DaemonFrame::Pong { pid, uptime_s, sessions } = frame else { unreachable!() };
    let pong = Pong { pid, uptime_s, sessions };
    assert_eq!(pong.pid, 42);
    let _purge: fn() = agent_core::core::memstat::purge_arenas;
    let _cancel = |attempt: &mut StreamAttempt| attempt.finish_canceled(None, None);
    assert!(is_gpt_6_2_model("openai-codex/gpt-6.2-astra"));
    assert!(!is_gpt_6_2_model("gpt-6.3-astra"));
}
