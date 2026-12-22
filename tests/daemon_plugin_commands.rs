//! Plugin commands from a socket client, run by the daemon: an interactive
//! one on the daemon's extension (`command.invoke`, the reply carries its
//! `command.output` events), a shell and a skill-prompt one on the session,
//! and an unknown one refused. The extension is the `demo` fixture the TUI's
//! in-process test drives (`tests/fixtures/interactive_command_extension.py`).

#[path = "support/phase2/mod.rs"]
mod phase2;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use agent_engine::daemon::{Daemon, DaemonOpts};
use agent_engine::session::socket_transport::SocketTransport;
use agent_engine::session::wire::*;
use agent_engine::session::*;
use agent_engine::{EngineHost, HostOpts};
use phase2::{spawn_stub, HomeGuard, Script, ANTHROPIC_SSE};
use serde_json::{json, Value};
use serial_test::serial;

fn fixture_python() -> String {
    if cfg!(windows) {
        let path = std::env::var("PATH").unwrap_or_default();
        path.split(';')
            .map(|d| Path::new(d.trim().trim_matches('"')).join("python.exe"))
            .find(|p| p.is_file() && !p.to_string_lossy().contains("WindowsApps"))
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "python".into())
    } else {
        "python3".into()
    }
}

/// `demo-plugin` under `root`: the interactive `demo` (its extension is the
/// fixture), the shell command `hello` and the skill prompt `ask`. A shell
/// command's program must be found on `PATH` (no absolute path), so `hello`
/// is `python3 -c …` and only run on Unix.
fn write_plugin(root: &Path) -> PathBuf {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/interactive_command_extension.py");
    let python = fixture_python();
    let dir = root.join("demo-plugin");
    std::fs::create_dir_all(dir.join(".synaps-plugin")).unwrap();
    let manifest = json!({
        "name": "demo-plugin",
        "commands": [
            {"name": "demo", "interactive": true},
            {"name": "hello", "command": "python3",
             "args": ["-c", "import sys; print('hi', *sys.argv[1:])"]},
            {"name": "ask", "skill": "helper", "prompt": "Say ${args}"}
        ],
        "extension": {
            "protocol_version": 1,
            "runtime": "process",
            "command": python,
            "args": [fixture.to_string_lossy()],
            "permissions": ["tools.register"]
        }
    });
    std::fs::write(dir.join(".synaps-plugin/plugin.json"), manifest.to_string()).unwrap();
    dir
}

async fn ask(t: &mut SocketTransport, id: u64, name: &str, arg: &str) -> Value {
    t.send(SessionCommand::PluginCommand {
        id,
        plugin: "demo-plugin".into(),
        name: name.into(),
        arg: arg.into(),
    })
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let env = t.next_event().await.expect("session open");
            if let SessionEventWire::QueryResult { id: rid, value } = env.event {
                if rid == id {
                    return value;
                }
            }
        }
    })
    .await
    .expect("a reply in time")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn plugin_commands_from_a_socket_client_run_on_the_daemon() {
    let guard = HomeGuard::new();
    let (url, _hits, _bodies) = spawn_stub(Script::Sse(ANTHROPIC_SSE)).await;
    std::env::set_var("SYNAPS_ANTHROPIC_BASE_URL", &url);
    let host: Arc<EngineHost> = EngineHost::boot_and_install(HostOpts {
        profile: None,
        no_extensions: true,
        mcp_discovery: agent_engine::McpDiscovery::Inline,
    })
    .await
    .expect("host boot");

    // The daemon's own discovery is off (`no_extensions`): load the plugin
    // as discovery would, its commands into the registry, its extension
    // into the manager.
    let plugins_root = guard.home.path().join("plugins");
    let plugin_dir = write_plugin(&plugins_root);
    let (plugins, _skills) = synaps_cli::skills::loader::load_all(&[plugins_root]);
    assert_eq!(plugins.len(), 1);
    let extension = plugins[0].extension.clone().expect("extension block");
    host.command_registry()
        .rebuild_with_plugins(Vec::new(), plugins);
    host.ext_manager()
        .write()
        .await
        .load_with_cwd("demo-plugin", &extension, Some(plugin_dir))
        .await
        .expect("load the fixture extension");

    let d = Daemon::start(
        Arc::clone(&host),
        DaemonOpts {
            runtime_dir: Some(guard.base_dir().join("run")),
            ..Default::default()
        },
    )
    .await
    .expect("daemon start");
    let sock = d.paths.sock.clone();
    let conn = SocketTransport::connect(&sock, Hello::new(ClientKind::Test))
        .await
        .unwrap();
    assert!(
        conn.welcome.supports(FEATURE_INTERACTIVE_PLUGIN_COMMANDS),
        "advertised"
    );
    let config = SessionConfig {
        cwd: Some(guard.home.path().to_path_buf()),
        model_override: Some("claude-sonnet-4-5".into()),
        persist: false,
        ..Default::default()
    };
    let mut t = SocketTransport::attach(conn, Attach::create(config, AttachMode::Mirror))
        .await
        .unwrap()
        .0;
    assert!(t.interactive_plugin_commands());

    // Interactive: the extension's output events, in order; its task
    // progress stays on the daemon.
    let demo = ask(&mut t, 1, "demo", "models").await;
    assert_eq!(
        demo,
        json!({
            "kind": "interactive_output",
            "events": [{"kind": "text", "content": "hello from demo"}, {"kind": "done"}],
        })
    );

    // Unknown to the daemon's registry.
    let unknown = ask(&mut t, 2, "nope", "").await;
    assert_eq!(
        unknown,
        json!({"kind": "error", "text": "unknown plugin command /demo-plugin:nope"})
    );

    // Not interactive: run by the session, as before.
    let prompt = ask(&mut t, 3, "ask", "hello").await;
    assert_eq!(prompt["kind"], "plugin_output", "{prompt}");
    assert_eq!(
        prompt["stdout"],
        "Skill prompt for /demo-plugin:ask (skill: helper)\nSay hello"
    );
    if cfg!(unix) {
        let hello = ask(&mut t, 4, "hello", "a b").await;
        assert_eq!(hello["kind"], "plugin_output", "{hello}");
        assert_eq!(hello["status"], 0, "{hello}");
        assert_eq!(
            hello["stdout"].as_str().map(str::trim_end),
            Some("hi a b"),
            "{hello}"
        );
    }

    drop(t);
    SocketTransport::shutdown(&sock, true).await.unwrap();
    tokio::time::timeout(Duration::from_secs(20), d.wait())
        .await
        .expect("daemon wait");
    host.ext_manager().write().await.shutdown_all().await;
}
