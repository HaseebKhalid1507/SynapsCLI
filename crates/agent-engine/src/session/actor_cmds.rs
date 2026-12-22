//! `SessionActor` — command bodies that belong to the TUI port (A3):
//! `engine_command` (structured reply), `submit_prepared`, `plugin_command`,
//! `resume`, `session_name`. Kept apart from
//! `actor.rs` so the turn machine (B) and the command surface (A) never
//! touch the same file.

use std::sync::Arc;

use super::actor::{Live, SessionActor};
use super::types::*;

/// `/compact [instructions]` as the engine parses it (no runtime mutation).
fn compact_request(cmd: &str, arg: &str) -> Option<crate::engine::commands::CommandResult> {
    match crate::engine::commands::evaluate_engine_command(cmd, arg) {
        Some(r @ crate::engine::commands::CommandResult::Compact { .. }) => Some(r),
        _ => None,
    }
}

/// `handle_engine_command` on `runtime` + the `QueryResult` value clients
/// render. Returns `(value, view_changed)`. Shared by the actor and the
/// TUI's `ScriptedTransport` so both answer identically.
pub fn engine_command_reply(
    cmd: &str,
    arg: &str,
    runtime: &mut crate::Runtime,
    session: &mut crate::Session,
) -> (serde_json::Value, bool) {
    use crate::engine::commands::{handle_engine_command, CommandResult};
    match handle_engine_command(cmd, arg, runtime) {
        None => (serde_json::json!({ "kind": "unhandled" }), false),
        Some(CommandResult::Quit) => (serde_json::json!({ "kind": "quit" }), false),
        Some(CommandResult::ModelChanged {
            model,
            reasoning_clamped,
        }) => {
            session.model = runtime.model().to_string();
            let mut text = format!("model → {}", model);
            let mut clamp = serde_json::Value::Null;
            if let Some(c) = reasoning_clamped {
                session.thinking_level = runtime.thinking_level().to_string();
                text.push_str(&format!(
                    "\nthinking → {} (clamped from {}: not supported by {})",
                    c.to.as_str(),
                    c.from.as_str(),
                    runtime.model()
                ));
                clamp = serde_json::json!({ "from": c.from.as_str(), "to": c.to.as_str() });
            }
            (
                serde_json::json!({
                    "kind": "notice",
                    "event": "model_changed",
                    "text": text,
                    "model": runtime.model(),
                    "clamp": clamp,
                }),
                true,
            )
        }
        Some(CommandResult::ThinkingChanged { spec }) => {
            session.thinking_level = spec.config_value();
            (
                serde_json::json!({
                    "kind": "notice",
                    "event": "thinking_changed",
                    "text": format!("thinking → {}", spec.level()),
                    "level": spec.level().to_string(),
                    "config_value": spec.config_value(),
                }),
                true,
            )
        }
        Some(CommandResult::Compact { .. }) => (serde_json::json!({ "kind": "none" }), false),
        Some(CommandResult::Error(e)) => (serde_json::json!({ "kind": "error", "text": e }), false),
        Some(CommandResult::Output(text)) => {
            (serde_json::json!({ "kind": "output", "text": text }), false)
        }
        Some(_) => (serde_json::json!({ "kind": "none" }), false),
    }
}

/// `/auth reload` → `{kind: output|error, text}`. Token values never appear:
/// success text is built by `Runtime::reload_auth`, failures carry the broker
/// error (which is token-free by construction).
pub async fn auth_command_reply(arg: &str, runtime: &crate::Runtime) -> serde_json::Value {
    match arg.trim() {
        "reload" => match runtime.reload_auth().await {
            Ok(text) => serde_json::json!({ "kind": "output", "text": text }),
            Err(e) => serde_json::json!({
                "kind": "error",
                "text": format!("auth reload failed: {e}"),
            }),
        },
        _ => serde_json::json!({ "kind": "error", "text": "usage: /auth reload" }),
    }
}

impl SessionActor {
    /// `engine::commands::handle_engine_command` on THE runtime; reply as a
    /// `QueryResult` the client renders. `kind`/`text` are what chat.rs
    /// reads (`notice`/`error`/`output`/`quit`/`unhandled`); the TUI reads
    /// the structured extras (`event`, `model`, `clamp`, `level`,
    /// `config_value`) to render its own lines byte-for-byte.
    pub(crate) async fn engine_command(&mut self, from: Option<ClientId>, id: u64, cmd: String, arg: String) {
        use crate::engine::commands::CommandResult;
        // TUI-only commands that need the actor's session (it owns the
        // journal): `saveas` names/unnames + force-saves.
        if cmd == "saveas" {
            let value = self.session_name(&arg).await;
            self.reply(from, SessionEventWire::QueryResult { id, value });
            return;
        }
        // `/keepwarm [status|off|auto|<N>h]`: actor-owned prompt-cache
        // keep-warm state (task #444).
        if cmd == "keepwarm" {
            let value = self.cache_keepwarm_command(&arg).await;
            self.reply(from, SessionEventWire::QueryResult { id, value });
            return;
        }
        // `/auth reload` is async (broker round-trip), so it cannot live in
        // the sync `handle_engine_command`. Never echoes a token.
        if cmd == "auth" {
            let value = auth_command_reply(&arg, &self.runtime).await;
            self.reply(from, SessionEventWire::QueryResult { id, value });
            return;
        }
        crate::engine::commands::prepare_engine_command(&cmd, &arg, &self.runtime).await;
        // `/workers cancel`: which workers this command stops (a cancel
        // already in flight is not this command's).
        let cancelling = cmd == "workers" && arg.trim_start().starts_with("cancel");
        let uncancelled = if cancelling { self.uncancelled_workers() } else { Vec::new() };
        let (value, view_changed) =
            engine_command_reply(&cmd, &arg, &mut self.runtime, &mut self.conv.session);
        if cancelling {
            let after = self
                .runtime
                .subagent_registry()
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .display_rows();
            for (id, agent) in &cancelled_by_command(uncancelled, &after) {
                self.note_in_main_conversation(super::actor::subagent_user_cancel_event(id, agent));
            }
            // The listing shows the cancel at once, not a tick later.
            self.publish_workers();
        }
        if view_changed {
            self.publish_view().await;
            // Clients mirror the view from `SettingChanged` (and `Attached`)
            // only: without this, `/model` in one tab left every other
            // tab's footer, and its next request's model chip, on the old one.
            let view = (**self.view.load()).clone();
            self.emit(SessionEventWire::SettingChanged(SettingApplied {
                id: super::wire::VIEW_CHANGED_SETTING_ID,
                setting: cmd.clone(),
                ok: true,
                message: None,
                view,
                clamp: None,
            }));
        }
        if let Some(CommandResult::Compact {
            custom_instructions,
        }) = compact_request(&cmd, &arg)
        {
            self.compact(custom_instructions, "manual").await;
        }
        self.reply(from, SessionEventWire::QueryResult { id, value });
    }

