#![allow(clippy::collapsible_match)]
//! End-to-end subprocess harness for `synaps rpc`.
//!
//! Spawns the real `synaps` binary as a child process, drives it over its
//! stdin/stdout pipes with line-delimited JSON frames, and asserts the
//! protocol invariants described in `synaps-bridge.SPEC.md §4`.
//!
//! See also:
//! - `tests/rpc_protocol.rs` (Task 1) — golden round-trip tests for the
//!   protocol types without spawning a process.
//! - `src/cmd/rpc.rs` — the implementation under test.
//!
//! # Structure
//!
//! * **`mod tier1`** — hermetic tests that never reach an LLM.  Each test
//!   spawns a fresh child with an isolated `HOME` tempdir, exchanges a few
//!   frames, then shuts down.  Stable across `--test-threads=1` and
//!   `--test-threads=4`.
//!
//! * **`mod tier2`** — tests that plant a fake streaming-provider extension
//!   and drive a real `Prompt` through the engine.  Guarded on `python3`
//!   availability; skipped (not failed) when python3 is absent.

use std::path::Path;
use std::time::Duration;

use serde_json::Value;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::time::timeout;

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

/// A running `synaps rpc` child process with typed send/recv helpers.
///
/// Drop automatically kills the child so that assertion failures in tests
/// don't leave zombie `synaps rpc` processes behind.
struct RpcChild {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    /// Kept alive so the tempdir isn't deleted while the child is running.
    _home: TempDir,
}

impl RpcChild {
    /// Spawn `synaps rpc` with the given extra args and a fresh isolated HOME.
    ///
    /// `setup` is called with the HOME path **before** the child is spawned,
    /// so callers can plant config files or plugin manifests.
    async fn spawn(args: &[&str], setup: impl FnOnce(&Path)) -> anyhow::Result<Self> {
        Self::spawn_with_env(args, setup, &[]).await
    }

    /// Spawn with explicit non-secret runtime configuration. This is the test
    /// injection seam for dependencies such as a credential broker; production
    /// credential resolution remains fail-closed.
    async fn spawn_with_env(
        args: &[&str],
        setup: impl FnOnce(&Path),
        env: &[(&str, &str)],
    ) -> anyhow::Result<Self> {
        let home = TempDir::new()?;
        setup(home.path());

        // Ensure the config dir exists; do not overwrite a config the setup
        // callback may have planted (e.g. tier2 fixtures plant a model =
        // <ext>:<provider>:<model> entry that selects an extension provider).
        let cfg_path = home.path().join(".synaps-cli");
        std::fs::create_dir_all(&cfg_path)?;
        let config_file = cfg_path.join("config");
        if !config_file.exists() {
            std::fs::write(&config_file, "")?;
        }

        let bin = env!("CARGO_BIN_EXE_synaps");

        let mut cmd = Command::new(bin);
        cmd.arg("rpc");
        for a in args {
            cmd.arg(a);
        }
        cmd.env("HOME", home.path())
            .env("SYNAPS_BASE_DIR", cfg_path)
            // Suppress any real API calls — no key means the engine uses the
            // extension provider path when an extension is present, and fails
            // gracefully otherwise.
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("OPENAI_API_KEY")
            .env_remove("GROQ_API_KEY")
            .env_remove("CEREBRAS_API_KEY")
            .env_remove("NVIDIA_API_KEY")
            .env_remove("SAMBANOVA_API_KEY")
            .env_remove("OPENROUTER_API_KEY")
            .env_remove("GOOGLE_API_KEY")
            .env_remove("DEEPINFRA_API_KEY")
            .env_remove("DEEPINFRA_TOKEN")
            .env_remove("HUGGINGFACE_API_KEY")
            .env_remove("HF_TOKEN")
            .env_remove("FIREWORKS_API_KEY")
            .env_remove("HYPERBOLIC_API_KEY")
            .env_remove("SCALEWAY_API_KEY")
            .env_remove("SILICONFLOW_API_KEY")
            .env_remove("TOGETHER_API_KEY")
            .env_remove("CHUTES_API_KEY")
            .env_remove("CODESTRAL_API_KEY")
            .env_remove("PERPLEXITY_API_KEY")
            .env_remove("PPLX_API_KEY")
            .env_remove("MISTRAL_API_KEY")
            .env_remove("XAI_API_KEY")
            .env_remove("DEEPSEEK_API_KEY");
        for (key, value) in env {
            cmd.env(key, value);
        }
        cmd.stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null()) // keep test output clean
            .kill_on_drop(true);

        let mut child = cmd.spawn()?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow::anyhow!("no stdin"))?;
        let stdout_raw = child
            .stdout
            .take()
            .ok_or_else(|| anyhow::anyhow!("no stdout"))?;
        let stdout = BufReader::new(stdout_raw);

        Ok(RpcChild {
            child,
            stdin,
            stdout,
            _home: home,
        })
    }

    /// Spawn `synaps rpc` reusing an existing HOME directory.
    ///
    /// This is used by `continue_resumes_history` to share a single `TempDir`
    /// between two successive children so session files are visible to both.
    /// The caller retains ownership of the `TempDir` and must ensure it
    /// outlives both children.
    async fn spawn_with_home(
        args: &[&str],
        home_path: &Path,
        dummy_home: TempDir, // caller passes a dummy TempDir to satisfy the _home field
    ) -> anyhow::Result<Self> {
        let cfg_path = home_path.join(".synaps-cli");
        std::fs::create_dir_all(&cfg_path)?;
        std::fs::write(cfg_path.join("config"), "")?;

        let bin = env!("CARGO_BIN_EXE_synaps");

        let mut cmd = Command::new(bin);
        cmd.arg("rpc");
        for a in args {
            cmd.arg(a);
        }
        cmd.env("HOME", home_path)
            .env("SYNAPS_BASE_DIR", &cfg_path)
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("OPENAI_API_KEY")
            .env_remove("GROQ_API_KEY")
            .env_remove("CEREBRAS_API_KEY")
            .env_remove("NVIDIA_API_KEY")
            .env_remove("SAMBANOVA_API_KEY")
            .env_remove("OPENROUTER_API_KEY")
            .env_remove("GOOGLE_API_KEY")
            .env_remove("DEEPINFRA_API_KEY")
            .env_remove("DEEPINFRA_TOKEN")
            .env_remove("HUGGINGFACE_API_KEY")
            .env_remove("HF_TOKEN")
            .env_remove("FIREWORKS_API_KEY")
            .env_remove("HYPERBOLIC_API_KEY")
            .env_remove("SCALEWAY_API_KEY")
            .env_remove("SILICONFLOW_API_KEY")
            .env_remove("TOGETHER_API_KEY")
            .env_remove("CHUTES_API_KEY")
            .env_remove("CODESTRAL_API_KEY")
            .env_remove("PERPLEXITY_API_KEY")
            .env_remove("PPLX_API_KEY")
            .env_remove("MISTRAL_API_KEY")
            .env_remove("XAI_API_KEY")
            .env_remove("DEEPSEEK_API_KEY")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);

        let mut child = cmd.spawn()?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow::anyhow!("no stdin"))?;
        let stdout_raw = child
            .stdout
            .take()
            .ok_or_else(|| anyhow::anyhow!("no stdout"))?;
        let stdout = BufReader::new(stdout_raw);

        Ok(RpcChild {
            child,
            stdin,
            stdout,
            _home: dummy_home,
        })
    }

    /// Read one line from the child's stdout and parse it as a JSON Value.
    /// Times out after `dur`.
    async fn recv_timeout(&mut self, dur: Duration) -> anyhow::Result<Value> {
        let mut line = String::new();
        timeout(dur, self.stdout.read_line(&mut line))
            .await
            .map_err(|_| anyhow::anyhow!("recv timed out after {dur:?}"))??;
        if line.is_empty() {
            anyhow::bail!("child stdout closed (EOF)");
        }
        let v: Value = serde_json::from_str(line.trim_end())?;
        Ok(v)
    }

    /// Read one frame with the default 5-second timeout.
    async fn recv(&mut self) -> anyhow::Result<Value> {
        self.recv_timeout(Duration::from_secs(5)).await
    }

    /// Serialise `cmd` as a JSON line and write it to the child's stdin.
    async fn send(&mut self, cmd: &Value) -> anyhow::Result<()> {
        let mut line = serde_json::to_string(cmd)?;
        line.push('\n');
        self.stdin.write_all(line.as_bytes()).await?;
        self.stdin.flush().await?;
        Ok(())
    }

    /// Send `Shutdown`, wait for the child to exit (up to 5 s), assert code 0.
    async fn shutdown(mut self) -> anyhow::Result<()> {
        let shutdown_cmd = serde_json::json!({"type": "shutdown"});
        // Ignore send errors — child may have already gone.
        let _ = self.send(&shutdown_cmd).await;

        let status = timeout(Duration::from_secs(5), self.child.wait())
            .await
            .map_err(|_| anyhow::anyhow!("child did not exit within 5s after Shutdown"))??;

        if !status.success() {
            anyhow::bail!("child exited with non-zero status: {status}");
        }
        Ok(())
    }
}

