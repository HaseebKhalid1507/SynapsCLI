use std::sync::Arc;

use serde_json::{json, Value};
use synaps_cli::extensions::hooks::events::{HookEvent, HookResult};
use synaps_cli::extensions::hooks::HookBus;
use synaps_cli::extensions::runtime::process::{execute_provider_tool_use, ProviderToolUse};
use synaps_cli::tools::activation::{SessionId, SessionToolSet};
use synaps_cli::tools::{Tool, ToolContext, ToolOrigin, ToolRegistry};

/// Default per-session set (verified tools as core, zero activations) —
/// what the extension route builds for the interior loop's execution gate.
fn session_set_for(registry: &ToolRegistry) -> SessionToolSet {
    SessionToolSet::default_core_for_catalog(
        SessionId::parse("provider-tool-use-test-session").expect("valid session id"),
        registry.catalog(),
    )
}

struct EchoTool;

#[async_trait::async_trait]
impl Tool for EchoTool {
    fn name(&self) -> &str {
        "echo_test"
    }
    fn description(&self) -> &str {
        "echo test tool"
    }
    fn parameters(&self) -> Value {
        json!({"type": "object"})
    }
    /// Verified-core fixture for the Task 16 execution gate.
    fn origin(&self) -> ToolOrigin {
        ToolOrigin::Builtin
    }
    async fn execute(&self, params: Value, _ctx: ToolContext) -> synaps_cli::Result<String> {
        Ok(params["message"].as_str().unwrap_or_default().to_string())
    }
}

struct FailingTool;

#[async_trait::async_trait]
impl Tool for FailingTool {
    fn name(&self) -> &str {
        "fail_test"
    }
    fn description(&self) -> &str {
        "failing test tool"
    }
    fn parameters(&self) -> Value {
        json!({"type": "object"})
    }
    /// Verified-core fixture for the Task 16 execution gate.
    fn origin(&self) -> ToolOrigin {
        ToolOrigin::Builtin
    }
    async fn execute(&self, _params: Value, _ctx: ToolContext) -> synaps_cli::Result<String> {
        Err(synaps_cli::RuntimeError::Tool("boom".to_string()))
    }
}

struct BlockingHook;

#[async_trait::async_trait]
impl synaps_cli::extensions::runtime::ExtensionHandler for BlockingHook {
    fn id(&self) -> &str {
        "blocking-hook"
    }
    async fn handle(&self, _event: &HookEvent) -> HookResult {
        HookResult::Block {
            reason: "blocked in test".to_string(),
        }
    }
    async fn shutdown(&self) {}
}