    /// `/close [force]`: end this session in the daemon. It is saved and
    /// ended exactly like the in-process quit (`End{ClientQuit}`), leaves the
    /// daemon's session list, and every attached client is told (`Ended`);
    /// `synaps --attach --continue <id>` brings it back from its journal.
    /// Over a socket `/quit` only detaches, which leaves the session loaded.
    ///
    /// Refused while closing would destroy work in flight: a running turn or
    /// compaction, a running worker (a session's workers die with its
    /// runtime), an armed `/auto` run. `force` closes anyway: it cancels those
    /// workers first and notes each one in the conversation, for whoever
    /// continues it. A parked session has none of these and closes without
    /// being rebuilt.
    ///
    /// Owner-only, like every engine command. Replies on the `QueryResult`
    /// (`output` / `error`) before the `Ended`. `Some(reason)` = end now.
    /// The host (`from: None`) may add [`super::actor::CLOSE_UNATTACHED_ARG`]:
    /// refused while any client is attached. Every reply is the asker's.
    pub(crate) fn close_command(&mut self, from: Option<ClientId>, id: u64, arg: &str) -> Option<EndReason> {
        let host = from.is_none();
        let answer = |text: String, kind: &str| SessionEventWire::QueryResult {
            id,
            value: serde_json::json!({ "kind": kind, "text": text }),
        };
        let (mut force, mut unattached) = (false, false);
        for word in arg.split_whitespace() {
            match word {
                "force" if !force => force = true,
                w if host && w == super::actor::CLOSE_UNATTACHED_ARG && !unattached => unattached = true,
                _ => {
                    self.reply(from, answer("usage: /close [force]".into(), "error"));
                    return None;
                }
            }
        }
        if unattached && !self.attached.is_empty() {
            let n = self.attached.len();
            self.reply(from, answer(format!("not closed: attached by {n} client(s)"), "error"));
            return None;
        }
        let live = self.runtime.is_live();
        let workers: Vec<(String, String)> = if live {
            let mut running: Vec<(String, String)> = self
                .runtime
                .subagent_registry()
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .display_rows()
                .into_iter()
                .filter(|r| r.is_live())
                .map(|r| (r.handle_id, r.agent_name))
                .collect();
            running.sort();
            running
        } else {
            Vec::new()
        };
        let mut blockers = Vec::new();
        if self.streaming {
            blockers.push("a turn is running".to_string());
        }
        if self.compact.is_some() {
            blockers.push("a compaction is running".to_string());
        }
        if !workers.is_empty() {
            let names: Vec<String> = workers.iter().map(|(id, agent)| format!("{id} {agent}")).collect();
            blockers.push(format!(
                "{} worker{} running ({})",
                workers.len(),
                if workers.len() == 1 { " is" } else { "s are" },
                names.join(", ")
            ));
        }
        if self.driver.is_some() {
            blockers.push("an /auto run is armed".to_string());
        }
        if !blockers.is_empty() && !force {
            self.reply(from, answer(
                format!(
                    "not closed: {}. Closing the session would stop {}. Wait, or use /close force.",
                    blockers.join("; "),
                    if blockers.len() == 1 { "it" } else { "them" },
                ),
                "error",
            ));
            return None;
        }
        if !workers.is_empty() {
            let cancelled = self
                .runtime
                .subagent_registry()
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .cancel_running(crate::runtime::subagent::WorkerCancelScope::All);
            for (handle_id, agent) in workers.iter().filter(|(h, _)| cancelled.contains(h)) {
                self.note_in_main_conversation(super::actor::subagent_close_cancel_event(handle_id, agent));
            }
            // At once on a cancel, like every other cancel site.
            self.publish_workers();
        }
        let session = self.journal_id_now();
        // No history, no journal: there is nothing to continue (a parked
        // session always has one).
        let text = if self.conv.is_live() && self.conv.api_messages.is_empty() {
            format!("closing session {session} (it never ran a turn, so there is nothing to resume)")
        } else {
            format!("closing session {session}; resume it with: synaps --attach --continue {session}")
        };
        self.reply(from, answer(text, "output"));
        Some(EndReason::ClientQuit)
    }

