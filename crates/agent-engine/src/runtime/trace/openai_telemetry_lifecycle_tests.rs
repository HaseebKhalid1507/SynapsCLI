//! The unhappy paths of an OpenAI-compatible attempt's telemetry record
//! (`api-log.jsonl`) and its request-trace record, through the real
//! transports: Codex over loopback HTTP, Chat Completions and broker
//! Responses (xAI) over a scripted broker.
//!
//! - An attempt that **entered the response stream** gets exactly one
//!   record, however it ended: completed, failed, cut short, empty, or
//!   canceled before its first event. An HTTP error status gets none.
//! - Usage the provider reported is **never dropped**: a failed, incomplete
//!   or retried attempt records what it was billed for.
//! - Finalizing attempt N never finalizes the same clock again as N+1: a
//!   cancel during retry backoff (no next send) writes nothing more.
//! - OpenAI cache writes are their own bucket (`cache_write`), out of
//!   ordinary input, priced at the model's write price.

use super::openai_telemetry_tests::{
    messages, session, spawn_stub, Reply, TokenOnlyBroker, CODEX_REQUEST_ID,
};
use super::TraceContext;
use crate::runtime::openai::catalog::CodexRequestRole;
use crate::runtime::openai::stream::{
    call_codex_stream_inner, call_oai_stream_inner, call_xai_responses_stream_inner,
};
use crate::runtime::openai::types::ProviderConfig;
use crate::{LlmEvent, SessionEvent, StreamEvent};
use agent_core::auth::{
    AccessToken, BrokerError, CredentialBroker, ProxyByteStream, ProxyRequest, ProxyResponse,
};
use agent_core::TurnOutcome;
use async_trait::async_trait;
use axum::routing::post as axum_post;
use axum::Router;
use futures::StreamExt;
use serde_json::Value;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

type Outcome = Result<Value, Box<dyn std::error::Error + Send + Sync>>;

const CODEX_MODEL: &str = "openai-codex/gpt-5.6-sol";

// ── Fixtures ─────────────────────────────────────────────────────────────────

const RESPONSES_DELTA: &str =
    "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hello\"}\n\n";

/// The model started answering, then the stream ended with no terminal
/// event: a retryable `stream_error`.
const RESPONSES_CUT_SHORT: &str = RESPONSES_DELTA;

/// Terminal failures that still report usage (1000 in, 900 of them cached,
/// 17 out): the attempt was billed, so its record must say so.
const CODEX_INCOMPLETE_WITH_USAGE: &str = concat!(
    "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hello\"}\n\n",
    "data: {\"type\":\"response.incomplete\",\"response\":{",
    "\"incomplete_details\":{\"reason\":\"max_output_tokens\"},",
    "\"usage\":{\"input_tokens\":1000,\"input_tokens_details\":{\"cached_tokens\":900},",
    "\"output_tokens\":17}}}\n\n",
);
const CODEX_FAILED_WITH_USAGE: &str = concat!(
    "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hello\"}\n\n",
    "data: {\"type\":\"response.failed\",\"response\":{",
    "\"error\":{\"type\":\"server_error\",\"code\":\"server_error\"},",
    "\"usage\":{\"input_tokens\":1000,\"input_tokens_details\":{\"cached_tokens\":900},",
    "\"output_tokens\":17}}}\n\n",
);

/// Completed, billed (500 in, 3 out), but no usable output: retried as
/// `responses_empty`.
const CODEX_EMPTY_COMPLETED: &str = concat!(
    "data: {\"type\":\"response.completed\",\"response\":{\"usage\":",
    "{\"input_tokens\":500,\"output_tokens\":3}}}\n\n",
);

const CODEX_COMPLETED: &str = concat!(
    "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hello\"}\n\n",
    "data: {\"type\":\"response.completed\",\"response\":{\"usage\":",
    "{\"input_tokens\":40,\"output_tokens\":2}}}\n\n",
);

/// GPT-5.6+ usage with cache writes (the prompt-caching guide's second
/// request): of 15 000 input tokens, 12 000 were read from the cache and
/// 3 000 written to it, so none was ordinary input.
const CODEX_WITH_CACHE_WRITES: &str = concat!(
    "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hello\"}\n\n",
    "data: {\"type\":\"response.completed\",\"response\":{\"usage\":{",
    "\"input_tokens\":15000,",
    "\"input_tokens_details\":{\"cached_tokens\":12000,\"cache_write_tokens\":3000},",
    "\"output_tokens\":100}}}\n\n",
);

const CODEX_HEADERS: &[(&str, &str)] = &[("x-oai-request-id", CODEX_REQUEST_ID)];

/// A 200 Codex reply carrying chatgpt.com's request-id header.
fn codex(body: &'static str) -> Reply {
    (200, CODEX_HEADERS, body)
}

const CHAT_DELTA: &str =
    "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"hi\"}}]}\n\n";
const CHAT_USAGE: &str = concat!(
    "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":3,",
    "\"prompt_tokens_details\":{\"cached_tokens\":2}}}\n\n",
);

// ── Drivers ──────────────────────────────────────────────────────────────────

