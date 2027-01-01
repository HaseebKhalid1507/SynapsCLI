//! Task 10A: trace wiring for the OpenAI-compatible transports — Chat
//! Completions (broker-proxied) and Responses/Codex (broker-proxied xAI and
//! direct ChatGPT-backend). Mirrors the Anthropic seam in `trace::anthropic`
//! and `runtime/api.rs`:
//!
//! - **Exact bytes only.** The wire digest/length always come from the one
//!   buffer serialized by the transport. Broker-backed sends pass that same
//!   buffer through the typed [`ProxyRequest::body_bytes`] handoff, which
//!   `LocalBroker` sends verbatim. On a **remote** broker the daemon
//!   re-serializes the JSON value out of process, so those records carry
//!   `wire: None` and `TransportKind::CloudProxy` — never a digest of bytes
//!   this process did not send.
//! - **One record per actual HTTP send/attempt**, sharing a request ID with
//!   strictly increasing attempt ordinals (rule documented in
//!   [`trace::emit`](super::emit)).
//! - **Validated identity only.** Error codes are static literals or
//!   `http_<status>`; provider request IDs pass [`TraceId`] validation;
//!   normalized stop reasons come from a closed mapping. Raw provider text
//!   never enters a record.
//! - **Correctness firewall.** Everything degrades to no-ops when the
//!   context is disabled or identity is unrepresentable.
//!
//! [`ProxyRequest::body_bytes`]: agent_core::auth::ProxyRequest

use super::emit::{AttemptClock, RequestStructure, RequestTracer, TraceContext};
use super::key::TraceDigestKey;
use super::reuse::{Probe, Terminal};
use super::types::{
    EndpointMeta, RetryClass, StopReason, TraceId, TranslationAction, TranslationElement,
    TranslationLoss, TransportKind, UsageMeta, UsageProvenance,
};
use crate::runtime::openai::translate::ToolNameMap;
use crate::runtime::telemetry::openai::{AttemptOutcome, OpenAiRequestTelemetry};
use agent_core::prompt::QualifiedModelId;
use agent_core::TurnOutcome;
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;

/// Map an OpenAI-compatible HTTP failure status to a coarse retry class.
pub fn retry_class_for_status(status: u16) -> RetryClass {
    match status {
        429 => RetryClass::RateLimited,
        500 | 502 | 503 | 504 | 520 | 529 => RetryClass::ServerError,
        401 | 403 => RetryClass::Auth,
        408 => RetryClass::Timeout,
        _ => RetryClass::Other,
    }
}

/// Normalize an OpenAI Chat Completions `finish_reason` into the trace enum.
/// Unknown values collapse to `Other` — the raw string is never stored.
pub fn stop_reason_from_finish_reason(raw: &str) -> StopReason {
    match raw {
        "stop" => StopReason::EndTurn,
        "length" => StopReason::MaxTokens,
        "tool_calls" | "function_call" => StopReason::ToolUse,
        "content_filter" => StopReason::Refusal,
        _ => StopReason::Other,
    }
}