fn test_context() -> ToolContext {
    ToolContext {
        channels: synaps_cli::tools::ToolChannels {
            tx_delta: None,
            tx_events: None,
        },
        capabilities: synaps_cli::tools::ToolCapabilities {
            session_allow_all: None,
            launch_cancel: None,
            memory_backend: None,
            telemetry: None,
            tool_register_tx: None,
            session_manager: None,
            subagent_registry: None,
            event_queue: None,
            delegation_parent: None,
            codex_parent_plan: None,
            secret_prompt: None,
            orchestration: None,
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
        limits: synaps_cli::tools::ToolLimits {
            max_tool_output: 1000,
            max_tool_buffer: 256 * 1024,
            bash_timeout: 1,
            bash_max_timeout: 1,
            subagent_timeout: 1,
        },
    }
}

#[test]
fn extracts_anthropic_tool_use_blocks_from_provider_content() {
    let content = vec![
        json!({"type": "text", "text": "checking"}),
        json!({
            "type": "tool_use",
            "id": "call-1",
            "name": "read",
            "input": {"path": "Cargo.toml"}
        }),
    ];

    let tool_uses = synaps_cli::extensions::runtime::process::extract_provider_tool_uses(&content)
        .expect("valid tool use blocks");

    assert_eq!(
        tool_uses,
        vec![ProviderToolUse {
            id: "call-1".to_string(),
            name: "read".to_string(),
            input: json!({"path": "Cargo.toml"}),
        }]
    );
}

#[test]
fn rejects_provider_tool_use_without_required_fields() {
    let content = vec![json!({
        "type": "tool_use",
        "id": "call-1",
        "input": {"path": "Cargo.toml"}
    })];

    let err =
        synaps_cli::extensions::runtime::process::extract_provider_tool_uses(&content).unwrap_err();

    assert!(err.contains("missing name"));
}

#[tokio::test]
async fn executes_provider_requested_tool_through_synaps_registry() {
    let mut registry = ToolRegistry::empty();
    registry.register(Arc::new(EchoTool));
    let hook_bus = Arc::new(HookBus::new());
    let tool_use = ProviderToolUse {
        id: "call-1".to_string(),
        name: "echo_test".to_string(),
        input: json!({"message": "hello"}),
    };

    let result = execute_provider_tool_use(
        &registry,
        &session_set_for(&registry),
        &hook_bus,
        tool_use,
        test_context(),
        1000,
    )
    .await;

    assert_eq!(
        result,
        json!({
            "type": "tool_result",
            "tool_use_id": "call-1",
            "content": "hello"
        })
    );
}

#[tokio::test]
async fn provider_requested_tool_execution_failure_is_marked_as_error() {
    let mut registry = ToolRegistry::empty();
    registry.register(Arc::new(FailingTool));
    let hook_bus = Arc::new(HookBus::new());
    let tool_use = ProviderToolUse {
        id: "call-1".to_string(),
        name: "fail_test".to_string(),
        input: json!({}),
    };

    let result = execute_provider_tool_use(
        &registry,
        &session_set_for(&registry),
        &hook_bus,
        tool_use,
        test_context(),
        1000,
    )
    .await;

    assert_eq!(result["tool_use_id"], "call-1");
    assert_eq!(result["is_error"], true);
    assert!(result["content"]
        .as_str()
        .unwrap()
        .contains("Tool execution failed"));
    assert!(result["content"].as_str().unwrap().contains("boom"));
}

#[tokio::test]
async fn provider_requested_tool_calls_are_blocked_by_hooks() {
    let mut registry = ToolRegistry::empty();
    registry.register(Arc::new(EchoTool));
    let hook_bus = Arc::new(HookBus::new());
    hook_bus
        .subscribe(
            synaps_cli::extensions::hooks::events::HookKind::BeforeToolCall,
            Arc::new(BlockingHook),
            Some("echo_test".to_string()),
            None,
            synaps_cli::extensions::permissions::PermissionSet::from_strings(&[
                "tools.intercept".to_string()
            ]),
        )
        .await
        .unwrap();
    let tool_use = ProviderToolUse {
        id: "call-1".to_string(),
        name: "echo_test".to_string(),
        input: json!({"message": "hello"}),
    };

    let result = execute_provider_tool_use(
        &registry,
        &session_set_for(&registry),
        &hook_bus,
        tool_use,
        test_context(),
        1000,
    )
    .await;

    assert_eq!(result["tool_use_id"], "call-1");
    assert_eq!(result["is_error"], true);
    assert!(result["content"]
        .as_str()
        .unwrap()
        .contains("blocked in test"));
}

/// A worker on an extension-provided model runs its tools in this loop: its
/// calls take the worker's hook route, not the host bus the loop was given.
#[tokio::test]
async fn a_workers_provider_tool_call_takes_the_workers_hook_route() {
    let mut registry = ToolRegistry::empty();
    registry.register(Arc::new(EchoTool));
    let hook_bus = Arc::new(HookBus::new());
    let mut ctx = test_context();
    ctx.capabilities.hook_bus = Some(Arc::new(HookBus::worker_route_missing("sa_1".into())));
    let tool_use = ProviderToolUse {
        id: "call-1".to_string(),
        name: "echo_test".to_string(),
        input: json!({"message": "hello"}),
    };

    let result = execute_provider_tool_use(
        &registry,
        &session_set_for(&registry),
        &hook_bus,
        tool_use,
        ctx,
        1000,
    )
    .await;

    assert_eq!(result["is_error"], true, "{result}");
    let content = result["content"].as_str().unwrap();
    assert!(content.contains("no route to the caller's hooks"), "{result}");
}
