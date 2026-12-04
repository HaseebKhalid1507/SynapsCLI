//! A worker's time limit, end to end through a loopback provider:
//! - a `timeout` given on the call is the worker's wall-clock limit; the
//!   WORKER turn budget (`turn_budget.worker.max_elapsed_secs`) never cuts
//!   it shorter (`timeout: 0` = no limit);
//! - with no `timeout` on the call, that budget still applies, and a worker
//!   it stops has timed out: the same resumable report, status and wake as
//!   a worker stopped by its `timeout`, never a provider failure.
//!
//! The budget here is 1 s and a "SLOW" task makes the worker run a 2 s
//! `bash` round, so the budget trips before the second provider request.

use crate::runtime::subagent::{SubagentRegistry, SubagentStatus};
use crate::tools::test_helpers::create_tool_context;
use crate::tools::Tool;
use crate::{AgentEvent, StreamEvent};
use axum::response::IntoResponse;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

const MODEL: &str = "anthropic/claude-sonnet-4-6";
/// Config for every test: the WORKER turn budget's wall clock is 1 s.
const ONE_SECOND_BUDGET: &str = "turn_budget.worker.max_elapsed_secs = 1\n";

fn sse(block_start: Value, delta: Value, stop: &str) -> String {
    let usage = json!({"input_tokens":10,"output_tokens":5,"cache_creation_input_tokens":0,"cache_read_input_tokens":0});
    let frames = [
        json!({"type":"message_start","message":{"id":"msg_tl","type":"message","role":"assistant","content":[],"model":"claude-sonnet-4-6","stop_reason":null,"stop_sequence":null,"usage":usage}}),
        json!({"type":"content_block_start","index":0,"content_block":block_start}),
        json!({"type":"content_block_delta","index":0,"delta":delta}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":stop,"stop_sequence":null},"usage":usage}),
        json!({"type":"message_stop"}),
    ];
    frames.iter().map(|f| format!("data: {f}\n\n")).collect()
}

/// A request whose newest message says "SLOW" gets a `bash` call that runs
/// 2 s; anything else (a tool result, a quick task) gets "done".
async fn spawn_provider() -> String {
    let app = axum::Router::new().route(
        "/v1/messages",
        axum::routing::post(|body: String| async move {
            let body: Value = serde_json::from_str(&body).unwrap_or_default();
            let last = body["messages"]
                .as_array()
                .and_then(|m| m.last())
                .cloned()
                .unwrap_or_default();
            let last = last.to_string();
            let frames = if last.contains("SLOW") && !last.contains("tool_result") {
                let input = json!({"command": "sleep 2"}).to_string();
                sse(
                    json!({"type":"tool_use","id":"toolu_slow","name":"bash","input":{}}),
                    json!({"type":"input_json_delta","partial_json":input}),
                    "tool_use",
                )
            } else {
                sse(
                    json!({"type":"text","text":""}),
                    json!({"type":"text_delta","text":"done"}),
                    "end_turn",
                )
            };
            ([("content-type", "text/event-stream")], frames).into_response()
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

struct Env {
    _base: crate::test_env::BaseDirGuard,
    _guards: Vec<crate::test_env::EnvVarGuard>,
    registry: Arc<Mutex<SubagentRegistry>>,
    queue: Arc<crate::events::EventQueue>,
    orchestration: Option<Arc<crate::orchestration::OrchestrationRuntime>>,
}

async fn env() -> Env {
    let base = crate::test_env::BaseDirGuard::new();
    std::fs::write(
        base.path().join("auth.json"),
        r#"{"anthropic": {"type": "oauth", "refresh": "synthetic", "access": "synthetic-access", "expires": 9999999999999}}"#,
    )
    .unwrap();
    std::fs::write(base.path().join("config"), ONE_SECOND_BUDGET).unwrap();
    let url = spawn_provider().await;
    let guards = vec![
        crate::test_env::EnvVarGuard::remove("SYNAPS_AUTH_ENDPOINT"),
        crate::test_env::EnvVarGuard::remove("SYNAPS_MACHINE_TOKEN"),
        crate::test_env::EnvVarGuard::remove("SYNAPS_SUBAGENT_FRESH_RUNTIME"),
        crate::test_env::EnvVarGuard::remove("ANTHROPIC_API_KEY"),
        crate::test_env::EnvVarGuard::remove("SYNAPS_DISABLE_SUBAGENT_WAKE"),
        crate::test_env::EnvVarGuard::set("SYNAPS_ANTHROPIC_BASE_URL", &url),
    ];
    Env {
        _base: base,
        _guards: guards,
        registry: Arc::new(Mutex::new(SubagentRegistry::new())),
        queue: Arc::new(crate::events::EventQueue::new(16)),
        // One orchestration across the calls: collect polls the worker start authorized.
        orchestration: create_tool_context().capabilities.orchestration,
    }
}

impl Env {
    fn ctx(&self) -> crate::tools::ToolContext {
        let mut ctx = create_tool_context();
        ctx.capabilities.subagent_registry = Some(self.registry.clone());
        ctx.capabilities.event_queue = Some(self.queue.clone());
        ctx.capabilities.orchestration = self.orchestration.clone();
        ctx
    }

    /// A context with its own orchestration: no collect needed between runs.
    fn fresh(&self) -> crate::tools::ToolContext {
        let mut ctx = create_tool_context();
        ctx.capabilities.subagent_registry = Some(self.registry.clone());
        ctx
    }

    async fn start(&self, params: Value, ctx: crate::tools::ToolContext) -> String {
        let out = super::SubagentStartTool
            .execute(params, ctx)
            .await
            .expect("subagent_start");
        serde_json::from_str::<Value>(&out).unwrap()["handle_id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    async fn resume(&self, params: Value, ctx: crate::tools::ToolContext) -> String {
        let out = super::SubagentResumeTool
            .execute(params, ctx)
            .await
            .expect("subagent_resume");
        serde_json::from_str::<Value>(&out).unwrap()["handle_id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    /// Wait for the worker's thread to exit; its final status.
    async fn finish(&self, handle_id: &str) -> SubagentStatus {
        for _ in 0..600 {
            let done = self
                .registry
                .lock()
                .unwrap()
                .get(handle_id)
                .is_none_or(|h| h.status() != SubagentStatus::Running);
            if done {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        let thread = self
            .registry
            .lock()
            .unwrap()
            .get_mut(handle_id)
            .and_then(|h| h.thread_handle.take());
        if let Some(thread) = thread {
            tokio::task::spawn_blocking(move || thread.join())
                .await
                .unwrap()
                .unwrap();
        }
        self.registry
            .lock()
            .unwrap()
            .get(handle_id)
            .map(|h| h.status())
            .expect("registered")
    }
}

fn task(params: Value) -> Value {
    let mut task = json!({"system_prompt": "test worker", "model": MODEL});
    task.as_object_mut()
        .unwrap()
        .extend(params.as_object().unwrap().clone());
    task
}

/// The bug: `subagent_resume` with `timeout: 14400` was stopped at 10800 s by
/// `turn_budget.worker.max_elapsed_secs = 10800`, as a provider failure. A
/// call's `timeout` is the worker's limit on every spawn path; 0 = none.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(synaps_base_dir)]
async fn a_timeout_on_the_call_outlives_the_worker_time_budget() {
    let env = env().await;

    let oneshot = super::SubagentTool
        .execute(task(json!({"task": "SLOW", "timeout": 30})), env.fresh())
        .await
        .expect("subagent");

    let started = env
        .start(task(json!({"task": "SLOW", "timeout": 30})), env.fresh())
        .await;
    let start_status = env.finish(&started).await;

    let unlimited = env
        .start(task(json!({"task": "SLOW", "timeout": 0})), env.fresh())
        .await;
    let unlimited_status = env.finish(&unlimited).await;

    // Resume a quick run: only the resumed run is slow.
    let quick = env
        .start(task(json!({"task": "quick", "timeout": 30})), env.fresh())
        .await;
    assert_eq!(env.finish(&quick).await, SubagentStatus::Completed);
    let resumed = env
        .resume(
            json!({"handle_id": quick, "instructions": "SLOW", "timeout": 30}),
            env.fresh(),
        )
        .await;
    let resume_status = env.finish(&resumed).await;

    assert_eq!(
        [&start_status, &unlimited_status, &resume_status],
        [&SubagentStatus::Completed; 3],
        "start (30s), start (0 = no limit), resume (30s) must outlive the 1s worker budget"
    );
    assert!(
        oneshot.contains("done") && !oneshot.contains("ERROR") && !oneshot.contains("TIMED OUT"),
        "blocking subagent (30s) must outlive the 1s worker budget: {oneshot}"
    );
}

/// No `timeout` on the call: the worker budget still applies, and a worker
/// it stops reads as timed out everywhere, with the resumable report.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(synaps_base_dir)]
async fn a_worker_stopped_by_its_time_budget_has_timed_out() {
    let env = env().await;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut ctx = env.ctx();
    ctx.channels.tx_events = Some(tx);
    let handle = env.start(task(json!({"task": "SLOW"})), ctx).await;
    let status = env.finish(&handle).await;
    assert_eq!(status, SubagentStatus::TimedOut, "status");

    // SubagentRows (the TUI tray and every attached client).
    let row = env
        .registry
        .lock()
        .unwrap()
        .display_rows()
        .into_iter()
        .find(|r| r.handle_id == handle);
    assert_eq!(
        row.map(|r| r.status),
        Some(SubagentStatus::TimedOut),
        "SubagentRows"
    );

    // The live panel's completion line leads with the timeout report.
    let mut preview = None;
    while let Ok(event) = rx.try_recv() {
        if let StreamEvent::Agent(AgentEvent::SubagentDone { result_preview, .. }) = event {
            preview = Some(result_preview);
        }
    }
    let preview = preview.expect("SubagentDone");
    assert!(
        preview.starts_with("[TIMED OUT after "),
        "SubagentDone preview: {preview}"
    );

    // The completion wake.
    let wake = env.queue.pop().expect("completion wake");
    let data = wake.content.data.as_ref().unwrap();
    assert_eq!(data["status"], "timed_out", "{}", wake.content.text);
    assert!(
        wake.content
            .text
            .contains("finished with status 'timed_out'"),
        "{}",
        wake.content.text
    );
    assert!(
        !wake.content.text.contains("budget_exceeded"),
        "{}",
        wake.content.text
    );

    // subagent_collect: the outer timeout's resumable report.
    let collect: Value = serde_json::from_str(
        &super::SubagentCollectTool
            .execute(json!({"handle_id": handle, "reconciled": true}), env.ctx())
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(collect["status"], "timed_out", "{collect}");
    assert_eq!(collect["error"], "worker timed out", "{collect}");
    let output = collect["output"].as_str().unwrap_or_default();
    assert!(output.starts_with("[TIMED OUT after "), "{output}");
    assert!(
        output.contains("subagent_resume continues it where it stopped"),
        "{output}"
    );

    // And it does: the resumed run picks up the kept conversation.
    let resumed = env
        .resume(
            json!({"handle_id": handle, "instructions": "carry on"}),
            env.ctx(),
        )
        .await;
    assert_eq!(
        env.finish(&resumed).await,
        SubagentStatus::Completed,
        "resume"
    );
}

/// The blocking `subagent` with no `timeout`: its budget stop is a timeout
/// too, reported like its own timeout, not as an error.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(synaps_base_dir)]
async fn a_blocking_worker_stopped_by_its_time_budget_has_timed_out() {
    let env = env().await;
    let out = super::SubagentTool
        .execute(task(json!({"task": "SLOW"})), env.fresh())
        .await
        .expect("subagent");
    assert!(
        out.starts_with("[subagent:inline] [TIMED OUT after "),
        "{out}"
    );
    assert!(
        !out.contains("ERROR") && !out.contains("budget_exceeded"),
        "{out}"
    );
}

/// The one policy point: a call's `timeout` (any, 0 included) drops the
/// budget's wall clock; no `timeout` keeps it; nothing else changes.
#[test]
fn the_worker_budget_drops_its_wall_clock_only_for_a_call_timeout() {
    let mut config = agent_core::config::TurnBudgetsConfig::default();
    config.worker.max_elapsed_secs = Some(10800);
    config.worker.max_tool_calls = Some(agent_core::config::TurnLimit::Max(1024));
    let capped = super::worker_turn_budget(&config, None);
    assert_eq!(
        capped.max_elapsed,
        Some(std::time::Duration::from_secs(10800))
    );
    for timeout in [14400, 600, 0] {
        let budget = super::worker_turn_budget(&config, Some(timeout));
        assert_eq!(budget.max_elapsed, None, "timeout {timeout}");
        assert_eq!(
            crate::runtime::budget::TurnBudget {
                max_elapsed: capped.max_elapsed,
                ..budget
            },
            capped,
            "timeout {timeout}: only the wall clock changes"
        );
    }
}
