//! Stands in for the `before_tool_call` guards an extension declares with
//! `on_failure: "block"` while it is not loaded, so a guard that fails to
//! start, or is between an unload and its reload, blocks calls instead of
//! vanishing.
//!
//! It is on the hook bus exactly while the extension is not, and swapped
//! with the extension's own handlers in one bus write
//! ([`crate::extensions::hooks::HookBus::replace`]): an emit snapshot holds
//! one or the other, and a stand-in in a snapshot always blocks what it
//! covers, however the load ends meanwhile.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;

use super::hooks::events::{HookEvent, HookFailurePolicy, HookKind, HookResult};
use super::hooks::{tool_filter_matches, Subscription};
use super::manifest::HookMatcher;
use super::permissions::{Permission, PermissionSet};
use super::runtime::ExtensionHandler;

/// The `(tool filter, matcher)` of each fail-closed `before_tool_call`
/// subscription.
pub(crate) type GuardedCalls = Vec<(Option<String>, Option<HookMatcher>)>;

pub(crate) struct GuardStandIn {
    bus_id: String,
    extension: String,
    guarded: GuardedCalls,
}

impl GuardStandIn {
    pub(crate) fn new(extension: &str, guarded: GuardedCalls) -> Self {
        Self {
            bus_id: Self::bus_id(extension),
            extension: extension.to_string(),
            guarded,
        }
    }

    /// Its hook-bus id: never an extension id (a directory name cannot
    /// contain `/`), so unsubscribing the extension leaves it in place.
    pub(crate) fn bus_id(extension: &str) -> String {
        format!("{extension}/guard-stand-in")
    }

    pub(crate) fn guarded(&self) -> &GuardedCalls {
        &self.guarded
    }

    /// Its one bus subscription.
    pub(crate) fn subscription(self: &Arc<Self>) -> Subscription {
        let mut permissions = PermissionSet::new();
        permissions.grant(Permission::ToolsIntercept);
        let handler: Arc<dyn ExtensionHandler> = self.clone();
        let (kind, policy) = (HookKind::BeforeToolCall, HookFailurePolicy::Continue);
        (kind, handler, None, None, permissions, policy)
    }

    /// The fail-closed guards of validated `subscriptions`.
    pub(crate) fn guarded_calls(
        subscriptions: &[(
            HookKind,
            Option<String>,
            Option<HookMatcher>,
            HookFailurePolicy,
        )],
    ) -> GuardedCalls {
        subscriptions
            .iter()
            .filter(|(kind, _, _, on_failure)| {
                *kind == HookKind::BeforeToolCall && *on_failure == HookFailurePolicy::Block
            })
            .map(|(_, tool, matcher, _)| (tool.clone(), matcher.clone()))
            .collect()
    }

    /// The fail-closed guards a raw `plugin.json` declares, read even when
    /// its `extension` block does not parse: a tool or matcher that does
    /// not parse is dropped, so the guard covers more calls, not fewer.
    pub(crate) fn declared_guarded_calls(plugin_json: &Value) -> GuardedCalls {
        let hooks = plugin_json.pointer("/extension/hooks");
        hooks
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|h| h["hook"] == "before_tool_call" && h["on_failure"] == "block")
            .map(|h| {
                let tool = h["tool"].as_str().map(str::to_string);
                (tool, serde_json::from_value(h["match"].clone()).ok())
            })
            .collect()
    }
}

#[async_trait]
impl ExtensionHandler for GuardStandIn {
    fn id(&self) -> &str {
        &self.bus_id
    }

    async fn handle(&self, event: &HookEvent) -> HookResult {
        let mut guards = self.guarded.iter();
        if guards.any(|(tool, matcher)| covers(tool, matcher, event)) {
            HookFailurePolicy::Block.unanswered(&self.extension)
        } else {
            HookResult::Continue
        }
    }

    async fn shutdown(&self) {}
}

/// The guard's subscription would see `event`, as the hook bus decides.
fn covers(tool: &Option<String>, matcher: &Option<HookMatcher>, event: &HookEvent) -> bool {
    let tool = tool.as_deref();
    tool.is_none_or(|t| tool_filter_matches(t, event))
        && matcher.as_ref().is_none_or(|m| m.matches(event))
}