    /// `(id, agent)` of every worker with no cancel requested, sorted.
    fn uncancelled_workers(&self) -> Vec<(String, String)> {
        let mut workers: Vec<(String, String)> = self
            .runtime
            .subagent_registry()
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .display_rows()
            .into_iter()
            .filter(|r| !r.cancel_requested)
            .map(|r| (r.handle_id, r.agent_name))
            .collect();
        workers.sort();
        workers
    }

    /// `/saveas <name>` | `/saveas` (clear). Force-saves even with no
    /// messages — persist the name change (commands.rs `saveas` arm).
    async fn session_name(&mut self, arg: &str) -> serde_json::Value {
        let trimmed = arg.trim();
        // The same process-wide lock as `synaps daemon rename`: a `/saveas`
        // here and a rename of another session can't both take one name.
        let Some(_guard) = name_lock().await else {
            return serde_json::json!({ "kind": "error", "text": NAME_LOCK_BUSY });
        };
        // This saves `conv.session` directly (even with no messages): a
        // queued save of it, without the new name, must not land after.
        self.persister.flush().await;
        if trimmed.is_empty() {
            self.conv.session.clear_name();
            let _ = self.conv.session.save().await;
            self.sync_name();
            self.emit_conversation();
            return serde_json::json!({
                "kind": "output", "text": "session name cleared", "name": serde_json::Value::Null,
            });
        }
        match self.conv.session.set_name(trimmed) {
            Ok(()) => {
                let _ = self.conv.session.save().await;
                self.sync_name();
                self.emit_conversation();
                serde_json::json!({
                    "kind": "output",
                    "text": format!("session named '{}'", trimmed),
                    "name": trimmed,
                })
            }
            Err(e) => serde_json::json!({ "kind": "error", "text": e.to_string() }),
        }
    }

    /// dispatch.rs LoadSkill (:330-360): pre-built tool_use/tool_result pair
    /// (+ optional user text) then a turn. Does NOT reset
    /// `consecutive_auto_turns`.
    pub(crate) async fn submit_prepared(
        &mut self,
        messages: Vec<crate::SharedMessage>,
        user_text: Option<String>,
    ) {
        if self.streaming {
            self.emit(SessionEventWire::SystemNotice(
                "cannot load a skill while streaming".into(),
            ));
            return;
        }
        self.conv.api_messages.extend(messages);
        if let Some(text) = user_text {
            self.conv
                .api_messages
                .push(Arc::new(serde_json::json!({"role": "user", "content": text})));
        }
        self.start_turn(TurnTrigger::PluginCommand, None).await;
    }

    /// commands.rs:123-158: tools-backed (non-interactive) plugin command on
    /// THE runtime's tool set. Reply `{kind:"plugin_output", status, stdout,
    /// stderr}` or `{kind:"error", text}`.
    ///
    /// An interactive (extension-backed) command comes from a socket client,
    /// which has no extension host of its own (the in-process TUI runs it on
    /// its manager). It runs on this host's extension, as in the in-process
    /// dispatch: a plugin with `session.drive` arms the driver
    /// ([`Self::driver_start`], whose refusals are notices) and the reply is
    /// `{kind:"interactive_output", events:[], driver:true}`; any other runs
    /// `command.invoke` and replies with what [`interactive_command_reply`]
    /// collected. Daemon feature
    /// [`interactive_plugin_commands`](super::wire::FEATURE_INTERACTIVE_PLUGIN_COMMANDS).
    pub(crate) async fn plugin_command(
        &mut self,
        from: Option<ClientId>,
        id: u64,
        plugin: String,
        name: String,
        arg: String,
    ) {
        let value = match find_plugin_command(self.host.command_registry(), &plugin, &name) {
            None => serde_json::json!({
                "kind": "error",
                "text": format!("unknown plugin command /{plugin}:{name}"),
            }),
            Some(cmd) => match &cmd.backend {
                crate::skills::registry::RegisteredPluginCommandBackend::Interactive {
                    plugin_extension_id,
                } => {
                    self.interactive_plugin_command(plugin_extension_id, &cmd.name, arg)
                        .await
                }
                _ => match crate::skills::commands::execute_plugin_command_with_tools(
                    &cmd,
                    &arg,
                    self.runtime.tools_shared(),
                    // The command is this chat's: an extension tool it runs is
                    // told the chat and its folder and given its memory
                    // binding, as in a turn; a shell command gets the
                    // session's environment.
                    self.runtime.command_chat(),
                )
                .await
                {
                    Ok(output) => serde_json::json!({
                        "kind": "plugin_output",
                        "status": output.status,
                        "stdout": output.stdout,
                        "stderr": output.stderr,
                    }),
                    Err(e) => serde_json::json!({ "kind": "error", "text": e.to_string() }),
                },
            },
        };
        self.reply(from, SessionEventWire::QueryResult { id, value });
    }

    /// The interactive half of [`Self::plugin_command`]: extension `ext`'s
    /// command `name`.
    async fn interactive_plugin_command(
        &mut self,
        ext: &str,
        name: &str,
        arg: String,
    ) -> serde_json::Value {
        // Not `read().await`: a reload holding the manager would stall this
        // actor (`driver_start` answers the same way).
        let looked_up = self.host.ext_manager().try_read().ok().map(|manager| {
            (
                manager.has_session_drive(ext),
                manager.user_action_handler(ext),
            )
        });
        match looked_up {
            None => serde_json::json!({
                "kind": "error",
                "text": "extensions are loading or busy — try again shortly",
            }),
            Some((true, _)) => {
                self.driver_start(ext.to_string(), name.to_string(), arg);
                serde_json::json!({ "kind": "interactive_output", "events": [], "driver": true })
            }
            Some((false, handler)) => {
                interactive_command_reply(handler, name, &arg, INTERACTIVE_COMMAND_TIMEOUT).await
            }
        }
    }

