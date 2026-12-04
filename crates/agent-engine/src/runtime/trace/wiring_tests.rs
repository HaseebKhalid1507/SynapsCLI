//! Task 8 wiring tests: the Anthropic transport emits one schema-valid
//! `synaps-request-trace/1` record per actual attempt, with wire metadata
//! computed from the exact bytes the loopback server received.
//!
//! All fixtures are local loopback servers — no real network. Timing
//! assertions use tolerant lower bounds against independently delayed
//! stages.

use super::{CollectingTraceSink, RequestTrace, StopReason, TraceContext};
use crate::runtime::api::{ApiMethods, ApiOptions};
use crate::runtime::telemetry::TelemetryLevel;
use crate::runtime::types::AuthState;
use crate::{LlmEvent, StreamEvent, ToolRegistry};
use agent_core::TurnOutcome;
use axum::body::Bytes;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post as axum_post;
use axum::Router;
use reqwest::Client;
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, RwLock};
use tokio_util::sync::CancellationToken;

const SENTINEL: &str = "TRACE_SENTINEL_0badc0de_never_persist";

const SSE_SUCCESS: &str = concat!(
    "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_01\",\"type\":\"message\",",
    "\"role\":\"assistant\",\"content\":[],\"model\":\"claude-sonnet-4-5\",\"stop_reason\":null,",
    "\"stop_sequence\":null,\"usage\":{\"input_tokens\":10,\"output_tokens\":0,",
    "\"cache_creation_input_tokens\":0,\"cache_read_input_tokens\":0}}}\n\n",
    "data: {\"type\":\"content_block_start\",\"index\":0,",
    "\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
    "data: {\"type\":\"content_block_delta\",\"index\":0,",
    "\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n\n",
    "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
    "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",",
    "\"stop_sequence\":null},\"usage\":{\"input_tokens\":10,\"output_tokens\":1,",
    "\"cache_creation_input_tokens\":0,\"cache_read_input_tokens\":0}}\n\n",
    "data: {\"type\":\"message_stop\"}\n\n",
);

type CapturedBodies = Arc<Mutex<Vec<Vec<u8>>>>;

fn sse_response() -> Response {
    (
        StatusCode::OK,
        [
            ("content-type", "text/event-stream"),
            ("request-id", "req_stub_abc123"),
        ],
        SSE_SUCCESS.to_string(),
    )
        .into_response()
}

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

/// Loopback Anthropic stub: the first `fail_statuses.len()` POSTs answer
/// with those statuses (`retry-after: 0` so tests stay fast), then SSE
/// success. Captures every received body byte-exactly.
async fn spawn_stub(fail_statuses: Vec<u16>) -> (String, CapturedBodies, Arc<AtomicUsize>) {
    let bodies: CapturedBodies = Arc::new(Mutex::new(Vec::new()));
    let hits = Arc::new(AtomicUsize::new(0));
    let bodies_c = Arc::clone(&bodies);
    let hits_c = Arc::clone(&hits);
    let app = Router::new().route(
        "/v1/messages",
        axum_post(move |body: Bytes| {
            let bodies = Arc::clone(&bodies_c);
            let hits = Arc::clone(&hits_c);
            let fail_statuses = fail_statuses.clone();
            async move {
                bodies.lock().unwrap().push(body.to_vec());
                let n = hits.fetch_add(1, Ordering::SeqCst);
                match fail_statuses.get(n) {
                    Some(&status) => (
                        StatusCode::from_u16(status).unwrap(),
                        [("retry-after", "0")],
                        "{\"type\":\"error\",\"error\":{\"type\":\"api_error\"}}".to_string(),
                    )
                        .into_response(),
                    None => sse_response(),
                }
            }
        }),
    );
    (serve(app).await, bodies, hits)
}

struct Harness {
    sink: Arc<CollectingTraceSink>,
    options: ApiOptions,
    key_path: std::path::PathBuf,
    _tmp: tempfile::TempDir,
}

fn harness(base_url: String) -> Harness {
    let tmp = tempfile::TempDir::new().unwrap();
    let key_path = tmp.path().join("trace").join("digest.key");
    let sink = CollectingTraceSink::new();
    let options = ApiOptions {
        anthropic_base_url: Some(base_url),
        trace: TraceContext::with_sink(sink.clone()).with_key_path(key_path.clone()),
        ..Default::default()
    };
    Harness {
        sink,
        options,
        key_path,
        _tmp: tmp,
    }
}

fn auth() -> Arc<RwLock<AuthState>> {
    Arc::new(RwLock::new(AuthState {
        auth_token: "sk-test".into(),
        auth_type: "api_key".into(),
        refresh_token: None,
        token_expires: Some(9_999_999_999_999),
        auth_file_mtime: None,
        bound_credential: None,
    }))
}

async fn drive_stream(
    options: &ApiOptions,
    max_retries: u32,
    cancel: &CancellationToken,
) -> crate::error::Result<serde_json::Value> {
    let (tx, _rx) = mpsc::unbounded_channel::<StreamEvent>();
    drive_stream_with_events(options, max_retries, cancel, tx).await
}