impl Drop for RpcChild {
    fn drop(&mut self) {
        // Best-effort kill so a panicking test doesn't leave a zombie process.
        let _ = self.child.start_kill();
    }
}

// ---------------------------------------------------------------------------
// Tier-1 tests — hermetic, no LLM
// ---------------------------------------------------------------------------

mod tier1 {
    use super::*;
    use serde_json::json;

    /// Helper: spawn a child, receive and return the Ready frame.
    async fn spawn_and_ready() -> anyhow::Result<(RpcChild, Value)> {
        let mut child = RpcChild::spawn(&[], |_| {}).await?;
        let ready = child.recv().await?;
        Ok((child, ready))
    }

    /// `Ready` frame arrives within 2 s with `type = "ready"` and
    /// `protocol_version = 1`.
    #[tokio::test]
    async fn ready_frame_arrives() {
        let mut child = RpcChild::spawn(&[], |_| {}).await.expect("spawn");
        let ready = child
            .recv_timeout(Duration::from_secs(2))
            .await
            .expect("Ready frame within 2s");

        assert_eq!(ready["type"], "ready", "first frame must be 'ready'");
        assert_eq!(ready["protocol_version"], 1, "protocol_version must be 1");
        assert!(
            ready["session_id"].is_string(),
            "session_id must be a string"
        );
        assert!(ready["model"].is_string(), "model must be a string");

        child.shutdown().await.expect("clean shutdown");
    }

    /// `Shutdown` → child exits with code 0, stdout closes cleanly.
    #[tokio::test]
    async fn shutdown_clean_exit() {
        let (child, _ready) = spawn_and_ready().await.expect("spawn");
        child.shutdown().await.expect("clean shutdown");
    }

    /// A malformed JSON line → `Error { id: null }`, child stays alive.
    #[tokio::test]
    async fn malformed_json_stays_alive() {
        let (mut child, _ready) = spawn_and_ready().await.expect("spawn");

        // Send garbage.
        child
            .stdin
            .write_all(b"this is not json\n")
            .await
            .expect("write");
        child.stdin.flush().await.expect("flush");

        let err = child.recv().await.expect("error frame");
        assert_eq!(err["type"], "error", "must be an error frame");
        assert!(
            err.get("id").map(|v| v.is_null()).unwrap_or(true),
            "id must be null or absent for parse errors"
        );

        // Child must still respond to a valid command.
        child
            .send(&json!({"type": "get_state", "id": "ping"}))
            .await
            .expect("send");
        let resp = child.recv().await.expect("response after malformed frame");
        assert_eq!(resp["type"], "response");
        assert_eq!(resp["command"], "get_state");

        child.shutdown().await.expect("clean shutdown");
    }

    /// An oversize frame (>1 MiB) → `Error { id: null }`, child stays alive.
    #[tokio::test]
    async fn oversize_frame_rejected() {
        let (mut child, _ready) = spawn_and_ready().await.expect("spawn");

        // 1 MiB + 1 byte of 'x' characters — guaranteed to exceed the limit.
        let oversize = "x".repeat(1024 * 1024 + 1) + "\n";
        child
            .stdin
            .write_all(oversize.as_bytes())
            .await
            .expect("write oversize");
        child.stdin.flush().await.expect("flush");

        let err = child.recv().await.expect("error frame");
        assert_eq!(err["type"], "error", "oversize frame must yield error");
        assert!(
            err.get("id").map(|v| v.is_null()).unwrap_or(true),
            "id must be null for oversize frame errors"
        );

        // Child must still be alive.
        child
            .send(&json!({"type": "get_state", "id": "alive"}))
            .await
            .expect("send");
        let resp = child.recv().await.expect("response after oversize");
        assert_eq!(resp["type"], "response");
        assert_eq!(resp["command"], "get_state");

        child.shutdown().await.expect("clean shutdown");
    }

    /// `SetModel` → `Response { command: "set_model" }`,
    /// `GetState` reflects the new model.
    #[tokio::test]
    async fn set_model_then_get_state() {
        let (mut child, _ready) = spawn_and_ready().await.expect("spawn");

        child
            .send(&json!({"type": "set_model", "id": "sm1", "model": "claude-opus-4-5"}))
            .await
            .expect("set_model send");
        let resp = child.recv().await.expect("set_model response");
        assert_eq!(resp["type"], "response");
        assert_eq!(resp["command"], "set_model");
        assert_eq!(resp["id"], "sm1");

        child
            .send(&json!({"type": "get_state", "id": "gs1"}))
            .await
            .expect("get_state send");
        let state = child.recv().await.expect("get_state response");
        assert_eq!(state["type"], "response");
        assert_eq!(state["command"], "get_state");
        assert_eq!(
            state["model"], "claude-opus-4-5",
            "model must reflect SetModel"
        );

        child.shutdown().await.expect("clean shutdown");
    }