/// Extract the upstream HTTP status from a redacted broker proxy error
/// (`… provider request failed: <status> <reason>`). Returns only a parsed
/// numeric status — never any provider-authored text.
pub fn broker_error_status(message: &str) -> Option<u16> {
    const MARKER: &str = "provider request failed: ";
    let rest = &message[message.find(MARKER)? + MARKER.len()..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok().filter(|s| (100..=599).contains(s))
}

/// Response headers that carry the provider-assigned request ID on the
/// OpenAI-compatible transports, in lookup order: `x-oai-request-id`
/// (chatgpt.com, the Codex backend), `x-request-id` (api.openai.com and most
/// OpenAI-compatible APIs), `request-id` (Anthropic-shaped gateways).
const PROVIDER_REQUEST_ID_HEADERS: [&str; 3] = ["x-oai-request-id", "x-request-id", "request-id"];

/// Validate a provider-assigned request ID from response headers into a
/// bounded [`TraceId`]. Invalid or hostile values are omitted — never copied
/// raw into a trace record. The same ID keys this attempt's telemetry record.
pub fn provider_request_id_from_headers(headers: &reqwest::header::HeaderMap) -> Option<TraceId> {
    PROVIDER_REQUEST_ID_HEADERS.iter().find_map(|name| {
        let value = headers.get(*name)?.to_str().ok()?;
        TraceId::new(value).ok()
    })
}

/// Provider-reported usage for a trace record. `None` inputs stay absent —
/// zeros are only recorded when the provider actually reported them.
pub fn provider_usage(input: u64, output: u64, cached: u64) -> UsageMeta {
    UsageMeta {
        provenance: UsageProvenance::ProviderReported,
        input_tokens: Some(input),
        output_tokens: Some(output),
        cache_read_tokens: Some(cached),
        cache_write_tokens: None,
    }
}

/// Translation-report entries for the rewrites the OpenAI adapter is known
/// to perform today: tool names sanitized for the OpenAI wire grammar.
/// Element IDs are the *original* names when they fit the bounded safe
/// grammar; otherwise the entry stands without an ID (never raw text). The
/// full per-element OpenAI IR report is incremental follow-up work (Task 9
/// allows per-provider reports to land incrementally) — but a known rename
/// is never silently claimed lossless.
pub fn renamed_tool_losses(name_map: &ToolNameMap) -> Vec<TranslationLoss> {
    name_map
        .renamed_originals()
        .into_iter()
        .map(|original| TranslationLoss {
            action: TranslationAction::Renamed,
            element: TranslationElement::Tool,
            element_id: TraceId::new(original).ok(),
        })
        .collect()
}

/// Text documents lose structural provenance on the OpenAI wire. Never let
/// that lowering bypass attachment privacy: consume the optional content arm
/// visibly without a bundle (metadata tracing still proceeds normally).
pub fn capture_request_content(
    trace: &TraceContext,
    request_id: &TraceId,
    body: &[u8],
    messages: &[crate::SharedMessage],
) {
    fn text_document(block: &Value) -> bool {
        (block["type"] == "document" && block["source"]["type"] == "text")
            || (block["type"] == "tool_result"
                && block["content"]
                    .as_array()
                    .is_some_and(|inner| inner.iter().any(text_document)))
    }
    if messages.iter().any(|message| {
        message["content"]
            .as_array()
            .is_some_and(|blocks| blocks.iter().any(text_document))
    }) {
        trace.capture_unsupported("text_document_attachment_content_withheld");
    } else {
        trace.capture_request_content(request_id, body);
    }
}

/// Metadata-only attachment rewrites. Native image/file bytes survive, but
/// origin labels and tool-result lifts synthesize user blocks; text documents
/// are lowered from documents to ordinary input text. Never record filenames,
/// tool outputs, URLs, or source payloads in this report.
pub fn attachment_translation_losses(messages: &[crate::SharedMessage]) -> Vec<TranslationLoss> {
    fn inspect(block: &Value, id: String, nested: bool, out: &mut Vec<TranslationLoss>) {
        if matches!(block["type"].as_str(), Some("image" | "document")) {
            out.push(TranslationLoss {
                action: if block["source"]["type"] == "text" {
                    TranslationAction::Downgraded
                } else {
                    TranslationAction::Synthesized
                },
                element: TranslationElement::MessageBlock,
                element_id: TraceId::new(&id).ok(),
            });
            if nested && block["source"]["type"] == "text" {
                out.push(TranslationLoss {
                    action: TranslationAction::Synthesized,
                    element: TranslationElement::MessageBlock,
                    element_id: TraceId::new(&id).ok(),
                });
            }
        } else if block["type"] == "tool_result" {
            if let Some(inner) = block["content"].as_array() {
                for (i, b) in inner.iter().enumerate() {
                    inspect(b, format!("{id}.content[{i}]"), true, out);
                }
            }
        }
    }
    let mut losses = Vec::new();
    for (m, message) in messages.iter().enumerate() {
        if let Some(blocks) = message["content"].as_array() {
            for (b, block) in blocks.iter().enumerate() {
                inspect(
                    block,
                    format!("messages[{m}].blocks[{b}]"),
                    false,
                    &mut losses,
                );
            }
        }
    }
    losses
}

/// Begin tracing one OpenAI-compatible request. Returns `None` when tracing
/// is disabled or any structural identity is unrepresentable — tracing can
/// never fail the request.
///
/// `exact_sent_bytes` MUST be the exact buffer this process hands to the
/// transport (reqwest body or `ProxyRequest::body_bytes`); pass `None` on
/// remote-broker paths where the upstream bytes are serialized out of
/// process — the record then carries no wire digest rather than a false one.
#[allow(clippy::too_many_arguments)]
pub async fn begin_openai_tracer(
    trace: &TraceContext,
    provider: &str,
    model: &str,
    transport: TransportKind,
    url: &str,
    exact_sent_bytes: Option<&[u8]>,
    messages: &[crate::SharedMessage],
    system_prompt: Option<&str>,
    tools_schema: &[Value],
    translation: Vec<TranslationLoss>,
) -> Option<RequestTracer> {
    if !trace.enabled() {
        return None;
    }
    let parsed = reqwest::Url::parse(url).ok()?;
    let host = parsed.host_str()?;
    let host = match parsed.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    };
    let endpoint = EndpointMeta::new(host, parsed.path()).ok()?;
    let model = QualifiedModelId::parse(format!("{provider}/{model}")).ok()?;
    // Lazy, spawn_blocking-backed key load; `None` degrades the record to
    // digest-free sections and is counted, never surfaced as an error.
    let key = trace.digest_key().await;
    let mut translation = translation;
    translation.extend(attachment_translation_losses(messages));
    let structure = openai_request_structure(
        key.as_deref(),
        exact_sent_bytes,
        messages,
        system_prompt,
        tools_schema,
        translation,
    );
    RequestTracer::begin(trace, None, model, transport, endpoint, structure)
}

