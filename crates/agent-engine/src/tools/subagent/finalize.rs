//! finalize.rs — single terminal finalizer for reactive subagent threads.
//!
//! Called exactly once at subagent-thread exit, outside `catch_unwind`.
//! Reads terminal status from shared state, stamps `finished_at`, and
//! publishes a completion event to the parent runtime's EventQueue so an
//! idle parent can wake and call `subagent_collect`.

use crate::events::types::{EventContent, EventSource, Severity};
use crate::events::{Event, EventQueue};
use crate::runtime::subagent::{SubagentState, SubagentStatus, WorkerUsage};
use std::sync::{Arc, RwLock};

/// Kill-switch for rollback: set SYNAPS_DISABLE_SUBAGENT_WAKE=1|true|yes to suppress
/// completion-event publication (state/reaper changes remain active).
fn wake_disabled_value(v: &str) -> bool {
    matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes")
}

fn wake_disabled() -> bool {
    std::env::var("SYNAPS_DISABLE_SUBAGENT_WAKE").is_ok_and(|v| wake_disabled_value(&v))
}

/// The live panel's completion line (`SubagentDone::result_preview`). Every
/// frontend reads a "[TIMED OUT" lead as timed out and "ERROR" as failed, so
/// a timed-out worker leads with its timeout report, not "ERROR: worker
/// timed out".
pub(crate) fn done_preview(s: &SubagentState) -> String {
    match s.status.failure_reason() {
        Some(reason) if s.status != SubagentStatus::TimedOut => format!("ERROR: {reason}"),
        _ => s.partial_text.chars().take(120).collect(),
    }
}

/// Build the completion event. Pure — unit-testable without threads.
/// `resumed_from`: set by resume.rs only (the prior handle_id this run continues from).
/// `usage`: what this run used, when the worker's totals are at hand; adds
/// `data.usage` and one sentence to `text`. `None` leaves both as before.
#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub fn build_completion_event(
    handle_id: &str,
    subagent_id: u64,
    agent_name: &str,
    status: &SubagentStatus,
    result_preview: &str, // caller pre-truncates to ≤300 chars
    duration_secs: f64,
    resumed_from: Option<&str>,
    usage: Option<&WorkerUsage>,
) -> Event {
    use chrono::Utc;
    use serde_json::json;
    use uuid::Uuid;

    let status_str = status.as_str();
    let reason_suffix = match status.failure_reason() {
        Some(r) => {
            let truncated: String = r.chars().take(300).collect();
            format!(" Reason: {}", truncated)
        }
        None => String::new(),
    };
    let usage_sentence = usage
        .and_then(WorkerUsage::sentence)
        .map(|s| format!(" {s}"))
        .unwrap_or_default();
    let text = format!(
        "Subagent '{agent_name}' ({handle_id}) finished with status '{status_str}' \
         after {duration_secs:.1}s.{reason_suffix}{usage_sentence} \
         Call subagent_collect with handle_id \"{handle_id}\" to retrieve the full result. \
         Preview: {result_preview}"
    );

    let mut data_map = json!({
        "handle_id":     handle_id,
        "subagent_id":   subagent_id,
        "agent_name":    agent_name,
        "status":        status_str,
        "duration_secs": (duration_secs * 10.0).round() / 10.0,
    });
    if let Some(reason) = status.failure_reason() {
        data_map["error"] = json!(reason);
    }
    if let Some(rf) = resumed_from {
        data_map["resumed_from"] = json!(rf);
    }
    if let Some(usage) = usage {
        data_map["usage"] = json!(usage);
    }

    Event {
        id: Uuid::new_v4().to_string(),
        timestamp: Utc::now(),
        source: EventSource {
            source_type: "subagent".to_string(),
            name: agent_name.to_string(),
            callback: None,
        },
        channel: None,
        sender: None,
        content: EventContent {
            text,
            content_type: "subagent_completion".to_string(),
            severity: Some(Severity::High),
            data: Some(data_map),
            disclosure: None,
        },
        expects_response: false,
        reply_to: None,
    }
}

