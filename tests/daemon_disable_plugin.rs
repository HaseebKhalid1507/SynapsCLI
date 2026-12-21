//! `synaps daemon --disable-plugin NAME` against a REAL daemon process. Two
//! process extensions, each with an `on_session_start` hook (the slow-start
//! fixture, answering at once): `policy-guard` and `context-link`.
//!
//! Started with `--disable-plugin policy-guard`: `daemon status` reports it,
//! its process never starts (no hook call for a new session),
//! `reload-extension` refuses it, `context-link` still runs its hook, and
//! all of that holds after a `daemon reload`. A `--detach` start forwards the
//! flag. Without the flag: no `disabled_plugins` in the status, and both
//! hooks run.

#![cfg(unix)]

#[path = "support/phase2/mod.rs"]
mod phase2;

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use agent_engine::daemon::registry;
use agent_engine::session::socket_transport::{Connected, SocketTransport};
use agent_engine::session::wire::*;
use agent_engine::session::*;
use phase2::*;
use serde_json::{json, Value};
use serial_test::serial;

const GUARD: &str = "policy-guard";
const LINK: &str = "context-link";
const REFUSAL: &str = "'policy-guard' is disabled for this daemon launch (--disable-plugin)";

struct DaemonProc {
    child: Child,
    paths: registry::DaemonPaths,
    run: PathBuf,
}

impl Drop for DaemonProc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_synaps")
}

fn synaps_env(cmd: &mut Command, guard: &HomeGuard, run: &Path, url: &str) {
    cmd.env("HOME", guard.home.path())
        .env("SYNAPS_BASE_DIR", guard.base_dir())
        .env("SYNAPS_RUNTIME_DIR", run)
        .env("SYNAPS_DAEMON", "1")
        .env("SYNAPS_ANTHROPIC_BASE_URL", url)
        .env("SYNAPS_NO_BOOT_FX", "1")
        .env_remove("SYNAPS_DAEMON_RELOAD_STATE")
        .env_remove("SYNAPS_DAEMON_LOCK_FD");
}

/// A private copy of the binary, mode 0755: `reload` refuses a group- or
/// world-writable exe, and cargo links `bin()` under the runner's umask.
fn private_exe(guard: &HomeGuard) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let exe = guard.home.path().join("synaps-under-test");
    std::fs::copy(bin(), &exe).unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    exe
}

/// `plugins/<id>`: the slow-start fixture with an `on_session_start` hook. It
/// logs each call to `<plugin>/session-start.jsonl`.
fn install_plugin(guard: &HomeGuard, id: &str) -> PathBuf {
    let dir = guard.base_dir().join("plugins").join(id);
    std::fs::create_dir_all(dir.join(".synaps-plugin")).unwrap();
    std::fs::create_dir_all(dir.join("extensions")).unwrap();
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/slow_session_start_extension.py"),
        dir.join("extensions/slow_session_start_extension.py"),
    )
    .unwrap();
    let manifest = json!({
        "name": id,
        "version": "0.1.0",
        "extension": {
            "protocol_version": 1,
            "runtime": "process",
            "command": "python3",
            "args": ["extensions/slow_session_start_extension.py"],
            "permissions": ["session.lifecycle"],
            "hooks": [{"hook": "on_session_start"}]
        }
    });
    std::fs::write(dir.join(".synaps-plugin/plugin.json"), manifest.to_string()).unwrap();
    dir
}

