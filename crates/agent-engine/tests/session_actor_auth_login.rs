//! The code sign-in queries (`SessionQuery::Auth*`), on a session actor and
//! over the daemon socket, against a loopback fake issuer and a temporary
//! store.

mod session_actor_common;

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_engine::auth::codex_code_login::CodeLogin;
use agent_engine::daemon::{daemon_is_idle, Daemon, DaemonOpts};
use agent_engine::runtime::openai::registry::set_codex_backend_for_tests;
use agent_engine::session::socket_transport::SocketTransport;
use agent_engine::session::wire::*;
use agent_engine::session::*;
use agent_engine::EngineHost;
use axum::http::StatusCode;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use serde_json::{json, Value};
use serial_test::serial;
use session_actor_common::*;
use tokio::sync::Notify;

const USERCODE: &str = "/api/accounts/deviceauth/usercode";
const POLL: &str = "/api/accounts/deviceauth/token";
const EXCHANGE: &str = "/oauth/token";
const USER_CODE: &str = "ABCD-12345";
const RESPONSES: &str = "/codex/responses";
const CODEX: &str = "openai-codex";
const CODEX_MODEL: &str = "openai-codex/gpt-5.6-sol";
const SSE_CODEX: &str = concat!(
    "data: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"delta\":\"hi\"}\n\n",
    "data: {\"type\":\"response.completed\",",
    "\"response\":{\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}}\n\n",
);
const LONG: Duration = Duration::from_secs(60);

#[derive(Default)]
struct Fake {
    seen: Mutex<Vec<String>>,
    /// Hold each user-code answer until `release` is notified.
    hold: AtomicBool,
    release: Notify,
    /// The person has entered the code.
    entered: AtomicBool,
    /// Non-zero: what the exchange answers instead of tokens.
    exchange_status: AtomicU16,
    /// Sign-ins exchanged so far.
    sign_ins: AtomicU64,
    /// The `authorization` header of each turn.
    bearers: Mutex<Vec<String>>,
}

impl Fake {
    async fn answer(&self, path: &str) -> (StatusCode, String) {
        self.seen.lock().unwrap().push(path.to_string());
        let ok = |body: Value| (StatusCode::OK, body.to_string());
        match path {
            USERCODE => {
                if self.hold.load(Ordering::SeqCst) {
                    self.release.notified().await;
                }
                ok(json!({ "device_auth_id": "device-1", "user_code": USER_CODE, "interval": "1" }))
            }
            POLL if !self.entered.load(Ordering::SeqCst) => (StatusCode::FORBIDDEN, "{}".into()),
            POLL => ok(json!({ "authorization_code": "code-1", "code_verifier": "verifier-1" })),
            EXCHANGE => match self.exchange_status.load(Ordering::SeqCst) {
                0 => ok(json!({
                    "access_token": access_token(self.sign_ins.fetch_add(1, Ordering::SeqCst) + 1),
                    "refresh_token": "refresh-1",
                    "expires_in": 3600,
                })),
                status => (StatusCode::from_u16(status).unwrap(), "{}".into()),
            },
            RESPONSES => (StatusCode::OK, SSE_CODEX.into()),
            _ => (StatusCode::NOT_FOUND, "{}".into()),
        }
    }
}

fn access_token(sign_in: u64) -> String {
    let auth = json!({ "chatgpt_account_id": "acct-1" });
    let claims = json!({ "https://api.openai.com/auth": auth, "sign_in": sign_in });
    format!("h.{}.s", URL_SAFE_NO_PAD.encode(claims.to_string()))
}

struct Issuer {
    url: String,
    fake: Arc<Fake>,
}