/// `drive_stream` with a caller-owned event channel, for tests that must
/// react to what the client has actually observed (never to a timer).
async fn drive_stream_with_events(
    options: &ApiOptions,
    max_retries: u32,
    cancel: &CancellationToken,
    tx: mpsc::UnboundedSender<StreamEvent>,
) -> crate::error::Result<serde_json::Value> {
    drive_stream_full(options, max_retries, cancel, tx, TelemetryLevel::Off).await
}

/// `drive_stream_with_events` at an explicit telemetry level.
async fn drive_stream_full(
    options: &ApiOptions,
    max_retries: u32,
    cancel: &CancellationToken,
    tx: mpsc::UnboundedSender<StreamEvent>,
    level: TelemetryLevel,
) -> crate::error::Result<serde_json::Value> {
    drive_stream_as(
        options,
        max_retries,
        cancel,
        tx,
        level,
        "claude-haiku-4-5",
        0,
        agent_core::reasoning::ReasoningLevel::Adaptive,
    )
    .await
}

/// `drive_stream_full` for a given model and thinking level.
#[allow(clippy::too_many_arguments)]
async fn drive_stream_as(
    options: &ApiOptions,
    max_retries: u32,
    cancel: &CancellationToken,
    tx: mpsc::UnboundedSender<StreamEvent>,
    level: TelemetryLevel,
    model: &str,
    thinking_budget: u32,
    reasoning: agent_core::reasoning::ReasoningLevel,
) -> crate::error::Result<serde_json::Value> {
    let client = Client::new();
    let tools = ToolRegistry::new();
    let messages = vec![Arc::new(json!({
        "role": "user",
        "content": format!("{SENTINEL} hello"),
    }))];
    ApiMethods::call_api_stream_inner(
        &auth(),
        &client,
        model,
        &tools,
        &Some(format!("system {SENTINEL}")),
        thinking_budget,
        reasoning,
        &messages,
        tx,
        cancel,
        max_retries,
        0,
        options,
        level,
    )
    .await
}

/// Every record must round-trip through serde (schema validity) and must
/// never contain the raw content sentinel.
fn assert_schema_valid_and_content_free(records: &[RequestTrace]) {
    for record in records {
        let json = serde_json::to_string(record).expect("record serializes");
        assert!(
            !json.contains(SENTINEL),
            "raw content leaked into serialized trace: {json}"
        );
        let back: RequestTrace = serde_json::from_str(&json).expect("record re-validates on read");
        assert_eq!(&back, record, "record must round-trip deterministically");
    }
}

fn expected_wire_digest(key_path: &std::path::Path, bytes: &[u8]) -> super::ComponentDigest {
    let key = super::load_or_create_digest_key_at(key_path).expect("test key loads");
    super::keyed_digest(&key, super::DigestDomain::Wire, bytes)
}

// ─── Success ────────────────────────────────────────────────────────────────

#[tokio::test]
async fn success_emits_one_record_with_exact_wire_digest() {
    let (url, bodies, _hits) = spawn_stub(vec![]).await;
    let h = harness(url);

    drive_stream(&h.options, 0, &CancellationToken::new())
        .await
        .expect("success fixture must succeed");

    let records = h.sink.records();
    assert_eq!(records.len(), 1, "success must emit exactly one record");
    let r = &records[0];
    assert_schema_valid_and_content_free(&records);

    assert_eq!(r.attempt, 1);
    assert!(r.outcome.retries.is_empty());
    assert_eq!(r.outcome.terminal, TurnOutcome::Completed);
    assert_eq!(r.outcome.http_status, Some(200));
    assert_eq!(r.outcome.stop_reason, Some(StopReason::EndTurn));
    assert_eq!(
        r.outcome.provider_request_id.as_ref().map(|id| id.as_str()),
        Some("req_stub_abc123"),
        "provider request id from response headers"
    );
    let usage = r.outcome.usage.expect("usage observed from stream");
    assert_eq!(usage.input_tokens, Some(10));
    assert_eq!(usage.output_tokens, Some(1));
    assert_eq!(r.model.provider(), "anthropic");
    assert_eq!(r.endpoint.path(), "/v1/messages");
    assert_eq!(r.anatomy.message_count, 1);

    // The exact-bytes contract (spec §6.2): digest + length of the bytes
    // the SERVER received, not any re-serialization.
    let received = bodies.lock().unwrap();
    assert_eq!(received.len(), 1);
    let wire = r.wire.as_ref().expect("wire metadata populated");
    assert_eq!(wire.byte_len, received[0].len() as u64);
    assert_eq!(wire.digest, expected_wire_digest(&h.key_path, &received[0]));
}

// ─── Terminal failure ───────────────────────────────────────────────────────