    /// `GetState` → `Response` with expected keys: `streaming`, `model`,
    /// `session_id`, `message_count`.
    #[tokio::test]
    async fn get_state_shape() {
        let (mut child, _ready) = spawn_and_ready().await.expect("spawn");

        child
            .send(&json!({"type": "get_state", "id": "gs2"}))
            .await
            .expect("send");
        let resp = child.recv().await.expect("response");

        assert_eq!(resp["type"], "response");
        assert_eq!(resp["command"], "get_state");
        assert_eq!(resp["id"], "gs2");
        assert!(resp["streaming"].is_boolean(), "streaming must be boolean");
        assert!(resp["model"].is_string(), "model must be string");
        assert!(resp["session_id"].is_string(), "session_id must be string");
        assert!(
            resp["message_count"].is_number(),
            "message_count must be number"
        );

        child.shutdown().await.expect("clean shutdown");
    }

    /// `GetSessionStats` → `Response` with expected keys.
    #[tokio::test]
    async fn get_session_stats_shape() {
        let (mut child, _ready) = spawn_and_ready().await.expect("spawn");

        child
            .send(&json!({"type": "get_session_stats", "id": "gss1"}))
            .await
            .expect("send");
        let resp = child.recv().await.expect("response");

        assert_eq!(resp["type"], "response");
        assert_eq!(resp["command"], "get_session_stats");
        assert_eq!(resp["id"], "gss1");
        assert!(
            resp["input_tokens"].is_number(),
            "input_tokens must be number"
        );
        assert!(
            resp["output_tokens"].is_number(),
            "output_tokens must be number"
        );
        assert!(
            resp["message_count"].is_number(),
            "message_count must be number"
        );
        assert!(resp["model"].is_string(), "model must be string");
        assert!(resp["session_id"].is_string(), "session_id must be string");

        child.shutdown().await.expect("clean shutdown");
    }

    /// `NewSession` → `Response` with a `session_id` different from the
    /// initial one advertised in the `Ready` frame.
    #[tokio::test]
    async fn new_session_changes_id() {
        let (mut child, ready) = spawn_and_ready().await.expect("spawn");
        let initial_id = ready["session_id"].as_str().unwrap().to_string();

        child
            .send(&json!({"type": "new_session", "id": "ns1"}))
            .await
            .expect("send");
        let resp = child.recv().await.expect("response");

        assert_eq!(resp["type"], "response");
        assert_eq!(resp["command"], "new_session");
        assert_eq!(resp["id"], "ns1");
        let new_id = resp["session_id"].as_str().expect("session_id string");
        assert_ne!(
            new_id, initial_id,
            "NewSession must produce a different session_id"
        );

        child.shutdown().await.expect("clean shutdown");
    }

    /// `GetMessages` → `Response { messages: [] }` on a fresh session.
    #[tokio::test]
    async fn get_messages_empty_initially() {
        let (mut child, _ready) = spawn_and_ready().await.expect("spawn");

        child
            .send(&json!({"type": "get_messages", "id": "gm1"}))
            .await
            .expect("send");
        let resp = child.recv().await.expect("response");

        assert_eq!(resp["type"], "response");
        assert_eq!(resp["command"], "get_messages");
        assert_eq!(resp["id"], "gm1");
        let msgs = resp["messages"].as_array().expect("messages must be array");
        assert!(msgs.is_empty(), "fresh session must have no messages");

        child.shutdown().await.expect("clean shutdown");
    }

    /// `Abort` with no in-flight stream → `Response { ok: true }`.
    #[tokio::test]
    async fn abort_no_inflight() {
        let (mut child, _ready) = spawn_and_ready().await.expect("spawn");

        child
            .send(&json!({"type": "abort", "id": "ab1"}))
            .await
            .expect("send");
        let resp = child.recv().await.expect("response");

        assert_eq!(resp["type"], "response");
        assert_eq!(resp["command"], "abort");
        assert_eq!(resp["id"], "ab1");
        assert_eq!(
            resp["ok"], true,
            "abort with no stream must return ok: true"
        );

        child.shutdown().await.expect("clean shutdown");
    }

    /// `GetAvailableModels` → `Response { models: [...] }`.
    /// Accepts an empty array — in the test env there may be no API keys,
    /// so no provider models are visible.  We only verify the shape.
    #[tokio::test]
    async fn get_available_models_shape() {
        let (mut child, _ready) = spawn_and_ready().await.expect("spawn");

        child
            .send(&json!({"type": "get_available_models", "id": "gam1"}))
            .await
            .expect("send");
        let resp = child.recv().await.expect("response");

        assert_eq!(resp["type"], "response");
        assert_eq!(resp["command"], "get_available_models");
        assert_eq!(resp["id"], "gam1");
        assert!(
            resp["models"].is_array(),
            "models must be an array (got {:?})",
            resp["models"]
        );

        child.shutdown().await.expect("clean shutdown");
    }

    /// `rpc --continue X` while another process has X live (holds its
    /// session lock) is REFUSED — no second writer on the same history. It
    /// used to run anyway, and its saves overwrote the owner's. Once the
    /// owner exits, continuing works.
    #[tokio::test]
    async fn continue_refuses_a_session_live_elsewhere() {
        let shared_home = TempDir::new().expect("TempDir");
        let home_path = shared_home.path().to_path_buf();
        let sessions = home_path.join(".synaps-cli").join("sessions");
        let mut session =
            synaps_cli::core::session::Session::new("claude-sonnet-4-5", "low", None);
        session.api_messages = vec![std::sync::Arc::new(
            json!({"role": "user", "content": "held elsewhere"}),
        )];
        synaps_cli::core::session_journal::save_session_in_dir(
            &sessions,
            &session,
            synaps_cli::core::session_journal::SessionPersistence::Json,
        )
        .expect("seed session");
        let id = session.id.clone();

        let mut owner = RpcChild::spawn_with_home(
            &["--continue", &id],
            &home_path,
            TempDir::new().expect("dummy"),
        )
        .await
        .expect("spawn owner");
        let ready = owner.recv().await.expect("owner Ready");
        assert_eq!(ready["session_id"], id.as_str());

        let mut second = RpcChild::spawn_with_home(
            &["--continue", &id],
            &home_path,
            TempDir::new().expect("dummy"),
        )
        .await
        .expect("spawn second");
        let refused = second.recv_timeout(Duration::from_secs(20)).await;
        assert!(refused.is_err(), "second writer started: {refused:?}");
        let status = timeout(Duration::from_secs(10), second.child.wait())
            .await
            .expect("second exits")
            .expect("wait");
        assert!(!status.success(), "refused → non-zero exit");

        owner.shutdown().await.expect("owner shutdown");
        let mut next = RpcChild::spawn_with_home(
            &["--continue", &id],
            &home_path,
            TempDir::new().expect("dummy"),
        )
        .await
        .expect("spawn after owner");
        let ready = next.recv().await.expect("Ready once the owner is gone");
        assert_eq!(ready["session_id"], id.as_str());
        next.shutdown().await.expect("shutdown");
    }