/// Structural, metadata-only description of one OpenAI-compatible request.
/// The walker operates on the internal normalized (Anthropic-shaped)
/// message array shared by every transport; prompt-cache markers are not
/// representable on the OpenAI wire, so the cache section is always empty.
fn openai_request_structure(
    key: Option<&TraceDigestKey>,
    exact_sent_bytes: Option<&[u8]>,
    messages: &[crate::SharedMessage],
    system_prompt: Option<&str>,
    tools_schema: &[Value],
    translation: Vec<TranslationLoss>,
) -> RequestStructure {
    let mut structure = super::anthropic::anthropic_request_structure(
        key,
        exact_sent_bytes.unwrap_or(&[]),
        messages,
        system_prompt,
        tools_schema,
        None,
        false,
        false,
        translation,
        None,
    );
    // No exact bytes → no wire claim, ever (remote broker serializes the
    // upstream body out of process).
    if exact_sent_bytes.is_none() {
        structure.wire = None;
    }
    // cache_control annotations on the internal messages are NOT sent on
    // the OpenAI wire — reporting them would fabricate cache boundaries.
    structure.cache = Default::default();
    structure
}

/// Per-attempt trace state for one OpenAI-compatible request: the optional
/// tracer plus this attempt's monotonic clock, and the request's telemetry
/// records (`telemetry::openai`) when it writes them. Every method is a no-op
/// when tracing and telemetry are off; nothing here can fail the request.
///
/// **One attempt is one send**, finalized exactly once ([`Phase`]):
/// - an attempt that entered its response stream ([`Self::enter_stream`])
///   gets exactly one telemetry record, however it ends: completed, failed,
///   retried, cut short or canceled, before its first event included. One
///   that never did (an HTTP error status, no response) gets none, like the
///   Anthropic transport;
/// - every finalizer carries the usage the provider reported, so a failed
///   or retried attempt records what it was billed for;
/// - a retried failure finalizes attempt N; N+1 is only active once it is
///   sent ([`Self::restart_clock`]). A cancel in between finalizes nothing:
///   no send was canceled (the Anthropic transport's rule).
pub struct StreamAttempt {
    tracer: Option<RequestTracer>,
    clock: AttemptClock,
    phase: Phase,
    telemetry: Option<AttemptTelemetry>,
    reuse: Option<Box<Probe>>,
}