#[tokio::test]
async fn non_retryable_failure_emits_one_terminal_record() {
    // 400 is non-retryable: exactly one attempt, one record.
    let (url, _bodies, hits) = spawn_stub(vec![400, 400, 400]).await;
    let h = harness(url);

    let err = drive_stream(&h.options, 3, &CancellationToken::new()).await;
    assert!(err.is_err(), "400 must surface as a typed failure");
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    let records = h.sink.records();
    assert_eq!(records.len(), 1, "failure must emit exactly one record");
    assert_schema_valid_and_content_free(&records);
    let r = &records[0];
    assert_eq!(r.attempt, 1);
    assert_eq!(r.outcome.http_status, Some(400));
    match &r.outcome.terminal {
        TurnOutcome::ProviderFailed { code, .. } => assert_eq!(code, "http_400"),
        other => panic!("expected ProviderFailed terminal, got {other:?}"),
    }
    assert!(r.outcome.timings.headers_ms.is_some());
    assert!(r.outcome.usage.is_none(), "no fabricated usage on failure");
}

// ─── Retry: one record per actual attempt ───────────────────────────────────

#[tokio::test]
async fn retry_emits_one_record_per_attempt_with_shared_request_id() {
    let (url, bodies, hits) = spawn_stub(vec![500]).await;
    let h = harness(url);

    drive_stream(&h.options, 2, &CancellationToken::new())
        .await
        .expect("retry fixture must eventually succeed");
    assert_eq!(hits.load(Ordering::SeqCst), 2);

    let records = h.sink.records();
    assert_eq!(records.len(), 2, "one record per actual attempt");
    assert_schema_valid_and_content_free(&records);

    let (first, second) = (&records[0], &records[1]);
    assert_eq!(
        first.request_id, second.request_id,
        "attempts of one request share its request id"
    );
    assert_eq!(first.attempt, 1);
    assert_eq!(second.attempt, 2);

    // First attempt: failed, no retries listed yet (attempt == retries+1).
    assert!(first.outcome.retries.is_empty());
    match &first.outcome.terminal {
        TurnOutcome::ProviderFailed { code, .. } => assert_eq!(code, "http_500"),
        other => panic!("expected ProviderFailed on attempt 1, got {other:?}"),
    }
    assert_eq!(first.outcome.http_status, Some(500));

    // Second attempt: carries the prior failed try, terminal success.
    assert_eq!(second.outcome.retries.len(), 1);
    assert_eq!(second.outcome.retries[0].attempt, 1);
    assert_eq!(
        second.outcome.retries[0].class,
        super::RetryClass::ServerError
    );
    assert_eq!(second.outcome.terminal, TurnOutcome::Completed);

    // Both attempts sent identical bytes; both records carry their digest.
    let received = bodies.lock().unwrap();
    assert_eq!(received[0], received[1], "retries resend identical bytes");
    for r in &records {
        let wire = r.wire.as_ref().expect("wire populated on every attempt");
        assert_eq!(wire.byte_len, received[0].len() as u64);
        assert_eq!(wire.digest, expected_wire_digest(&h.key_path, &received[0]));
    }
}

/// A Cloudflare 520 (seen live, failed for good before) retries like a 5xx
/// and succeeds on the next attempt, classed as a server error.
#[tokio::test]
async fn cloudflare_520_is_retried_and_the_next_attempt_succeeds() {
    let (url, _bodies, hits) = spawn_stub(vec![520]).await;
    let h = harness(url);

    drive_stream(&h.options, 2, &CancellationToken::new())
        .await
        .expect("a 520 must be retried");
    assert_eq!(hits.load(Ordering::SeqCst), 2, "one 520, then success");

    let records = h.sink.records();
    assert_eq!(records.len(), 2, "one record per actual attempt");
    assert_eq!(records[0].outcome.http_status, Some(520));
    assert_eq!(records[1].outcome.retries.len(), 1);
    assert_eq!(
        records[1].outcome.retries[0].class,
        super::RetryClass::ServerError
    );
    assert_eq!(records[1].outcome.terminal, TurnOutcome::Completed);
}

// ─── Cancellation ───────────────────────────────────────────────────────────

#[tokio::test]
async fn cancellation_mid_stream_emits_one_canceled_record() {
    // Stream that never finishes: message_start, then endless SSE pings.
    let app = Router::new().route(
        "/v1/messages",
        axum_post(|| async {
            let first = Bytes::from(
                "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_02\",\
                 \"usage\":{\"input_tokens\":5,\"output_tokens\":0,\
                 \"cache_creation_input_tokens\":0,\"cache_read_input_tokens\":0}}}\n\n",
            );
            let stream = futures::stream::unfold(0u64, move |i| {
                let first = first.clone();
                async move {
                    if i == 0 {
                        return Some((Ok::<_, std::convert::Infallible>(first), 1));
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    Some((Ok(Bytes::from(": ping\n\n")), i + 1))
                }
            });
            Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "text/event-stream")
                .body(axum::body::Body::from_stream(stream))
                .unwrap()
        }),
    );
    let url = serve(app).await;
    let h = harness(url);

    // Cancel on an observed event, not a wall-clock timer: `ResponseStart`
    // is sent only after a 2xx response opened the stream, so the cancel is
    // guaranteed to land mid-stream. A timer could fire before or during
    // the send on a loaded runner, which legitimately emits no record.
    let cancel = CancellationToken::new();
    let (tx, mut rx) = mpsc::unbounded_channel::<StreamEvent>();
    let canceler = cancel.clone();
    tokio::spawn(async move {
        while let Some(event) = rx.recv().await {
            if matches!(event, StreamEvent::Llm(LlmEvent::ResponseStart)) {
                canceler.cancel();
                break;
            }
        }
    });

    let result = tokio::time::timeout(
        Duration::from_secs(30),
        drive_stream_with_events(&h.options, 0, &cancel, tx),
    )
    .await
    .expect("stream never opened: no ResponseStart observed");
    assert!(result.is_ok(), "cancellation is not an error: {result:?}");

    let records = h.sink.records();
    assert_eq!(
        records.len(),
        1,
        "cancellation must emit exactly one record"
    );
    assert_schema_valid_and_content_free(&records);
    let r = &records[0];
    assert_eq!(r.outcome.terminal, TurnOutcome::Canceled);
    assert_eq!(r.attempt, 1);
    assert!(r.outcome.timings.stream_end_ms.is_some());
    assert!(
        r.outcome.stop_reason.is_none(),
        "no stop reason was observed — must stay absent"
    );
}