    /// commands.rs:647-693 `/resume`: save current, load `query`, restore
    /// model/reasoning/system prompt, swap conversation. Reply `Resumed{id}`
    /// then `Conversation`; error → `QueryResult{id, {kind:"error", text}}`.
    pub(crate) async fn resume(&mut self, from: Option<ClientId>, id: u64, query: String) {
        if self.streaming {
            self.reply(from, SessionEventWire::QueryResult {
                id,
                value: serde_json::json!({ "kind": "error", "text": "cannot resume while streaming" }),
            });
            return;
        }
        // Queued saves first: resuming the CURRENT session reloads it from
        // disk, which must hold its latest state.
        self.persister.flush().await;
        let session = match crate::resolve_session(&query) {
            Ok(s) => s,
            Err(e) => {
                self.reply(from, SessionEventWire::QueryResult {
                    id,
                    value: serde_json::json!({ "kind": "error", "text": e.to_string() }),
                });
                return;
            }
        };
        let old_id = self.conv.session.id.clone();
        let new_id = session.id.clone();
        // F10: the journal lock follows the conversation. Take the new lock
        // FIRST, before anything changes: a session locked by another
        // process (or another session of this daemon) is live there right
        // now, and resuming it here would fork its history. The old lock is
        // only released once the new one is held.
        let new_lock = if new_id == old_id {
            None // resuming the current session: keep its lock
        } else {
            match Self::try_lock_session(&new_id) {
                Ok(lock) => Some(lock),
                Err(e @ agent_core::session_lock::SessionLockError::Held { .. })
                | Err(e @ agent_core::session_lock::SessionLockError::CompactedInto { .. }) => {
                    self.reply(from, SessionEventWire::QueryResult {
                        id,
                        value: serde_json::json!({
                            "kind": "error",
                            "text": format!("cannot resume: {e}"),
                        }),
                    });
                    return;
                }
                Err(e) => {
                    // I/O trouble (e.g. a read-only sessions dir): proceed
                    // unlocked, as create/unpark do.
                    tracing::warn!(session = %new_id, "resume: session lock: {e}");
                    None
                }
            }
        };
        // Committed to the swap: end keep-warm now, booking any ping in
        // flight to the conversation being left (saved just below).
        self.cache_keepwarm_conversation_replaced();
        self.runtime.set_model(session.model.clone());
        // A resumed session owns its saved choice. Preserve that explicit
        // provenance across later model switches.
        let clamp_notice = self
            .runtime
            .restore_session_reasoning(&session.thinking_level)
            .map(|clamp| {
                format!(
                    "thinking → {} (clamped from {}: not supported by {})",
                    clamp.to.as_str(),
                    clamp.from.as_str(),
                    self.runtime.model()
                )
            });
        if let Some(ref sp) = session.system_prompt {
            self.runtime.set_system_prompt(sp.clone());
        }
        self.save().await;
        let via = if crate::chain::load_chain(&query).is_ok() {
            Some(format!("chain '{}'", query))
        } else if crate::find_session_by_name(&query).is_ok() {
            Some(format!("name '{}'", query))
        } else {
            None
        };
        if new_id != old_id {
            // Drops (releases) the old lock; `None` = proceeding unlocked.
            self.session_lock = new_lock;
        }
        self.conv = Live::new(crate::engine::session::ConversationState::from_resumed(session));
        // Crash recovery is the lock holder's alone (`recover_turn_draft`).
        if self.config.persist && self.session_lock.is_some() {
            crate::engine::setup::recover_turn_draft(&mut self.conv).await;
        }
        if clamp_notice.is_some() {
            // Keep the session file in sync with the clamped runtime.
            self.conv.session.thinking_level = self.runtime.thinking_level().to_string();
        }
        self.consecutive_auto_turns = 0;
        self.runtime.begin_conversation(Some(new_id.clone()));
        self.set_journal_id(new_id.clone(), super::handle::JournalMove::Resume);
        // The listing follows the conversation now held: its name, title,
        // cost and messages (as `/clear` does).
        self.sync_name();
        self.publish_presence();
        self.publish_view().await;
        self.emit_shared(from, SessionEventWire::Resumed {
            id,
            old_id,
            new_id,
            via,
            clamp_notice,
        });
        self.emit_conversation();
    }
}

/// `/plugin:name` in this host's command registry, if it is a plugin command.
fn find_plugin_command(
    registry: &crate::skills::registry::CommandRegistry,
    plugin: &str,
    name: &str,
) -> Option<Arc<crate::skills::registry::RegisteredPluginCommand>> {
    match registry.resolve(&format!("{plugin}:{name}")) {
        crate::skills::registry::Resolution::PluginCommand(c) => Some(c),
        _ => None,
    }
}

/// Longest the actor waits for an interactive plugin command
/// ([`interactive_command_reply`]). A process extension times
/// `command.invoke` out after 30 s itself; this bounds any other handler,
/// since the actor serves nothing else meanwhile.
pub(crate) const INTERACTIVE_COMMAND_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(60);