/// The wake a new daemon image posts for a worker carried over a reload
/// (`SessionCommand::AdoptWorkers`): stopped mid-run by the reload, or
/// finished with its completion wake still queued when the exec discarded
/// the queue. Same shape as [`build_completion_event`], so it routes, wakes
/// and renders like one.
pub fn build_reload_carry_event(w: &crate::runtime::subagent::CarriedWorker) -> Event {
    use serde_json::json;
    let agent = if w.agent.is_empty() { "subagent" } else { w.agent.as_str() };
    let id = w.id.as_str();
    let mut ev = if w.stopped_by_reload {
        let resume = if w.archive_path.is_some() {
            format!(
                "Its conversation is archived: subagent_resume with handle_id \"{id}\" continues it \
                 where it stopped (its last tool call reads as canceled — it may have partially run); \
                 subagent_collect reads its partial result."
            )
        } else {
            format!(
                "It did not stop in time to archive this run, so subagent_resume with handle_id \"{id}\" \
                 continues from its previous archive or restarts it from its task."
            )
        };
        let text = format!(
            "Subagent '{agent}' ({id}) was stopped after {}s by a daemon reload, not by the user, \
             and is no longer running. {resume} Preview: {}",
            w.elapsed_secs, w.preview
        );
        let mut ev = build_completion_event(
            id,
            w.subagent_id,
            agent,
            &SubagentStatus::Cancelled,
            &w.preview,
            w.elapsed_secs as f64,
            None,
            None,
        );
        ev.content.text = text;
        if let Some(data) = ev.content.data.as_mut() {
            data["stopped_by"] = json!("daemon_reload");
        }
        ev
    } else {
        let status = match w.status.as_str() {
            "completed" => SubagentStatus::Completed,
            "timed_out" => SubagentStatus::TimedOut,
            "cancelled" => SubagentStatus::Cancelled,
            other => SubagentStatus::Failed(other.to_string()),
        };
        build_completion_event(
            id,
            w.subagent_id,
            agent,
            &status,
            &w.preview,
            w.elapsed_secs as f64,
            None,
            None,
        )
    };
    if let (Some(data), Some(path)) = (ev.content.data.as_mut(), &w.archive_path) {
        data["archive_path"] = json!(path);
    }
    ev.content.severity = Some(Severity::High);
    ev
}

/// Terminal finalizer. Called EXACTLY ONCE at subagent-thread exit,
/// OUTSIDE catch_unwind. Reads terminal status from shared state,
/// stamps finished_at, publishes the completion event with a
/// never-drop guarantee (push → push_priority fallback).
///
/// `resumed_from`: `Some(prior_handle_id)` when called from resume.rs, `None` from start.rs.
#[doc(hidden)]
pub fn finalize_subagent(
    state: &Arc<RwLock<SubagentState>>,
    parent_queue: Option<&Arc<EventQueue>>,
    handle_id: &str,
    subagent_id: u64,
    agent_name: &str,
    started_at: std::time::Instant,
    resumed_from: Option<&str>,
) {
    let dir = state
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .archive_dir
        .clone();
    finalize_subagent_impl(
        state,
        parent_queue,
        handle_id,
        subagent_id,
        agent_name,
        started_at,
        resumed_from,
        dir.as_deref(),
    )
}

/// [`finalize_subagent`] with an explicit resume-archive directory (tests).
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn finalize_subagent_in(
    state: &Arc<RwLock<SubagentState>>,
    parent_queue: Option<&Arc<EventQueue>>,
    handle_id: &str,
    subagent_id: u64,
    agent_name: &str,
    started_at: std::time::Instant,
    resumed_from: Option<&str>,
    archive_dir: &std::path::Path,
) {
    finalize_subagent_impl(
        state,
        parent_queue,
        handle_id,
        subagent_id,
        agent_name,
        started_at,
        resumed_from,
        Some(archive_dir),
    );
}

/// Marks [`SubagentState::completion_settled`] when the finalizer returns.
struct SettleOnDrop<'a>(&'a Arc<RwLock<SubagentState>>);

impl Drop for SettleOnDrop<'_> {
    fn drop(&mut self) {
        self.0.write().unwrap_or_else(|p| p.into_inner()).completion_settled = true;
    }
}

