//! The OpenAI-compatible transports write `api-log.jsonl` telemetry records
//! the way the Anthropic transport does: one per attempt that reached the
//! model's stream, through the session's writer, keyed by the same provider
//! request id the request trace records (the join key telemetry readers use),
//! with usage in the record's own meaning (`input` = uncached input only).
//! Loopback servers only, no real network.

use super::{CollectingTraceSink, TraceContext};
use crate::runtime::openai::catalog::CodexRequestRole;
use crate::runtime::openai::stream::{call_codex_stream_inner, call_oai_stream_inner};
use crate::runtime::openai::types::ProviderConfig;
use crate::runtime::telemetry::openai::OpenAiRequestTelemetry;
use crate::runtime::telemetry::{
    ContextRecord, TelemetryWriter, WriterOptions, DEFAULT_MAX_FILE_BYTES, DEFAULT_MAX_GENERATIONS,
};
use crate::StreamEvent;
use agent_core::auth::{
    AccessToken, BrokerError, CredentialBroker, LocalBroker, ProxyByteStream, ProxyRequest,
    ProxyResponse,
};
use async_trait::async_trait;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::post as axum_post;
use axum::Router;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// chatgpt.com's request-id header and value shape (a UUID).
pub(super) const CODEX_REQUEST_ID: &str = "7f3c2a10-5b1e-4c3d-9e8f-0a1b2c3d4e5f";

/// A Codex reply whose usage has a cached slice and reasoning tokens:
/// `input_tokens` 1000 INCLUDES the 900 cached; `output_tokens` 17 INCLUDES
/// the 9 reasoning tokens (OpenAI counts and bills them as output).
const CODEX_SSE_CACHED: &str = concat!(
    "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hello\"}\n\n",
    "data: {\"type\":\"response.completed\",\"response\":{\"usage\":{",
    "\"input_tokens\":1000,\"input_tokens_details\":{\"cached_tokens\":900},",
    "\"output_tokens\":17,\"output_tokens_details\":{\"reasoning_tokens\":9}}}}\n\n",
    "data: [DONE]\n\n",
);

const CHAT_SSE_CACHED: &str = concat!(
    "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"hi\"}}]}\n\n",
    "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
    "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":3,",
    "\"prompt_tokens_details\":{\"cached_tokens\":2}}}\n\n",
    "data: [DONE]\n\n",
);

/// One canned reply: status, extra headers, body.
pub(super) type Reply = (u16, &'static [(&'static str, &'static str)], &'static str);