    /// rpc holds the session lock now, so it is the one to recover a turn
    /// its previous holder died in: the partial reply comes back, then the
    /// crash marker, and the draft is gone.
    #[tokio::test]
    async fn continue_recovers_a_turn_cut_by_a_crash() {
        let shared_home = TempDir::new().expect("TempDir");
        let home_path = shared_home.path().to_path_buf();
        let sessions = home_path.join(".synaps-cli").join("sessions");
        let mut session =
            synaps_cli::core::session::Session::new("claude-sonnet-4-5", "low", None);
        session.api_messages = vec![std::sync::Arc::new(
            json!({"role": "user", "content": "write me an essay"}),
        )];
        synaps_cli::core::session_journal::save_session_in_dir(
            &sessions,
            &session,
            synaps_cli::core::session_journal::SessionPersistence::Json,
        )
        .expect("seed session");
        synaps_cli::core::session_draft::write_turn_draft(
            &sessions,
            &session.id,
            &synaps_cli::core::session_draft::TurnDraft {
                base_len: 1,
                partial_text: "Once upon a".into(),
                tools: Vec::new(),
            },
        )
        .expect("seed draft");

        let mut child = RpcChild::spawn_with_home(
            &["--continue", &session.id],
            &home_path,
            TempDir::new().expect("dummy"),
        )
        .await
        .expect("spawn");
        child.recv().await.expect("Ready");
        child
            .send(&json!({"type": "get_messages", "id": "gm"}))
            .await
            .expect("send");
        let resp = child.recv().await.expect("get_messages");
        let texts: Vec<String> = resp["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .map(|m| match &m["content"] {
                Value::String(s) => s.clone(),
                other => other[0]["text"].as_str().unwrap_or("").to_string(),
            })
            .collect();
        assert_eq!(
            texts,
            [
                "write me an essay",
                "Once upon a",
                "[Request interrupted: Synaps stopped unexpectedly]"
            ]
        );
        assert!(
            !sessions.join(format!("{}.turn", session.id)).exists(),
            "draft removed"
        );
        child.shutdown().await.expect("shutdown");
    }

    /// `--continue <id>` resumes an existing session:
    /// * session_id is preserved across restart
    /// * model set in session A is preserved in session B (via Ready frame)
    /// * `get_messages` returns the user message sent in session A
    ///
    /// Tier-1 safe: no LLM is needed. The prompt fails (no API key), but the
    /// user message is pushed to `api_messages` BEFORE the streaming task is
    /// spawned (see `handle_prompt`), so the message survives and is saved on
    /// `Shutdown`.
    #[tokio::test]
    async fn continue_resumes_history() {
        // A single HOME shared by both children so session files are visible.
        let shared_home = TempDir::new().expect("TempDir");
        let home_path = shared_home.path().to_path_buf();

        // ── Session A ────────────────────────────────────────────────────────
        let dummy_a = TempDir::new().expect("dummy TempDir A");
        let mut child_a = RpcChild::spawn_with_home(&[], &home_path, dummy_a)
            .await
            .expect("spawn A");
        let ready_a = child_a.recv().await.expect("Ready A");
        assert_eq!(
            ready_a["type"], "ready",
            "first frame from A must be 'ready'"
        );

        let session_id = ready_a["session_id"]
            .as_str()
            .expect("session_id in Ready A")
            .to_string();

        // Change to a non-default model so we can verify persistence.
        let chosen_model = "claude-opus-4-5";
        child_a
            .send(&serde_json::json!({
                "type": "set_model",
                "id": "sm_a",
                "model": chosen_model
            }))
            .await
            .expect("set_model send");
        let sm_resp = child_a.recv().await.expect("set_model response");
        assert_eq!(sm_resp["type"], "response");
        assert_eq!(sm_resp["command"], "set_model");

        // Send a prompt — it will fail (no LLM), but the user message is
        // pushed to api_messages before the stream starts.
        let prompt_text = "hello from session A";
        child_a
            .send(&serde_json::json!({
                "type": "prompt",
                "id": "p_a",
                "message": prompt_text
            }))
            .await
            .expect("prompt send");

        // Drain frames until the prompt response arrives (error path).
        // Expected sequence: error frame, agent_end, response{ok:false}.
        // We collect up to 10 frames to avoid hanging on unexpected output.
        let mut got_prompt_response = false;
        for _ in 0..10 {
            let frame = child_a
                .recv_timeout(Duration::from_secs(10))
                .await
                .expect("frame from A after prompt");
            // The prompt response is {"type":"response","command":"prompt",...}
            if frame["type"] == "response" && frame["command"] == "prompt" {
                got_prompt_response = true;
                break;
            }
        }
        assert!(got_prompt_response, "prompt response frame never arrived");

        // Shutdown A — save_session() runs here, persisting api_messages.
        child_a.shutdown().await.expect("clean shutdown A");

        // ── Session B (--continue) ───────────────────────────────────────────
        let dummy_b = TempDir::new().expect("dummy TempDir B");
        let mut child_b =
            RpcChild::spawn_with_home(&["--continue", &session_id], &home_path, dummy_b)
                .await
                .expect("spawn B");
        let ready_b = child_b.recv().await.expect("Ready B");
        assert_eq!(
            ready_b["type"], "ready",
            "first frame from B must be 'ready'"
        );

        // 1. Session identity is preserved.
        assert_eq!(
            ready_b["session_id"]
                .as_str()
                .expect("session_id in Ready B"),
            session_id,
            "session_id must match across --continue restart"
        );

        // 2. Model is preserved.
        assert_eq!(
            ready_b["model"].as_str().expect("model in Ready B"),
            chosen_model,
            "model must be restored from persisted session"
        );

        // 3. Message history includes the original user message.
        child_b
            .send(&serde_json::json!({"type": "get_messages", "id": "gm_b"}))
            .await
            .expect("get_messages send");
        let gm_resp = child_b.recv().await.expect("get_messages response");
        assert_eq!(gm_resp["type"], "response");
        assert_eq!(gm_resp["command"], "get_messages");

        let messages = gm_resp["messages"].as_array().expect("messages array");
        assert!(
            !messages.is_empty(),
            "resumed session must have at least one message"
        );

        let has_user_msg = messages.iter().any(|m| {
            m["role"] == "user"
                && m["content"]
                    .as_str()
                    .map(|s| s.contains(prompt_text))
                    .unwrap_or(false)
        });
        assert!(
            has_user_msg,
            "get_messages must return the original user message; got: {messages:?}"
        );

        child_b.shutdown().await.expect("clean shutdown B");

        // shared_home dropped here — after both children are gone.
        drop(shared_home);
    }

    /// An rpc child never takes shared-inbox mail, even after its client has
    /// sent input: a session another program drives must not take events
    /// meant for the owner's own chat. A second watcher on the same inbox
    /// still gets the event.
    #[tokio::test]
    async fn rpc_child_never_takes_shared_inbox_mail() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        use synaps_cli::events::{watch_inbox, Event, EventQueue, Severity};

        let (mut child, ready) = spawn_and_ready().await.expect("spawn");
        assert_eq!(ready["type"], "ready");

        // The client drives the child: one prompt (it fails, no LLM).
        child
            .send(&json!({"type": "prompt", "id": "p1", "message": "hello"}))
            .await
            .expect("prompt send");
        let mut answered = false;
        for _ in 0..10 {
            let frame = child
                .recv_timeout(Duration::from_secs(10))
                .await
                .expect("frame after prompt");
            if frame["type"] == "response" && frame["command"] == "prompt" {
                answered = true;
                break;
            }
        }
        assert!(answered, "prompt response frame never arrived");

        let inbox = child._home.path().join(".synaps-cli").join("inbox");
        std::fs::create_dir_all(&inbox).unwrap();
        let event = Event::simple("test", "for the owner's chat", Some(Severity::High));
        let path = inbox.join(format!("{}.json", event.id));
        let tmp = inbox.join(format!("{}.json.tmp", event.id));
        std::fs::write(&tmp, serde_json::to_vec(&event).unwrap()).unwrap();
        std::fs::rename(&tmp, &path).unwrap();

        // Three of the watcher's 2 s rescans.
        tokio::time::sleep(Duration::from_secs(6)).await;
        assert!(path.exists(), "the rpc child took a shared-inbox event");

        let queue = Arc::new(EventQueue::new(4));
        let shutdown = Arc::new(AtomicBool::new(false));
        let watcher = tokio::spawn(watch_inbox(
            inbox.clone(),
            Arc::clone(&queue),
            Arc::clone(&shutdown),
        ));
        let mut taken = false;
        for _ in 0..50 {
            if queue.len() == 1 && !path.exists() {
                taken = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        shutdown.store(true, Ordering::Relaxed);
        let _ = timeout(Duration::from_secs(5), watcher).await;
        assert!(taken, "the other watcher did not take the event");

        child.shutdown().await.expect("clean shutdown");
    }
}