impl Issuer {
    async fn new() -> Self {
        let fake = Arc::new(Fake::default());
        let state = fake.clone();
        let app = axum::Router::new().fallback(move |request: axum::extract::Request| {
            let fake = state.clone();
            async move {
                if request.uri().path() == RESPONSES {
                    let bearer = request.headers().get("authorization");
                    let bearer = bearer.and_then(|v| v.to_str().ok()).unwrap_or_default();
                    fake.bearers.lock().unwrap().push(bearer.to_string());
                }
                fake.answer(request.uri().path()).await
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { url, fake }
    }

    fn count(&self, path: &str) -> usize {
        let seen = self.fake.seen.lock().unwrap();
        seen.iter().filter(|p| *p == path).count()
    }
}

/// A host whose code sign-in talks to `issuer`.
async fn login_host(issuer: &Issuer, lifetime: Duration) -> Arc<EngineHost> {
    let host = host().await;
    let tick = Duration::from_millis(5);
    host.set_code_login_for_tests(CodeLogin::for_tests(&issuer.url, tick, lifetime));
    host
}

fn auth_json(home: &Home) -> String {
    std::fs::read_to_string(home.dir.path().join(".synaps-cli/auth.json")).unwrap()
}

fn auth_status() -> SessionQuery {
    SessionQuery::AuthStatus {
        provider: CODEX.into(),
    }
}
fn start() -> SessionQuery {
    SessionQuery::AuthLoginStart {
        provider: CODEX.into(),
    }
}
fn status(id: &str) -> SessionQuery {
    SessionQuery::AuthLoginStatus {
        login_id: id.into(),
    }
}
fn cancel(id: &str) -> SessionQuery {
    SessionQuery::AuthLoginCancel {
        login_id: id.into(),
    }
}
fn frame(id: &str, state: &str) -> Value {
    json!({ "login_id": id, "provider": CODEX, "state": state })
}
fn error(why: &str) -> Value {
    json!({ "error": why })
}

fn next_id() -> u64 {
    static ID: AtomicU64 = AtomicU64::new(1);
    ID.fetch_add(1, Ordering::SeqCst)
}

/// A host query: no client attaches, so nothing wakes the session for it.
async fn ask(handle: &SessionHandle, query: SessionQuery) -> Value {
    let id = next_id();
    let mut rx = handle.subscribe();
    handle
        .send(SessionCommand::Query { id, query })
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let SessionEventWire::QueryResult { id: got, value } = rx.recv().await.unwrap().event
            {
                if got == id {
                    return value;
                }
            }
        }
    })
    .await
    .expect("a reply")
}

/// A client's query over its socket.
async fn query(t: &mut SocketTransport, query: SessionQuery) -> Value {
    let id = next_id();
    t.send(SessionCommand::Query { id, query }).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let env = t.next_event().await.expect("connected");
            if let SessionEventWire::QueryResult { id: got, value } = env.event {
                if got == id {
                    return value;
                }
            }
        }
    })
    .await
    .expect("a reply")
}

