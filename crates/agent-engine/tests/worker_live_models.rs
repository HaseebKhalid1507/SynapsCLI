//! Worker models that only xAI's live list knows: each way to trust or run
//! one reads the list in THIS process first. A daemon that never listed the
//! models itself must not call them unknown.
//!
//! The list is process-global and read once, so each case runs alone in its
//! own copy of this test binary ([`alone`]), with a private base dir and a
//! loopback credential broker.

use std::future::Future;
use std::sync::{Arc, Mutex};

use agent_engine::runtime::subagent::SubagentRegistry;
use agent_engine::session::{
    AttachMode, ClientKind, ClientMeta, ClientTransport, LocalTransport, SessionCommand, SessionConfig,
    SessionEventWire, SessionSetting,
};
use agent_engine::tools::{
    SubagentModelAuthorizeTool, SubagentModelsTool, SubagentStartTool, SubagentTool, Tool,
    ToolCapabilities, ToolChannels, ToolContext, ToolLimits,
};
use axum::response::IntoResponse;
use serde_json::{json, Value};

const CASE: &str = "WORKER_LIVE_MODELS_CASE";
const FOREGROUND: &str = "anthropic/claude-opus-4-6";
/// On the live list only.
const LISTED: &str = "xai-auth/grok-77-nova";
const UNLISTED: &str = "xai-auth/grok-78";
const LANGUAGE_MODELS: &str = r#"{"models":[{"id":"grok-77-nova","created":200,
  "input_modalities":["text"],"output_modalities":["text"],
  "capabilities":{"reasoning_effort":["low","high"],"default_reasoning_effort":"low"}}]}"#;
const MODELS: &str = r#"{"data":[{"id":"grok-77-nova","context_length":640000}]}"#;

type Requests = Arc<Mutex<Vec<Value>>>;

/// Runs `case` in a child process of its own.
fn alone<F: Future<Output = ()>>(name: &str, config: &str, case: impl FnOnce(Requests) -> F) {
    if std::env::var(CASE).as_deref() == Ok(name) {
        return tokio::runtime::Runtime::new().unwrap().block_on(async {
            let requests = serve_broker(config).await;
            case(requests).await;
        });
    }
    let base = tempfile::TempDir::new().unwrap();
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([name, "--exact", "--nocapture"])
        .env(CASE, name)
        .env("HOME", base.path())
        .env("SYNAPS_BASE_DIR", base.path())
        .env_remove("SYNAPS_AUTH_ENDPOINT")
        .env_remove("SYNAPS_MACHINE_TOKEN")
        .output()
        .unwrap();
    assert!(
        child.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&child.stdout),
        String::from_utf8_lossy(&child.stderr)
    );
}