/// Run interactive plugin command `name` on `handler` (`command.invoke`,
/// arguments split on whitespace as the TUI does) and build the reply for
/// a client with no extension host:
/// `{kind:"interactive_output", events, notice?, error?}`. `events` are
/// the retained `command.output` events ([`CommandOutputEvent`] JSON, in
/// order), `notice` is the output budget's limit notice as `{message,
/// error}`, and `error` the invoke's own error. The client renders them
/// as the in-process TUI renders the same command's output. `task.*`
/// progress stays here: a task that outlives the command would get no
/// further updates over the socket. A handler that cannot be had, or a
/// command still running after `timeout`, is `{kind:"error", text}`.
///
/// [`CommandOutputEvent`]: crate::extensions::commands::CommandOutputEvent
pub(crate) async fn interactive_command_reply(
    handler: Result<Arc<dyn crate::extensions::runtime::ExtensionHandler>, String>,
    name: &str,
    arg: &str,
    timeout: std::time::Duration,
) -> serde_json::Value {
    use crate::extensions::invoke_output::{invoke_event_channel, InvokeOutputBudget};
    use crate::extensions::runtime::InvokeCommandEvent;
    let handler = match handler {
        Ok(handler) => handler,
        Err(text) => return serde_json::json!({ "kind": "error", "text": text }),
    };
    let args: Vec<String> = arg.split_whitespace().map(str::to_owned).collect();
    let request_id = uuid::Uuid::new_v4().to_string();
    // As `ExtensionManager::invoke_command_collected`, but on a handler
    // taken out of the manager: the manager's lock is not held meanwhile.
    let (sink, collector) = invoke_event_channel(InvokeOutputBudget::default());
    let invoke = async {
        tokio::join!(
            handler.invoke_command(name, args, &request_id, sink),
            collector.collect()
        )
    };
    let Ok((result, report)) = tokio::time::timeout(timeout, invoke).await else {
        return serde_json::json!({
            "kind": "error",
            "text": format!("no reply in {timeout:?}"),
        });
    };
    let notice = report
        .limit_notice()
        .map(|n| serde_json::json!({ "message": n.message, "error": n.severity_error }));
    let events: Vec<serde_json::Value> = report
        .events
        .into_iter()
        .filter_map(|event| match event {
            InvokeCommandEvent::Output(output) => serde_json::to_value(output).ok(),
            InvokeCommandEvent::Task(_) => None,
        })
        .collect();
    let mut value = serde_json::json!({ "kind": "interactive_output", "events": events });
    if let Some(notice) = notice {
        value["notice"] = notice;
    }
    if let Err(error) = result {
        value["error"] = error.into();
    }
    value
}

/// Of the workers that had no cancel requested before a `/workers cancel`,
/// those that have one now. A worker that left the registry meanwhile
/// (reaped at a turn end that raced the command) was not cancelled by it.
fn cancelled_by_command(
    before: Vec<(String, String)>,
    after: &[crate::runtime::subagent::SubagentDisplayRow],
) -> Vec<(String, String)> {
    before
        .into_iter()
        .filter(|(id, _)| after.iter().any(|r| &r.handle_id == id && r.cancel_requested))
        .collect()
}

#[cfg(test)]
mod tests {
    //! `/resume`'s reasoning restore is the runtime's `restore_session_reasoning`
    //! + the clamp line above; pin the two behaviours the TUI tests pinned.
    use crate::Runtime;

    fn row(id: &str, cancel_requested: bool) -> crate::runtime::subagent::SubagentDisplayRow {
        serde_json::from_value(serde_json::json!({
            "subagent_id": 0, "agent_name": "a", "status": "running",
            "cancel_requested": cancel_requested, "elapsed_secs": 0.0,
            "finished_elapsed": null, "handle_id": id,
        }))
        .unwrap()
    }

    /// `/workers cancel` tells the main agent only about workers the command
    /// flagged: one reaped from the registry while it ran (it completed; its
    /// wake is the truth) is not "cancelled by the user".
    #[test]
    fn the_cancel_note_names_only_workers_the_command_flagged() {
        let before: Vec<(String, String)> = ["sa_1", "sa_2", "sa_3"]
            .iter()
            .map(|id| (id.to_string(), "a".to_string()))
            .collect();
        // sa_1 flagged; sa_2 reaped meanwhile; sa_3 untouched.
        let after = [row("sa_1", true), row("sa_3", false)];
        let named: Vec<String> =
            super::cancelled_by_command(before, &after).into_iter().map(|(id, _)| id).collect();
        assert_eq!(named, ["sa_1"]);
    }

    #[tokio::test]
    async fn restore_session_reasoning_keeps_explicit_provenance() {
        let mut runtime = Runtime::new().await.unwrap();
        runtime.set_model("openai-codex/gpt-5.6-sol".to_string());
        let clamp = runtime.restore_session_reasoning("ultra");
        assert!(clamp.is_none());
        assert_eq!(
            runtime.reasoning_level(),
            agent_core::reasoning::ReasoningLevel::Ultra
        );
        assert!(runtime.is_reasoning_explicit());
        runtime.set_model("openai-codex/gpt-5.6-terra".to_string());
        assert_eq!(
            runtime.reasoning_level(),
            agent_core::reasoning::ReasoningLevel::Ultra
        );
    }

    #[tokio::test]
    async fn restore_session_reasoning_clamps_unsupported_level() {
        let mut runtime = Runtime::new().await.unwrap();
        runtime.set_model("xai-auth/grok-4.6".to_string());
        let clamp = runtime.restore_session_reasoning("xhigh");
        assert!(clamp.is_some());
        assert_eq!(
            runtime.reasoning_level(),
            agent_core::reasoning::ReasoningLevel::High
        );
        assert!(runtime.is_reasoning_explicit());
    }
}