/// One scripted `proxy_stream` reply: its chunks (`Err` = a broker transport
/// error mid-stream), then EOF, or a stream that stays open forever.
#[derive(Clone)]
struct Script {
    chunks: Vec<Result<&'static str, &'static str>>,
    hang: bool,
}

fn ends(chunks: &[Result<&'static str, &'static str>]) -> Script {
    Script {
        chunks: chunks.to_vec(),
        hang: false,
    }
}

fn hangs(chunks: &[Result<&'static str, &'static str>]) -> Script {
    Script {
        chunks: chunks.to_vec(),
        hang: true,
    }
}

/// A broker that answers each `proxy_stream` with the next script.
struct ScriptedBroker(Mutex<VecDeque<Script>>, crate::auth::AccountSelector);

fn scripted(scripts: Vec<Script>) -> Arc<dyn CredentialBroker> {
    scripted_for_account(scripts, "auto")
}

fn scripted_for_account(scripts: Vec<Script>, slot: &str) -> Arc<dyn CredentialBroker> {
    Arc::new(ScriptedBroker(
        Mutex::new(scripts.into()),
        crate::auth::AccountSelector::parse(slot).unwrap(),
    ))
}

#[async_trait]
impl CredentialBroker for ScriptedBroker {
    fn account_selector(&self, _: crate::auth::OAuthProviderId) -> crate::auth::AccountSelector {
        self.1.clone()
    }

    async fn access_token(
        &self,
        _p: agent_core::auth::OAuthProviderId,
    ) -> Result<AccessToken, BrokerError> {
        Err(BrokerError::Denied("not used".into()))
    }
    async fn proxy(&self, _request: ProxyRequest) -> Result<ProxyResponse, BrokerError> {
        Err(BrokerError::Denied("not used".into()))
    }
    async fn proxy_stream(&self, _request: ProxyRequest) -> Result<ProxyByteStream, BrokerError> {
        let script = self
            .0
            .lock()
            .unwrap()
            .pop_front()
            .expect("a scripted reply per send");
        let head = futures::stream::iter(script.chunks.into_iter().map(|chunk| match chunk {
            Ok(text) => Ok(bytes::Bytes::from_static(text.as_bytes())),
            Err(message) => Err(BrokerError::Transport(message.to_string())),
        }));
        let stream: ProxyByteStream = if script.hang {
            Box::pin(head.chain(futures::stream::pending()))
        } else {
            Box::pin(head)
        };
        Ok(stream)
    }
    async fn anthropic_usage(&self) -> Result<Value, BrokerError> {
        Err(BrokerError::Denied("not used".into()))
    }
    async fn capabilities(&self) -> Result<Vec<agent_core::auth::ProviderStatus>, BrokerError> {
        Ok(vec![])
    }
}

/// The event channel a request streams to, and the task collecting what it
/// streamed (returned once the sender is dropped). When `cancel_at` is given,
/// the request is canceled at the first event it matches: an observed point
/// in the request's life, never a wall-clock timer.
fn events(
    cancel: &CancellationToken,
    cancel_at: Option<fn(&StreamEvent) -> bool>,
) -> (
    mpsc::UnboundedSender<StreamEvent>,
    tokio::task::JoinHandle<Vec<StreamEvent>>,
) {
    let (tx, mut rx) = mpsc::unbounded_channel::<StreamEvent>();
    let canceler = cancel.clone();
    let collector = tokio::spawn(async move {
        let mut seen = Vec::new();
        while let Some(event) = rx.recv().await {
            if cancel_at.is_some_and(|at| at(&event)) {
                canceler.cancel();
            }
            seen.push(event);
        }
        seen
    });
    (tx, collector)
}

/// Everything the request streamed, once it has finished.
async fn collected(
    tx: mpsc::UnboundedSender<StreamEvent>,
    collector: tokio::task::JoinHandle<Vec<StreamEvent>>,
) -> Vec<StreamEvent> {
    drop(tx);
    tokio::time::timeout(Duration::from_secs(5), collector)
        .await
        .expect("nothing else holds the event sender")
        .unwrap()
}

/// Retry backoff has begun: the attempt was finalized, the next is not sent.
fn retry_backoff(event: &StreamEvent) -> bool {
    matches!(event, StreamEvent::Session(SessionEvent::Retry(_)))
}

/// The response was accepted and its stream entered; nothing decoded yet.
fn stream_entered(event: &StreamEvent) -> bool {
    matches!(event, StreamEvent::Llm(LlmEvent::ResponseStart))
}

async fn within_deadline(fut: impl std::future::Future<Output = Outcome>) -> Outcome {
    tokio::time::timeout(Duration::from_secs(30), fut)
        .await
        .expect("the request must finish (cancel trigger never observed?)")
}

async fn drive_codex(
    upstream: &str,
    trace: &TraceContext,
    max_retries: u32,
    cancel_at: Option<fn(&StreamEvent) -> bool>,
) -> (Outcome, Vec<StreamEvent>) {
    drive_codex_round(upstream, trace, max_retries, cancel_at, Default::default()).await
}