/// Where the active attempt is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Sent, or about to be: no successful response stream yet.
    Sent,
    /// A successful response was accepted and its stream entered: this
    /// attempt owes its telemetry record, however it ends.
    Streaming,
    /// Finalized as a failure that will be retried. The next attempt is not
    /// active until it is sent; nothing more is written for this clock.
    AwaitingRetry,
    /// Final records written; every finalizer is a no-op.
    Finished,
}

/// The telemetry side of a [`StreamAttempt`]: where records go, the trace
/// correlation ids they carry, and the 1-based send number in flight.
struct AttemptTelemetry {
    request: Arc<OpenAiRequestTelemetry>,
    session: TraceId,
    ids: Option<(TraceId, TraceId, TraceId)>,
    attempt: u32,
}

impl StreamAttempt {
    /// Start the first attempt's clock. Call immediately before the send.
    pub fn new(tracer: Option<RequestTracer>) -> Self {
        Self {
            tracer,
            clock: AttemptClock::start(),
            phase: Phase::Sent,
            telemetry: None,
            reuse: None,
        }
    }

    /// Also write this request's telemetry records when `trace` carries a
    /// request-telemetry handle (`TraceContext::with_request_telemetry`),
    /// independently of whether the request is traced.
    pub fn with_telemetry(mut self, trace: &TraceContext) -> Self {
        self.telemetry = trace.request_telemetry().map(|request| AttemptTelemetry {
            request: Arc::clone(request),
            session: trace.session_id().clone(),
            ids: self.tracer.as_ref().map(|t| {
                let (session, turn, request) = t.correlation_ids();
                (session.clone(), turn.clone(), request.clone())
            }),
            attempt: 1,
        });
        self
    }

    pub(crate) fn observe_request(
        mut self,
        trace: &TraceContext,
        route: (&str, &str),
        body: &Value,
        bytes: usize,
        account: Option<&str>,
    ) -> Self {
        if let Some(t) = &self.telemetry {
            self.reuse = Some(Box::new(Probe::begin(
                &trace.reuse,
                route,
                body,
                bytes,
                account,
                t.request.rollover.is_some_and(|r| r.first_request),
            )));
        }
        self
    }

    // A request reshaped after a rejection gets a fresh trace and attempt
    // number, but it is still a resend for cache measurement.
    pub(crate) fn mark_resend(&mut self) {
        if let Some(probe) = &mut self.reuse {
            probe.retry();
        }
    }

    pub(crate) fn account_failover(&mut self, account: &str) {
        if let Some(probe) = &mut self.reuse {
            probe.failover(account);
        }
    }

    /// This attempt's response was accepted (a success status, or the
    /// broker's stream opened) and its stream is being entered: it now owes
    /// a telemetry record, however it ends. Marks the headers too.
    pub fn enter_stream(&mut self) {
        self.clock.mark_headers();
        if self.phase == Phase::Sent {
            self.phase = Phase::Streaming;
        }
    }

    /// Whether this attempt's records are already written: retried (and the
    /// next not yet sent) or finished.
    fn settled(&self) -> bool {
        matches!(self.phase, Phase::AwaitingRetry | Phase::Finished)
    }

    /// Write this attempt's telemetry record if it is owed: it entered its
    /// response stream, or `completed`. Callers settle the phase after.
    fn write_telemetry(
        &mut self,
        terminal: Terminal,
        provider_request_id: Option<&TraceId>,
        stop_reason: Option<StopReason>,
        usage: Option<&UsageMeta>,
    ) {
        let Some(t) = &self.telemetry else {
            return;
        };
        if terminal != Terminal::Completed && self.phase != Phase::Streaming {
            return;
        }
        let mut record = t.request.record(AttemptOutcome {
            attempt: t.attempt,
            provider_request_id,
            stop_reason,
            usage,
            ttft_ms: self.clock.first_model_event_ms(),
            total_ms: self.clock.stream_end_or_now_ms(),
        });
        record.set_correlation(&t.session, t.ids.as_ref().map(|(s, tu, r)| (s, tu, r)));
        // Non-blocking, bounded: can never delay or fail the request.
        let reuse = self.reuse.as_mut().map(|p| p.finish(terminal, usage));
        t.request.writer.enqueue_with_reuse(record, reuse);
    }

