//! Telemetry records (`api-log.jsonl`) for the OpenAI-compatible transports:
//! Chat Completions, Responses (xAI, Muse) and Codex.
//!
//! The Anthropic transport builds its record inline (`runtime/api.rs`). An
//! OpenAI-compatible request carries an [`OpenAiRequestTelemetry`] on its
//! [`TraceContext`](crate::runtime::trace::TraceContext), and every attempt
//! ends in [`StreamAttempt`](crate::runtime::trace::openai::StreamAttempt),
//! which writes the record through the same writer, behind the same level gate.
//!
//! **Which attempts.** Like the Anthropic transport: one record per attempt
//! that entered its response stream, however it ended (completed, failed,
//! retried, cut short, canceled; before its first event too). An attempt
//! that ended on an HTTP error status, or before any response, gets none.
//! A failed or retried attempt keeps the usage the provider reported for it.
//!
//! **Usage means what it means on an Anthropic record.** OpenAI's
//! `input_tokens` / `prompt_tokens` *include* the cached slice and, on the
//! Responses API for GPT-5.6 and later, the slice written to the cache
//! (`input_tokens_details.cache_write_tokens`). The three are exclusive
//! buckets, so `cache_read = cached`, `cache_write = written` (0 when not
//! reported: never invented), `input = input_tokens − cached − written`,
//! each bounded by what the reported total leaves. `cache_write` carries no
//! Anthropic TTL split (`cache_write_5m` / `_1h` stay absent): it is OpenAI's
//! default 30-minute write, the only lifetime Synaps requests, which
//! `agent_core::pricing` bills at the model's own write price. `output` is
//! the provider's count as reported, reasoning tokens included: OpenAI counts
//! and bills them as output. The runtime's own `SessionEvent::Usage` makes
//! the same split; the request trace keeps the provider's raw totals.
//!
//! **No guessed cost.** `cost_usd` is only recorded for a model
//! `agent_core::pricing::has_list_price` prices; any other (a local model,
//! an unlisted route) records its usage and no cost, never the Sonnet
//! fallback.
//!
//! **Fields this transport does not observe stay absent**: `msg_id`,
//! `effort` (each route derives its wire effort differently), `ratelimit`,
//! `cache_diag`, `refusal_retries_used`, and `stop_reason` where the route
//! reports none (Codex).

use super::{
    ContextRecord, RolloverStamp, TelemetryLevel, TelemetryRecord, TelemetryWriter, UsageRecord,
};
use crate::runtime::trace::{StopReason, TraceId, UsageMeta, UsageProvenance};

/// What a request through an OpenAI-compatible route tells its telemetry
/// records, decided where the request's options are in scope
/// (`call_api_stream_inner`). Only built when a record may be written (see
/// [`writer_for`]), so its presence on the trace context is the gate.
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

/// The writer an OpenAI-compatible request's records go through, or `None`
/// when none may be written. The Anthropic record's gate (level Basic/Full,
/// and the session has a writer); never for a native Anthropic model, whose
/// own transport writes its record.
pub(crate) fn writer_for(
    level: TelemetryLevel,
    writer: Option<&TelemetryWriter>,
    model: &str,
) -> Option<TelemetryWriter> {
    if !level.enabled() || crate::runtime::auth::model_is_anthropic(model) {
        return None;
    }
    writer.cloned()
}

/// One attempt's outcome as the trace seam observed it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AttemptOutcome<'a> {
    /// 1-based send number within the logical request (1 = no retries).
    pub attempt: u32,
    /// The provider's request id from the response headers: the record's
    /// `request_id` and the trace's `provider_request_id`.
    pub provider_request_id: Option<&'a TraceId>,
    pub stop_reason: Option<StopReason>,
    pub usage: Option<&'a UsageMeta>,
    pub ttft_ms: Option<u64>,
    pub total_ms: u64,
}

impl OpenAiRequestTelemetry {
    /// This attempt's record, before the writer stamps its identity and the
    /// caller sets the trace correlation ids.
    pub(crate) fn record(&self, outcome: AttemptOutcome<'_>) -> TelemetryRecord {
        let usage = usage_record(outcome.usage);
        TelemetryRecord {
            ts: TelemetryRecord::now_ms(),
            request_id: outcome
                .provider_request_id
                .map(|id| id.as_str().to_string()),
            model: self.model.clone(),
            thinking: self.thinking.clone(),
            attempt: outcome.attempt,
            ttft_ms: outcome.ttft_ms,
            total_ms: outcome.total_ms,
            stop_reason: outcome.stop_reason.map(|r| stop_reason_name(r).to_string()),
            cost_usd: usage
                .cost_usd(&self.model)
                .filter(|_| agent_core::pricing::has_list_price(&self.model)),
            usage,
            context: self.context.clone(),
            keepwarm: self.keepwarm,
            compaction: self.compaction,
            summary_request: self
                .compaction
                .then_some(agent_core::compaction::SummaryRequest::ChatRequest),
            worker: self.worker,
            rollover_window: self.rollover.map(|r| r.window),
            rollover: self.rollover.is_some_and(|r| r.first_request),
            ..Default::default()
        }
    }
}