async fn wait_generation(paths: &registry::DaemonPaths, generation: u64) {
    let t0 = std::time::Instant::now();
    loop {
        if registry::read_daemon_json(paths).is_some_and(|i| i.generation == generation)
            && tokio::time::timeout(Duration::from_millis(500), SocketTransport::ping(&paths.sock))
                .await
                .is_ok_and(|r| r.is_ok())
        {
            return;
        }
        assert!(t0.elapsed() < Duration::from_secs(20), "generation {generation} never answered");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// `<exe> daemon --foreground <extra>`; waits for Ping.
async fn spawn_foreground(guard: &HomeGuard, url: &str, exe: &Path, extra: &[&str]) -> DaemonProc {
    let run = guard.base_dir().join("run");
    std::fs::create_dir_all(&run).unwrap();
    let paths = registry::daemon_paths_in(&run, None);
    let mut cmd = Command::new(exe);
    cmd.args(["daemon", "--foreground"]).args(extra);
    synaps_env(&mut cmd, guard, &run, url);
    let child = cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::inherit()).spawn().expect("spawn daemon");
    let d = DaemonProc { child, paths, run };
    wait_generation(&d.paths, 1).await;
    d
}

/// `synaps daemon status [--json]` as a separate client process.
fn status(guard: &HomeGuard, run: &Path, json: bool) -> String {
    let mut cmd = Command::new(bin());
    cmd.args(["daemon", "status"]);
    if json {
        cmd.arg("--json");
    }
    synaps_env(&mut cmd, guard, run, "http://127.0.0.1:9");
    let out = cmd.stdin(Stdio::null()).output().expect("run status");
    assert!(out.status.success(), "status: {:?} {}", out.status, String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

fn status_json(guard: &HomeGuard, run: &Path) -> Value {
    let text = status(guard, run, true);
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{e}: {text}"))
}

/// How many `on_session_start` calls `plugin` logged for `id`.
fn hook_count(plugin: &Path, id: &SessionId) -> usize {
    std::fs::read_to_string(plugin.join("session-start.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|v| v["session_id"].as_str() == Some(id.as_str()))
        .count()
}

async fn wait_hook(plugin: &Path, id: &SessionId) -> bool {
    let t0 = std::time::Instant::now();
    while hook_count(plugin, id) == 0 {
        if t0.elapsed() > Duration::from_secs(15) {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    true
}

/// A new session with one finished turn; returns its id.
async fn session_with_one_turn(paths: &registry::DaemonPaths, cwd: &Path) -> SessionId {
    let conn = SocketTransport::connect(&paths.sock, Hello::new(ClientKind::Test)).await.unwrap();
    let (mut t, _) = SocketTransport::attach(
        conn,
        Attach::create(
            SessionConfig {
                cwd: Some(cwd.to_path_buf()),
                env: None,
                model_override: Some("claude-sonnet-4-5".into()),
                ..Default::default()
            },
            AttachMode::Mirror,
        ),
    )
    .await
    .unwrap();
    t.send_from_self(SessionCommand::Submit { text: "hello".into(), attachments: vec![] }).await.unwrap();
    loop {
        let env = tokio::time::timeout(Duration::from_secs(20), t.next_event()).await.expect("turn hung").expect("alive");
        match env.event {
            SessionEventWire::Idle => break,
            SessionEventWire::Refused { reason, .. } => panic!("refused: {reason}"),
            _ => {}
        }
    }
    let id = t.session_id().clone();
    t.detach().await;
    id
}

/// `ReloadExtension{name}`: the refusal message (panics if it reloaded).
async fn reload_extension_refusal(paths: &registry::DaemonPaths, name: &str) -> String {
    let mut c = Connected::connect(&paths.sock, Hello::new(ClientKind::Attach)).await.unwrap();
    match c.reload_extension(name).await.expect("an answer") {
        Err(failure) => {
            assert!(!failure.unloaded, "nothing was running to unload");
            failure.message
        }
        Ok(_) => panic!("{name} was loaded"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn a_disabled_plugin_stays_out_for_the_launch_and_across_a_reload() {
    let guard = HomeGuard::new();
    let guard_dir = install_plugin(&guard, GUARD);
    let link_dir = install_plugin(&guard, LINK);
    let (url, _hits, _) = spawn_stub(Script::Sse(ANTHROPIC_SSE)).await;
    let exe = private_exe(&guard);
    let d = spawn_foreground(&guard, &url, &exe, &["--disable-plugin", GUARD]).await;

    for generation in [1u64, 2] {
        if generation == 2 {
            let gen = SocketTransport::reload(&d.paths.sock, true, None, None).await.expect("reload accepted");
            assert_eq!(gen, 2);
            wait_generation(&d.paths, 2).await;
        }
        let st = status_json(&guard, &d.run);
        assert_eq!(st["disabled_plugins"], json!([GUARD]), "generation {generation}: {st}");
        assert!(
            status(&guard, &d.run, false).contains("disabled for this launch (--disable-plugin): policy-guard"),
            "generation {generation}"
        );

        let id = session_with_one_turn(&d.paths, guard.home.path()).await;
        assert!(wait_hook(&link_dir, &id).await, "generation {generation}: {LINK}'s hook ran");
        assert_eq!(hook_count(&guard_dir, &id), 0, "generation {generation}: {GUARD} never ran");
        assert!(!guard_dir.join("session-start.jsonl").exists(), "generation {generation}: {GUARD} never started");

        let msg = reload_extension_refusal(&d.paths, GUARD).await;
        assert!(msg.contains(REFUSAL), "generation {generation}: {msg}");
    }

    SocketTransport::shutdown(&d.paths.sock, true).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn without_the_flag_every_plugin_loads_and_status_is_unchanged() {
    let guard = HomeGuard::new();
    let guard_dir = install_plugin(&guard, GUARD);
    let link_dir = install_plugin(&guard, LINK);
    let (url, _hits, _) = spawn_stub(Script::Sse(ANTHROPIC_SSE)).await;
    let d = spawn_foreground(&guard, &url, Path::new(bin()), &[]).await;

    let st = status_json(&guard, &d.run);
    assert!(st.get("disabled_plugins").is_none(), "{st}");
    assert!(!status(&guard, &d.run, false).contains("--disable-plugin"));

    let id = session_with_one_turn(&d.paths, guard.home.path()).await;
    assert!(wait_hook(&guard_dir, &id).await, "{GUARD}'s hook ran");
    assert!(wait_hook(&link_dir, &id).await, "{LINK}'s hook ran");

    SocketTransport::shutdown(&d.paths.sock, true).await.unwrap();
}

/// `daemon start --detach --disable-plugin NAME`: the detached child gets
/// the flag. `--idle-exit` ends a daemon a failed assert leaves behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn a_detached_start_forwards_the_flag() {
    let guard = HomeGuard::new();
    install_plugin(&guard, GUARD);
    let run = guard.base_dir().join("run");
    std::fs::create_dir_all(&run).unwrap();
    let paths = registry::daemon_paths_in(&run, None);
    let mut cmd = Command::new(bin());
    cmd.args(["daemon", "start", "--detach", "--idle-exit", "30", "--disable-plugin", GUARD]);
    synaps_env(&mut cmd, &guard, &run, "http://127.0.0.1:9");
    let out = cmd.stdin(Stdio::null()).output().expect("run daemon start --detach");
    assert!(out.status.success(), "{:?} {}", out.status, String::from_utf8_lossy(&out.stderr));

    let st = status_json(&guard, &run);
    assert_eq!(st["disabled_plugins"], json!([GUARD]), "{st}");
    let msg = reload_extension_refusal(&paths, GUARD).await;
    assert!(msg.contains(REFUSAL), "{msg}");

    SocketTransport::shutdown(&paths.sock, true).await.unwrap();
    let t0 = std::time::Instant::now();
    while registry::is_alive(&paths) && t0.elapsed() < Duration::from_secs(10) {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(!registry::is_alive(&paths), "the detached daemon stopped");
}