    /// The next attempt is being sent now: retry loops call this right
    /// before each re-send. After a retried failure it becomes the active
    /// attempt, numbered one more; the clock restarts either way (retry
    /// clocks reset per attempt). A finished request stays finished.
    pub fn restart_clock(&mut self) {
        if self.phase == Phase::AwaitingRetry {
            self.mark_resend();
            if let Some(t) = self.telemetry.as_mut() {
                t.attempt += 1;
            }
            self.phase = Phase::Sent;
        }
        self.clock = AttemptClock::start();
    }

    /// The trace request ID, when a tracer began (for content-capture
    /// correlation). `None` when tracing is disabled for this request.
    pub fn request_id(&self) -> Option<&super::TraceId> {
        self.tracer.as_ref().map(|t| t.request_id())
    }

    pub fn mark_headers(&mut self) {
        self.clock.mark_headers();
    }

    pub fn mark_first_byte(&mut self) {
        self.clock.mark_first_byte();
    }

    pub fn mark_first_model_event(&mut self) {
        self.clock.mark_first_model_event();
    }

    /// Record a failed attempt that WILL be retried (one record per actual
    /// send), with the usage the provider reported for it, if any. `code`
    /// must be a static literal or `http_<status>`. The next attempt starts
    /// at [`Self::restart_clock`], when it is sent.
    #[allow(clippy::too_many_arguments)]
    pub fn attempt_failed(
        &mut self,
        class: RetryClass,
        delay: Duration,
        http_status: Option<u16>,
        provider_request_id: Option<TraceId>,
        code: &str,
        usage: Option<UsageMeta>,
    ) {
        if self.settled() {
            return;
        }
        self.write_telemetry(
            Terminal::Retry,
            provider_request_id.as_ref(),
            None,
            usage.as_ref(),
        );
        if let Some(t) = self.tracer.as_mut() {
            t.attempt_failed_with_usage(
                self.clock,
                class,
                delay,
                http_status,
                provider_request_id,
                code,
                usage,
            );
        }
        self.phase = Phase::AwaitingRetry;
    }

    /// Final record: request completed. Every finalizer is a no-op once the
    /// attempt is settled, so error paths can never double-emit.
    pub fn finish_success(
        &mut self,
        http_status: Option<u16>,
        provider_request_id: Option<TraceId>,
        stop_reason: Option<StopReason>,
        usage: Option<UsageMeta>,
    ) {
        if self.settled() {
            return;
        }
        self.clock.mark_stream_end();
        self.write_telemetry(
            Terminal::Completed,
            provider_request_id.as_ref(),
            stop_reason,
            usage.as_ref(),
        );
        self.phase = Phase::Finished;
        if let Some(t) = self.tracer.take() {
            t.finish(
                self.clock,
                http_status,
                provider_request_id,
                stop_reason,
                usage,
                TurnOutcome::Completed,
            );
        }
    }

    /// Finish a canceled attempt without a provider request ID (0.13.0 API).
    pub fn finish_canceled(&mut self, http_status: Option<u16>, usage: Option<UsageMeta>) {
        self.finish_canceled_with_id(http_status, None, usage);
    }

    /// Final record: request canceled mid-attempt, with the provider request
    /// id and usage observed before the cancel. Canceled during retry
    /// backoff, no attempt is in flight (the retried one is already
    /// recorded, the next was never sent): nothing more is written.
    pub fn finish_canceled_with_id(
        &mut self,
        http_status: Option<u16>,
        provider_request_id: Option<TraceId>,
        usage: Option<UsageMeta>,
    ) {
        if self.settled() {
            self.phase = Phase::Finished;
            return;
        }
        self.clock.mark_stream_end();
        self.write_telemetry(
            Terminal::Canceled,
            provider_request_id.as_ref(),
            None,
            usage.as_ref(),
        );
        self.phase = Phase::Finished;
        if let Some(t) = self.tracer.take() {
            t.finish(
                self.clock,
                http_status,
                provider_request_id,
                None,
                usage,
                TurnOutcome::Canceled,
            );
        }
    }