async fn drive_codex_round(
    upstream: &str,
    trace: &TraceContext,
    max_retries: u32,
    cancel_at: Option<fn(&StreamEvent) -> bool>,
    policy: crate::runtime::openai::stream::CodexEmptyPolicy,
) -> (Outcome, Vec<StreamEvent>) {
    let cfg = ProviderConfig {
        base_url: upstream.to_string(),
        model: "gpt-5.6-sol".to_string(),
        provider: "openai-codex".to_string(),
    };
    let broker: Arc<dyn CredentialBroker> = Arc::new(TokenOnlyBroker);
    let cancel = CancellationToken::new();
    let (tx, collector) = events(&cancel, cancel_at);
    let outcome = within_deadline(call_codex_stream_inner(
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
        policy,
        &cancel,
        max_retries,
        trace,
    ))
    .await;
    (outcome, collected(tx, collector).await)
}

async fn drive_chat(
    broker: Arc<dyn CredentialBroker>,
    trace: &TraceContext,
    max_retries: u32,
    cancel_at: Option<fn(&StreamEvent) -> bool>,
) -> Outcome {
    let cfg = ProviderConfig {
        base_url: "http://unused.invalid".to_string(),
        model: "test-model".to_string(),
        provider: "local".to_string(),
    };
    let cancel = CancellationToken::new();
    let (tx, collector) = events(&cancel, cancel_at);
    let outcome = within_deadline(call_oai_stream_inner(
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
        &cancel,
        trace,
        true,
        false,
        max_retries,
    ))
    .await;
    collected(tx, collector).await;
    outcome
}

async fn drive_xai(
    broker: Arc<dyn CredentialBroker>,
    trace: &TraceContext,
    max_retries: u32,
    cancel_at: Option<fn(&StreamEvent) -> bool>,
) -> Outcome {
    let cfg = ProviderConfig {
        base_url: "https://api.x.ai/v1".to_string(),
        model: "grok-4.7".to_string(),
        provider: "xai-auth".to_string(),
    };
    let cancel = CancellationToken::new();
    let (tx, collector) = events(&cancel, cancel_at);
    let outcome = within_deadline(call_xai_responses_stream_inner(
        &cfg,
        &broker,
        &[],
        &Some("system".to_string()),
        &messages(),
        &tx,
        None,
        agent_core::reasoning::ReasoningLevel::Adaptive,
        &cancel,
        max_retries,
        trace,
        true,
    ))
    .await;
    collected(tx, collector).await;
    outcome
}