/// Follow-up evidence, not fixed here: `trace::emit` promises one record per
/// actual transport attempt (one HTTP send), but a cancel that lands while
/// awaiting response headers — after the server has received the full body —
/// currently returns `Err(Canceled)` from `await_or_cancel(.. send ..)` with
/// no record (`api.rs`, `call_api_stream_inner`).
#[tokio::test]
#[ignore = "known gap: cancel while awaiting headers emits no record (follow-up)"]
async fn cancellation_while_awaiting_headers_emits_one_canceled_record() {
    let received = Arc::new(tokio::sync::Notify::new());
    let received_c = Arc::clone(&received);
    let app = Router::new().route(
        "/v1/messages",
        axum_post(move |_body: Bytes| {
            let received = Arc::clone(&received_c);
            async move {
                // The whole request body is in: the send happened. Never
                // answer, so the client sits waiting for headers.
                received.notify_one();
                std::future::pending::<()>().await;
                StatusCode::OK
            }
        }),
    );
    let h = harness(serve(app).await);
    let cancel = CancellationToken::new();
    let canceler = cancel.clone();
    tokio::spawn(async move {
        received.notified().await;
        canceler.cancel();
    });

    let result = tokio::time::timeout(Duration::from_secs(30), drive_stream(&h.options, 0, &cancel))
        .await
        .expect("server never received the request");
    assert!(
        matches!(result, Err(crate::error::RuntimeError::Canceled)),
        "{result:?}"
    );
    let records = h.sink.records();
    assert_eq!(
        records.len(),
        1,
        "a sent attempt canceled before headers must still be recorded"
    );
    assert_eq!(records[0].outcome.terminal, TurnOutcome::Canceled);
    assert!(records[0].outcome.timings.headers_ms.is_none());
}

// ─── Timing buckets ─────────────────────────────────────────────────────────

#[tokio::test]
async fn timing_buckets_from_independently_delayed_stages() {
    // As long as S3's delays (`tests/support/phase2/cases/privacy.rs`): the
    // strict ordering below carries the distinct-buckets claim alone, and a
    // client stalled for a whole stage observes two stages in the same
    // millisecond.
    const STAGE_MS: u64 = 250;
    const SLACK_MS: u64 = 20;
    let app = Router::new().route(
        "/v1/messages",
        axum_post(|| async {
            // Stage 1: delay headers.
            tokio::time::sleep(Duration::from_millis(STAGE_MS)).await;
            let stream = futures::stream::unfold(0u8, |i| async move {
                match i {
                    // Stage 2: delay first body byte (a non-event comment).
                    0 => {
                        tokio::time::sleep(Duration::from_millis(STAGE_MS)).await;
                        Some((
                            Ok::<_, std::convert::Infallible>(Bytes::from(": warmup\n\n")),
                            1,
                        ))
                    }
                    // Stage 3: delay first model event.
                    1 => {
                        tokio::time::sleep(Duration::from_millis(STAGE_MS)).await;
                        Some((Ok(Bytes::from(SSE_SUCCESS)), 2))
                    }
                    _ => None,
                }
            });
            Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "text/event-stream")
                .body(axum::body::Body::from_stream(stream))
                .unwrap()
        }),
    );
    let url = serve(app).await;
    let h = harness(url);

    drive_stream(&h.options, 0, &CancellationToken::new())
        .await
        .expect("delayed fixture must succeed");

    let records = h.sink.records();
    assert_eq!(records.len(), 1);
    let t = records[0].outcome.timings;
    let headers = t.headers_ms.expect("headers stage observed");
    let first_byte = t.first_byte_ms.expect("first byte stage observed");
    let first_event = t.first_model_event_ms.expect("first model event observed");
    let end = t.stream_end_ms.expect("stream end observed");

    // Lower bounds are CUMULATIVE from send start, never a gap between two
    // client observations. The server's delays run back to back, so stage k
    // cannot be observed before k * STAGE_MS, however the threads are
    // scheduled. A gap bound (`first_byte >= headers + delay`) does not hold
    // under load: the server arms its next delay when it has sent a stage,
    // and a client that is scheduled late observes that stage late, which
    // eats into the gap (seen: headers 132 ms, first byte 162 ms).
    assert!(
        headers >= STAGE_MS - SLACK_MS,
        "headers carry the header delay: {headers}ms"
    );
    assert!(
        first_byte >= 2 * STAGE_MS - SLACK_MS,
        "first byte carries the header and body delays: {headers} → {first_byte}"
    );
    assert!(
        first_event >= 3 * STAGE_MS - SLACK_MS,
        "first model event carries all three delays: {first_byte} → {first_event}"
    );
    // Distinct buckets: one observation recorded for two stages fails here.
    assert!(
        headers < first_byte && first_byte < first_event,
        "three distinct observations: {headers} / {first_byte} / {first_event}"
    );
    assert!(end >= first_event, "stream end ordered last");
    assert!(t.send_start_unix_ms.is_some());
}