    /// Final record: terminal provider/transport failure, with the usage the
    /// provider reported for it, if any. `code` must be a static literal or
    /// `http_<status>` — never raw provider text.
    pub fn finish_failed(
        &mut self,
        code: &str,
        http_status: Option<u16>,
        provider_request_id: Option<TraceId>,
        usage: Option<UsageMeta>,
    ) {
        if self.settled() {
            return;
        }
        self.clock.mark_stream_end();
        self.write_telemetry(
            Terminal::Failed,
            provider_request_id.as_ref(),
            None,
            usage.as_ref(),
        );
        self.phase = Phase::Finished;
        if let Some(t) = self.tracer.take() {
            let terminal = t.failed_terminal(code);
            t.finish(
                self.clock,
                http_status,
                provider_request_id,
                None,
                usage,
                terminal,
            );
        }
    }
}

impl Drop for StreamAttempt {
    /// A safety net, not a code path: an attempt that entered its response
    /// stream owes its telemetry record even when an early return skipped
    /// every finalizer. (Its trace record is left to the transport, as on
    /// every route.)
    fn drop(&mut self) {
        if self.phase == Phase::Streaming {
            self.clock.mark_stream_end();
            self.write_telemetry(Terminal::Dropped, None, None, None);
        }
    }
}

#[cfg(test)]
mod attachment_capture_tests {
    use super::*;
    use std::sync::Arc;
    #[test]
    fn lowered_document_capture_is_visibly_withheld_using_canonical_provenance() {
        let temp = tempfile::tempdir().unwrap();
        let capture = Arc::new(super::super::controls::ContentCapture::new(
            temp.path().to_path_buf(),
        ));
        let trace = TraceContext::disabled().with_content_capture(capture);
        let messages = vec![Arc::new(serde_json::json!({"role":"user","content":[
            {"type":"document","title":"private.txt","source":{"type":"text","media_type":"text/plain","data":"FILE_SENTINEL"}}
        ]}))];
        capture_request_content(
            &trace,
            &TraceId::new("capture-test").unwrap(),
            br#"{"input":"FILE_SENTINEL"}"#,
            &messages,
        );
        assert_eq!(trace.degraded_records(), 1);
        assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 0);
    }
}

#[cfg(test)]
mod provider_request_id_tests {
    use super::provider_request_id_from_headers;
    use reqwest::header::{HeaderMap, HeaderValue};

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for &(name, value) in pairs {
            map.insert(name, HeaderValue::from_static(value));
        }
        map
    }

    fn id(pairs: &[(&'static str, &'static str)]) -> Option<String> {
        provider_request_id_from_headers(&headers(pairs)).map(|id| id.as_str().to_string())
    }

    #[test]
    fn reads_chatgpt_openai_and_anthropic_shaped_request_ids() {
        let uuid = "7f3c2a10-5b1e-4c3d-9e8f-0a1b2c3d4e5f";
        assert_eq!(id(&[("x-oai-request-id", uuid)]).as_deref(), Some(uuid));
        assert_eq!(
            id(&[("x-request-id", "req_81fc6971e264431a")]).as_deref(),
            Some("req_81fc6971e264431a")
        );
        assert_eq!(
            id(&[("request-id", "req_011C")]).as_deref(),
            Some("req_011C")
        );
        assert_eq!(id(&[]), None);
    }

    #[test]
    fn the_first_valid_id_wins_and_hostile_values_are_dropped() {
        assert_eq!(
            id(&[
                ("request-id", "c"),
                ("x-request-id", "b"),
                ("x-oai-request-id", "a")
            ])
            .as_deref(),
            Some("a")
        );
        assert_eq!(
            id(&[
                ("x-oai-request-id", "bad id; rm -rf"),
                ("x-request-id", "b")
            ])
            .as_deref(),
            Some("b")
        );
        assert_eq!(id(&[("x-oai-request-id", "bad id")]), None);
    }
}