async fn until_state(handle: &SessionHandle, id: &str, state: &str) -> Value {
    for _ in 0..2000 {
        let value = ask(handle, status(id)).await;
        if value["state"] == state {
            return value;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("never {state}");
}

async fn until_state_over(t: &mut SocketTransport, id: &str, state: &str) -> Value {
    for _ in 0..2000 {
        let value = query(t, status(id)).await;
        if value["state"] == state {
            return value;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("never {state}");
}

async fn eventually(what: &str, mut check: impl FnMut() -> bool) {
    for _ in 0..2000 {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("never: {what}");
}

async fn start_daemon(host: Arc<EngineHost>, run: &Path) -> Daemon {
    let opts = DaemonOpts {
        runtime_dir: Some(run.to_path_buf()),
        ..Default::default()
    };
    Daemon::start(host, opts).await.expect("daemon start")
}

async fn stop(daemon: Daemon) {
    daemon.shutdown_token().cancel();
    daemon.wait().await;
}

fn hello() -> Hello {
    Hello::new(ClientKind::Test)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn answers_from_start_to_signed_in() {
    let home = Home::new();
    let issuer = Issuer::new().await;
    issuer.fake.hold.store(true, Ordering::SeqCst);
    let host = login_host(&issuer, LONG).await;
    let handle = host.create_session(cfg()).await.unwrap();

    assert_eq!(
        ask(&handle, auth_status()).await,
        json!({
            "provider": CODEX, "source": "local", "present": false, "kind": null,
            "refreshable": false, "access_expired": false, "expires_at_ms": null,
            "verdict": "missing",
        })
    );
    let other = SessionQuery::AuthLoginStart {
        provider: "anthropic".into(),
    };
    assert_eq!(ask(&handle, other).await, error("unsupported_provider"));
    assert_eq!(ask(&handle, status("nope")).await, error("unknown_login"));
    assert_eq!(ask(&handle, cancel("nope")).await, error("unknown_login"));

    let started = ask(&handle, start()).await;
    let id = started["login_id"].as_str().unwrap().to_string();
    assert_eq!(started, frame(&id, "starting"));
    assert_eq!(ask(&handle, status(&id)).await, started);
    assert_eq!(
        ask(&handle, start()).await,
        started,
        "second start while starting"
    );

    issuer.fake.release.notify_one();
    let pending = until_state(&handle, &id, "pending").await;
    let expires = pending["expires_at_ms"].as_u64().unwrap();
    assert_eq!(
        pending,
        json!({
            "login_id": id, "provider": CODEX, "state": "pending",
            "user_code": USER_CODE,
            "verification_url": format!("{}/codex/device", issuer.url),
            "expires_at_ms": expires,
        })
    );
    // Another session of the same daemon gets the running sign-in.
    let second = host.create_session(cfg()).await.unwrap();
    assert_eq!(
        ask(&second, start()).await,
        frame(&id, "starting"),
        "second start while pending"
    );
    assert_eq!(ask(&second, status(&id)).await, pending);
    assert_eq!(issuer.count(USERCODE), 1);

    issuer.fake.entered.store(true, Ordering::SeqCst);
    let done = until_state(&handle, &id, "signed_in").await;
    assert_eq!(done, frame(&id, "signed_in"));
    assert_eq!(
        ask(&second, cancel(&id)).await,
        done,
        "a finished sign-in is left as it is"
    );

    let after = ask(&handle, auth_status()).await;
    assert_eq!(after["present"], true);
    assert_eq!(after["kind"], "oauth");
    assert_eq!(after["verdict"], "ok");
    assert!(
        auth_json(&home).contains("synthetic-token"),
        "other providers are kept"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn cancelled_failed_and_expired_answers() {
    let home = Home::new();
    let before = auth_json(&home);
    let issuer = Issuer::new().await;
    let host = login_host(&issuer, LONG).await;
    let handle = host.create_session(cfg()).await.unwrap();

    let first = ask(&handle, start()).await["login_id"]
        .as_str()
        .unwrap()
        .to_string();
    until_state(&handle, &first, "pending").await;
    assert_eq!(
        ask(&handle, cancel(&first)).await,
        frame(&first, "cancelled")
    );
    assert_eq!(
        ask(&handle, status(&first)).await,
        frame(&first, "cancelled")
    );

    issuer.fake.exchange_status.store(400, Ordering::SeqCst);
    let next = ask(&handle, start()).await["login_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(next, first);
    assert_eq!(
        ask(&handle, status(&first)).await,
        error("unknown_login"),
        "replaced"
    );
    issuer.fake.entered.store(true, Ordering::SeqCst);
    let mut failed = frame(&next, "failed");
    failed["reason"] = json!("exchange_failed");
    assert_eq!(until_state(&handle, &next, "failed").await, failed);
    assert_eq!(issuer.count(EXCHANGE), 1);

    issuer.fake.entered.store(false, Ordering::SeqCst);
    let brief = login_host(&issuer, Duration::from_millis(100)).await;
    let handle = brief.create_session(cfg()).await.unwrap();
    let id = ask(&handle, start()).await["login_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        until_state(&handle, &id, "expired").await,
        frame(&id, "expired")
    );
    assert_eq!(auth_json(&home), before, "nothing but a success writes");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn a_broker_source_is_refused_and_nothing_is_sent_or_written() {
    const BROKER: &str = "http://127.0.0.1:9";
    for from_env in [false, true] {
        let home = Home::new();
        if from_env {
            std::env::set_var("SYNAPS_AUTH_ENDPOINT", BROKER);
        } else {
            let config = home.dir.path().join(".synaps-cli/config");
            std::fs::write(config, format!("auth.remote_endpoint = {BROKER}\n")).unwrap();
        }
        let before = auth_json(&home);
        let issuer = Issuer::new().await;
        let host = login_host(&issuer, LONG).await;
        let handle = host.create_session(cfg()).await.unwrap();

        let started = ask(&handle, start()).await;
        let source = ask(&handle, auth_status()).await;
        std::env::remove_var("SYNAPS_AUTH_ENDPOINT");

        assert_eq!(started, error("remote_source"), "from_env={from_env}");
        if !from_env {
            assert_eq!(source, json!({ "provider": CODEX, "source": "remote" }));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(issuer.count(USERCODE), 0, "no request");
        assert_eq!(auth_json(&home), before, "nothing written");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn a_parked_session_answers_without_waking() {
    struct Grace;
    impl Drop for Grace {
        fn drop(&mut self) {
            std::env::remove_var("SYNAPS_DAEMON_PARK_GRACE_SECS");
        }
    }
    let _grace = Grace;
    std::env::set_var("SYNAPS_DAEMON_PARK_GRACE_SECS", "0");
    let _home = Home::new();
    let (url, _) = stub(SSE_HI, false).await;
    std::env::set_var("SYNAPS_ANTHROPIC_BASE_URL", &url);
    let issuer = Issuer::new().await;
    let host = login_host(&issuer, LONG).await;
    let config = SessionConfig {
        persist: true,
        ..cfg()
    };
    let handle = host.create_session(config).await.unwrap();

    // A session without a turn would end rather than park.
    let (mut client, _) = LocalTransport::attach(handle.clone(), ClientMeta::new(ClientKind::Tui))
        .await
        .unwrap();
    client.send(submit("hello")).await.unwrap();
    until(&mut client, |e| matches!(e, SessionEventWire::Idle)).await;
    client
        .send(SessionCommand::Detach {
            client: client.client_id(),
        })
        .await
        .unwrap();
    eventually("parked", || handle.lifecycle() == SessionLifecycle::Parked).await;

    let mut watch = handle.subscribe();
    assert_eq!(ask(&handle, auth_status()).await["verdict"], "missing");
    let id = ask(&handle, start()).await["login_id"]
        .as_str()
        .unwrap()
        .to_string();
    until_state(&handle, &id, "pending").await;
    assert_eq!(ask(&handle, cancel(&id)).await, frame(&id, "cancelled"));
    assert_eq!(handle.lifecycle(), SessionLifecycle::Parked);
    while let Ok(env) = watch.try_recv() {
        assert!(
            !matches!(env.event, SessionEventWire::Lifecycle(_)),
            "woken: {env:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn a_sign_in_outlives_the_client_and_session_that_started_it() {
    let home = Home::new();
    let issuer = Issuer::new().await;
    // The user code is not out yet when the asking session goes away.
    issuer.fake.hold.store(true, Ordering::SeqCst);
    let host = login_host(&issuer, LONG).await;
    let daemon = start_daemon(host, &home.dir.path().join("run")).await;
    let sock = daemon.paths.sock.clone();

    let conn = SocketTransport::connect(&sock, hello()).await.unwrap();
    assert!(conn.welcome.supports("auth_code_login"));
    conn.bye().await;

    // Owned: the session ends with the connection that asked.
    let (mut owner, _) =
        SocketTransport::create_owned(&sock, hello(), cfg(), AttachMode::Mirror, false)
            .await
            .unwrap();
    let id = query(&mut owner, start()).await["login_id"]
        .as_str()
        .unwrap()
        .to_string();
    owner.detach().await;
    drop(owner);
    eventually("nobody left", || {
        daemon.state.connections.load(Ordering::SeqCst) == 0
            && daemon.state.live_sessions().is_empty()
    })
    .await;
    assert!(
        !daemon_is_idle(&daemon.state).await,
        "a running sign-in holds the idle exit"
    );
    issuer.fake.release.notify_one();

    let conn = SocketTransport::connect(&sock, hello()).await.unwrap();
    let (mut later, _) = SocketTransport::attach(conn, Attach::create(cfg(), AttachMode::Mirror))
        .await
        .unwrap();
    assert_eq!(
        until_state_over(&mut later, &id, "pending").await["user_code"],
        USER_CODE
    );
    issuer.fake.entered.store(true, Ordering::SeqCst);
    assert_eq!(
        until_state_over(&mut later, &id, "signed_in").await,
        frame(&id, "signed_in")
    );
    assert!(auth_json(&home).contains("refresh-1"));
    later.detach().await;
    drop(later);
    stop(daemon).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn a_watcher_of_an_owned_session_reads_but_cannot_start_or_cancel() {
    let home = Home::new();
    let issuer = Issuer::new().await;
    let host = login_host(&issuer, LONG).await;
    let daemon = start_daemon(host, &home.dir.path().join("run")).await;
    let sock = daemon.paths.sock.clone();
    let (mut owner, _) =
        SocketTransport::create_owned(&sock, hello(), cfg(), AttachMode::Mirror, false)
            .await
            .unwrap();
    let session_id = owner.session_id().clone();

    let mut watchers = Vec::new();
    for mode in [AttachMode::Mirror, AttachMode::Observe] {
        let conn = SocketTransport::connect(&sock, hello()).await.unwrap();
        let existing = Attach::Existing {
            session_id: session_id.clone(),
            mode,
        };
        let (mut watcher, _) = SocketTransport::attach(conn, existing).await.unwrap();
        assert_eq!(
            query(&mut watcher, start()).await,
            error("not_owner"),
            "{mode:?}"
        );
        watchers.push(watcher);
    }
    assert_eq!(issuer.count(USERCODE), 0);

    let id = query(&mut owner, start()).await["login_id"]
        .as_str()
        .unwrap()
        .to_string();
    eventually("polling", || issuer.count(POLL) > 0).await;
    for watcher in &mut watchers {
        assert_eq!(query(watcher, cancel(&id)).await, error("not_owner"));
        assert_eq!(query(watcher, status(&id)).await["state"], "pending");
        assert_eq!(query(watcher, auth_status()).await["source"], "local");
    }
    assert_eq!(
        query(&mut owner, cancel(&id)).await,
        frame(&id, "cancelled")
    );
    stop(daemon).await;
}

/// Undoes the process-wide settings of the turn test.
struct Loopback;
impl Loopback {
    fn only(backend: &str) -> Self {
        // Whatever is not on loopback has nowhere to go.
        std::env::set_var("HTTPS_PROXY", "http://127.0.0.1:9");
        set_codex_backend_for_tests(Some(backend.to_string()));
        Self
    }
}
impl Drop for Loopback {
    fn drop(&mut self) {
        set_codex_backend_for_tests(None);
        std::env::remove_var("HTTPS_PROXY");
    }
}

async fn turn(client: &mut LocalTransport) -> Vec<Envelope> {
    client.send(submit("hello")).await.unwrap();
    until(client, |e| matches!(e, SessionEventWire::Idle)).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn the_next_turn_of_a_running_session_uses_the_new_sign_in() {
    let home = Home::new();
    std::fs::remove_file(home.dir.path().join(".synaps-cli/auth.json")).unwrap();
    let issuer = Issuer::new().await;
    let _loopback = Loopback::only(&issuer.url);
    let host = login_host(&issuer, LONG).await;
    let config = SessionConfig {
        model_override: Some(CODEX_MODEL.into()),
        ..cfg()
    };
    let handle = host.create_session(config).await.unwrap();
    let (mut client, _) = LocalTransport::attach(handle.clone(), ClientMeta::new(ClientKind::Tui))
        .await
        .unwrap();

    turn(&mut client).await;
    assert_eq!(issuer.count(RESPONSES), 0, "signed out");

    issuer.fake.entered.store(true, Ordering::SeqCst);
    // The first sign-in, then one that replaces it.
    for sign_in in 1..=2 {
        let id = ask(&handle, start()).await["login_id"]
            .as_str()
            .unwrap()
            .to_string();
        until_state(&handle, &id, "signed_in").await;
        let seen = turn(&mut client).await;
        let bearer = issuer.fake.bearers.lock().unwrap().last().cloned();
        assert_eq!(
            bearer,
            Some(format!("Bearer {}", access_token(sign_in))),
            "{seen:?}"
        );
    }
}