// ─── Key I/O failure never affects the request ──────────────────────────────

#[tokio::test]
async fn key_failure_degrades_trace_but_never_the_request() {
    let (url, _bodies, _hits) = spawn_stub(vec![]).await;
    let tmp = tempfile::TempDir::new().unwrap();
    // Plant a regular FILE where the key's parent directory must go — key
    // creation cannot succeed.
    let blocker = tmp.path().join("blocker");
    std::fs::write(&blocker, b"not a dir").unwrap();
    let sink = CollectingTraceSink::new();
    let trace = TraceContext::with_sink(sink.clone()).with_key_path(blocker.join("digest.key"));
    let options = ApiOptions {
        anthropic_base_url: Some(url),
        trace: trace.clone(),
        ..Default::default()
    };

    drive_stream(&options, 0, &CancellationToken::new())
        .await
        .expect("key I/O failure must never fail the request");

    let records = sink.records();
    assert_eq!(records.len(), 1, "record still emitted, degraded");
    assert_schema_valid_and_content_free(&records);
    let r = &records[0];
    assert!(
        r.wire.is_none(),
        "no digest key → no wire digest, never fake"
    );
    assert!(r.system_segments.is_empty());
    assert_eq!(r.outcome.terminal, TurnOutcome::Completed);
    assert!(trace.degraded_records() >= 1, "degradation is counted");
}

// ─── Compaction path: call_api_simple ───────────────────────────────────────

#[tokio::test]
async fn compaction_call_api_simple_emits_one_record_from_exact_bytes() {
    let bodies: CapturedBodies = Arc::new(Mutex::new(Vec::new()));
    let bodies_c = Arc::clone(&bodies);
    let app = Router::new().route(
        "/v1/messages",
        axum_post(move |body: Bytes| {
            let bodies = Arc::clone(&bodies_c);
            async move {
                bodies.lock().unwrap().push(body.to_vec());
                (
                    StatusCode::OK,
                    [("content-type", "application/json")],
                    json!({
                        "content": [{"type": "text", "text": "summary"}],
                        "stop_reason": "end_turn",
                        "usage": {"input_tokens": 3, "output_tokens": 1}
                    })
                    .to_string(),
                )
            }
        }),
    );
    let url = serve(app).await;
    let h = harness(url);

    let client = Client::new();
    let messages = vec![Arc::new(json!({
        "role": "user",
        "content": format!("{SENTINEL} compact this"),
    }))];
    let text = ApiMethods::call_api_simple(
        &auth(),
        &client,
        "claude-haiku-4-5",
        &format!("summarize {SENTINEL}"),
        0,
        agent_core::reasoning::ReasoningLevel::Adaptive,
        &messages,
        0,
        &h.options,
        Default::default(),
    )
    .await
    .expect("compaction call must succeed");
    assert_eq!(text, "summary");

    let records = h.sink.records();
    assert_eq!(records.len(), 1, "compaction is traced too");
    assert_schema_valid_and_content_free(&records);
    let r = &records[0];
    assert_eq!(r.outcome.terminal, TurnOutcome::Completed);
    let received = bodies.lock().unwrap();
    let wire = r.wire.as_ref().expect("wire populated");
    assert_eq!(wire.byte_len, received[0].len() as u64);
    assert_eq!(wire.digest, expected_wire_digest(&h.key_path, &received[0]));
}

// ─── Task 11: slow persistence must not delay the model turn ────────────────