#[cfg(test)]
mod plugin_command_tests {
    //! A socket client's interactive plugin command: what the actor finds
    //! and what it replies ([`super::interactive_command_reply`]).
    use std::sync::Arc;
    use std::time::Duration;

    use crate::extensions::commands::CommandOutputEvent;
    use crate::extensions::invoke_output::InvokeEventSink;
    use crate::extensions::runtime::{ExtensionHandler, InvokeCommandEvent};
    use crate::extensions::tasks::{TaskEvent, TaskKind};
    use serde_json::json;

    /// Sends `events`, then answers `result`; `hang` never answers.
    struct Scripted {
        events: Vec<InvokeCommandEvent>,
        result: Result<serde_json::Value, String>,
        hang: bool,
        /// `(command, args)` of the last invoke.
        seen: std::sync::Mutex<Option<(String, Vec<String>)>>,
    }

    impl Scripted {
        fn new(
            events: Vec<InvokeCommandEvent>,
            result: Result<serde_json::Value, String>,
        ) -> Arc<Self> {
            Arc::new(Scripted {
                events,
                result,
                hang: false,
                seen: Default::default(),
            })
        }
    }

    #[async_trait::async_trait]
    impl ExtensionHandler for Scripted {
        fn id(&self) -> &str {
            "scripted"
        }
        async fn handle(
            &self,
            _event: &crate::extensions::hooks::events::HookEvent,
        ) -> crate::extensions::hooks::events::HookResult {
            Default::default()
        }
        async fn shutdown(&self) {}
        async fn invoke_command(
            &self,
            command: &str,
            args: Vec<String>,
            _request_id: &str,
            sink: InvokeEventSink,
        ) -> Result<serde_json::Value, String> {
            *self.seen.lock().unwrap() = Some((command.to_string(), args));
            for event in self.events.clone() {
                let _ = sink.send(event).await;
            }
            if self.hang {
                std::future::pending::<()>().await;
            }
            self.result.clone()
        }
    }

    fn handler(h: &Arc<Scripted>) -> Result<Arc<dyn ExtensionHandler>, String> {
        Ok(Arc::clone(h) as Arc<dyn ExtensionHandler>)
    }

    fn out(event: CommandOutputEvent) -> InvokeCommandEvent {
        InvokeCommandEvent::Output(event)
    }

    async fn reply(h: &Arc<Scripted>, arg: &str) -> serde_json::Value {
        super::interactive_command_reply(handler(h), "demo", arg, Duration::from_secs(10)).await
    }

    /// The output events, in order and as the wire spells them; task
    /// progress is left out; no notice or error when there is none.
    #[tokio::test]
    async fn the_reply_carries_the_output_events_in_order() {
        let h = Scripted::new(
            vec![
                out(CommandOutputEvent::Text {
                    content: "hello".into(),
                }),
                InvokeCommandEvent::Task(TaskEvent::Start {
                    id: "t".into(),
                    label: "Task".into(),
                    kind: TaskKind::Generic,
                }),
                out(CommandOutputEvent::System {
                    content: "note".into(),
                }),
                out(CommandOutputEvent::Error {
                    content: "bad".into(),
                }),
                out(CommandOutputEvent::Table {
                    headers: vec!["a".into()],
                    rows: vec![vec!["1".into()]],
                }),
                out(CommandOutputEvent::Done),
                InvokeCommandEvent::Task(TaskEvent::Done {
                    id: "t".into(),
                    error: None,
                }),
            ],
            Ok(json!({"ok": true})),
        );
        let v = reply(&h, "  one   two ").await;
        assert_eq!(
            v,
            json!({
                "kind": "interactive_output",
                "events": [
                    {"kind": "text", "content": "hello"},
                    {"kind": "system", "content": "note"},
                    {"kind": "error", "content": "bad"},
                    {"kind": "table", "headers": ["a"], "rows": [["1"]]},
                    {"kind": "done"},
                ],
            })
        );
        let seen = h.seen.lock().unwrap().clone();
        assert_eq!(
            seen,
            Some((
                "demo".to_string(),
                vec!["one".to_string(), "two".to_string()]
            ))
        );
    }

    /// The invoke's own error comes with whatever output it sent first.
    #[tokio::test]
    async fn an_invoke_error_keeps_the_output_before_it() {
        let h = Scripted::new(
            vec![out(CommandOutputEvent::Text {
                content: "partial".into(),
            })],
            Err("extension crashed".into()),
        );
        let v = reply(&h, "").await;
        assert_eq!(v["kind"], "interactive_output");
        assert_eq!(v["events"], json!([{"kind": "text", "content": "partial"}]));
        assert_eq!(v["error"], "extension crashed");
        assert!(v.get("notice").is_none(), "{v}");
    }

    /// No handler (the extension is not loaded): an error reply, no invoke.
    #[tokio::test]
    async fn an_unknown_extension_is_an_error() {
        let v = super::interactive_command_reply(
            Err("unknown extension 'gone'".into()),
            "demo",
            "",
            Duration::from_secs(10),
        )
        .await;
        assert_eq!(
            v,
            json!({"kind": "error", "text": "unknown extension 'gone'"})
        );
    }