/// A Codex upstream that accepts the request (200, request id) and sends
/// `prefix`, then keeps the stream open forever.
async fn spawn_hanging_codex(prefix: &'static str) -> String {
    let app = Router::new().route(
        "/codex/responses",
        axum_post(move || async move {
            let body = futures::stream::iter([Ok::<_, std::io::Error>(bytes::Bytes::from_static(
                prefix.as_bytes(),
            ))])
            .chain(futures::stream::pending());
            axum::response::Response::builder()
                .status(200)
                .header("content-type", "text/event-stream")
                .header("x-oai-request-id", CODEX_REQUEST_ID)
                .body(axum::body::Body::from_stream(body))
                .unwrap()
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

fn usage_of(record: &Value) -> (u64, u64, u64, u64) {
    let u = &record["usage"];
    let n = |k: &str| {
        u[k].as_u64()
            .unwrap_or_else(|| panic!("usage.{k}: {record}"))
    };
    (n("input"), n("cache_read"), n("cache_write"), n("output"))
}

fn cost_of(record: &Value) -> f64 {
    record["cost_usd"]
        .as_f64()
        .unwrap_or_else(|| panic!("cost_usd: {record}"))
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-12
}

// ── Usage on failed, incomplete and retried attempts ────────────────────────

/// A billed failure is not a free call: `response.incomplete` and
/// `response.failed` both carry usage, and both records keep it, in the
/// telemetry record's meaning and as the provider's raw totals on the trace.
#[tokio::test]
async fn codex_failed_and_incomplete_responses_record_their_usage() {
    for body in [CODEX_INCOMPLETE_WITH_USAGE, CODEX_FAILED_WITH_USAGE] {
        let upstream = spawn_stub("/codex/responses", vec![codex(body)]).await;
        let s = session();

        let (outcome, _) = drive_codex(&upstream, &s.request_trace(CODEX_MODEL), 0, None).await;
        assert!(outcome.is_err(), "a terminal failure");

        let records = s.api_log_records();
        assert_eq!(records.len(), 1, "{body}: {records:?}");
        let r = &records[0];
        assert_eq!(usage_of(r), (100, 900, 0, 17), "{r}");
        assert!(close(
            cost_of(r),
            agent_core::pricing::calculate_cost(CODEX_MODEL, 100, 17, 900, 0)
        ));
        assert_eq!(r["request_id"], CODEX_REQUEST_ID);
        let traces = s.sink.records();
        assert_eq!(traces.len(), 1);
        let usage = traces[0].outcome.usage.as_ref().expect("trace keeps usage");
        assert_eq!(
            (
                usage.input_tokens,
                usage.cache_read_tokens,
                usage.output_tokens
            ),
            (Some(1000), Some(900), Some(17))
        );
    }
}

#[tokio::test]
async fn codex_overload_records_one_attempt_per_send_even_on_cancel() {
    const BUSY: &str = concat!(
        "data: {\"type\":\"error\",\"code\":\"server_is_overloaded\"}\n\n",
        "data: {\"type\":\"response.failed\",\"response\":{",
        "\"error\":{\"type\":\"service_unavailable_error\",\"code\":\"server_is_overloaded\"},",
        "\"usage\":{\"input_tokens\":12,\"output_tokens\":0}}}\n\n",
    );
    for cancel in [true, false] {
        let upstream =
            spawn_stub("/codex/responses", vec![codex(BUSY), codex(CODEX_COMPLETED)]).await;
        let s = session();
        let (outcome, _) = drive_codex(
            &upstream,
            &s.request_trace(CODEX_MODEL),
            1,
            cancel.then_some(retry_backoff),
        )
        .await;
        let traces = s.sink.records();
        assert!(matches!(
            &traces[0].outcome.terminal,
            TurnOutcome::ProviderFailed { code, .. } if code == "responses_capacity"
        ));
        if cancel {
            assert!(outcome.unwrap_err().to_string().contains("canceled"));
            assert_one_attempt(&s);
        } else {
            outcome.unwrap();
            let records = s.api_log_records();
            assert_eq!(records.len(), 2);
            assert_eq!(usage_of(&records[0]), (12, 0, 0, 0));
            assert_eq!(usage_of(&records[1]), (40, 0, 0, 2));
            assert_eq!(traces.len(), 2);
            assert_eq!(traces[0].request_id, traces[1].request_id);
            assert_eq!(traces[1].outcome.terminal, TurnOutcome::Completed);
            let retries = &traces[1].outcome.retries;
            assert_eq!(retries.len(), 1);
            assert_eq!(retries[0].class, super::RetryClass::Overloaded);
            assert_eq!(retries[0].delay_ms, 1000);
        }
    }
}

/// A completed-but-empty response is billed, then retried: its own record
/// (attempt 1) keeps that usage; the retry is attempt 2.
#[tokio::test]
async fn an_empty_completed_codex_response_that_is_retried_records_its_usage() {
    let upstream = spawn_stub(
        "/codex/responses",
        vec![codex(CODEX_EMPTY_COMPLETED), codex(CODEX_COMPLETED)],
    )
    .await;
    let s = session();

    let (outcome, _) = drive_codex(&upstream, &s.request_trace(CODEX_MODEL), 1, None).await;
    outcome.expect("the retry succeeds");

    let records = s.api_log_records();
    assert_eq!(records.len(), 2, "{records:?}");
    assert_eq!(records[0]["attempt"], 1);
    assert_eq!(usage_of(&records[0]), (500, 0, 0, 3));
    assert!(close(
        cost_of(&records[0]),
        agent_core::pricing::calculate_cost(CODEX_MODEL, 500, 3, 0, 0)
    ));
    assert_eq!(records[1]["attempt"], 2);
    assert_eq!(usage_of(&records[1]), (40, 0, 0, 2));
    let traces = s.sink.records();
    assert_eq!(traces.len(), 2);
    let first = traces[0]
        .outcome
        .usage
        .as_ref()
        .expect("retried attempt keeps usage");
    assert_eq!(
        (first.input_tokens, first.output_tokens),
        (Some(500), Some(3))
    );
}

#[tokio::test]
async fn codex_silent_completion_is_billed_once_but_terminal_errors_still_fail() {
    use crate::runtime::openai::stream::CodexEmptyPolicy::AllowSilence;
    for (reply, silent) in [
        (CODEX_EMPTY_COMPLETED, true),
        (CODEX_INCOMPLETE_WITH_USAGE, false),
        (CODEX_FAILED_WITH_USAGE, false),
        ("data: [DONE]\n\n", false),
    ] {
        let upstream = spawn_stub("/codex/responses", vec![codex(reply)]).await;
        let s = session();
        let (result, events) = drive_codex_round(
            &upstream,
            &s.request_trace(CODEX_MODEL),
            0,
            None,
            AllowSilence,
        )
        .await;
        assert_eq!(result.is_ok(), silent);
        assert!(!events.iter().any(retry_backoff));
        let traces = s.sink.records();
        assert_eq!(traces.len(), 1);
        assert_eq!(traces[0].outcome.terminal == TurnOutcome::Completed, silent);
        let records = s.api_log_records();
        assert_eq!(records.len(), 1);
        if silent {
            assert!(result.unwrap()["content"].as_array().unwrap().is_empty());
            assert_eq!(usage_of(&records[0]), (500, 0, 0, 3));
        }
    }
}

#[tokio::test]
async fn codex_empty_retry_can_be_canceled_and_keeps_only_billed_attempts() {
    for cancel in [true, false] {
        let upstream = spawn_stub(
            "/codex/responses",
            vec![
                codex(CODEX_EMPTY_COMPLETED),
                codex(CODEX_EMPTY_COMPLETED),
                codex(CODEX_COMPLETED),
            ],
        )
        .await;
        let s = session();
        let (result, events) = drive_codex(
            &upstream,
            &s.request_trace(CODEX_MODEL),
            10,
            cancel.then_some(retry_backoff),
        )
        .await;
        let error = result.unwrap_err().to_string();
        assert_eq!(error.contains("canceled"), cancel);
        assert_eq!(events.iter().filter(|ev| retry_backoff(ev)).count(), 1);
        let records = s.api_log_records();
        let traces = s.sink.records();
        assert_eq!(records.len(), if cancel { 1 } else { 2 });
        assert_eq!(traces.len(), records.len());
        for (record, trace) in records.iter().zip(&traces) {
            assert_eq!(usage_of(record), (500, 0, 0, 3));
            assert!(matches!(
                &trace.outcome.terminal,
                TurnOutcome::ProviderFailed { code, .. } if code == "responses_empty"
            ));
        }
    }
}

/// Chat Completions cut off after its usage chunk: the usage it reported
/// stays on the attempt's records, terminal or retried.
#[tokio::test]
async fn interrupted_chat_completions_after_a_usage_chunk_records_its_usage() {
    let cut = ends(&[Ok(CHAT_DELTA), Ok(CHAT_USAGE), Err("connection reset")]);
    let done = ends(&[
        Ok(CHAT_DELTA),
        Ok("data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n"),
        Ok("data: [DONE]\n\n"),
    ]);
    // Terminal: no retry budget.
    let s = session();
    let trace = s.request_trace("local/test-model");
    assert!(drive_chat(scripted(vec![cut.clone()]), &trace, 0, None)
        .await
        .is_err());
    let records = s.api_log_records();
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(usage_of(&records[0]), (8, 2, 0, 3));
    let usage = s.sink.records()[0]
        .outcome
        .usage
        .expect("trace keeps usage");
    assert_eq!(
        (usage.input_tokens, usage.cache_read_tokens),
        (Some(10), Some(2))
    );

    // Retried: attempt 1 keeps its usage; attempt 2 reported none.
    let s = session();
    let trace = s.request_trace("local/test-model");
    drive_chat(scripted(vec![cut, done]), &trace, 1, None)
        .await
        .expect("the retry succeeds");
    let records = s.api_log_records();
    assert_eq!(records.len(), 2, "{records:?}");
    assert_eq!(records[0]["attempt"], 1);
    assert_eq!(usage_of(&records[0]), (8, 2, 0, 3));
    assert_eq!(records[1]["attempt"], 2);
    let traces = s.sink.records();
    assert_eq!(traces.len(), 2);
    assert!(
        traces[0].outcome.usage.is_some(),
        "retried attempt keeps usage"
    );
}

// ── Cancel during retry backoff: no phantom attempt ─────────────────────────

fn assert_one_attempt(s: &super::openai_telemetry_tests::Session) -> Vec<Value> {
    let records = s.api_log_records();
    assert_eq!(records.len(), 1, "one send, one record: {records:?}");
    assert_eq!(records[0]["attempt"], 1);
    let traces = s.sink.records();
    assert_eq!(traces.len(), 1, "one send, one trace record");
    assert_eq!(traces[0].attempt, 1);
    assert!(
        !matches!(traces[0].outcome.terminal, TurnOutcome::Canceled),
        "attempt 1 failed (and was to be retried); no send was canceled"
    );
    records
}

#[tokio::test]
async fn cancel_during_codex_retry_backoff_writes_no_phantom_attempt() {
    let upstream = spawn_stub("/codex/responses", vec![codex(RESPONSES_CUT_SHORT)]).await;
    let s = session();

    let (outcome, _) = drive_codex(
        &upstream,
        &s.request_trace(CODEX_MODEL),
        2,
        Some(retry_backoff),
    )
    .await;
    assert!(outcome.unwrap_err().to_string().contains("canceled"));

    let records = assert_one_attempt(&s);
    assert_eq!(records[0]["request_id"], CODEX_REQUEST_ID);
}

#[tokio::test]
async fn cancel_during_chat_completions_retry_backoff_writes_no_phantom_attempt() {
    let s = session();
    let broker = scripted(vec![ends(&[Ok(CHAT_DELTA)])]);

    let outcome = drive_chat(
        broker,
        &s.request_trace("local/test-model"),
        2,
        Some(retry_backoff),
    )
    .await;
    assert!(outcome.unwrap_err().to_string().contains("canceled"));

    assert_one_attempt(&s);
}

#[tokio::test]
async fn cancel_during_broker_responses_retry_backoff_writes_no_phantom_attempt() {
    let s = session();
    let broker = scripted(vec![ends(&[Ok(RESPONSES_CUT_SHORT)])]);

    let outcome = drive_xai(
        broker,
        &s.request_trace("xai-auth/grok-4.7"),
        2,
        Some(retry_backoff),
    )
    .await;
    assert!(outcome.unwrap_err().to_string().contains("canceled"));

    assert_one_attempt(&s);
}

// ── Every attempt that entered the stream gets exactly one record ───────────

/// 200, then EOF before any event: the attempt reached the stream, so it has
/// a record, with no usage and no cost (unknown, not free).
#[tokio::test]
async fn a_codex_stream_that_ends_before_any_event_gets_one_record() {
    let upstream = spawn_stub("/codex/responses", vec![codex("")]).await;
    let s = session();

    let (outcome, _) = drive_codex(&upstream, &s.request_trace(CODEX_MODEL), 0, None).await;
    assert!(outcome.is_err());

    let records = s.api_log_records();
    assert_eq!(records.len(), 1, "{records:?}");
    let r = &records[0];
    assert_eq!(r["attempt"], 1);
    assert_eq!(r["request_id"], CODEX_REQUEST_ID);
    assert_eq!(usage_of(r), (0, 0, 0, 0));
    assert!(
        r.get("cost_usd").is_none() && r.get("ttft_ms").is_none(),
        "{r}"
    );
}

/// Canceled after the response was accepted, before its first model event:
/// one record, keyed by the provider request id the response carried (on
/// the trace too).
#[tokio::test]
async fn a_codex_stream_canceled_before_its_first_event_gets_one_record_with_its_request_id() {
    let upstream = spawn_hanging_codex("data: {\"type\":\"response.created\"}\n\n").await;
    let s = session();

    let (outcome, _) = drive_codex(
        &upstream,
        &s.request_trace(CODEX_MODEL),
        0,
        Some(stream_entered),
    )
    .await;
    assert!(outcome.unwrap_err().to_string().contains("canceled"));

    let records = s.api_log_records();
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["request_id"], CODEX_REQUEST_ID);
    assert!(records[0].get("cost_usd").is_none());
    let traces = s.sink.records();
    assert_eq!(traces.len(), 1);
    assert_eq!(traces[0].outcome.terminal, TurnOutcome::Canceled);
    assert_eq!(
        traces[0]
            .outcome
            .provider_request_id
            .as_ref()
            .map(|id| id.as_str()),
        Some(CODEX_REQUEST_ID)
    );
}

#[tokio::test]
async fn broker_streams_canceled_before_their_first_event_get_one_record() {
    let s = session();
    let outcome = drive_chat(
        scripted(vec![hangs(&[])]),
        &s.request_trace("local/test-model"),
        0,
        Some(stream_entered),
    )
    .await;
    assert!(outcome.unwrap_err().to_string().contains("canceled"));
    assert_eq!(s.api_log_records().len(), 1, "chat completions");

    let s = session();
    let outcome = drive_xai(
        scripted(vec![hangs(&[])]),
        &s.request_trace("xai-auth/grok-4.7"),
        0,
        Some(stream_entered),
    )
    .await;
    assert!(outcome.unwrap_err().to_string().contains("canceled"));
    assert_eq!(s.api_log_records().len(), 1, "broker responses");
}

// ── Cache writes ─────────────────────────────────────────────────────────────

/// `input_tokens_details.cache_write_tokens` is its own exclusive bucket:
/// out of ordinary input, into `cache_write` (no Anthropic TTL split), and
/// billed at the model's write price, 1.25× input for GPT-5.6 Sol. The trace
/// keeps the raw count; the session's usage event agrees with the record.
#[tokio::test]
async fn codex_cache_writes_are_their_own_bucket_at_the_write_price() {
    let upstream = spawn_stub("/codex/responses", vec![codex(CODEX_WITH_CACHE_WRITES)]).await;
    let s = session();

    let (outcome, seen) = drive_codex(&upstream, &s.request_trace(CODEX_MODEL), 0, None).await;
    outcome.expect("completed");

    let records = s.api_log_records();
    assert_eq!(records.len(), 1, "{records:?}");
    let r = &records[0];
    assert_eq!(usage_of(r), (0, 12_000, 3_000, 100), "{r}");
    assert!(
        r["usage"].get("cache_write_5m").is_none() && r["usage"].get("cache_write_1h").is_none(),
        "OpenAI writes are not Anthropic TTL buckets: {r}"
    );
    // 3 000 writes × $5 × 1.25 + 12 000 reads × $0.50 + 100 out × $30, per 1M.
    let want = 0.018_75 + 0.006 + 0.003;
    assert!(close(cost_of(r), want), "${} != ${want}", cost_of(r));
    let usage = s.sink.records()[0].outcome.usage.unwrap();
    assert_eq!(
        (
            usage.input_tokens,
            usage.cache_read_tokens,
            usage.cache_write_tokens
        ),
        (Some(15_000), Some(12_000), Some(3_000))
    );
    let session_usage: Vec<(u64, u64, u64)> = seen
        .iter()
        .filter_map(|e| match e {
            StreamEvent::Session(SessionEvent::Usage {
                input_tokens,
                cache_read_input_tokens,
                cache_creation_input_tokens,
                ..
            }) => Some((
                *input_tokens,
                *cache_read_input_tokens,
                *cache_creation_input_tokens,
            )),
            _ => None,
        })
        .collect();
    assert_eq!(session_usage, vec![(0, 12_000, 3_000)]);
}

// ── No guessed cost ──────────────────────────────────────────────────────────

/// A route `agent_core::pricing` has no price for (a local model) records
/// its usage but no `cost_usd`: the Sonnet fallback is a guess, and
/// `pricing::has_list_price` callers that must not guess omit it.
#[tokio::test]
async fn an_unpriced_route_records_usage_but_no_cost() {
    let s = session();
    let done = ends(&[
        Ok(CHAT_DELTA),
        Ok("data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n"),
        Ok(CHAT_USAGE),
        Ok("data: [DONE]\n\n"),
    ]);
    drive_chat(
        scripted(vec![done]),
        &s.request_trace("local/test-model"),
        0,
        None,
    )
    .await
    .expect("completed");
    let records = s.api_log_records();
    assert_eq!(records.len(), 1);
    assert_eq!(usage_of(&records[0]), (8, 2, 0, 3));
    assert!(records[0].get("cost_usd").is_none(), "{}", records[0]);
}

// ── The attempt state machine (`StreamAttempt`) ─────────────────────────────

/// A traced, telemetry-writing attempt on a fresh session.
async fn traced_attempt(
    s: &super::openai_telemetry_tests::Session,
) -> (super::openai::StreamAttempt, TraceContext) {
    let trace = s.request_trace(CODEX_MODEL);
    let tracer = super::openai::begin_openai_tracer(
        &trace,
        "openai-codex",
        "gpt-5.6-sol",
        super::TransportKind::OpenAiResponses,
        "https://chatgpt.com/backend-api/codex/responses",
        Some(b"{}".as_slice()),
        &messages(),
        Some("system"),
        &[],
        Vec::new(),
    )
    .await;
    assert!(tracer.is_some(), "the fixture traces");
    let attempt = super::openai::StreamAttempt::new(tracer).with_telemetry(&trace);
    (attempt, trace)
}

fn attempts(records: &[Value]) -> Vec<u64> {
    records
        .iter()
        .map(|r| r["attempt"].as_u64().unwrap())
        .collect()
}

/// Finalizing attempt N settles it: a second finalizer of the same clock is
/// a no-op, and N+1 exists only once `restart_clock` says it is being sent.
#[tokio::test]
async fn a_retried_attempt_is_finalized_once_and_the_next_only_when_sent() {
    let s = session();
    let (mut attempt, _trace) = traced_attempt(&s).await;
    attempt.enter_stream();
    attempt.mark_first_model_event();
    let retry = |attempt: &mut super::openai::StreamAttempt| {
        attempt.attempt_failed(
            super::RetryClass::Network,
            Duration::ZERO,
            Some(200),
            None,
            "stream_error",
            None,
        )
    };
    retry(&mut attempt);
    // Still attempt 1's clock: every finalizer is now a no-op.
    retry(&mut attempt);
    attempt.finish_failed("stream_error", Some(200), None, None);
    attempt.finish_success(Some(200), None, None, None);
    // Sent: attempt 2, which completes.
    attempt.restart_clock();
    attempt.enter_stream();
    attempt.finish_success(Some(200), None, None, None);
    attempt.finish_canceled(Some(200), None);

    assert_eq!(attempts(&s.api_log_records()), vec![1, 2]);
    let traces = s.sink.records();
    assert_eq!(
        traces.iter().map(|t| t.attempt).collect::<Vec<_>>(),
        vec![1, 2]
    );
    assert_eq!(traces[1].outcome.terminal, TurnOutcome::Completed);
}

/// Canceled during retry backoff: nothing in flight, nothing more written,
/// and the request stays finished.
#[tokio::test]
async fn a_cancel_during_backoff_finishes_the_request_without_a_record() {
    let s = session();
    let (mut attempt, _trace) = traced_attempt(&s).await;
    attempt.enter_stream();
    attempt.attempt_failed(
        super::RetryClass::Network,
        Duration::ZERO,
        Some(200),
        None,
        "stream_error",
        None,
    );
    attempt.finish_canceled(None, None);
    attempt.restart_clock();
    attempt.enter_stream();
    attempt.finish_success(Some(200), None, None, None);
    drop(attempt);

    assert_eq!(attempts(&s.api_log_records()), vec![1]);
    assert_eq!(s.sink.records().len(), 1);
}

/// Only an attempt that entered its response stream owes a telemetry
/// record; one that did is recorded even if no finalizer ever runs.
#[tokio::test]
async fn an_entered_stream_owes_exactly_one_record_even_when_dropped() {
    // Never entered (an HTTP error status): traced, not recorded.
    let s = session();
    let (mut attempt, _trace) = traced_attempt(&s).await;
    attempt.mark_headers();
    attempt.finish_failed("http_503", Some(503), None, None);
    assert!(s.api_log_records().is_empty());
    assert_eq!(s.sink.records().len(), 1);

    // Entered, then dropped by an early return: recorded once.
    let s = session();
    let (mut attempt, _trace) = traced_attempt(&s).await;
    attempt.enter_stream();
    drop(attempt);
    let records = s.api_log_records();
    assert_eq!(attempts(&records), vec![1]);
    assert!(
        records[0].get("cost_usd").is_none(),
        "usage unknown, not free"
    );

    // Entered and finalized: the drop adds nothing.
    let s = session();
    let (mut attempt, _trace) = traced_attempt(&s).await;
    attempt.enter_stream();
    attempt.finish_canceled(Some(200), None);
    drop(attempt);
    assert_eq!(attempts(&s.api_log_records()), vec![1]);
}

#[tokio::test]
async fn cache_reuse_distinguishes_missing_from_explicit_zero_on_both_wires() {
    const CHAT_UNKNOWN: &str = "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":40}}\n\n";
    const CHAT_ZERO: &str = "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":40,\"prompt_tokens_details\":{\"cached_tokens\":0}}}\n\n";
    const XAI_ZERO: &str = concat!(
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hello\"}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":40,",
        "\"input_tokens_details\":{\"cached_tokens\":0},\"output_tokens\":2}}}\n\n",
    );
    for chat in [true, false] {
        let s = session();
        for missing in [true, false, false] {
            if chat {
                let reply = if missing { CHAT_UNKNOWN } else { CHAT_ZERO };
                let broker = scripted(vec![ends(&[
                    Ok(CHAT_DELTA),
                    Ok("data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n"),
                    Ok(reply),
                    Ok("data: [DONE]\n\n"),
                ])]);
                drive_chat(broker, &s.request_trace("local/test-model"), 0, None)
                    .await
                    .unwrap();
            } else {
                let reply = if missing { CODEX_COMPLETED } else { XAI_ZERO };
                let broker = scripted(vec![ends(&[Ok(reply)])]);
                drive_xai(broker, &s.request_trace("xai-auth/grok-4.7"), 0, None)
                    .await
                    .unwrap();
            }
        }
        let rows = s.api_log_records();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0]["cache_reuse"]["status"], "unknown");
        assert_eq!(rows[1]["cache_reuse"]["status"], "reported");
        assert!(rows[1]["cache_reuse"].get("previous_read").is_none());
        let last = &rows[2]["cache_reuse"];
        assert_eq!(last["terminal"], "completed");
        assert_eq!(last["previous_read"], 0);
        assert_eq!(last["previous_input"], 40);
        assert!(last["idle_ms"].is_u64());
        assert_eq!(last["changes"]["history"], false);
        assert!(last["changes"].get("account").is_none());
        let traces = s.sink.records();
        assert_eq!(traces[0].outcome.usage.unwrap().cache_read_tokens, None);
        assert_eq!(traces[1].outcome.usage.unwrap().cache_read_tokens, Some(0));
    }
}