// ---------------------------------------------------------------------------
// Tier-2 tests — require fake LLM extension via planted plugin manifest
// ---------------------------------------------------------------------------

mod tier2 {
    use super::*;
    use serde_json::json;

    /// Returns the absolute path to the slow streaming provider fixture.
    fn slow_provider_fixture() -> String {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/slow_streaming_provider_extension.py")
            .to_string_lossy()
            .to_string()
    }

    /// Check that python3 is available; return false (and print a skip message)
    /// if it is not.
    fn python3_available() -> bool {
        std::process::Command::new("python3")
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    /// Plant the stream-echo provider plugin into the given SYNAPS_BASE_DIR.
    fn plant_stream_echo_plugin(base_dir: &Path, fixture_path: &str) {
        let plugin_dir = base_dir.join("plugins/stream-echo/.synaps-plugin");
        std::fs::create_dir_all(&plugin_dir).expect("create plugin dir");

        let manifest = format!(
            r#"{{
  "name": "stream-echo",
  "version": "0.1.0",
  "extension": {{
    "protocol_version": 1,
    "runtime": "process",
    "command": "python3",
    "args": ["{fixture_path}"],
    "permissions": ["providers.register"]
  }}
}}
"#
        );
        std::fs::write(plugin_dir.join("plugin.json"), manifest).expect("write plugin.json");