    /// A handler that never answers cannot hold the actor past the timeout.
    #[tokio::test]
    async fn a_command_that_never_answers_times_out() {
        let h = Arc::new(Scripted {
            events: vec![out(CommandOutputEvent::Text {
                content: "started".into(),
            })],
            result: Ok(json!({})),
            hang: true,
            seen: Default::default(),
        });
        let v = tokio::time::timeout(
            Duration::from_secs(10),
            super::interactive_command_reply(handler(&h), "demo", "", Duration::from_millis(50)),
        )
        .await
        .expect("bounded by its own timeout");
        assert_eq!(v, json!({"kind": "error", "text": "no reply in 50ms"}));
    }

    /// Output past the retained budget is cut, and the reply says so.
    #[tokio::test]
    async fn output_over_the_budget_comes_with_a_notice() {
        let chunk = "x".repeat(4096);
        let events = (0..100)
            .map(|_| {
                out(CommandOutputEvent::Text {
                    content: chunk.clone(),
                })
            })
            .chain([out(CommandOutputEvent::Done)])
            .collect();
        let h = Scripted::new(events, Ok(json!({})));
        let v = reply(&h, "").await;
        assert_eq!(v["kind"], "interactive_output");
        let kept = v["events"].as_array().unwrap().len();
        assert!(kept < 101, "kept {kept}");
        assert!(
            v["notice"]["message"]
                .as_str()
                .is_some_and(|m| !m.is_empty()),
            "{v}"
        );
        assert_eq!(v["notice"]["error"], false);
        assert!(v.get("error").is_none(), "{v}");
    }

    /// Only a plugin command is found: an unknown name, an unknown plugin
    /// and a builtin are not.
    #[test]
    fn only_a_plugin_command_is_found() {
        let manifest: crate::skills::manifest::PluginManifest = serde_json::from_value(json!({
            "name": "alpha",
            "commands": [
                {"name": "talk", "interactive": true},
                {"name": "run", "command": "echo"}
            ]
        }))
        .unwrap();
        let plugin = crate::skills::Plugin {
            name: "alpha".into(),
            root: std::env::temp_dir(),
            marketplace: None,
            version: None,
            description: None,
            extension: None,
            manifest: Some(manifest),
        };
        let registry = crate::skills::registry::CommandRegistry::new_with_plugins(
            crate::skills::BUILTIN_COMMANDS,
            Vec::new(),
            vec![plugin],
        );
        let found = super::find_plugin_command(&registry, "alpha", "talk").expect("talk");
        assert!(matches!(
            &found.backend,
            crate::skills::registry::RegisteredPluginCommandBackend::Interactive { plugin_extension_id }
                if plugin_extension_id == "alpha"
        ));
        assert!(super::find_plugin_command(&registry, "alpha", "run").is_some());
        assert!(super::find_plugin_command(&registry, "alpha", "nope").is_none());
        assert!(super::find_plugin_command(&registry, "beta", "talk").is_none());
        assert!(super::find_plugin_command(&registry, "alpha", "help").is_none());
    }
}

#[cfg(test)]
mod auth_command_tests {
    use super::auth_command_reply;

    #[tokio::test]
    async fn auth_command_usage_and_token_free_error() {
        let rt = crate::Runtime::new_headless(); // api_key "test-token"
        let v = auth_command_reply("bogus", &rt).await;
        assert_eq!(v["kind"], "error");
        assert!(v["text"].as_str().unwrap().contains("usage: /auth reload"));
        let v = auth_command_reply("  reload ", &rt).await;
        let t = v["text"].as_str().unwrap();
        assert_eq!(v["kind"], "error");
        assert!(t.contains("nothing to reload"), "{t}");
        assert!(!t.contains("test-token"), "{t}");
    }

    #[test]
    fn auth_is_a_builtin_command() {
        assert!(crate::skills::BUILTIN_COMMANDS.contains(&"auth"));
    }
}

// ── `synaps daemon rename` (host-only engine command `rename`) ──────────────

/// Held from the uniqueness check through the save and the published name,
/// by `synaps daemon rename` AND `/saveas`, so two sessions of this process
/// can never take the same name at once (the actors are separate tasks).
/// Only this process: a journal lock is per session, so another process
/// (an in-process TUI's `/saveas`, the session picker) can still race.
static NAME_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Longest a session waits for [`NAME_LOCK`] (another session's rename is
/// saving). The wait blocks this actor's loop, so it is bounded: on expiry
/// the rename answers `busy` instead.
pub const NAME_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

async fn name_lock() -> Option<tokio::sync::MutexGuard<'static, ()>> {
    tokio::time::timeout(NAME_LOCK_WAIT, NAME_LOCK.lock()).await.ok()
}

const NAME_LOCK_BUSY: &str = "another session is saving a rename; retry in a moment";

/// Test seam: hold the process-wide name lock (as a slow rename would).
#[doc(hidden)]
pub async fn hold_name_lock_for_tests() -> tokio::sync::MutexGuard<'static, ()> {
    NAME_LOCK.lock().await
}

/// The `rename` command's argument: JSON, written only by the daemon
/// (`daemon/rename.rs`). Plain text (an in-process `/rename foo`) is refused.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct RenameArgs {
    pub name: Option<String>,
    /// Compare-and-set: `Some(None)` = only if unnamed, `Some(Some(x))` =
    /// only if named `x`, `None` = no precondition.
    #[serde(
        default,
        deserialize_with = "crate::session::wire::present_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub expect: Option<Option<String>>,
}

fn rename_error(code: &str, text: impl Into<String>) -> serde_json::Value {
    serde_json::json!({ "kind": "error", "code": code, "text": text.into() })
}

