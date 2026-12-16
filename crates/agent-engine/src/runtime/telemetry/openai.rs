//! Telemetry records (`api-log.jsonl`) for the OpenAI-compatible transports:
//! Chat Completions, Responses (xAI, Muse) and Codex.
//!
//! The Anthropic transport builds its record inline (`runtime/api.rs`). An
//! OpenAI-compatible request carries an [`OpenAiRequestTelemetry`] on its
//! [`TraceContext`](crate::runtime::trace::TraceContext), and every attempt
//! ends in [`StreamAttempt`](crate::runtime::trace::openai::StreamAttempt),
//! which writes the record through the same writer, behind the same level gate.

use super::{ContextRecord, RolloverStamp, TelemetryWriter};

/// What a request through an OpenAI-compatible route tells its telemetry
/// records, decided where the request's options are in scope
/// (`call_api_stream_inner`). Only built when a record may be written, so its
/// presence on the trace context is the gate.
#[derive(Debug, Clone)]
pub struct OpenAiRequestTelemetry {
    /// The session's (or worker's) writer; its stamp adds the persisted
    /// session id and the worker/parent identity, as on Anthropic records.
    pub writer: TelemetryWriter,
    /// The full routed model id (`openai-codex/gpt-6.3-astra`): what the
    /// request trace records and what `agent_core::pricing` prices by.
    pub model: String,
    /// The thinking level the request was made at, by its config name.
    pub thinking: Option<String>,
    /// What was sent: messages, tools, system prompt bytes. No cache
    /// breakpoints: the OpenAI wire carries none.
    pub context: ContextRecord,
    pub keepwarm: bool,
    pub compaction: bool,
    pub worker: bool,
    pub rollover: Option<RolloverStamp>,
}