/// Loopback request through a `TraceContext` whose sink is the production
/// bounded writer (`WriterTraceSink`) whose storage is stuck: its worker waits
/// on a gate this test holds closed for the whole turn (capacity 1). The model
/// turn must complete anyway; queue overflow is counted, never propagated.
/// (Spec §6.5.) No wall clock: if the request path waited on the writer, the
/// turn could never finish while the gate is closed, and the hang guard fires.
#[tokio::test]
async fn slow_writer_sink_does_not_delay_model_turn() {
    use crate::runtime::telemetry::{TelemetryWriter, WriteGate, WriterOptions, WriterTraceSink};

    let (url, _bodies, hits) = spawn_stub(vec![]).await;
    let tmp = tempfile::TempDir::new().unwrap();
    let gate = WriteGate::closed();
    let writer = TelemetryWriter::new(WriterOptions {
        telemetry_path: Some(tmp.path().join("synaps/api-log.jsonl")),
        trace_path: Some(tmp.path().join("synaps/request-trace.jsonl")),
        capacity: 1,
        write_gate: Some(gate.clone()),
        ..WriterOptions::default()
    });
    // Saturate: the worker takes one job and blocks on the gate, the queue
    // holds one more, so this request's records hit a full writer.
    for _ in 0..4 {
        writer.enqueue_telemetry(crate::runtime::telemetry::TelemetryRecord::default());
    }
    let options = ApiOptions {
        anthropic_base_url: Some(url),
        trace: TraceContext::with_sink(Arc::new(WriterTraceSink::new(writer.clone())))
            .with_key_path(tmp.path().join("trace").join("digest.key")),
        ..Default::default()
    };

    // Hang guard only, not a performance bound.
    tokio::time::timeout(
        Duration::from_secs(30),
        drive_stream(&options, 0, &CancellationToken::new()),
    )
    .await
    .expect("the turn waited on the stuck writer")
    .expect("stream must succeed while storage is stuck");

    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert!(writer.stats().dropped > 0, "overflow was counted, not blocked");
    // Bounded shutdown even while the worker is stuck: the gate is still
    // closed, so nothing can have flushed.
    let out = writer.shutdown(Duration::from_millis(100));
    assert!(!out.is_flushed());
    gate.open(); // release the worker thread
}

// ─── Subagent telemetry: worker requests are marked in api-log.jsonl ────────

/// Telemetry on, one loopback request per role, both through one writer. The
/// worker's record carries `"worker":true`; the foreground record has no
/// `worker` key at all, so existing api-log readers see no change.
#[tokio::test]
async fn api_log_marks_worker_requests() {
    use crate::runtime::openai::catalog::CodexRequestRole;
    use crate::runtime::telemetry::{TelemetryWriter, WriterOptions};

    let (url, _bodies, hits) = spawn_stub(vec![]).await;
    let tmp = tempfile::TempDir::new().unwrap();
    let log = tmp.path().join("synaps/api-log.jsonl");
    let writer = TelemetryWriter::new(WriterOptions {
        telemetry_path: Some(log.clone()),
        trace_path: Some(tmp.path().join("synaps/request-trace.jsonl")),
        ..WriterOptions::default()
    });
    for role in [CodexRequestRole::Foreground, CodexRequestRole::Worker] {
        let options = ApiOptions {
            anthropic_base_url: Some(url.clone()),
            telemetry: Some(writer.clone()),
            codex_request_role: role,
            ..Default::default()
        };
        let (tx, _rx) = mpsc::unbounded_channel::<StreamEvent>();
        drive_stream_full(
            &options,
            0,
            &CancellationToken::new(),
            tx,
            TelemetryLevel::Basic,
        )
        .await
        .expect("stub stream succeeds");
    }
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    assert!(writer.shutdown(Duration::from_secs(10)).is_flushed());

    let records: Vec<serde_json::Value> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(records.len(), 2, "one record per request");
    assert!(records[0].get("worker").is_none(), "{}", records[0]);
    assert_eq!(records[1]["worker"], json!(true), "{}", records[1]);
}

// ─── api-log.jsonl: the thinking level of a request ─────────────────────────

/// A record names the thinking level the request was made at, and the
/// `effort` it carried: read from the body that went out, so the log cannot
/// say one thing while the wire carried another. A request that carries no
/// effort (adaptive, or a model that takes a token budget) has no `effort`
/// key; the level is still recorded.
#[tokio::test]
async fn api_log_records_the_thinking_level_and_the_effort_sent() {
    use crate::runtime::telemetry::{TelemetryWriter, WriterOptions};
    use agent_core::reasoning::ReasoningLevel;

    let (url, bodies, _hits) = spawn_stub(vec![]).await;
    let tmp = tempfile::TempDir::new().unwrap();
    let log = tmp.path().join("synaps/api-log.jsonl");
    let writer = TelemetryWriter::new(WriterOptions {
        telemetry_path: Some(log.clone()),
        trace_path: Some(tmp.path().join("synaps/request-trace.jsonl")),
        ..WriterOptions::default()
    });
    let options = ApiOptions {
        anthropic_base_url: Some(url),
        telemetry: Some(writer.clone()),
        ..Default::default()
    };
    // (model, legacy budget, level, effort expected on the wire)
    let cases = [
        ("claude-opus-4-7", 4096, ReasoningLevel::High, Some("high")),
        ("claude-opus-4-7", 0, ReasoningLevel::Adaptive, None),
        ("claude-sonnet-4-6", 4096, ReasoningLevel::Medium, None),
    ];
    for (model, budget, level, _) in cases {
        let (tx, _rx) = mpsc::unbounded_channel::<StreamEvent>();
        drive_stream_as(
            &options,
            0,
            &CancellationToken::new(),
            tx,
            TelemetryLevel::Basic,
            model,
            budget,
            level,
        )
        .await
        .expect("stub stream succeeds");
    }
    assert!(writer.shutdown(Duration::from_secs(10)).is_flushed());

    let records: Vec<serde_json::Value> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let sent: Vec<serde_json::Value> = bodies
        .lock()
        .unwrap()
        .iter()
        .map(|b| serde_json::from_slice(b).unwrap())
        .collect();
    assert_eq!(records.len(), cases.len(), "one record per request");
    assert_eq!(sent.len(), cases.len());
    for (i, (model, _, level, effort)) in cases.iter().enumerate() {
        let (record, body) = (&records[i], &sent[i]);
        assert_eq!(record["thinking"], json!(level.as_str()), "{model}: {record}");
        assert_eq!(
            record.get("effort").and_then(|v| v.as_str()),
            *effort,
            "{model} at {level}: {record}"
        );
        assert_eq!(
            record.get("effort"),
            body.get("output_config").and_then(|c| c.get("effort")),
            "the record's effort is the body's: {record}"
        );
    }
}