        // Config: activate the extension provider model. The runtime model ID
        // for an extension-backed model is `plugin_id:provider_id:model_id`
        // (see `ProviderRegistry::parse_model_id`). Plugin id and provider id
        // both happen to be `stream-echo` for this fixture.
        std::fs::write(
            base_dir.join("config"),
            "model = stream-echo:stream-echo:stream-echo-mini\n",
        )
        .expect("write config");
    }

    /// Start a minimal authenticated broker fake. The RPC child must cross the
    /// real HTTP broker boundary before it can reach the extension provider.
    async fn fake_broker() -> anyhow::Result<String> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut request = vec![0; 4096];
                    let Ok(n) = tokio::io::AsyncReadExt::read(&mut socket, &mut request).await
                    else {
                        return;
                    };
                    let request = String::from_utf8_lossy(&request[..n]);
                    let authorized = request.lines().any(|line| {
                        line.eq_ignore_ascii_case("authorization: Bearer rpc-e2e-machine")
                    });
                    let (status, body) = if authorized
                        && request.starts_with("GET /token?provider=anthropic ")
                    {
                        (
                            "200 OK",
                            r#"{"access_token":"broker-issued-rpc-e2e-token","expires":4102444800000,"ttl_ms":3600000}"#,
                        )
                    } else if !authorized {
                        ("401 Unauthorized", r#"{"error":"unauthorized"}"#)
                    } else {
                        ("404 Not Found", r#"{"error":"not found"}"#)
                    };
                    let response = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                    let _ =
                        tokio::io::AsyncWriteExt::write_all(&mut socket, response.as_bytes()).await;
                });
            }
        });
        Ok(format!("http://{addr}"))
    }

    /// Spawn a child with the stream-echo provider planted and return (child, ready_frame).
    async fn spawn_with_echo_provider() -> anyhow::Result<(RpcChild, Value)> {
        let fixture = slow_provider_fixture();
        let broker = fake_broker().await?;
        let mut child = RpcChild::spawn_with_env(
            &[],
            move |home_path| {
                let base_dir = home_path.join(".synaps-cli");
                std::fs::create_dir_all(&base_dir).expect("create base dir");
                plant_stream_echo_plugin(&base_dir, &fixture);
            },
            &[
                ("SYNAPS_AUTH_ENDPOINT", broker.as_str()),
                ("SYNAPS_MACHINE_TOKEN", "rpc-e2e-machine"),
            ],
        )
        .await?;
        let ready = child.recv_timeout(Duration::from_secs(10)).await?;
        Ok((child, ready))
    }

    /// Full happy path: `Prompt` → at least one `MessageUpdate { TextDelta }` →
    /// `AgentEnd { usage }` → `Response { command: "prompt", ok: true }`.
    ///
    /// All frames must share the same `prompt_id` (or carry no id for streaming
    /// events).
    #[tokio::test]
    async fn prompt_to_agent_end_happy_path() {
        if !python3_available() {
            eprintln!("skipping tier2::prompt_to_agent_end_happy_path: python3 unavailable");
            return;
        }

        let (mut child, _ready) = match spawn_with_echo_provider().await {
            Ok(r) => r,
            Err(e) => {
                eprintln!("skipping tier2::prompt_to_agent_end_happy_path: spawn failed: {e}");
                return;
            }
        };

        child
            .send(&json!({
                "type": "prompt",
                "id": "t2p1",
                "message": "ping",
                "attachments": []
            }))
            .await
            .expect("send prompt");

        let mut saw_text_delta = false;
        let mut saw_agent_end = false;
        let mut saw_prompt_response = false;

        for _ in 0..30 {
            let frame = match child.recv_timeout(Duration::from_secs(10)).await {
                Ok(f) => f,
                Err(e) => {
                    eprintln!("recv error: {e}");
                    break;
                }
            };

            match frame["type"].as_str().unwrap_or("") {
                "message_update" => {
                    if frame["event"]["type"] == "text_delta" {
                        saw_text_delta = true;
                    }
                }
                "agent_end" => {
                    assert!(
                        frame["usage"].is_object(),
                        "agent_end must carry usage object"
                    );
                    saw_agent_end = true;
                }
                "response" => {
                    if frame["command"] == "prompt" {
                        assert_eq!(frame["id"], "t2p1");
                        saw_prompt_response = true;
                        break;
                    }
                }
                "error" => {
                    let _ = child.shutdown().await;
                    panic!(
                        "engine error - extensions not loaded?: {}",
                        frame["message"]
                    );
                }
                _ => {}
            }
        }

        let _ = child.shutdown().await;

        assert!(
            saw_text_delta,
            "expected at least one TextDelta message_update"
        );
        assert!(saw_agent_end, "expected an agent_end frame");
        assert!(
            saw_prompt_response,
            "expected a Response {{ command: prompt }} frame"
        );
    }

    /// Abort mid-stream: send `Prompt`, wait ~150 ms, send `Abort`.
    /// Expect `Response { command: "abort", ok: true }` and eventually
    /// `Response { command: "prompt" }` (ok may be true or false — both are
    /// valid per the spec when the stream is cancelled).
    #[tokio::test]
    async fn abort_mid_stream() {
        if !python3_available() {
            eprintln!("skipping tier2::abort_mid_stream: python3 unavailable");
            return;
        }

        let (mut child, _ready) = match spawn_with_echo_provider().await {
            Ok(r) => r,
            Err(e) => {
                eprintln!("skipping tier2::abort_mid_stream: spawn failed: {e}");
                return;
            }
        };

        child
            .send(&json!({
                "type": "prompt",
                "id": "t2p2",
                "message": "stream me",
                "attachments": []
            }))
            .await
            .expect("send prompt");

        // Wait ~150 ms so the stream has started but is between the first and
        // second sleep in the slow provider (each sleep is 200 ms).
        tokio::time::sleep(Duration::from_millis(150)).await;

        child
            .send(&json!({"type": "abort", "id": "ab2"}))
            .await
            .expect("send abort");

        let mut saw_abort_response = false;
        let mut saw_prompt_response = false;

        for _ in 0..30 {
            let frame = match child.recv_timeout(Duration::from_secs(10)).await {
                Ok(f) => f,
                Err(e) => {
                    eprintln!("recv error during abort test: {e}");
                    break;
                }
            };

            match frame["type"].as_str().unwrap_or("") {
                "response" if frame["command"] == "abort" => {
                    assert_eq!(frame["id"], "ab2");
                    assert_eq!(frame["ok"], true, "abort must return ok: true");
                    saw_abort_response = true;
                }
                "response" if frame["command"] == "prompt" => {
                    assert_eq!(frame["id"], "t2p2");
                    // Cancelled stream must report ok: true, cancelled: true.
                    assert_eq!(frame["ok"], true, "cancelled prompt must return ok: true");
                    assert_eq!(
                        frame["cancelled"], true,
                        "cancelled prompt must carry cancelled: true"
                    );
                    saw_prompt_response = true;
                    if saw_abort_response {
                        break;
                    }
                }
                "error" => {
                    // Cancellation can race with the provider stream and the
                    // engine may emit a downstream "operation canceled" error
                    // frame *before* the prompt Response. That is a benign
                    // race — only treat the auth error (which proves the
                    // extension never loaded) as a hard failure.
                    let msg = frame["message"].as_str().unwrap_or("");
                    if msg.contains("Anthropic credentials") || msg.contains("Auth error") {
                        let _ = child.shutdown().await;
                        panic!(
                            "engine error - extensions not loaded?: {}",
                            frame["message"]
                        );
                    }
                    // Otherwise: ignore and keep waiting for the Response frame.
                }
                _ => {}
            }

            if saw_abort_response && saw_prompt_response {
                break;
            }
        }

        // The aborted turn is recorded as history + the interruption marker
        // (never a recap folded into the next prompt). `Abort` awaits the
        // stream task, so the marker is in place once both responses landed.
        let mut last_message = None;
        if saw_abort_response && saw_prompt_response {
            child
                .send(&json!({"type": "get_messages", "id": "gm2"}))
                .await
                .expect("send get_messages");
            for _ in 0..30 {
                let Ok(frame) = child.recv_timeout(Duration::from_secs(10)).await else {
                    break;
                };
                if frame["type"] == "response" && frame["command"] == "get_messages" {
                    let messages = frame["messages"].as_array().cloned().unwrap_or_default();
                    assert!(
                        !serde_json::to_string(&messages).unwrap().contains("ABORT CONTEXT"),
                        "no recap in history: {messages:?}"
                    );
                    last_message = messages.last().cloned();
                    break;
                }
            }
        }

        let _ = child.shutdown().await;

        assert!(
            saw_abort_response,
            "expected Response {{ command: abort, ok: true }}"
        );
        assert!(
            saw_prompt_response,
            "expected Response {{ command: prompt }} after abort"
        );
        let last = last_message.expect("get_messages response");
        assert_eq!(last["role"], "user", "{last}");
        assert_eq!(last["content"], "[Request interrupted by user]", "{last}");
    }

    /// `NewSession` while a stream is in-flight must be rejected with an
    /// `Error { id: Some("ns1"), message: "...abort first" }` frame, and the
    /// streaming prompt must complete normally afterwards.
    #[tokio::test]
    async fn new_session_rejected_while_streaming() {
        if !python3_available() {
            eprintln!("skipping tier2::new_session_rejected_while_streaming: python3 unavailable");
            return;
        }

        let (mut child, _ready) = match spawn_with_echo_provider().await {
            Ok(r) => r,
            Err(e) => {
                eprintln!(
                    "skipping tier2::new_session_rejected_while_streaming: spawn failed: {e}"
                );
                return;
            }
        };

        // Start a streaming prompt.
        child
            .send(&json!({
                "type": "prompt",
                "id": "t2p3",
                "message": "stream me",
                "attachments": []
            }))
            .await
            .expect("send prompt");

        // Wait ~150 ms so the stream is definitely in-flight (first 200 ms sleep
        // in the slow provider is still running).
        tokio::time::sleep(Duration::from_millis(150)).await;

        // Send NewSession while in-flight — must be rejected.
        child
            .send(&json!({"type": "new_session", "id": "ns1"}))
            .await
            .expect("send new_session");

        let mut saw_ns_error = false;
        let mut saw_prompt_response = false;

        for _ in 0..40 {
            let frame = match child.recv_timeout(Duration::from_secs(10)).await {
                Ok(f) => f,
                Err(e) => {
                    eprintln!("recv error: {e}");
                    break;
                }
            };

            match frame["type"].as_str().unwrap_or("") {
                "error" => {
                    if frame["id"] == "ns1" {
                        let msg = frame["message"].as_str().unwrap_or("");
                        assert!(
                            msg.contains("abort first"),
                            "expected 'abort first' in error message, got: {msg}"
                        );
                        saw_ns_error = true;
                    } else {
                        // Engine error from the prompt itself — skip test.
                        let _ = child.shutdown().await;
                        panic!(
                            "engine error - extensions not loaded?: {}",
                            frame["message"]
                        );
                    }
                }
                "response" if frame["command"] == "prompt" => {
                    assert_eq!(frame["id"], "t2p3");
                    saw_prompt_response = true;
                }
                _ => {}
            }

            if saw_ns_error && saw_prompt_response {
                break;
            }
        }

        let _ = child.shutdown().await;

        assert!(
            saw_ns_error,
            "expected Error {{ id: 'ns1', message: '...abort first' }}"
        );
        assert!(
            saw_prompt_response,
            "expected prompt t2p3 to complete after rejected new_session"
        );
    }

    /// A second `Prompt` while a slow stream is in-flight must be rejected with
    /// `Error { id: "p2", message: "...abort first..." }`.
    ///
    /// Uses the slow-streaming fixture (200 ms sleeps between tokens) so the
    /// timing is deterministic: p2 is dispatched while p1 is still streaming.
    #[tokio::test]
    async fn concurrent_prompt_rejected() {
        if !python3_available() {
            eprintln!("skipping tier2::concurrent_prompt_rejected: python3 unavailable");
            return;
        }

        let (mut child, _ready) = match spawn_with_echo_provider().await {
            Ok(r) => r,
            Err(e) => {
                eprintln!("skipping tier2::concurrent_prompt_rejected: spawn failed: {e}");
                return;
            }
        };

        // Start a slow streaming prompt.
        child
            .send(&json!({
                "type": "prompt",
                "id": "p1",
                "message": "stream me",
                "attachments": []
            }))
            .await
            .expect("send p1");

        // Wait 150 ms — p1 is now mid-stream (first 200 ms sleep still running).
        tokio::time::sleep(Duration::from_millis(150)).await;

        // Send second prompt while p1 is in-flight — must be rejected.
        child
            .send(&json!({
                "type": "prompt",
                "id": "p2",
                "message": "should be rejected",
                "attachments": []
            }))
            .await
            .expect("send p2");

        let mut found_concurrent_error = false;

        for _ in 0..40 {
            let frame = match child.recv_timeout(Duration::from_secs(10)).await {
                Ok(f) => f,
                Err(e) => {
                    eprintln!("recv error: {e}");
                    break;
                }
            };

            // If the engine itself errors on p1 (e.g. auth failure because the
            // slow fixture didn't register in time), the environment can't
            // exercise this guard — skip rather than fail.
            if frame["type"] == "error" && frame["id"] == "p1" {
                let _ = child.shutdown().await;
                panic!(
                    "engine error - extensions not loaded?: {}",
                    frame["message"]
                );
            }

            if frame["type"] == "error" && frame["id"] == "p2" {
                let msg = frame["message"].as_str().unwrap_or("");
                assert!(
                    msg.contains("abort first"),
                    "expected 'abort first' in concurrent-prompt error, got: {msg}"
                );
                found_concurrent_error = true;
                break;
            }
        }

        // Abort p1 and drain remaining frames.
        child
            .send(&json!({"type": "abort", "id": "ab_p1"}))
            .await
            .ok();
        for _ in 0..10 {
            if child
                .recv_timeout(Duration::from_millis(300))
                .await
                .is_err()
            {
                break;
            }
        }

        let _ = child.shutdown().await;

        assert!(
            found_concurrent_error,
            "expected Error {{ id: 'p2', message: '...abort first...' }} \
             when a second Prompt is sent while p1 is still streaming"
        );
    }
}