fn rename_ok(name: &Option<String>, in_memory_only: bool) -> serde_json::Value {
    let text = match (name, in_memory_only) {
        (Some(n), false) => format!("session named '{n}'"),
        (None, false) => "session name cleared".to_string(),
        (Some(n), true) => format!("session named '{n}' (in memory only: this session is not saved)"),
        (None, true) => "session name cleared (in memory only: this session is not saved)".to_string(),
    };
    serde_json::json!({ "kind": "output", "text": text, "name": name, "in_memory_only": in_memory_only })
}

fn name_error_reply(e: agent_core::session::NameError) -> serde_json::Value {
    let mut v = rename_error(e.code(), e.to_string());
    if let agent_core::session::NameError::Taken { by, .. } = &e {
        v["taken_by"] = serde_json::json!(by);
    }
    if matches!(e, agent_core::session::NameError::Io(_)) {
        v["code"] = serde_json::json!("failed");
    }
    v
}

impl SessionActor {
    /// `synaps daemon rename`: `/saveas`'s rules (valid, unique across the
    /// sessions dir, no chain clash) under [`NAME_LOCK`], with the
    /// compare-and-set `expect`. A live session saves durably and keeps its
    /// file mtimes (a rename is not activity: `--continue` and `/sessions`
    /// go by mtime); a failed save rolls the name back. A parked session is
    /// renamed on disk under its journal lock and is not woken.
    pub(crate) async fn host_rename(&mut self, arg: &str) -> serde_json::Value {
        let Ok(args) = serde_json::from_str::<RenameArgs>(arg) else {
            return rename_error(
                "failed",
                "rename is the daemon's control command (`synaps daemon rename`); use /saveas",
            );
        };
        let want = args.name.as_deref().map(str::trim).filter(|n| !n.is_empty()).map(str::to_string);
        if let Some(n) = &want {
            if let Err(e) = agent_core::session::validate_name(n) {
                return rename_error("invalid", e);
            }
        }
        let Some(_guard) = name_lock().await else {
            return rename_error("busy", NAME_LOCK_BUSY);
        };
        let current: Option<String> =
            if self.is_parked() { (**self.name.load()).clone() } else { self.conv.session.name.clone() };
        if let Some(expected) = &args.expect {
            if *expected != current {
                let text = match (&current, expected) {
                    (Some(c), None) => format!("session is named '{c}'; rename never replaces a name without --force"),
                    (Some(c), Some(e)) => format!("session is named '{c}', not '{e}'; not renamed"),
                    (None, _) => "session has no name any more; not renamed".to_string(),
                };
                let mut v = rename_error("named", text);
                v["current_name"] = serde_json::json!(current);
                return v;
            }
        }
        if self.is_parked() {
            // Checked again against the file, under its journal lock.
            self.rename_parked(want, args.expect).await
        } else if want == current {
            rename_ok(&want, !self.config.persist)
        } else {
            self.rename_live(want).await
        }
    }

    async fn rename_live(&mut self, want: Option<String>) -> serde_json::Value {
        if let Some(n) = &want {
            // One sessions-dir scan; the name is then assigned directly.
            if let Err(e) = self.conv.session.check_name(n) {
                return name_error_reply(e);
            }
        }
        if !self.config.persist {
            self.conv.session.name = want.clone();
            self.sync_name();
            self.emit_conversation();
            return rename_ok(&want, true);
        }
        if self.session_lock.is_none() {
            return rename_error(
                "locked",
                "this daemon does not hold the session's journal lock (it may be open in another process); not renamed",
            );
        }
        // A queued save of the old name must not land after ours.
        self.persister.flush().await;
        let dir = agent_core::session_lock::sessions_dir();
        let id = self.conv.session.id.clone();
        let mtimes = agent_core::session_catalog::SessionMtimes::capture(&dir, &id);
        let old = std::mem::replace(&mut self.conv.session.name, want.clone());
        if let Err(e) = self.conv.session.save_durable().await {
            self.conv.session.name = old;
            return rename_error("failed", format!("rename not saved (rolled back): {e}"));
        }
        mtimes.restore(&dir, &id);
        self.sync_name();
        self.emit_conversation();
        rename_ok(&want, false)
    }

    /// A parked session has released its journal lock, so another process
    /// may have renamed its file: `expect` is checked against the FILE, under
    /// the journal lock, and a mismatch republishes the name found there.
    async fn rename_parked(&mut self, want: Option<String>, expect: Option<Option<String>>) -> serde_json::Value {
        use agent_core::session_catalog::RenameError;
        let dir = agent_core::session_lock::sessions_dir();
        let id = self.journal_id_now();
        let name = want.clone();
        let res = tokio::task::spawn_blocking(move || {
            let expect = expect.as_ref().map(|e| e.as_deref());
            agent_core::session_catalog::rename_past_session_if(&dir, &id, name.as_deref(), expect)
        })
        .await;
        match res {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                let code = match &e {
                    RenameError::InvalidName(_) => "invalid",
                    RenameError::NameTaken { .. } => "taken",
                    RenameError::ChainConflict => "chain_conflict",
                    RenameError::Live { .. } => "locked",
                    RenameError::NameMismatch { .. } => "named",
                    _ => "failed",
                };
                let mut v = rename_error(code, e.to_string());
                if let RenameError::NameTaken { other_id } = &e {
                    v["taken_by"] = serde_json::json!(other_id);
                }
                if let RenameError::NameMismatch { current } = e {
                    v["current_name"] = serde_json::json!(current);
                    self.mirror_name(current);
                }
                return v;
            }
            Err(e) => return rename_error("failed", format!("rename failed: {e}")),
        }
        self.mirror_name(want.clone());
        rename_ok(&want, false)
    }
}