// ─── api-log.jsonl: TTFT, correlation ids and cost ───────────────────────────

const PERSISTED_ID: &str = "20261028-045932-eb8e";

/// Drive one request with telemetry on (trace into `h.sink`, api-log into a
/// temp file) and return the single api-log record.
async fn one_api_log_record(h: &Harness) -> serde_json::Value {
    one_api_log_record_with_retries(h, 0).await
}

async fn one_api_log_record_with_retries(h: &Harness, max_retries: u32) -> serde_json::Value {
    use crate::runtime::telemetry::{TelemetryWriter, WriterOptions};
    let log = h._tmp.path().join("synaps/api-log.jsonl");
    let writer = TelemetryWriter::new(WriterOptions {
        telemetry_path: Some(log.clone()),
        trace_path: Some(h._tmp.path().join("synaps/request-trace.jsonl")),
        ..WriterOptions::default()
    });
    // As `Runtime::request_telemetry` hands it out: stamped with the
    // persisted conversation id.
    let options = ApiOptions {
        telemetry: Some(writer.with_session(Some(PERSISTED_ID.to_string()))),
        ..h.options.clone()
    };
    let (tx, _rx) = mpsc::unbounded_channel::<StreamEvent>();
    let _ = drive_stream_full(
        &options,
        max_retries,
        &CancellationToken::new(),
        tx,
        TelemetryLevel::Basic,
    )
    .await;
    assert!(writer.shutdown(Duration::from_secs(10)).is_flushed());
    let text = std::fs::read_to_string(&log).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 1, "one api-log record per request: {text}");
    serde_json::from_str(lines[0]).unwrap()
}

/// The api-log tells a cache-preserving compaction request from a turn:
/// its record, and no other, carries `"compaction": true`. (Its
/// `usage.cache_read` is then the history that was not paid for as fresh
/// input.)
#[tokio::test]
async fn api_log_marks_a_cache_preserving_compaction_request() {
    use crate::runtime::telemetry::{TelemetryWriter, WriterOptions};
    let app = Router::new().route("/v1/messages", axum_post(|| async { sse_response() }));
    let h = harness(serve(app).await);
    let log = h._tmp.path().join("synaps/api-log.jsonl");
    let writer = TelemetryWriter::new(WriterOptions {
        telemetry_path: Some(log.clone()),
        ..WriterOptions::default()
    });
    // The turn before: an accepted request stamps its cache identity.
    let cell = Arc::new(crate::runtime::keepwarm::CacheAnchorCell::default());
    let turn = ApiOptions {
        telemetry: Some(writer.clone()),
        cache_anchor: Some(Arc::clone(&cell)),
        ..h.options.clone()
    };
    let drive = |options: ApiOptions| async move {
        let (tx, _rx) = mpsc::unbounded_channel::<StreamEvent>();
        drive_stream_full(&options, 0, &CancellationToken::new(), tx, TelemetryLevel::Basic)
            .await
            .expect("request");
    };
    drive(turn.clone()).await;
    drive(ApiOptions {
        // The harness sends the turn's own messages again: only the cache
        // identity is compared here (an empty prefix leads any history).
        compaction: Some(crate::runtime::api::CompactionRequest::expecting(
            crate::runtime::keepwarm::CachedPrefix::of(
                cell.prefix().expect("stamped").identity,
                &[],
            ),
        )),
        ..turn
    })
    .await;
    assert!(writer.shutdown(Duration::from_secs(10)).is_flushed());
    let text = std::fs::read_to_string(&log).unwrap();
    let records: Vec<serde_json::Value> =
        text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(records.len(), 2, "{text}");
    assert!(records[0].get("compaction").is_none(), "a turn: {}", records[0]);
    assert_eq!(records[1]["compaction"], true, "{}", records[1]);
}

