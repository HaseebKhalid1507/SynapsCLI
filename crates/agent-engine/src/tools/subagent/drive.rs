//! The event loop shared by reactive workers (`subagent_start`, `subagent_resume`).
//!
//! It used to be copied into both tools. One copy now also:
//! - keeps the worker's real message history (every `MessageHistory` event), so
//!   the finalizer can archive it and `subagent_resume` can continue it;
//! - tracks where the latest model response starts, so completion previews and
//!   timeout reports lead with the worker's latest word, not its first;
//! - on timeout, cancels the worker and drains its stream briefly, because the
//!   runtime only sends the final history when the turn ends (cancel included);
//! - treats `timeout_secs == 0` as "no time limit";
//! - treats a stop by the worker's wall-clock turn budget as a timeout too.

use std::pin::Pin;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use futures::{Stream, StreamExt};

use crate::runtime::subagent::{SubagentResult, SubagentState, SubagentStatus};
use crate::{AgentEvent, LlmEvent, SessionEvent, StreamEvent};

/// After a timeout the worker is cancelled and its stream drained at most this
/// long, so the runtime's final `MessageHistory` reaches the archive.
const CANCEL_DRAIN: Duration = Duration::from_secs(30);

pub(super) type WorkerStream = Pin<Box<dyn Stream<Item = StreamEvent> + Send>>;

pub(super) struct WorkerDrive {
    pub state: Arc<RwLock<SubagentState>>,
    pub tx_events: Option<tokio::sync::mpsc::UnboundedSender<StreamEvent>>,
    pub subagent_id: u64,
    pub label: String,
    pub model: String,
    /// Wall-clock limit in seconds; 0 = none.
    pub timeout_secs: u64,
    /// The worker's cancellation token (cancelled on timeout).
    pub cancel: crate::CancellationToken,
    /// The text that started this run, for the legacy `conversation_state`.
    pub task: String,
}

#[derive(Default)]
struct Totals {
    input: u64,
    output: u64,
    cache_read: u64,
    cache_creation: u64,
    // TTL split: None only if no turn ever reported one; otherwise summed.
    cache_5m: Option<u64>,
    cache_1h: Option<u64>,
}

/// Per-response bookkeeping (a provider round can be reset and retried).
#[derive(Default)]
struct ResponseMarks {
    /// (partial_text len, tool_log len, tool_count) when the response started.
    baseline: (usize, usize, u32),
    /// `last_response_start` before this response, restored on reset.
    prev_last_start: usize,
    /// Set at ResponseStart; consumed by the response's first text.
    pending: bool,
}

enum Flow {
    Continue,
    Done,
    /// The worker's wall-clock turn budget ended the run.
    OutOfTime,
    Failed(String),
}