/// Provider-reported OpenAI usage in the record's meaning (module docs):
/// ordinary input, cache reads and cache writes as exclusive buckets of the
/// reported input, output as reported. Usage that was not provider-reported,
/// or none at all, records zeros, and [`UsageRecord::cost_usd`] then reports
/// no cost.
pub(crate) fn usage_record(usage: Option<&UsageMeta>) -> UsageRecord {
    let Some(u) = usage.filter(|u| u.provenance == UsageProvenance::ProviderReported) else {
        return UsageRecord::default();
    };
    let reported_input = u.input_tokens.unwrap_or(0);
    // Counts above the input they are part of are malformed: reads are
    // bounded by the total, writes by what the reads leave.
    let cached = u.cache_read_tokens.unwrap_or(0).min(reported_input);
    let written = u
        .cache_write_tokens
        .unwrap_or(0)
        .min(reported_input - cached);
    let mut record = UsageRecord {
        input: reported_input - cached - written,
        output: u.output_tokens.unwrap_or(0),
        cache_read: cached,
        cache_write: written,
        ..Default::default()
    };
    record.compute_hit_pct();
    record
}

/// A normalized stop reason by its trace name, which is also the Anthropic
/// `stop_reason` vocabulary where the two overlap (`end_turn`, `tool_use`,
/// `max_tokens`, ...).
fn stop_reason_name(reason: StopReason) -> &'static str {
    match reason {
        StopReason::EndTurn => "end_turn",
        StopReason::MaxTokens => "max_tokens",
        StopReason::StopSequence => "stop_sequence",
        StopReason::ToolUse => "tool_use",
        StopReason::PauseTurn => "pause_turn",
        StopReason::Refusal => "refusal",
        StopReason::ContentFilter => "content_filter",
        StopReason::Other => "other",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::telemetry::{
        WriterOptions, DEFAULT_MAX_FILE_BYTES, DEFAULT_MAX_GENERATIONS,
    };

    fn reported(input: u64, output: u64, cached: u64) -> UsageMeta {
        crate::runtime::trace::openai::provider_usage(input, output, cached)
    }

    #[test]
    fn cached_tokens_move_out_of_input_into_cache_read() {
        let u = usage_record(Some(&reported(203_373, 341, 202_667)));
        assert_eq!(
            (u.input, u.cache_read, u.cache_write, u.output),
            (706, 202_667, 0, 341)
        );
        assert_eq!((u.cache_write_5m, u.cache_write_1h), (None, None));
        assert_eq!(u.hit_pct, 99.7);
    }

    #[test]
    fn uncached_and_malformed_usage() {
        let none_cached = usage_record(Some(&reported(1000, 20, 0)));
        assert_eq!((none_cached.input, none_cached.cache_read), (1000, 0));
        assert_eq!(none_cached.hit_pct, 0.0);
        // More cached than input: everything was a cache read, never a
        // negative (or wrapped) input.
        let over = usage_record(Some(&reported(100, 5, 900)));
        assert_eq!((over.input, over.cache_read), (0, 100));
    }

    /// OpenAI's input buckets are exclusive: ordinary input, cache reads and
    /// cache writes add up to `input_tokens`. Writes leave ordinary input for
    /// `cache_write` (no Anthropic TTL bucket); they are only recorded when
    /// reported, and never exceed what the reported total leaves.
    #[test]
    fn cache_writes_leave_ordinary_input_bounded_by_the_reported_total() {
        let with_writes = |input, output, cached, writes| UsageMeta {
            cache_write_tokens: Some(writes),
            ..reported(input, output, cached)
        };
        // The prompt-caching guide's second request: 15 000 = 12 000 + 3 000.
        let u = usage_record(Some(&with_writes(15_000, 100, 12_000, 3_000)));
        assert_eq!(
            (u.input, u.cache_read, u.cache_write, u.output),
            (0, 12_000, 3_000, 100)
        );
        assert_eq!((u.cache_write_5m, u.cache_write_1h), (None, None));
        assert_eq!(u.hit_pct, 80.0);
        let u = usage_record(Some(&with_writes(20_000, 1, 12_000, 3_000)));
        assert_eq!(
            (u.input, u.cache_read, u.cache_write),
            (5_000, 12_000, 3_000)
        );
        // Malformed (reads + writes above the total): reads first, writes get
        // what is left, input none.
        let u = usage_record(Some(&with_writes(1_000, 1, 900, 500)));
        assert_eq!((u.input, u.cache_read, u.cache_write), (0, 900, 100));
        // Absent: none invented.
        let u = usage_record(Some(&reported(15_000, 100, 12_000)));
        assert_eq!((u.input, u.cache_write), (3_000, 0));
    }

    #[test]
    fn no_or_estimated_usage_records_zeros_and_no_cost() {
        let mut estimated = reported(1000, 20, 500);
        estimated.provenance = UsageProvenance::Estimated;
        for usage in [None, Some(&estimated)] {
            let u = usage_record(usage);
            assert_eq!(
                (u.input, u.output, u.cache_read, u.cache_write),
                (0, 0, 0, 0)
            );
            assert_eq!(u.cost_usd("openai-codex/gpt-6.3-astra"), None);
        }
    }

    fn handle(writer: TelemetryWriter) -> OpenAiRequestTelemetry {
        OpenAiRequestTelemetry {
            writer,
            model: "openai-codex/gpt-6.3-astra".to_string(),
            thinking: Some("high".to_string()),
            context: ContextRecord::default(),
            keepwarm: false,
            compaction: true,
            worker: true,
            rollover: Some(RolloverStamp {
                window: 2,
                first_request: true,
            }),
        }
    }

    fn writer(dir: &std::path::Path) -> TelemetryWriter {
        TelemetryWriter::new(WriterOptions {
            telemetry_path: Some(dir.join("api-log.jsonl")),
            trace_path: Some(dir.join("request-trace.jsonl")),
            capacity: 4,
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            max_generations: DEFAULT_MAX_GENERATIONS,
            write_delay: None,
            write_gate: None,
        })
    }

    #[test]
    fn the_record_is_priced_by_the_routed_model_and_carries_the_request_flags() {
        let tmp = tempfile::TempDir::new().unwrap();
        let id = TraceId::new("7f3c2a10-5b1e-4c3d-9e8f-0a1b2c3d4e5f").unwrap();
        let usage = reported(300_000, 1_000, 200_000);
        let r = handle(writer(tmp.path())).record(AttemptOutcome {
            attempt: 3,
            provider_request_id: Some(&id),
            stop_reason: Some(StopReason::ToolUse),
            usage: Some(&usage),
            ttft_ms: Some(812),
            total_ms: 4_000,
        });
        assert_eq!(r.request_id.as_deref(), Some(id.as_str()));
        assert_eq!(r.attempt, 3);
        assert_eq!(r.stop_reason.as_deref(), Some("tool_use"));
        assert_eq!((r.ttft_ms, r.total_ms), (Some(812), 4_000));
        assert_eq!(r.thinking.as_deref(), Some("high"));
        assert!(r.effort.is_none() && r.msg_id.is_none() && r.ratelimit.is_none());
        // 300K prompt: GPT-6.3 Astra's long tier, priced on the whole request.
        let want = agent_core::pricing::calculate_cost(
            "openai-codex/gpt-6.3-astra",
            100_000,
            1_000,
            200_000,
            0,
        );
        assert_eq!(r.cost_usd, Some(want));
        assert!((want - (0.1 * 16.0 + 0.2 * 0.8 + 0.001 * 60.0)).abs() < 1e-9);
        assert!(r.compaction && r.worker && r.rollover);
        assert_eq!(
            r.summary_request,
            Some(agent_core::compaction::SummaryRequest::ChatRequest)
        );
        assert_eq!(r.rollover_window, Some(2));
    }

    #[test]
    fn records_are_written_only_behind_the_anthropic_records_gate() {
        let tmp = tempfile::TempDir::new().unwrap();
        let w = writer(tmp.path());
        let astra = "openai-codex/gpt-6.3-astra";
        assert!(writer_for(TelemetryLevel::Basic, Some(&w), astra).is_some());
        assert!(writer_for(TelemetryLevel::Full, Some(&w), astra).is_some());
        assert!(writer_for(TelemetryLevel::Off, Some(&w), astra).is_none());
        assert!(writer_for(TelemetryLevel::Basic, None, astra).is_none());
        // The Anthropic transport writes its own record.
        assert!(writer_for(TelemetryLevel::Basic, Some(&w), "claude-opus-5-5").is_none());
        assert!(writer_for(TelemetryLevel::Basic, Some(&w), "anthropic/claude-opus-5-5").is_none());
    }
}