/// Regression: `ttft_ms` was measured from an instant taken AFTER the
/// response headers arrived, and Anthropic sends `message_start` with the
/// headers, so 44.5K of 44.9K live records read `"ttft_ms":0` while the
/// trace showed ~480 ms. With the headers delayed by STAGE_MS, TTFT must
/// cover that delay, equal the trace record's `first_model_event_ms`, and
/// never exceed `total_ms`.
#[tokio::test]
async fn api_log_ttft_is_measured_from_send_and_matches_the_trace() {
    const STAGE_MS: u64 = 80;
    const TOL_MS: u64 = 60;
    let app = Router::new().route(
        "/v1/messages",
        axum_post(|| async {
            tokio::time::sleep(Duration::from_millis(STAGE_MS)).await;
            sse_response()
        }),
    );
    let h = harness(serve(app).await);
    let record = one_api_log_record(&h).await;

    let ttft = record["ttft_ms"].as_u64().expect("ttft_ms present");
    let total = record["total_ms"].as_u64().unwrap();
    assert!(ttft >= TOL_MS, "TTFT covers the header delay: {record}");
    assert!(ttft <= total, "TTFT within the request: {record}");

    let traces = h.sink.records();
    assert_eq!(traces.len(), 1);
    let trace = &traces[0];
    assert_eq!(
        Some(ttft),
        trace.outcome.timings.first_model_event_ms,
        "api-log TTFT is the trace first_model_event_ms"
    );
    // `session_id` is the persisted conversation id; the trace's runtime
    // session id rides as `runtime_session_id`.
    assert_eq!(record["session_id"], PERSISTED_ID);
    assert_eq!(record["runtime_session_id"], trace.session_id.as_str());
    assert_eq!(record["turn_id"], trace.turn_id.as_str());
    assert_eq!(record["trace_request_id"], trace.request_id.as_str());
    assert!(trace.session_id.as_str().starts_with("session-"));
    assert!(trace.turn_id.as_str().starts_with("turn-"));
    // Cost from agent_core::pricing over the record's own usage.
    let expected = agent_core::pricing::calculate_cost(
        "claude-haiku-4-5",
        record["usage"]["input"].as_u64().unwrap(),
        record["usage"]["output"].as_u64().unwrap(),
        0,
        0,
    );
    let cost = record["cost_usd"].as_f64().expect("cost_usd present");
    assert!(cost > 0.0 && (cost - expected).abs() < 1e-12, "{record}");
    // Foreground: no worker identity fields.
    for key in [
        "worker",
        "worker_agent",
        "worker_handle",
        "parent_session_id",
        "parent_runtime_session_id",
    ] {
        assert!(record.get(key).is_none(), "{key}: {record}");
    }
}

/// A stream that ends without a single model event has no TTFT: the field
/// is absent (never `0`), and with no usage there is no cost either.
#[tokio::test]
async fn api_log_omits_ttft_and_cost_when_no_event_arrived() {
    let app = Router::new().route(
        "/v1/messages",
        axum_post(|| async {
            (
                StatusCode::OK,
                [("content-type", "text/event-stream")],
                ": keepalive\n\n".to_string(),
            )
                .into_response()
        }),
    );
    let h = harness(serve(app).await);
    let record = one_api_log_record(&h).await;
    assert!(record.get("ttft_ms").is_none(), "{record}");
    assert!(record.get("cost_usd").is_none(), "{record}");
    assert_eq!(record["session_id"], PERSISTED_ID, "{record}");
    assert!(record["runtime_session_id"].is_string(), "{record}");
}

/// Each attempt restarts the clock at its own send: after a 529 (itself
/// slow, then a 1 s `retry-after` backoff) the successful attempt's TTFT
/// covers only its own header delay, never attempt 1 or the backoff.
#[tokio::test]
async fn api_log_ttft_after_a_retry_excludes_the_failed_attempt_and_the_backoff() {
    const FAIL_MS: u64 = 300;
    const OK_MS: u64 = 80;
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_c = Arc::clone(&hits);
    let app = Router::new().route(
        "/v1/messages",
        axum_post(move || {
            let hits = Arc::clone(&hits_c);
            async move {
                if hits.fetch_add(1, Ordering::SeqCst) == 0 {
                    tokio::time::sleep(Duration::from_millis(FAIL_MS)).await;
                    (
                        StatusCode::from_u16(529).unwrap(),
                        [("retry-after", "1")],
                        "{\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\"}}".to_string(),
                    )
                        .into_response()
                } else {
                    tokio::time::sleep(Duration::from_millis(OK_MS)).await;
                    sse_response()
                }
            }
        }),
    );
    let h = harness(serve(app).await);
    let record = one_api_log_record_with_retries(&h, 3).await;
    assert_eq!(hits.load(Ordering::SeqCst), 2, "one 529, then success");

    assert_eq!(record["attempt"], 2, "{record}");
    let ttft = record["ttft_ms"].as_u64().expect("ttft_ms present");
    let total = record["total_ms"].as_u64().unwrap();
    assert!(ttft >= OK_MS - 20, "covers attempt 2's own header delay: {record}");
    assert!(ttft < FAIL_MS, "excludes attempt 1 ({FAIL_MS} ms) and the 1 s backoff: {record}");
    assert!(total < 1000, "total_ms is attempt 2's too: {record}");
    let traces = h.sink.records();
    assert_eq!(traces.len(), 2, "one trace record per attempt");
    assert_eq!(Some(ttft), traces[1].outcome.timings.first_model_event_ms);
    assert_eq!(record["trace_request_id"], traces[1].request_id.as_str(), "attempts share the request id");
    assert_eq!(record["attempt"], traces[1].attempt, "the join key's attempt matches the trace's");
    assert_eq!(traces[0].attempt, 1);
}