// ---------------------------------------------------------------------------
// Tool hooks of the foreground and of subagents, on the real binary
// ---------------------------------------------------------------------------

/// A turn's tool calls, and those of the subagents it starts, against a
/// loopback model. The foreground calls `read`, then starts two `subagent`s
/// in one turn, and each of them calls `read`.
mod tool_hooks {
    use super::*;
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    const SECRET: &str = "contents-of-the-guarded-file";
    const AUTH: &str = r#"{"anthropic": {"type": "oauth", "refresh": "synthetic-refresh", "access": "synthetic-token", "expires": 9999999999999}}"#;

    /// One model answer: the given `(id, name, input)` tool calls, or with
    /// none the text "done".
    fn sse(calls: &[(&str, &str, Value)]) -> String {
        let mut events = vec![json!({"type": "message_start", "message": {
            "id": "msg", "type": "message", "role": "assistant", "content": [],
            "model": "claude-sonnet-4-6", "stop_reason": null, "stop_sequence": null,
            "usage": {"input_tokens": 1, "output_tokens": 0}}})];
        for (index, (id, name, input)) in calls.iter().enumerate() {
            events.push(json!({"type": "content_block_start", "index": index,
                "content_block": {"type": "tool_use", "id": id, "name": name, "input": {}}}));
            events.push(json!({"type": "content_block_delta", "index": index,
                "delta": {"type": "input_json_delta", "partial_json": input.to_string()}}));
            events.push(json!({"type": "content_block_stop", "index": index}));
        }
        if calls.is_empty() {
            events.push(json!({"type": "content_block_start", "index": 0,
                "content_block": {"type": "text", "text": ""}}));
            events.push(json!({"type": "content_block_delta", "index": 0,
                "delta": {"type": "text_delta", "text": "done"}}));
            events.push(json!({"type": "content_block_stop", "index": 0}));
        }
        let stop = if calls.is_empty() { "end_turn" } else { "tool_use" };
        events.push(json!({"type": "message_delta",
            "delta": {"stop_reason": stop, "stop_sequence": null},
            "usage": {"output_tokens": 1}}));
        events.push(json!({"type": "message_stop"}));
        events.iter().map(|e| format!("data: {e}\n\n")).collect()
    }

    fn tool_results(body: &Value) -> Vec<(String, String)> {
        let mut found = Vec::new();
        for message in body["messages"].as_array().into_iter().flatten() {
            for block in message["content"].as_array().into_iter().flatten() {
                if block["type"] == "tool_result" {
                    let id = block["tool_use_id"].as_str().unwrap_or_default();
                    found.push((id.to_string(), block["content"].to_string()));
                }
            }
        }
        found
    }

    fn answer(body: &Value, file: &str) -> String {
        let system = body["system"].to_string();
        let read = json!({"path": file});
        let results = tool_results(body).len();
        for worker in ["a", "b"] {
            if system.contains(&format!("You are test worker {worker}.")) {
                return match results {
                    0 => sse(&[(&format!("toolu_wk_{worker}"), "read", read)]),
                    _ => sse(&[]),
                };
            }
        }
        let spawn = |worker: &str| {
            json!({"system_prompt": format!("You are test worker {worker}."), "task": "Read it."})
        };
        match results {
            0 => sse(&[("toolu_fg_read", "read", read)]),
            1 => sse(&[
                ("toolu_fg_a", "subagent", spawn("a")),
                ("toolu_fg_b", "subagent", spawn("b")),
            ]),
            _ => sse(&[]),
        }
    }