/// A credential broker that answers the two list reads and refuses model
/// requests. Returns every proxied request.
async fn serve_broker(config: &str) -> Requests {
    let requests = Requests::default();
    let log = Arc::clone(&requests);
    let app = axum::Router::new().route(
        "/proxy",
        axum::routing::post(move |axum::Json(request): axum::Json<Value>| {
            let log = Arc::clone(&log);
            async move {
                let body = match request["path"].as_str() {
                    Some("/language-models") => Some(LANGUAGE_MODELS),
                    Some("/models") => Some(MODELS),
                    _ => None,
                };
                log.lock().unwrap().push(request);
                match body {
                    Some(body) => axum::Json(json!({"status": 200, "body": body})).into_response(),
                    None => axum::http::StatusCode::BAD_REQUEST.into_response(),
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    std::fs::write(
        agent_engine::config::base_dir().join("config"),
        format!("auth.remote_endpoint = {endpoint}\nauth.machine_token = m\n{config}"),
    )
    .unwrap();
    let auth = agent_engine::config::load_config().auth;
    agent_engine::auth::set_global_broker(agent_engine::auth::broker_from_source(
        &auth.credential_source(),
        &agent_engine::auth::TokenCache::new(),
        reqwest::Client::new(),
    ));
    requests
}

fn ctx() -> ToolContext {
    let foreground = agent_core::prompt::QualifiedModelId::parse(FOREGROUND).unwrap();
    ToolContext {
        channels: ToolChannels {
            tx_delta: None,
            tx_events: None,
        },
        capabilities: ToolCapabilities {
            session_allow_all: None,
            launch_cancel: None,
            memory_backend: None,
            telemetry: None,
            tool_register_tx: None,
            session_manager: None,
            subagent_registry: Some(Arc::new(Mutex::new(SubagentRegistry::new()))),
            event_queue: None,
            delegation_parent: None,
            codex_parent_plan: None,
            secret_prompt: None,
            orchestration: Some(Arc::new(
                agent_engine::orchestration::OrchestrationRuntime::baseline(foreground, 8, 64)
                    .unwrap(),
            )),
            tool_activation: None,
            mcp_leases: None,
            extension_leases: None,
            cwd: None,
            env: None,
            env_stripped: Vec::new(),
            env_warned: Default::default(),
            session_id: None,
            hook_bus: None,
            continuation: None,
        },
        limits: ToolLimits {
            max_tool_output: 30000,
            max_tool_buffer: 256 * 1024,
            bash_timeout: 30,
            bash_max_timeout: 300,
            subagent_timeout: 300,
        },
    }
}

/// The models whose turns reached the broker.
fn asked_models(requests: &Requests) -> Vec<String> {
    requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request["path"] == "/responses")
        .map(|request| request["body"]["model"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn the_authorize_tool_reads_the_list_first() {
    alone("the_authorize_tool_reads_the_list_first", "", |requests| async move {
        let ctx = ctx();
        let policy = ctx.capabilities.orchestration.clone().unwrap();
        let output = SubagentModelAuthorizeTool
            .execute(json!({"model": LISTED}), ctx)
            .await
            .expect("a model on the live list");
        let output: Value = serde_json::from_str(&output).unwrap();
        assert_eq!(output["authorized_model"], LISTED);
        policy.resolve_and_authorize("sa_listed", Some(LISTED)).unwrap();

        for refused in [UNLISTED, "xai-auth/../keys"] {
            assert!(SubagentModelAuthorizeTool
                .execute(json!({"model": refused}), self::ctx())
                .await
                .is_err());
        }
        assert_eq!(requests.lock().unwrap().len(), 2, "one read of the list");
    });
}

#[test]
fn the_trust_setting_reads_the_list_first() {
    alone("the_trust_setting_reads_the_list_first", "", |_| async move {
        let host = agent_engine::EngineHost::boot(agent_engine::HostOpts {
            profile: None,
            no_extensions: true,
            mcp_discovery: agent_engine::McpDiscovery::Inline,
        })
        .await
        .unwrap();
        let session = host
            .create_session(SessionConfig {
                model_override: Some("xai-auth/grok-4.7".into()),
                persist: false,
                ..SessionConfig::default()
            })
            .await
            .unwrap();
        let (mut client, _) =
            LocalTransport::attach_with(session, ClientMeta::new(ClientKind::Tui), AttachMode::Mirror)
                .await
                .unwrap();
        assert_ne!(agent_core::models::context_window_for_model(LISTED), 640_000);
        client
            .send(SessionCommand::Set {
                id: 7,
                setting: SessionSetting::GrantWorkerModel {
                    model: LISTED.into(),
                },
            })
            .await
            .unwrap();
        loop {
            let event = client.next_event().await.expect("the session answers").event;
            if let SessionEventWire::SettingChanged(applied) = event {
                assert!(applied.ok, "{:?}", applied.message);
                break;
            }
        }
        assert_eq!(agent_core::models::context_window_for_model(LISTED), 640_000);
    });
}

const CONFIGURED: &str = "subagent_model = xai-auth/grok-77-nova\nsubagent_thinking = low\n";

#[test]
fn the_configured_worker_model_is_listed_as_allowed() {
    alone("the_configured_worker_model_is_listed_as_allowed", CONFIGURED, |_| async move {
        let report = SubagentModelsTool.execute(json!({}), ctx()).await.unwrap();
        let report: Value = serde_json::from_str(&report).unwrap();
        assert_eq!(report["configured_default"], LISTED);
        assert_eq!(report["configured_default_allowed"], true, "{report}");
    });
}

#[test]
fn subagent_runs_the_configured_worker_model() {
    alone("subagent_runs_the_configured_worker_model", CONFIGURED, |requests| async move {
        let task = json!({"system_prompt": "test worker", "task": "run it", "timeout": 60});
        // The broker refuses the turn itself; that it was asked is the point.
        let result = SubagentTool.execute(task, ctx()).await;
        assert!(asked_models(&requests).iter().any(|m| m == "grok-77-nova"), "{result:?}");
    });
}

#[test]
fn subagent_start_runs_a_trusted_model_after_a_restart() {
    // `high` is a level of the live list only.
    let config = "subagent_thinking = high\n";
    alone("subagent_start_runs_a_trusted_model_after_a_restart", config, |requests| async move {
        let ctx = ctx();
        let policy = ctx.capabilities.orchestration.clone().unwrap();
        policy.grant_worker_model(LISTED).unwrap();
        // Dropping the last handle stops the worker.
        let registry = ctx.capabilities.subagent_registry.clone().unwrap();
        let task = json!({
            "system_prompt": "test worker", "task": "run it", "timeout": 60, "model": LISTED
        });
        SubagentStartTool.execute(task, ctx).await.expect("the worker starts");
        for _ in 0..200 {
            if !asked_models(&requests).is_empty() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        let started: Vec<_> = registry
            .lock()
            .unwrap()
            .iter_mut_handles()
            .map(|worker| format!("{:?}", worker.status()))
            .collect();
        panic!("no request for the worker's model: {started:?}");
    });
}