#[allow(clippy::too_many_arguments)]
fn finalize_subagent_impl(
    state: &Arc<RwLock<SubagentState>>,
    parent_queue: Option<&Arc<EventQueue>>,
    handle_id: &str,
    subagent_id: u64,
    agent_name: &str,
    started_at: std::time::Instant,
    resumed_from: Option<&str>,
    archive_dir: Option<&std::path::Path>,
) {
    let (status, preview, cancelled, usage) = {
        // R6: poison-safe — if the thread panicked while holding the write lock,
        // recover the inner value rather than re-panicking outside catch_unwind.
        let mut s = state.write().unwrap_or_else(|p| p.into_inner());

        if s.finalization_started {
            return;
        }
        s.finalization_started = true;
        if s.cancel_requested {
            // Honest label: user abort ≠ error, ≠ completion.
            s.status = SubagentStatus::Cancelled;
        } else if matches!(s.status, SubagentStatus::Running) {
            // Defensive: a thread exiting while still "Running" is itself a bug
            // (e.g. tokio-runtime build failure path exits early) — coerce to Failed
            // so the parent is never told a lie.
            s.status = SubagentStatus::Failed("thread exited without terminal status".into());
        }
        // The worker's latest word (its result), not the first words of the run.
        let latest = s.last_response_text().trim();
        let source = if latest.is_empty() {
            s.partial_text.trim()
        } else {
            latest
        };
        let preview: String = source.chars().take(300).collect();
        (s.status.clone(), preview, s.cancel_requested, s.usage.clone())
    };
    // However this returns from here on: settled, so a reload's checkpoint
    // knows the wake (if any) is in the queue it is about to carry.
    let _settled = SettleOnDrop(state);

    // Archive the full conversation (every terminal status, cancel included) so
    // subagent_resume and subagent_collect still work after the handle is reaped.
    if let Some(dir) = archive_dir {
        super::archive::archive_finished_worker(state, handle_id, dir);
    } else {
        let mut s = state.write().unwrap_or_else(|p| p.into_inner());
        if s.history.is_some() || s.archive_meta.is_some() {
            s.archive_error =
                Some("missing launch archive directory; history retained in memory".into());
        }
    }
    {
        let mut s = state.write().unwrap_or_else(|p| p.into_inner());
        s.stamp_finished();
        s.finalization_ready = true;
    }

    if cancelled {
        // A reload's stop is re-announced by the next image (AdoptWorkers);
        // this image's queue dies with the exec.
        if state.read().unwrap_or_else(|p| p.into_inner()).stopped_by_reload {
            tracing::info!("subagent {handle_id}: stopped by daemon reload — archived; the next image wakes the parent");
        } else {
            tracing::info!("subagent {handle_id}: cancelled by user — suppressing completion wake");
        }
        return;
    }

    if wake_disabled() {
        return;
    }

    let Some(queue) = parent_queue else {
        tracing::warn!("subagent {handle_id}: no parent event_queue — completion wake unavailable");
        return;
    };

    let ev = build_completion_event(
        handle_id,
        subagent_id,
        agent_name,
        &status,
        &preview,
        started_at.elapsed().as_secs_f64(),
        resumed_from,
        Some(&usage),
    );

    if let Err(e) = queue.push(ev.clone()) {
        tracing::warn!("subagent {handle_id}: event queue full ({e}) — forcing priority push");
        queue.push_priority(ev); // control-plane: never dropped
    }
}