impl WorkerDrive {
    pub async fn run(self, mut stream: WorkerStream) -> Result<SubagentResult, String> {
        let mut totals = Totals::default();
        let mut tool_count = 0u32;
        let mut marks = ResponseMarks::default();
        let started = std::time::Instant::now();
        let mut deadline = (self.timeout_secs > 0)
            .then(|| Box::pin(tokio::time::sleep(Duration::from_secs(self.timeout_secs))));

        loop {
            tokio::select! {
                event = stream.next() => {
                    let Some(event) = event else { break };
                    match self.on_event(event, &mut tool_count, &mut marks, &mut totals) {
                        Flow::Continue => {}
                        Flow::Done => break,
                        Flow::OutOfTime => {
                            let secs = started.elapsed().as_secs();
                            tracing::info!(
                                subagent_id = self.subagent_id,
                                elapsed_secs = secs,
                                "worker stopped by its wall-clock turn budget: timed out"
                            );
                            return Ok(self.time_out(stream, tool_count, totals, secs).await);
                        }
                        Flow::Failed(reason) => return Err(reason),
                    }
                }
                _ = async {
                    match deadline.as_mut() {
                        Some(sleep) => sleep.as_mut().await,
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    return Ok(self.time_out(stream, tool_count, totals, self.timeout_secs).await);
                }
            }
        }

        let text = self
            .state
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .partial_text
            .clone();
        Ok(self.result(text, tool_count, totals, false))
    }

    fn on_event(
        &self,
        event: StreamEvent,
        tool_count: &mut u32,
        marks: &mut ResponseMarks,
        totals: &mut Totals,
    ) -> Flow {
        {
            let mut s = self.state.write().unwrap_or_else(|p| p.into_inner());
            // Everything the worker shows, for clients watching its thread.
            s.watch.record(&event);
            // What it used so far, for status/collect and its completion event.
            if let StreamEvent::Session(session) = &event {
                s.usage.add(session, &self.model);
            }
        }
        // Hosted web_search is egress: show worker searches in the parent.
        crate::runtime::openai::codex_wire::forward_worker_web_search(
            &self.label,
            &event,
            self.tx_events.as_ref(),
        );
        match event {
            StreamEvent::Llm(LlmEvent::Thinking(_)) => {
                self.update("💭 thinking...".to_string(), *tool_count)
            }
            StreamEvent::Llm(LlmEvent::ResponseStart) => {
                let s = self.state.read().unwrap_or_else(|p| p.into_inner());
                marks.baseline = (s.partial_text.len(), s.tool_log.len(), *tool_count);
                marks.prev_last_start = s.last_response_start;
                marks.pending = true;
            }
            StreamEvent::Llm(LlmEvent::ResponseReset) => {
                let mut s = self.state.write().unwrap_or_else(|p| p.into_inner());
                s.partial_text.truncate(marks.baseline.0);
                s.tool_log.truncate(marks.baseline.1);
                s.last_response_start = marks.prev_last_start.min(s.partial_text.len());
                *tool_count = marks.baseline.2;
                s.tools = *tool_count;
                marks.pending = true;
            }
            StreamEvent::Llm(LlmEvent::Text(text)) => {
                let mut s = self.state.write().unwrap_or_else(|p| p.into_inner());
                if std::mem::take(&mut marks.pending) && !text.is_empty() {
                    // Separate this response from the previous one's narration.
                    if !s.partial_text.is_empty() && !s.partial_text.ends_with('\n') {
                        s.partial_text.push_str("\n\n");
                    }
                    s.last_response_start = s.partial_text.len();
                } else if text.is_empty() {
                    marks.pending |= s.partial_text.len() == marks.baseline.0;
                }
                s.partial_text.push_str(&text);
            }
            StreamEvent::Llm(LlmEvent::ToolUseStart { tool_name, .. }) => {
                *tool_count += 1;
                self.update(
                    format!("⚙ {} (tool #{})", tool_name, tool_count),
                    *tool_count,
                );
            }
            StreamEvent::Llm(LlmEvent::ToolUse {
                tool_name, input, ..
            }) => {
                let input_preview: String = input.to_string().chars().take(200).collect();
                self.state
                    .write()
                    .unwrap_or_else(|p| p.into_inner())
                    .tool_log
                    .push(format!("[tool_use]: {} — {}", tool_name, input_preview));
                self.update(tool_detail(&tool_name, &input), *tool_count);
            }
            StreamEvent::Llm(LlmEvent::ToolResult { result, .. }) => {
                let preview: String = result.chars().take(300).collect();
                self.state
                    .write()
                    .unwrap_or_else(|p| p.into_inner())
                    .tool_log
                    .push(format!("[tool_result]: {}", preview));
            }
            StreamEvent::Session(SessionEvent::MessageHistory(history)) => {
                self.state
                    .write()
                    .unwrap_or_else(|p| p.into_inner())
                    .history = Some(history);
            }
            StreamEvent::Session(SessionEvent::Usage {
                input_tokens,
                output_tokens,
                cache_read_input_tokens,
                cache_creation_input_tokens,
                cache_creation_5m,
                cache_creation_1h,
                model: _,
            }) => {
                totals.input += input_tokens;
                totals.output += output_tokens;
                totals.cache_read += cache_read_input_tokens;
                totals.cache_creation += cache_creation_input_tokens;
                crate::core::rpc_dispatch::merge_split(&mut totals.cache_5m, cache_creation_5m);
                crate::core::rpc_dispatch::merge_split(&mut totals.cache_1h, cache_creation_1h);
            }
            StreamEvent::Session(SessionEvent::Error(e)) if super::is_wall_clock_stop(&e) => {
                return Flow::OutOfTime
            }
            StreamEvent::Session(SessionEvent::Error(e)) => {
                return Flow::Failed(format!(
                    "provider request failed [{}]: {}",
                    e.category_label(),
                    e.message
                ))
            }
            StreamEvent::Session(SessionEvent::Done) => return Flow::Done,
            _ => {}
        }
        Flow::Continue
    }

    /// Stop a worker that ran out of time after `secs` (its `timeout`, or its
    /// wall-clock turn budget): cancel it, collect its final history, and
    /// replace the output with a report that leads with its latest progress.
    async fn time_out(
        &self,
        mut stream: WorkerStream,
        tool_count: u32,
        totals: Totals,
        secs: u64,
    ) -> SubagentResult {
        self.state.write().unwrap_or_else(|p| p.into_inner()).status = SubagentStatus::TimedOut;
        self.cancel.cancel();
        let _ = tokio::time::timeout(CANCEL_DRAIN, async {
            while let Some(event) = stream.next().await {
                let mut s = self.state.write().unwrap_or_else(|p| p.into_inner());
                s.watch.record(&event);
                // A response that ends after the cancel was still billed.
                if let StreamEvent::Session(session) = &event {
                    s.usage.add(session, &self.model);
                }
                if let StreamEvent::Session(SessionEvent::MessageHistory(history)) = event {
                    s.history = Some(history);
                }
            }
        })
        .await;
        drop(stream);

        let text = {
            let mut s = self.state.write().unwrap_or_else(|p| p.into_inner());
            let report = super::archive::timeout_report(
                secs,
                tool_count,
                &s,
                s.history.is_some(),
            );
            s.conversation_state = vec![
                serde_json::json!({"role": "user", "content": self.task.clone()}),
                serde_json::json!({"role": "assistant", "content": s.partial_text.clone()}),
            ];
            s.partial_text = report.clone();
            s.last_response_start = 0;
            report
        };
        self.result(text, tool_count, totals, true)
    }

    fn result(&self, text: String, tool_count: u32, t: Totals, timed_out: bool) -> SubagentResult {
        SubagentResult {
            text,
            model: self.model.clone(),
            input_tokens: t.input,
            output_tokens: t.output,
            cache_read: t.cache_read,
            cache_creation: t.cache_creation,
            cache_creation_5m: t.cache_5m,
            cache_creation_1h: t.cache_1h,
            tool_count,
            timed_out,
        }
    }

    /// Publish the worker's progress: kept in its state (clients read it once
    /// the turn that started the worker has ended) and sent as a live update.
    fn update(&self, status: String, tools: u32) {
        self.state
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .note_progress(&status, tools);
        if let Some(tx) = &self.tx_events {
            let _ = tx.send(StreamEvent::Agent(AgentEvent::SubagentUpdate {
                subagent_id: self.subagent_id,
                agent_name: self.label.clone(),
                status,
            }));
        }
    }
}

/// One-line status for the TUI's subagent panel.
fn tool_detail(tool_name: &str, input: &serde_json::Value) -> String {
    let base = |key: &str, default: &str| {
        input[key]
            .as_str()
            .unwrap_or(default)
            .rsplit('/')
            .next()
            .unwrap_or(default)
            .to_string()
    };
    match tool_name {
        "bash" => {
            let preview: String = input["command"]
                .as_str()
                .unwrap_or("")
                .chars()
                .take(60)
                .collect();
            format!("$ {}", preview)
        }
        "read" => format!("reading {}", base("path", "?")),
        "write" => format!("writing {}", base("path", "?")),
        "edit" => format!("editing {}", base("path", "?")),
        "multi_edit" => crate::tools::multi_edit_label(input),
        "grep" => format!(
            "grep /{}/",
            input["pattern"]
                .as_str()
                .unwrap_or("?")
                .chars()
                .take(30)
                .collect::<String>()
        ),
        "find" => format!("find {}", input["pattern"].as_str().unwrap_or("?")),
        "ls" => format!("ls {}", base("path", ".")),
        other if other.starts_with("ext__") => {
            other.splitn(3, "__").last().unwrap_or(other).to_string()
        }
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn drive(
        timeout_secs: u64,
    ) -> (
        WorkerDrive,
        Arc<RwLock<SubagentState>>,
        crate::CancellationToken,
    ) {
        let state = Arc::new(RwLock::new(SubagentState::new()));
        let cancel = crate::CancellationToken::new();
        (
            WorkerDrive {
                state: Arc::clone(&state),
                tx_events: None,
                subagent_id: 1,
                label: "inline".into(),
                model: "m".into(),
                timeout_secs,
                cancel: cancel.clone(),
                task: "the task".into(),
            },
            state,
            cancel,
        )
    }

    fn text(t: &str) -> StreamEvent {
        StreamEvent::Llm(LlmEvent::Text(t.into()))
    }

    fn history(n: usize) -> StreamEvent {
        StreamEvent::Session(SessionEvent::MessageHistory(
            (0..n)
                .map(|i| Arc::new(json!({"role": "user", "content": format!("m{i}")})))
                .collect(),
        ))
    }

    #[tokio::test]
    async fn completes_with_history_and_separated_responses() {
        let (d, state, _) = drive(60);
        let events = vec![
            StreamEvent::Llm(LlmEvent::ResponseStart),
            text("Reading the files."),
            StreamEvent::Llm(LlmEvent::ResponseStart),
            text("All done: "),
            text("plate renders."),
            history(4),
            StreamEvent::Session(SessionEvent::Done),
        ];
        let r = d
            .run(Box::pin(futures::stream::iter(events)))
            .await
            .unwrap();
        assert!(!r.timed_out);
        assert_eq!(r.text, "Reading the files.\n\nAll done: plate renders.");
        let s = state.read().unwrap();
        assert_eq!(s.last_response_text(), "All done: plate renders.");
        assert_eq!(s.history.as_ref().map(Vec::len), Some(4));
    }

    #[tokio::test]
    async fn worker_web_search_notices_reach_the_parent() {
        let (mut d, _state, _) = drive(60);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        d.tx_events = Some(tx);
        let events = vec![
            StreamEvent::Session(SessionEvent::Notice(
                "🔎 Codex web_search (search, completed): rust tokio".into(),
            )),
            StreamEvent::Session(SessionEvent::Notice("retry: upstream body".into())),
            StreamEvent::Session(SessionEvent::Done),
        ];
        d.run(Box::pin(futures::stream::iter(events)))
            .await
            .unwrap();
        let mut notices = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if let StreamEvent::Session(SessionEvent::Notice(t)) = ev {
                notices.push(t);
            }
        }
        assert_eq!(
            notices,
            vec!["🔎 [worker inline] Codex web_search (search, completed): rust tokio".to_string()]
        );
    }

    #[tokio::test]
    async fn the_watch_journal_records_what_the_worker_showed() {
        use crate::runtime::subagent_watch::WatchEvent as W;
        let (d, state, _) = drive(60);
        let events = vec![
            StreamEvent::Llm(LlmEvent::ResponseStart),
            StreamEvent::Llm(LlmEvent::Thinking("plan".into())),
            text("Look"),
            text("ing."),
            StreamEvent::Llm(LlmEvent::ToolUse {
                tool_name: "bash".into(),
                tool_id: "t1".into(),
                input: json!({"command": "ls"}),
            }),
            StreamEvent::Llm(LlmEvent::ToolResult { tool_id: "t1".into(), result: "a".into() }),
            StreamEvent::Session(SessionEvent::Notice("retry: upstream body".into())),
            history(2),
            StreamEvent::Session(SessionEvent::Done),
        ];
        d.run(Box::pin(futures::stream::iter(events))).await.unwrap();
        let page = state.write().unwrap().watch.read(0);
        assert_eq!(
            page.events,
            vec![
                W::ResponseStart,
                W::Thinking { text: "plan".into() },
                W::Text { text: "Looking.".into() },
                W::ToolUse {
                    tool_id: "t1".into(),
                    tool_name: "bash".into(),
                    input: json!({"command": "ls"}),
                },
                W::ToolResult { tool_id: "t1".into(), result: "a".into() },
                W::Done,
            ],
            "notices and history are not journaled; deltas coalesce"
        );
    }

    #[tokio::test]
    async fn progress_is_kept_in_state_for_background_clients() {
        let (d, state, _) = drive(60);
        let events = vec![
            StreamEvent::Llm(LlmEvent::ResponseStart),
            StreamEvent::Llm(LlmEvent::ToolUseStart {
                tool_name: "bash".into(),
                tool_id: "t1".into(),
            }),
            StreamEvent::Llm(LlmEvent::ToolUse {
                tool_name: "bash".into(),
                tool_id: "t1".into(),
                input: serde_json::json!({"command": "cargo test"}),
            }),
            StreamEvent::Llm(LlmEvent::ResponseStart),
            StreamEvent::Llm(LlmEvent::ToolUseStart {
                tool_name: "read".into(),
                tool_id: "t2".into(),
            }),
            StreamEvent::Llm(LlmEvent::ResponseReset),
            StreamEvent::Session(SessionEvent::Done),
        ];
        d.run(Box::pin(futures::stream::iter(events)))
            .await
            .unwrap();
        let s = state.read().unwrap();
        // The retried round's tool start is rolled back; the bash call stays.
        assert_eq!(s.tools, 1);
        assert_eq!(s.step, "⚙ read (tool #2)", "last published step is kept");
    }

    #[tokio::test]
    async fn reset_restores_the_previous_response_mark() {
        let (d, state, _) = drive(60);
        let events = vec![
            StreamEvent::Llm(LlmEvent::ResponseStart),
            text("First."),
            StreamEvent::Llm(LlmEvent::ResponseStart),
            text("Half a resp"),
            StreamEvent::Llm(LlmEvent::ResponseReset),
            text("Retried response."),
            StreamEvent::Session(SessionEvent::Done),
        ];
        let r = d
            .run(Box::pin(futures::stream::iter(events)))
            .await
            .unwrap();
        assert_eq!(r.text, "First.\n\nRetried response.");
        assert_eq!(
            state.read().unwrap().last_response_text(),
            "Retried response."
        );
    }

    #[tokio::test]
    async fn tool_only_rounds_keep_the_last_spoken_response() {
        let (d, state, _) = drive(60);
        let events = vec![
            StreamEvent::Llm(LlmEvent::ResponseStart),
            text("Rendering now."),
            StreamEvent::Llm(LlmEvent::ResponseStart),
            StreamEvent::Session(SessionEvent::Done),
        ];
        d.run(Box::pin(futures::stream::iter(events)))
            .await
            .unwrap();
        assert_eq!(state.read().unwrap().last_response_text(), "Rendering now.");
    }

    #[tokio::test]
    async fn error_keeps_history_sent_before_it() {
        let (d, state, _) = drive(60);
        let events = vec![
            history(3),
            StreamEvent::Session(SessionEvent::Error(
                agent_core::TurnError::interrupted_after_side_effect("c1"),
            )),
        ];
        let err = d
            .run(Box::pin(futures::stream::iter(events)))
            .await
            .unwrap_err();
        assert!(err.starts_with("provider request failed"));
        assert_eq!(
            state.read().unwrap().history.as_ref().map(Vec::len),
            Some(3)
        );
    }

    #[tokio::test]
    async fn human_error_survives_completion_and_archive() {
        let (drive, state, _) = drive(600);
        let error = crate::runtime::helpers::turn_error_for(
            &crate::RuntimeError::NetworkTimeout("waiting for response headers"),
            "turn-test",
        );
        let reason = drive
            .run(Box::pin(futures::stream::iter(vec![StreamEvent::Session(
                SessionEvent::Error(error),
            )])))
            .await
            .unwrap_err();
        assert!(reason.contains("network_error"));
        assert!(reason.contains("waiting for response headers"));
        let status = SubagentStatus::Failed(reason.clone());
        let event = super::super::finalize::build_completion_event(
            "sa_test", 1, "test", &status, "", 1.0, None, None,
        );
        assert_eq!(event.content.data.unwrap()["error"], reason);
        {
            let mut s = state.write().unwrap();
            s.status = status;
            s.archive_meta = Some(crate::runtime::subagent::SubagentArchiveMeta {
                agent_name: "test".into(),
                model: "anthropic/claude-opus-5-5".into(),
                system_prompt: "test".into(),
                timeout_secs: 600,
                cwd: None,
                thinking: None,
            });
        }
        let dir = tempfile::tempdir().unwrap();
        super::super::archive::archive_finished_worker(&state, "sa_test", dir.path());
        let path = state.read().unwrap().archive_path.clone().unwrap();
        let archive = super::super::archive::read_archive(&path).unwrap();
        assert_eq!(archive.error.as_deref(), Some(reason.as_str()));
        let mut legacy: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        legacy.as_object_mut().unwrap().remove("error");
        std::fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();
        assert!(super::super::archive::read_archive(&path)
            .unwrap()
            .error
            .is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn timeout_cancels_then_collects_the_final_history() {
        let (d, state, cancel) = drive(5);
        // A worker that talks, then hangs until cancelled, then (like the
        // runtime's cancel path) sends its history and ends.
        let stream = futures::stream::iter(vec![
            StreamEvent::Llm(LlmEvent::ResponseStart),
            text("Rendering pass 2."),
        ])
        .chain(futures::stream::once(async move {
            cancel.cancelled().await;
            history(7)
        }));
        let r = d.run(Box::pin(stream)).await.unwrap();
        assert!(r.timed_out);
        assert!(r.text.starts_with("[TIMED OUT after 5s"), "{}", r.text);
        assert!(r.text.contains("Rendering pass 2."));
        let s = state.read().unwrap();
        assert_eq!(s.status, SubagentStatus::TimedOut);
        assert_eq!(s.history.as_ref().map(Vec::len), Some(7));
        assert_eq!(s.partial_text, r.text);
    }

    #[tokio::test(start_paused = true)]
    async fn timeout_drain_barrier_keeps_managed_worker_publicly_running() {
        let (d, state, cancel) = drive(5);
        state.write().unwrap().archive_meta = Some(crate::runtime::subagent::SubagentArchiveMeta {
            agent_name: "worker".into(),
            model: "model".into(),
            system_prompt: "system".into(),
            timeout_secs: 5,
            cwd: None,
            thinking: None,
        });
        let observed = Arc::clone(&state);
        let stream = futures::stream::once(async move {
            cancel.cancelled().await;
            // Timeout already set the raw status, but the history has not arrived.
            {
                let s = observed.read().unwrap();
                assert_eq!(s.status, SubagentStatus::TimedOut);
                assert_eq!(s.public_status(), SubagentStatus::Running);
                assert!(s.finished_at.is_none());
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
            history(7)
        });
        d.run(Box::pin(stream)).await.unwrap();
        let s = state.read().unwrap();
        assert_eq!(s.public_status(), SubagentStatus::Running);
        assert_eq!(s.history.as_ref().unwrap().len(), 7);
    }

    fn usage(input: u64, output: u64, read: u64) -> StreamEvent {
        StreamEvent::Session(SessionEvent::Usage {
            input_tokens: input,
            output_tokens: output,
            cache_read_input_tokens: read,
            cache_creation_input_tokens: 0,
            cache_creation_5m: None,
            cache_creation_1h: None,
            model: Some("claude-opus-5-5".into()),
        })
    }

    /// Usage is kept live in the state, and a timed-out worker reports it,
    /// including a response billed while it was being cancelled.
    #[tokio::test(start_paused = true)]
    async fn a_timed_out_worker_reports_its_usage() {
        let (d, state, cancel) = drive(5);
        let observed = Arc::clone(&state);
        let stream = futures::stream::iter(vec![usage(1_000, 100, 0), usage(10, 200, 50_000)])
            .chain(futures::stream::once(async move {
                {
                    let s = observed.read().unwrap();
                    assert_eq!(s.usage.requests, 2, "live, before the run ends");
                    assert_eq!(s.usage.context_tokens, 50_010);
                }
                cancel.cancelled().await;
                usage(5, 7, 60_000)
            }));
        let r = d.run(Box::pin(stream)).await.unwrap();
        assert!(r.timed_out);
        let s = state.read().unwrap();
        assert_eq!(s.status, SubagentStatus::TimedOut);
        assert_eq!(s.usage.requests, 3);
        assert_eq!(
            (s.usage.input_tokens, s.usage.output_tokens, s.usage.cache_read_tokens),
            (1_015, 307, 110_000)
        );
        assert_eq!(s.usage.context_tokens, 60_005);
        assert!(s.usage.cost_usd.is_some(), "priced by the event's model");
    }

    #[tokio::test]
    async fn a_failed_worker_keeps_its_usage() {
        let (d, state, _) = drive(60);
        let events = vec![
            usage(2_000, 50, 0),
            StreamEvent::Session(SessionEvent::Error(
                agent_core::TurnError::interrupted_after_side_effect("c1"),
            )),
        ];
        d.run(Box::pin(futures::stream::iter(events))).await.unwrap_err();
        let s = state.read().unwrap();
        assert_eq!((s.usage.requests, s.usage.input_tokens, s.usage.output_tokens), (1, 2_000, 50));
    }

    #[tokio::test(start_paused = true)]
    async fn zero_timeout_never_times_out() {
        let (d, _, _) = drive(0);
        let stream = futures::stream::once(async {
            tokio::time::sleep(Duration::from_secs(365 * 24 * 3600)).await;
            text("still here")
        })
        .chain(futures::stream::iter(vec![StreamEvent::Session(
            SessionEvent::Done,
        )]));
        let r = d.run(Box::pin(stream)).await.unwrap();
        assert!(!r.timed_out);
        assert_eq!(r.text, "still here");
    }
}