#[tokio::test]
async fn responses_compare_visible_slots_even_without_a_routing_key() {
    let s = session();
    for slot in ["private-a", "private-a", "private-b", "auto", "auto"] {
        let broker = scripted_for_account(vec![ends(&[Ok(CODEX_WITH_CACHE_WRITES)])], slot);
        drive_xai(broker, &s.request_trace("xai-auth/grok-4.7"), 0, None)
            .await
            .unwrap();
    }
    let rows = s.api_log_records();
    assert_eq!(rows.len(), 5);
    assert_eq!(rows[1]["cache_reuse"]["changes"]["account"], false);
    assert_eq!(rows[2]["cache_reuse"]["changes"]["account"], true);
    assert_eq!(rows[3]["cache_reuse"]["changes"]["account"], true);
    assert!(rows[4]["cache_reuse"]["changes"].get("account").is_none());
    assert!(!serde_json::to_string(&rows).unwrap().contains("private-"));
}

#[tokio::test]
async fn reported_reads_without_a_prompt_total_are_not_cache_misses() {
    let s = session();
    let chat = concat!(
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: {\"choices\":[],\"usage\":{\"completion_tokens\":1,\"prompt_tokens_details\":{\"cached_tokens\":7}}}\n\n",
        "data: [DONE]\n\n",
    );
    drive_chat(
        scripted(vec![ends(&[Ok(CHAT_DELTA), Ok(chat)])]),
        &s.request_trace("local/test-model"),
        0,
        None,
    )
    .await
    .unwrap();
    let xai = concat!(
        "data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"output_tokens\":1,",
        "\"input_tokens_details\":{\"cached_tokens\":7}}}}\n\n",
    );
    drive_xai(
        scripted(vec![ends(&[Ok(RESPONSES_DELTA), Ok(xai)])]),
        &s.request_trace("xai-auth/grok-4.7"),
        0,
        None,
    )
    .await
    .unwrap();
    let rows = s.api_log_records();
    assert_eq!(rows.len(), 2);
    for r in rows {
        assert_eq!(r["cache_reuse"]["status"], "unknown");
        assert_eq!(usage_of(&r), (0, 0, 0, 1));
    }
    for trace in s.sink.records() {
        let u = trace.outcome.usage.unwrap();
        assert_eq!((u.input_tokens, u.cache_read_tokens), (None, Some(7)));
    }
}