/// Fix for workers that outlive their cancellation in the orchestration
/// registry: a user-cancelled worker suppresses its completion wake (above),
/// so nothing would ever prompt the model to collect it, and it stayed
/// "unreconciled" forever — deferring context rollover until the hard limit.
///
/// Once the finalizer has run for a cancelled worker, retire it in the
/// orchestration registry. Called from the worker thread right after
/// [`finalize_subagent`], and again by the launcher after `mark_running`
/// (the thread can finish before the launcher marks it running). Returns
/// whether the worker is now retired; a no-op for anything not cancelled.
#[doc(hidden)]
pub fn retire_if_cancelled(
    state: &Arc<RwLock<SubagentState>>,
    orchestration: &crate::orchestration::OrchestrationRuntime,
    handle_id: &str,
) -> bool {
    let cancelled_and_final = {
        let s = state.read().unwrap_or_else(|p| p.into_inner());
        s.cancel_requested && s.finalization_ready
    };
    cancelled_and_final && orchestration.retire_cancelled(handle_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::EventQueue;

    fn carried(stopped: bool, wake_lost: bool, archive: Option<&str>) -> crate::runtime::subagent::CarriedWorker {
        crate::runtime::subagent::CarriedWorker {
            id: "sa_288".into(),
            subagent_id: 288,
            agent: "integrator".into(),
            status: if stopped { "cancelled" } else { "completed" }.into(),
            archive_path: archive.map(std::path::PathBuf::from),
            stopped_by_reload: stopped,
            wake_lost,
            wake: stopped || wake_lost,
            elapsed_secs: 1234,
            preview: "polling the build".into(),
        }
    }

    /// The reload wake says who stopped the worker (not the user), that it
    /// is resumable, and routes exactly like a completion.
    #[test]
    fn reload_carry_event_for_a_stopped_worker_points_at_resume() {
        let ev = build_reload_carry_event(&carried(true, false, Some("/h/sa_288.json")));
        assert_eq!(ev.content.content_type, "subagent_completion");
        assert_eq!(ev.source.source_type, "subagent");
        assert_eq!(ev.content.severity, Some(Severity::High));
        let text = &ev.content.text;
        assert!(text.contains("(sa_288)") && text.contains("daemon reload"), "{text}");
        assert!(text.contains("not by the user"), "{text}");
        assert!(text.contains("subagent_resume with handle_id \"sa_288\""), "{text}");
        assert!(text.contains("polling the build"), "{text}");
        let data = ev.content.data.unwrap();
        assert_eq!(data["handle_id"], "sa_288");
        assert_eq!(data["status"], "cancelled");
        assert_eq!(data["stopped_by"], "daemon_reload");
        assert_eq!(data["archive_path"], "/h/sa_288.json");

        let text = build_reload_carry_event(&carried(true, false, None)).content.text;
        assert!(text.contains("did not stop in time"), "{text}");
    }

    /// A finished worker whose wake the exec discarded gets the ordinary
    /// completion wake again.
    #[test]
    fn reload_carry_event_for_a_lost_wake_is_the_normal_completion() {
        let ev = build_reload_carry_event(&carried(false, true, Some("/h/sa_288.json")));
        let text = &ev.content.text;
        assert!(text.contains("finished with status 'completed'"), "{text}");
        assert!(!text.contains("daemon reload"), "{text}");
        let data = ev.content.data.unwrap();
        assert_eq!(data["status"], "completed");
        assert!(data.get("stopped_by").is_none());
    }
    use crate::runtime::subagent::{SubagentState, SubagentStatus};
    use std::sync::{Arc, RwLock};

    fn make_state(status: SubagentStatus, text: &str) -> Arc<RwLock<SubagentState>> {
        let s = Arc::new(RwLock::new(SubagentState::new()));
        {
            let mut inner = s.write().unwrap();
            inner.status = status;
            inner.partial_text = text.to_string();
        }
        s
    }

    #[test]
    fn completion_is_published_only_with_recovery_outcome_and_only_once() {
        let dir = tempfile::tempdir().unwrap();
        let state = make_state(SubagentStatus::Completed, "done");
        {
            let mut s = state.write().unwrap();
            s.archive_meta = Some(crate::runtime::subagent::SubagentArchiveMeta {
                agent_name: "worker".into(),
                model: "model".into(),
                system_prompt: "system".into(),
                timeout_secs: 1,
                cwd: None,
                thinking: None,
            });
            s.history = Some(vec![Arc::new(
                serde_json::json!({"role":"user", "content":"task"}),
            )]);
            assert_eq!(s.public_status(), SubagentStatus::Running);
        }
        let queue = Arc::new(EventQueue::new(100));
        let started = std::time::Instant::now();
        finalize_subagent_in(
            &state,
            Some(&queue),
            "sa_order",
            1,
            "worker",
            started,
            None,
            dir.path(),
        );
        {
            let s = state.read().unwrap();
            assert!(s.finalization_ready);
            assert!(s.finished_at.is_some());
            assert!(super::super::archive::read_archive(s.archive_path.as_ref().unwrap()).is_ok());
            assert_eq!(s.public_status(), SubagentStatus::Completed);
        }
        let count = queue.len();
        assert_eq!(count, 1);
        state.write().unwrap().cancel_requested = true;
        finalize_subagent_in(
            &state,
            Some(&queue),
            "sa_order",
            1,
            "worker",
            started,
            None,
            dir.path(),
        );
        assert_eq!(queue.len(), count);
        assert_eq!(state.read().unwrap().status, SubagentStatus::Completed);
    }

    fn orchestration_with_running(id: &str) -> crate::orchestration::OrchestrationRuntime {
        let model = agent_core::prompt::QualifiedModelId::parse("openrouter/z-ai/glm-5.2").unwrap();
        let orchestration =
            crate::orchestration::OrchestrationRuntime::baseline(model, 3, 8).unwrap();
        orchestration.resolve_and_authorize(id, None).unwrap();
        orchestration.mark_starting(id).unwrap();
        orchestration.mark_running(id).unwrap();
        orchestration
    }

    /// A user-cancelled worker publishes no completion wake, so the model is
    /// never told to collect it. It must not stay "unreconciled" forever:
    /// that deferred context rollover until the hard limit refused every
    /// further request (incident 2026-10-13).
    #[test]
    fn cancelled_worker_is_retired_from_orchestration() {
        let dir = tempfile::tempdir().unwrap();
        let orchestration = orchestration_with_running("sa_cancel");
        let state = make_state(SubagentStatus::Running, "partial");
        state.write().unwrap().cancel_requested = true;

        // Before the finalizer runs there is nothing to retire yet.
        assert!(!retire_if_cancelled(&state, &orchestration, "sa_cancel"));
        assert!(orchestration.is_unreconciled("sa_cancel"));

        let queue = Arc::new(EventQueue::new(100));
        finalize_subagent_in(
            &state,
            Some(&queue),
            "sa_cancel",
            1,
            "worker",
            std::time::Instant::now(),
            None,
            dir.path(),
        );
        assert!(queue.is_empty(), "cancel still suppresses the wake");
        assert!(retire_if_cancelled(&state, &orchestration, "sa_cancel"));
        assert!(!orchestration.is_unreconciled("sa_cancel"));
        assert!(
            orchestration.unreconciled_runtime_handles().is_empty(),
            "nothing left to pin rollover"
        );
        // Idempotent: the launcher's post-mark_running re-check is harmless,
        // and a later model collect still succeeds.
        assert!(retire_if_cancelled(&state, &orchestration, "sa_cancel"));
        orchestration
            .terminal_and_collect(
                "sa_cancel",
                agent_core::orchestration::WorkerTerminal::Failed,
            )
            .unwrap();
        orchestration.reconcile("sa_cancel").unwrap();
    }

    /// Completed (not cancelled) workers keep the collect-and-attest contract.
    #[test]
    fn completed_worker_is_never_auto_reconciled() {
        let dir = tempfile::tempdir().unwrap();
        let orchestration = orchestration_with_running("sa_done");
        let state = make_state(SubagentStatus::Completed, "result");
        finalize_subagent_in(
            &state,
            None,
            "sa_done",
            1,
            "worker",
            std::time::Instant::now(),
            None,
            dir.path(),
        );
        assert!(!retire_if_cancelled(&state, &orchestration, "sa_done"));
        assert!(orchestration.is_unreconciled("sa_done"));
    }

    #[test]
    fn cancelled_finalizer_is_ready_without_duplicate_publication() {
        let dir = tempfile::tempdir().unwrap();
        let state = make_state(SubagentStatus::Running, "cancelled");
        state.write().unwrap().cancel_requested = true;
        let queue = Arc::new(EventQueue::new(100));
        for _ in 0..2 {
            finalize_subagent_in(
                &state,
                Some(&queue),
                "sa_cancel",
                1,
                "worker",
                std::time::Instant::now(),
                None,
                dir.path(),
            );
        }
        assert!(queue.is_empty());
        let s = state.read().unwrap();
        assert!(s.finalization_ready);
        assert!(s.finished_at.is_some());
        assert_eq!(s.public_status(), SubagentStatus::Cancelled);
    }

    // U6: completion event schema
    #[test]
    fn completion_event_schema() {
        let ev = build_completion_event(
            "sa_7",
            7,
            "researcher",
            &SubagentStatus::Completed,
            "analysis done",
            3.5,
            None,
            None,
        );

        assert_eq!(ev.source.source_type, "subagent");
        assert_eq!(ev.source.name, "researcher");
        assert_eq!(ev.content.content_type, "subagent_completion");
        assert_eq!(ev.content.severity, Some(Severity::High));
        assert!(!ev.expects_response);

        let text = &ev.content.text;
        assert!(text.contains("sa_7"), "text must contain handle_id");
        assert!(text.contains("completed"), "text must contain status");
        assert!(
            text.contains("subagent_collect"),
            "text must be self-instructing"
        );

        let data = ev.content.data.as_ref().unwrap();
        assert_eq!(data["handle_id"], "sa_7");
        assert_eq!(data["status"], "completed");
        assert!(data["duration_secs"].is_number());
    }

    // U7: finalizer coerces Running → Failed
    #[test]
    fn finalizer_coerces_running_to_failed() {
        let state = make_state(SubagentStatus::Running, "");
        let queue = Arc::new(EventQueue::new(100));

        finalize_subagent(
            &state,
            Some(&queue),
            "sa_1",
            1,
            "inline",
            std::time::Instant::now(),
            None,
        );

        // State must now be Failed
        let s = state.read().unwrap();
        assert!(
            matches!(s.status, SubagentStatus::Failed(_)),
            "Running must be coerced to Failed"
        );
        drop(s);

        // Event must be published with status=failed
        let ev = queue.pop().unwrap();
        assert!(ev.content.text.contains("failed"));
    }

    // U8: completion survives full queue via push_priority
    #[test]
    fn completion_survives_full_queue() {
        use crate::events::types::Severity as Sev;
        let queue = Arc::new(EventQueue::new(2));
        // Pre-fill with 2 Medium events
        queue
            .push(Event::simple("x", "m1", Some(Sev::Medium)))
            .unwrap();
        queue
            .push(Event::simple("x", "m2", Some(Sev::Medium)))
            .unwrap();
        assert!(queue
            .push(Event::simple("x", "m3", Some(Sev::Medium)))
            .is_err());

        let state = make_state(SubagentStatus::Completed, "done");
        finalize_subagent(
            &state,
            Some(&queue),
            "sa_8",
            8,
            "worker",
            std::time::Instant::now(),
            None,
        );

        // The completion event must be in the queue (priority-pushed to front)
        assert_eq!(queue.len(), 2, "capacity still 2 after eviction");
        let front = queue.pop().unwrap();
        assert_eq!(
            front.content.content_type, "subagent_completion",
            "completion event must be at front after priority push"
        );
    }

    // kill_switch_value_parsing: exhaustive unit test for wake_disabled_value()
    // on: 1, true, TRUE, yes, Yes, " 1 "; off: "", 0, false, no, 2, on
    #[test]
    fn kill_switch_value_parsing() {
        // ON values
        assert!(wake_disabled_value("1"), "\"1\" must be recognized");
        assert!(wake_disabled_value("true"), "\"true\" must be recognized");
        assert!(
            wake_disabled_value("TRUE"),
            "\"TRUE\" must be recognized (case-insensitive)"
        );
        assert!(wake_disabled_value("yes"), "\"yes\" must be recognized");
        assert!(
            wake_disabled_value("Yes"),
            "\"Yes\" must be recognized (case-insensitive)"
        );
        assert!(
            wake_disabled_value(" 1 "),
            "\" 1 \" must be recognized (trimmed)"
        );
        // OFF values
        assert!(!wake_disabled_value(""), "empty string must be OFF");
        assert!(!wake_disabled_value("0"), "\"0\" must be OFF");
        assert!(!wake_disabled_value("false"), "\"false\" must be OFF");
        assert!(!wake_disabled_value("no"), "\"no\" must be OFF");
        assert!(!wake_disabled_value("2"), "\"2\" must be OFF");
        assert!(!wake_disabled_value("on"), "\"on\" must be OFF");
    }

    // Positive-path: kill-switch OFF → event is published when finalize runs
    #[test]
    fn kill_switch_off_event_published() {
        // Verify that with a real queue + no kill-switch, the event IS published.
        let state = make_state(SubagentStatus::Completed, "done");
        let queue = Arc::new(EventQueue::new(100));

        finalize_subagent(
            &state,
            Some(&queue),
            "sa_9",
            9,
            "silent",
            std::time::Instant::now(),
            None,
        );

        // Event should be published (kill-switch is OFF in normal test runs)
        assert!(
            !queue.is_empty(),
            "completion event must be published when kill-switch is off"
        );
        // And finished_at must be stamped
        let s = state.read().unwrap();
        assert!(
            s.finished_at.is_some(),
            "finished_at must be stamped by finalizer"
        );
    }

    // U10 lives in events/format.rs tests (prompt-injection stripping) — see that file.
    // Here we confirm the preview passes through without modification when clean.
    #[test]
    fn preview_in_event_text() {
        let ev = build_completion_event(
            "sa_10",
            10,
            "analyst",
            &SubagentStatus::Completed,
            "clean preview text",
            1.0,
            None,
            None,
        );
        assert!(ev.content.text.contains("clean preview text"));
    }

    // #3 finalize unit test: Failed("boom") must populate data["error"] and text must contain reason
    #[test]
    fn failed_reason_in_event_data_and_text() {
        let ev = build_completion_event(
            "sa_fail",
            11,
            "bomber",
            &SubagentStatus::Failed("boom".to_string()),
            "partial output",
            2.0,
            None,
            None,
        );

        let data = ev.content.data.as_ref().unwrap();
        assert_eq!(
            data["error"], "boom",
            "data[\"error\"] must contain the failure reason"
        );
        assert_eq!(data["status"], "failed");
        assert!(
            ev.content.text.contains("boom"),
            "event text must contain failure reason: {}",
            ev.content.text
        );
    }
    fn priced_usage(model: &str) -> WorkerUsage {
        let mut u = WorkerUsage::default();
        u.add(
            &crate::SessionEvent::Usage {
                input_tokens: 1_234,
                output_tokens: 370_000,
                cache_read_input_tokens: 61_200_000,
                cache_creation_input_tokens: 0,
                cache_creation_5m: None,
                cache_creation_1h: None,
                model: None,
            },
            model,
        );
        u
    }

    /// The completion event says what the worker used, before the collect
    /// instruction; the price clause only with a known price; no sentence
    /// without requests; and no `usage` at all when none was passed.
    #[test]
    fn completion_event_reports_usage() {
        let event = |usage: Option<&WorkerUsage>| {
            build_completion_event(
                "sa_u", 1, "spike", &SubagentStatus::Completed, "done", 2.0, None, usage,
            )
        };

        let priced = priced_usage("claude-opus-5-5");
        let ev = event(Some(&priced));
        assert_eq!(
            ev.content.text,
            "Subagent 'spike' (sa_u) finished with status 'completed' after 2.0s. \
             Used 1 request, 1.2k input, 61.2M cache-read and 370k output tokens, \
             about $19.64 at list prices. \
             Call subagent_collect with handle_id \"sa_u\" to retrieve the full result. \
             Preview: done"
        );
        let data = ev.content.data.unwrap();
        assert_eq!(data["usage"]["requests"], 1);
        assert_eq!(data["usage"]["cache_read_tokens"], 61_200_000);
        assert_eq!(data["usage"]["context_tokens"], 61_201_234);
        assert_eq!(data["usage"]["cost_usd"], 19.6449);

        let unpriced = priced_usage("openai/gpt-5");
        let ev = event(Some(&unpriced));
        assert!(
            ev.content.text.contains(
                "after 2.0s. Used 1 request, 1.2k input, 61.2M cache-read and 370k output tokens. Call subagent_collect"
            ),
            "{}",
            ev.content.text
        );
        let data = ev.content.data.unwrap();
        assert_eq!(data["usage"]["output_tokens"], 370_000);
        assert!(data["usage"].get("cost_usd").is_none());

        let none_used = WorkerUsage::default();
        let ev = event(Some(&none_used));
        assert!(!ev.content.text.contains("Used "), "{}", ev.content.text);
        assert!(ev.content.text.contains("after 2.0s. Call subagent_collect"), "{}", ev.content.text);
        assert_eq!(ev.content.data.unwrap()["usage"]["requests"], 0);

        let ev = event(None);
        assert!(ev.content.text.contains("after 2.0s. Call subagent_collect"), "{}", ev.content.text);
        assert!(ev.content.data.unwrap().get("usage").is_none());
    }

    /// A failed worker's wake carries the usage its state accumulated.
    #[test]
    fn finalizer_publishes_the_usage_of_a_failed_worker() {
        let state = make_state(SubagentStatus::Failed("provider request failed".into()), "partial");
        state.write().unwrap().usage = priced_usage("claude-opus-5-5");
        let queue = Arc::new(EventQueue::new(100));
        let dir = tempfile::tempdir().unwrap();
        finalize_subagent_in(
            &state,
            Some(&queue),
            "sa_dead",
            1,
            "worker",
            std::time::Instant::now(),
            None,
            dir.path(),
        );
        let ev = queue.pop().expect("completion wake");
        assert!(ev.content.text.contains("Reason: provider request failed Used 1 request,"), "{}", ev.content.text);
        assert_eq!(ev.content.data.unwrap()["usage"]["cost_usd"], 19.6449);
    }
}