/// Answers the `n`th POST to `path` with `replies[n]` (the last one repeats).
pub(super) async fn spawn_stub(path: &'static str, replies: Vec<Reply>) -> String {
    let hits = Arc::new(AtomicUsize::new(0));
    let app = Router::new().route(
        path,
        axum_post(move || {
            let hits = Arc::clone(&hits);
            let replies = replies.clone();
            async move {
                let n = hits.fetch_add(1, Ordering::SeqCst).min(replies.len() - 1);
                let (status, headers, body) = replies[n];
                let mut response = (
                    StatusCode::from_u16(status).unwrap(),
                    [(
                        "content-type",
                        if status == 200 {
                            "text/event-stream"
                        } else {
                            "application/json"
                        },
                    )],
                    body,
                )
                    .into_response();
                for &(name, value) in headers {
                    response
                        .headers_mut()
                        .insert(name, axum::http::HeaderValue::from_static(value));
                }
                response
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

/// A session writer onto a temp `api-log.jsonl`, the trace sink the request
/// trace goes to, and the session's trace context.
pub(super) struct Session {
    writer: TelemetryWriter,
    api_log: PathBuf,
    pub(super) sink: Arc<CollectingTraceSink>,
    pub(super) trace: TraceContext,
    _tmp: tempfile::TempDir,
}

pub(super) fn session() -> Session {
    let tmp = tempfile::TempDir::new().unwrap();
    let api_log = tmp.path().join("api-log.jsonl");
    let writer = TelemetryWriter::new(WriterOptions {
        telemetry_path: Some(api_log.clone()),
        trace_path: Some(tmp.path().join("request-trace.jsonl")),
        capacity: 64,
        max_file_bytes: DEFAULT_MAX_FILE_BYTES,
        max_generations: DEFAULT_MAX_GENERATIONS,
        write_delay: None,
        write_gate: None,
    })
    .with_session(Some("20261216-050000-abcd".to_string()));
    let sink = CollectingTraceSink::new();
    let trace = TraceContext::with_sink(sink.clone())
        .with_key_path(tmp.path().join("trace").join("digest.key"));
    Session {
        writer,
        api_log,
        sink,
        trace,
        _tmp: tmp,
    }
}

impl Session {
    /// The per-request context the runtime routes an OpenAI-family request
    /// with when its telemetry is on.
    pub(super) fn request_trace(&self, model: &str) -> TraceContext {
        self.trace
            .clone()
            .with_request_telemetry(Arc::new(OpenAiRequestTelemetry {
                writer: self.writer.clone(),
                model: model.to_string(),
                thinking: Some("medium".to_string()),
                context: ContextRecord {
                    messages: 1,
                    tools: 0,
                    system_bytes: 6,
                    breakpoints: Vec::new(),
                },
                keepwarm: false,
                compaction: false,
                worker: false,
                rollover: None,
            }))
    }

    /// Flush the writer and return every api-log record written.
    pub(super) fn api_log_records(&self) -> Vec<Value> {
        assert!(self.writer.shutdown(Duration::from_secs(5)).is_flushed());
        read_records(&self.api_log)
    }
}

fn read_records(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).expect("api-log line is JSON"))
        .collect()
}

pub(super) fn messages() -> Vec<crate::SharedMessage> {
    vec![Arc::new(
        json!({"role": "user", "content": [{"type": "text", "text": "hi"}]}),
    )]
}

fn fake_codex_token() -> String {
    let payload = json!({ "https://api.openai.com/auth": { "chatgpt_account_id": "acct_test" } });
    format!("h.{}.s", URL_SAFE_NO_PAD.encode(payload.to_string()))
}

pub(super) struct TokenOnlyBroker;

#[async_trait]
impl CredentialBroker for TokenOnlyBroker {
    async fn access_token(
        &self,
        _p: agent_core::auth::OAuthProviderId,
    ) -> Result<AccessToken, BrokerError> {
        Ok(AccessToken {
            token: fake_codex_token(),
            expires: u64::MAX,
        })
    }
    async fn proxy(&self, _request: ProxyRequest) -> Result<ProxyResponse, BrokerError> {
        Err(BrokerError::Denied("not used".into()))
    }
    async fn proxy_stream(&self, _request: ProxyRequest) -> Result<ProxyByteStream, BrokerError> {
        Err(BrokerError::Denied("not used".into()))
    }
    async fn anthropic_usage(&self) -> Result<Value, BrokerError> {
        Err(BrokerError::Denied("not used".into()))
    }
    async fn capabilities(&self) -> Result<Vec<agent_core::auth::ProviderStatus>, BrokerError> {
        Ok(vec![])
    }
}

async fn drive_codex(upstream: &str, trace: &TraceContext, max_retries: u32) {
    let cfg = ProviderConfig {
        base_url: upstream.to_string(),
        model: "gpt-5.6-sol".to_string(),
        provider: "openai-codex".to_string(),
    };
    let broker: Arc<dyn CredentialBroker> = Arc::new(TokenOnlyBroker);
    let (tx, _rx) = mpsc::unbounded_channel::<StreamEvent>();
    call_codex_stream_inner(
        &cfg,
        &reqwest::Client::new(),
        &broker,
        &[],
        &Some("system".to_string()),
        &messages(),
        &tx,
        None,
        None,
        agent_core::reasoning::ReasoningLevel::Medium,
        CodexRequestRole::Foreground,
        Default::default(),
        &CancellationToken::new(),
        max_retries,
        trace,
    )
    .await
    .expect("codex fixture must succeed");
}

const CODEX_OK: Reply = (
    200,
    &[("x-oai-request-id", CODEX_REQUEST_ID)],
    CODEX_SSE_CACHED,
);
/// An HTTP error: no model stream, so no telemetry record.
const CODEX_503: Reply = (503, &[("x-oai-request-id", "failed-attempt")], "{}");
/// Chat Completions through the broker: no response headers reach us.
const CHAT_OK: Reply = (200, &[], CHAT_SSE_CACHED);

#[tokio::test]
async fn a_codex_attempt_writes_one_record_keyed_like_its_trace() {
    let upstream = spawn_stub("/codex/responses", vec![CODEX_OK]).await;
    let s = session();
    let model = "openai-codex/gpt-5.6-sol";

    drive_codex(&upstream, &s.request_trace(model), 0).await;

    let records = s.api_log_records();
    assert_eq!(records.len(), 1, "one attempt, one record: {records:?}");
    let r = &records[0];
    // Keyed by chatgpt.com's request id — the id the trace records too.
    assert_eq!(r["request_id"], CODEX_REQUEST_ID);
    let traces = s.sink.records();
    assert_eq!(traces.len(), 1);
    let t = &traces[0];
    assert_eq!(
        t.outcome.provider_request_id.as_ref().map(|id| id.as_str()),
        Some(CODEX_REQUEST_ID)
    );
    // Correlated with that trace record, and stamped like an Anthropic one.
    assert_eq!(r["runtime_session_id"], t.session_id.as_str());
    assert_eq!(r["turn_id"], t.turn_id.as_str());
    assert_eq!(r["trace_request_id"], t.request_id.as_str());
    assert_eq!(r["session_id"], "20261216-050000-abcd");
    assert_eq!(r["model"], model);
    assert_eq!(r["thinking"], "medium");
    assert_eq!(r["attempt"], 1);
    assert!(r["ts"].as_u64().unwrap() > 0);
    assert!(r["ttft_ms"].is_u64(), "first model event observed: {r}");
    assert!(r["total_ms"].is_u64());
    assert_eq!(r["context"]["messages"], 1);
    assert_eq!(r["context"]["breakpoints"], json!([]));
    // Not observed on this transport: absent, never invented.
    for absent in [
        "msg_id",
        "effort",
        "stop_reason",
        "ratelimit",
        "cache_diag",
        "refusal_retries_used",
        "worker",
        "keepwarm",
        "compaction",
    ] {
        assert!(r.get(absent).is_none(), "{absent} must be absent: {r}");
    }
}

/// OpenAI usage counts the cached slice inside `input_tokens`; the record's
/// `input` is uncached input only (Anthropic semantics), so 1000 in with 900
/// cached is 100 input + 900 cache read, and cost is priced from those.
#[tokio::test]
async fn codex_usage_is_recorded_uncached_input_plus_cache_read() {
    let upstream = spawn_stub("/codex/responses", vec![CODEX_OK]).await;
    let s = session();
    let model = "openai-codex/gpt-5.6-sol";

    drive_codex(&upstream, &s.request_trace(model), 0).await;

    let records = s.api_log_records();
    assert_eq!(records.len(), 1, "{records:?}");
    let usage = &records[0]["usage"];
    assert_eq!(usage["input"], 100);
    assert_eq!(usage["cache_read"], 900);
    assert_eq!(usage["cache_write"], 0);
    assert_eq!(usage["output"], 17, "reasoning tokens stay in output");
    assert_eq!(usage["hit_pct"], 90.0);
    assert!(usage.get("cache_write_5m").is_none() && usage.get("cache_write_1h").is_none());
    let want = agent_core::pricing::calculate_cost(model, 100, 17, 900, 0);
    let cost = records[0]["cost_usd"].as_f64().expect("cost recorded");
    assert!((cost - want).abs() < 1e-12, "${cost} != ${want}");
}

/// Like the Anthropic transport: an attempt that ended on an HTTP error
/// status gets no record; the attempt that streamed is numbered by send.
#[tokio::test]
async fn a_codex_retry_writes_only_the_streamed_attempt_numbered_by_send() {
    let upstream = spawn_stub("/codex/responses", vec![CODEX_503, CODEX_OK]).await;
    let s = session();

    drive_codex(&upstream, &s.request_trace("openai-codex/gpt-5.6-sol"), 1).await;

    let records = s.api_log_records();
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["attempt"], 2);
    assert_eq!(records[0]["request_id"], CODEX_REQUEST_ID);
}

/// Chat Completions through the broker: no response headers reach this
/// process, so no provider request id (the trace has none either); the
/// trace correlation ids still identify the record. `prompt_tokens` includes
/// the cached slice, as on Responses.
#[tokio::test]
async fn a_chat_completions_attempt_writes_one_record() {
    let upstream = spawn_stub("/chat/completions", vec![CHAT_OK]).await;
    let s = session();
    let model = "local/test-model";
    let cfg = ProviderConfig {
        base_url: upstream.clone(),
        model: "test-model".to_string(),
        provider: "local".to_string(),
    };
    let broker: Arc<dyn CredentialBroker> = Arc::new(LocalBroker::with_local_base_url(
        reqwest::Client::new(),
        upstream,
    ));
    let (tx, _rx) = mpsc::unbounded_channel::<StreamEvent>();
    call_oai_stream_inner(
        &cfg,
        &broker,
        &[],
        &Some("system".to_string()),
        &messages(),
        &tx,
        None,
        None,
        0,
        agent_core::reasoning::ReasoningLevel::Medium,
        &CancellationToken::new(),
        &s.request_trace(model),
        true,
        false,
        0,
    )
    .await
    .expect("chat fixture must succeed");

    let records = s.api_log_records();
    assert_eq!(records.len(), 1, "{records:?}");
    let r = &records[0];
    assert!(r.get("request_id").is_none(), "{r}");
    assert_eq!(
        r["trace_request_id"],
        s.sink.records()[0].request_id.as_str()
    );
    assert_eq!(r["model"], model);
    assert_eq!(r["stop_reason"], "end_turn");
    assert_eq!(r["usage"]["input"], 8);
    assert_eq!(r["usage"]["cache_read"], 2);
    assert_eq!(r["usage"]["output"], 3);
}

/// No request-telemetry handle (telemetry off, or no session writer): the
/// request is traced as before and no record is written.
#[tokio::test]
async fn without_the_handle_nothing_is_written() {
    let upstream = spawn_stub("/codex/responses", vec![CODEX_OK]).await;
    let s = session();

    drive_codex(&upstream, &s.trace, 0).await;

    assert!(s.api_log_records().is_empty());
    assert_eq!(s.sink.records().len(), 1, "still traced");
}