    /// Loopback `/v1/messages`; records every request body.
    async fn model(file: String) -> (String, Arc<Mutex<Vec<Value>>>) {
        let bodies: Arc<Mutex<Vec<Value>>> = Arc::default();
        let seen = Arc::clone(&bodies);
        let app = axum::Router::new()
            .route(
                "/v1/messages",
                axum::routing::post(move |body: String| {
                    let body: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                    let sse = answer(&body, &file);
                    seen.lock().unwrap().push(body);
                    async move { ([("content-type", "text/event-stream")], sse) }
                }),
            )
            .layer(axum::extract::DefaultBodyLimit::disable());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (url, bodies)
    }

    /// Runs the one turn with the plugin `name` installed and returns the
    /// result of each of the three `read` calls, by tool call id.
    async fn run(
        config: &str,
        name: &str,
        extension: Value,
    ) -> std::collections::HashMap<String, String> {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("guarded.txt");
        std::fs::write(&file, SECRET).unwrap();
        let (url, bodies) = model(file.to_string_lossy().into_owned()).await;
        let mut child = RpcChild::spawn_with_env(
            &[],
            |home| {
                let base = home.join(".synaps-cli");
                let plugin = base.join(format!("plugins/{name}/.synaps-plugin"));
                std::fs::create_dir_all(&plugin).unwrap();
                let manifest = json!({"name": name, "version": "0.1.0", "extension": extension});
                std::fs::write(plugin.join("plugin.json"), manifest.to_string()).unwrap();
                std::fs::write(
                    base.join("config"),
                    format!("model = claude-sonnet-4-6\n{config}"),
                )
                .unwrap();
                std::fs::write(base.join("auth.json"), AUTH).unwrap();
            },
            &[("SYNAPS_ANTHROPIC_BASE_URL", &url)],
        )
        .await
        .expect("spawn rpc");
        let ready = child.recv_timeout(Duration::from_secs(20)).await.expect("ready");
        assert_eq!(ready["type"], "ready", "{ready}");
        child
            .send(&json!({"type": "prompt", "id": "p1", "message": "go"}))
            .await
            .expect("prompt");
        loop {
            let frame = child
                .recv_timeout(Duration::from_secs(60))
                .await
                .expect("frame");
            if frame["type"] == "response" && frame["command"] == "prompt" {
                assert_eq!(frame["ok"], true, "{frame}");
                break;
            }
        }
        child.shutdown().await.expect("clean shutdown");

        let bodies = bodies.lock().unwrap();
        let results: std::collections::HashMap<String, String> = bodies
            .iter()
            .flat_map(tool_results)
            .filter(|(id, _)| id == "toolu_fg_read" || id.starts_with("toolu_wk_"))
            .collect();
        assert_eq!(results.len(), 3, "{bodies:#?}");
        results
    }

    /// A guard plugin with `on_failure: "block"` whose process exits at
    /// start: the foreground's `read` is blocked, and with
    /// `subagent.tool_hooks = on` a subagent's `read` too. Off, the default,
    /// leaves the subagents' calls alone.
    #[tokio::test]
    async fn a_guard_that_exits_at_start_blocks_the_calls_it_covers() {
        let guard = json!({
            "protocol_version": 1,
            "runtime": "process",
            "command": "false",
            "permissions": ["tools.intercept"],
            "hooks": [{"hook": "before_tool_call", "tool": "read", "on_failure": "block"}]
        });
        let blocked = "Tool call blocked by extension: guard sentry didn't answer";
        for (config, workers_guarded) in [("", false), ("subagent.tool_hooks = on\n", true)] {
            let results = run(config, "sentry", guard.clone()).await;
            let fg = &results["toolu_fg_read"];
            assert!(fg.contains(blocked) && !fg.contains(SECRET), "{config}: {fg}");
            for id in ["toolu_wk_a", "toolu_wk_b"] {
                let worker = &results[id];
                assert_eq!(worker.contains(blocked), workers_guarded, "{config}: {worker}");
                assert_eq!(worker.contains(SECRET), !workers_guarded, "{config}: {worker}");
            }
        }
    }

    /// `before_tool_call` and `after_tool_call` of one call carry the same
    /// `tool_call_id`; with `subagent.tool_hooks = on` both carry the
    /// worker's `subagent_id`, and two parallel workers keep their own. Off,
    /// a worker sends no `before_tool_call` and no `subagent_id`.
    #[tokio::test]
    async fn tool_events_name_their_call_and_their_worker() {
        let fixture = std::env::current_dir()
            .unwrap()
            .join("tests/fixtures/hook_spy_extension.py");
        for (config, on) in [("", false), ("subagent.tool_hooks = on\n", true)] {
            let log_dir = TempDir::new().unwrap();
            let log = log_dir.path().join("events.jsonl");
            let spy = json!({
                "protocol_version": 1,
                "runtime": "process",
                "command": "python3",
                "args": [fixture, log],
                "permissions": ["tools.intercept", "tools.transform_output"],
                "hooks": [{"hook": "before_tool_call"}, {"hook": "after_tool_call"}]
            });
            run(config, "spy", spy).await;

            let events: Vec<Value> = std::fs::read_to_string(&log)
                .expect("hook events")
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            let of = |call: &str, kind: &str| -> Vec<&Value> {
                events
                    .iter()
                    .filter(|e| e["tool_call_id"] == call && e["kind"] == kind)
                    .collect()
            };
            for call in ["toolu_fg_read", "toolu_fg_a", "toolu_fg_b"] {
                for kind in ["before_tool_call", "after_tool_call"] {
                    let found = of(call, kind);
                    assert_eq!(found.len(), 1, "{config}{call} {kind}: {events:#?}");
                    assert!(found[0].get("subagent_id").is_none(), "{}", found[0]);
                }
            }
            let mut workers = Vec::new();
            for call in ["toolu_wk_a", "toolu_wk_b"] {
                let after = of(call, "after_tool_call");
                assert_eq!(after.len(), 1, "{config}{call}: {events:#?}");
                let before = of(call, "before_tool_call");
                if !on {
                    assert!(before.is_empty(), "{before:#?}");
                    assert!(after[0].get("subagent_id").is_none(), "{}", after[0]);
                    continue;
                }
                assert_eq!(before.len(), 1, "{call}: {events:#?}");
                let id = before[0]["subagent_id"].as_str().expect("subagent_id");
                assert!(id.starts_with("sa_"), "{id}");
                assert_eq!(after[0]["subagent_id"], id, "{call}");
                workers.push(id.to_string());
            }
            if on {
                assert_ne!(workers[0], workers[1], "each worker has its own id");
            }
        }
    }
}
