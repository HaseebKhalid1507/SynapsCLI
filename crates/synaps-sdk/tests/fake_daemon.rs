//! The SDK against a daemon played by the test, one line at a time. No async
//! runtime here: the SDK brings its own thread, and these tests poll it the
//! way a game loop would.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::task::Poll;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use synaps_sdk::{Error, Event, Op, Reply, Result, Session, Synaps};

const SID: &str = "20261225-013000-abcd";
const LIMIT: Duration = Duration::from_secs(10);

// ── the fake ────────────────────────────────────────────────────────────────

struct Fake {
    listener: UnixListener,
    path: PathBuf,
}

impl Fake {
    fn new() -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("synaps-sdk-{}-{n}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        Self { listener: UnixListener::bind(&path).unwrap(), path }
    }

    /// The next connection, with its `Hello` read and not answered yet.
    fn accept(&self) -> (Peer, Value) {
        let (s, _) = self.listener.accept().unwrap();
        s.set_read_timeout(Some(LIMIT)).unwrap();
        let mut peer = Peer { read: BufReader::new(s.try_clone().unwrap()), write: s };
        let hello = peer.recv();
        assert_eq!(hello["type"], "hello");
        (peer, hello)
    }

    fn connect(&self) -> Synaps {
        let op = Synaps::connect_socket(&self.path);
        self.accept().0.send(welcome());
        take(op).unwrap()
    }

    fn open(&self) -> (Session, Peer) {
        let op = self.connect().new_session("/tmp").open();
        let (mut peer, _) = self.accept();
        peer.send(welcome());
        assert_eq!(peer.recv()["type"], "attach");
        peer.send(attached());
        (take(op).unwrap(), peer)
    }

    /// A session with a turn under way.
    fn running(&self) -> (Session, Peer, Reply) {
        let (chat, mut peer) = self.open();
        let reply = begin(&chat, &mut peer);
        (chat, peer, reply)
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

struct Peer {
    read: BufReader<UnixStream>,
    write: UnixStream,
}

impl Peer {
    fn send(&mut self, frame: Value) {
        self.write.write_all(format!("{frame}\n").as_bytes()).unwrap();
    }

    fn event(&mut self, event: Value) {
        self.send(json!({"type": "event", "session_id": SID, "seq": 1, "ts": "2026-12-25T06:30:00Z", "event": event}));
    }

    fn stream(&mut self, event: Value) {
        self.event(json!({"ev": "stream", "event": event}));
    }

    fn text(&mut self, text: &str) {
        self.stream(json!({"kind": "llm", "llm": "text", "text": text}));
    }

    fn start(&mut self) {
        self.event(json!({"ev": "turn_started", "turn_baseline": 1, "trigger": "user", "user_text": "hi"}));
        self.stream(json!({"kind": "llm", "llm": "response_start"}));
    }

    fn usage(&mut self, input: u64, output: u64) {
        self.stream(json!({"kind": "session", "session": "usage", "input_tokens": input, "output_tokens": output,
            "cache_read_input_tokens": 100, "cache_creation_input_tokens": 10,
            "cache_creation_5m": null, "cache_creation_1h": null, "model": "m"}));
    }

    fn done(&mut self) {
        self.stream(json!({"kind": "session", "session": "done"}));
        self.event(json!({"ev": "conversation", "digest": {"messages_len": 2}}));
        self.event(json!({"ev": "idle"}));
    }

    fn recv(&mut self) -> Value {
        let mut line = String::new();
        assert_ne!(self.read.read_line(&mut line).expect("a message from the SDK"), 0, "the SDK hung up");
        serde_json::from_str(&line).unwrap()
    }

    /// The next command, by name.
    fn command(&mut self, name: &str) -> Value {
        let frame = self.recv();
        assert_eq!((&frame["type"], &frame["session_id"]), (&json!("cmd"), &json!(SID)));
        assert_eq!(frame["cmd"]["cmd"], name, "{frame}");
        frame["cmd"].clone()
    }

    /// Returns once the SDK has handled everything sent so far: it answers a
    /// prompt when it gets to it.
    fn sync(&mut self) {
        self.event(json!({"ev": "prompt", "request": {"id": 1}}));
        self.command("answer");
    }

    fn hung_up(&mut self) -> bool {
        self.read.read_line(&mut String::new()).unwrap() == 0
    }
}

fn welcome() -> Value {
    json!({"type": "welcome", "protocol_version": 3, "daemon_version": "0.13.1", "pid": 1, "profile": null,
        "sessions": [], "progressive_tool_disclosure": true, "features": ["owned_sessions", "from_the_future"]})
}

fn attached() -> Value {
    json!({"type": "attached", "client": 1, "meta": {"id": SID, "model": "m"}, "view": {}, "conversation": {},
        "streaming": false, "replay": [], "pending_prompts": [], "clients": [[1, "attach"]],
        "client_input": "exclusive", "input_owner": 1, "owner_token": "t"})
}

// ── the app's side ──────────────────────────────────────────────────────────

fn poll<T>(what: &str, mut f: impl FnMut() -> Poll<T>) -> T {
    let start = Instant::now();
    loop {
        if let Poll::Ready(t) = f() {
            return t;
        }
        assert!(start.elapsed() < LIMIT, "waited too long for {what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn take<T>(mut op: Op<T>) -> Result<T> {
    poll("an op", || op.try_take())
}

fn failed<T>(op: Op<T>) -> Error {
    take(op).err().expect("an error")
}

fn next(reply: &mut Reply) -> Option<Result<Event>> {
    poll("an event", || reply.try_next())
}

/// Everything up to and with the last event, text joined.
fn rest(reply: &mut Reply) -> (String, Result<Event>) {
    let mut text = String::new();
    loop {
        match next(reply).expect("a last event") {
            Ok(Event::Text(t)) => text.push_str(&t),
            last => {
                assert_eq!(next(reply), None, "nothing after the last event");
                return (text, last);
            }
        }
    }
}

fn begin(chat: &Session, peer: &mut Peer) -> Reply {
    let op = chat.send("hi");
    assert_eq!(peer.command("submit")["text"], "hi");
    peer.start();
    take(op).unwrap()
}

/// The session takes messages again once the daemon is idle.
fn works_again(chat: &Session, peer: &mut Peer) {
    let mut reply = begin(chat, peer);
    peer.text("ok");
    peer.done();
    let (text, last) = rest(&mut reply);
    assert_eq!(text, "ok");
    assert!(matches!(last, Ok(Event::Done(_))), "{last:?}");
}

// ── a reply from start to end ───────────────────────────────────────────────

#[test]
fn text_arrives_while_the_agent_is_still_talking() {
    let fake = Fake::new();
    let (chat, mut peer, mut reply) = fake.running();
    assert!(reply.try_next().is_pending(), "never waits");

    peer.text("Hey");
    assert_eq!(next(&mut reply), Some(Ok(Event::Text("Hey".into()))));
    // The daemon has sent nothing else yet, so this was a stream, not a replay.
    peer.text(", wörld");
    peer.usage(5, 7);
    peer.stream(json!({"kind": "llm", "llm": "response_start"}));
    peer.text("!");
    peer.usage(6, 8);
    peer.done();

    let (text, last) = rest(&mut reply);
    assert_eq!(text, ", wörld!");
    let Ok(Event::Done(usage)) = last else { panic!("{last:?}") };
    assert_eq!((usage.input_tokens, usage.output_tokens), (5 + 6 + 2 * 110, 15));
    works_again(&chat, &mut peer);
}

#[test]
fn done_waits_until_the_turn_is_saved() {
    let fake = Fake::new();
    let (chat, mut peer, mut reply) = fake.running();
    peer.stream(json!({"kind": "session", "session": "done"}));
    peer.event(json!({"ev": "conversation", "digest": {}}));
    peer.sync();
    assert!(reply.try_next().is_pending());
    assert_eq!(failed(chat.send("more")), Error::Busy);
    peer.event(json!({"ev": "idle"}));
    assert!(matches!(rest(&mut reply).1, Ok(Event::Done(_))));
}

#[test]
fn a_frame_may_arrive_in_pieces_and_unknown_ones_are_skipped() {
    let fake = Fake::new();
    let (_chat, mut peer, mut reply) = fake.running();
    peer.send(json!({"type": "from_the_future", "x": 1}));
    peer.event(json!({"ev": "from_the_future", "x": 1}));
    peer.stream(json!({"kind": "from_the_future", "x": 1}));
    peer.stream(json!({"kind": "llm", "llm": "tool_use_start", "tool_name": "ls", "tool_id": "1"}));
    let line = json!({"type": "event", "session_id": SID, "event":
        {"ev": "stream", "event": {"kind": "llm", "llm": "text", "text": "añb"}}});
    for byte in format!("{line}\n").as_bytes() {
        peer.write.write_all(&[*byte]).unwrap();
    }
    peer.done();
    assert_eq!(rest(&mut reply).0, "añb");
}

// ── what the SDK asks for ───────────────────────────────────────────────────

#[test]
fn it_asks_for_a_new_session_of_its_own() {
    std::env::set_var("SDK_TEST_API_KEY", "canary-7f3a");
    let fake = Fake::new();
    let synaps = fake.connect();
    let op = synaps.new_session("/tmp").model("anthropic/claude-haiku-4-5").open();
    let (mut peer, hello) = fake.accept();
    peer.send(welcome());
    let attach = peer.recv();
    peer.send(attached());
    take(op).unwrap();

    assert_eq!(hello["protocol_version"], 3);
    assert_eq!(hello["client"]["history"], "digest");
    assert_ne!(hello["client"]["tail_items"], 0, "0 asks for the whole conversation");
    assert_eq!((&attach["attach"], &attach["owned"]), (&json!("create"), &json!({})));
    let config = attach["config"].as_object().unwrap();
    assert_eq!(config["cwd"], "/tmp");
    assert_eq!(config["client_input"], "exclusive");
    assert_eq!(config["model_override"], "anthropic/claude-haiku-4-5");
    assert!(!config.contains_key("continue_session"), "even null looks for an old conversation");
    assert!(config["env"].is_array(), "left out, the tools get the daemon's environment");
    assert!(!format!("{hello}{attach}").contains("canary-7f3a"), "the app's secrets stay in the app");
}

#[test]
fn a_session_somebody_else_can_use_is_refused() {
    for (field, value) in [
        ("owner_token", json!(null)),
        ("input_owner", json!(2)),
        ("client_input", json!("shared")),
        ("streaming", json!(true)),
    ] {
        let fake = Fake::new();
        let op = fake.connect().new_session("/tmp").open();
        let (mut peer, _) = fake.accept();
        peer.send(welcome());
        peer.recv();
        let mut frame = attached();
        frame[field] = value;
        peer.send(frame);
        assert!(matches!(failed(op), Error::Incompatible(_)), "{field}");
        assert!(peer.hung_up(), "{field}: the daemon ends it");
    }
}

#[test]
fn approvals_are_denied() {
    let fake = Fake::new();
    let (_chat, mut peer, mut reply) = fake.running();
    peer.event(json!({"ev": "prompt", "request": {"id": 42, "kind": "confirm", "title": "t", "prompt": "p"}}));
    assert_eq!(peer.command("answer"), json!({"cmd": "answer", "prompt_id": 42, "value": null}));
    peer.text("fine");
    peer.done();
    assert_eq!(rest(&mut reply).0, "fine");
}

// ── connecting ──────────────────────────────────────────────────────────────

#[test]
fn no_daemon_says_how_to_start_one() {
    let path = std::env::temp_dir().join("synaps-sdk-nobody-here.sock");
    let why = failed(Synaps::connect_socket(&path));
    assert_eq!(why, Error::NotRunning { socket: path });
    assert!(why.to_string().contains("synaps daemon start"));
}

#[test]
fn a_daemon_it_cannot_use_is_named() {
    let mut old = welcome();
    old["features"] = json!([]);
    let mut other = welcome();
    other["protocol_version"] = json!(4);
    for (answer, says) in [
        (old, "0.13.1 is too old"),
        (other, "protocol 4"),
        (json!({"type": "refused", "reason": {"reason": "protocol"}, "message": "nope"}), "nope"),
        (json!({"type": "pong"}), "greet"),
    ] {
        let fake = Fake::new();
        let op = Synaps::connect_socket(&fake.path);
        fake.accept().0.send(answer);
        let why = failed(op).to_string();
        assert!(why.contains(says), "{why}");
    }
}

#[test]
fn a_refused_session_says_why() {
    let fake = Fake::new();
    let op = fake.connect().new_session("nowhere").open();
    let (mut peer, _) = fake.accept();
    peer.send(welcome());
    peer.recv();
    peer.send(json!({"type": "error", "session_id": null, "message": "cwd must be absolute"}));
    assert_eq!(failed(op), Error::Refused("cwd must be absolute".into()));
}

// ── one message at a time ───────────────────────────────────────────────────

#[test]
fn a_second_message_is_busy_and_never_sent() {
    let fake = Fake::new();
    let (chat, mut peer) = fake.open();
    let first = chat.send("hi");
    assert_eq!(failed(chat.send("again")), Error::Busy, "before the first one starts");
    peer.command("submit");
    peer.start();
    let mut reply = take(first).unwrap();
    assert_eq!(failed(chat.send("again")), Error::Busy, "while it runs");
    peer.done();
    assert!(rest(&mut reply).1.is_ok());
    // `command` would see an extra "submit" here.
    works_again(&chat, &mut peer);
}

#[test]
fn a_refused_message_leaves_the_session_usable() {
    let fake = Fake::new();
    let (chat, mut peer) = fake.open();
    let op = chat.send("hi");
    peer.command("submit");
    peer.event(json!({"ev": "refused", "client": 1, "command": "submit", "reason": "not now"}));
    assert_eq!(failed(op), Error::Refused("not now".into()));

    let op = chat.send("hi");
    peer.command("submit");
    peer.send(json!({"type": "error", "session_id": SID, "message": "backpressure"}));
    assert_eq!(failed(op), Error::Refused("backpressure".into()));
    works_again(&chat, &mut peer);
}

// ── stopping ────────────────────────────────────────────────────────────────

#[test]
fn dropping_a_reply_stops_the_turn() {
    let fake = Fake::new();
    let (chat, mut peer, reply) = fake.running();
    drop(reply);
    peer.command("cancel");
    assert_eq!(failed(chat.send("hi")), Error::Busy, "until it has stopped");
    peer.text("late");
    peer.event(json!({"ev": "aborted", "context_saved": true}));
    peer.event(json!({"ev": "idle"}));
    peer.sync();
    works_again(&chat, &mut peer);
}

#[test]
fn dropping_an_unread_op_stops_the_turn_too() {
    let fake = Fake::new();
    let (chat, mut peer) = fake.open();
    drop(chat.send("hi"));
    peer.command("submit");
    peer.start();
    peer.command("cancel");
}

#[test]
fn a_stop_that_comes_too_late_does_not_disturb_the_next_message() {
    let fake = Fake::new();
    let (chat, mut peer, reply) = fake.running();
    drop(reply);
    peer.command("cancel");
    // The turn had ended already: its own idle, then one for the stop.
    peer.done();
    peer.sync();
    let op = chat.send("hi");
    peer.command("submit");
    peer.event(json!({"ev": "idle"}));
    peer.start();
    let mut reply = take(op).unwrap();
    peer.text("ok");
    peer.done();
    assert_eq!(rest(&mut reply).0, "ok");
}

// ── turns that go wrong ─────────────────────────────────────────────────────

#[test]
fn a_failed_turn_keeps_its_text_and_the_session() {
    let fake = Fake::new();
    let (chat, mut peer, mut reply) = fake.running();
    peer.text("Let me");
    peer.stream(json!({"kind": "session", "session": "error", "message": "overloaded",
        "outcome": {"kind": "provider_failed", "code": "529", "correlation_id": "c"}}));
    assert_eq!(rest(&mut reply), ("Let me".into(), Err(Error::Turn("overloaded".into()))));
    peer.event(json!({"ev": "conversation", "digest": {}}));
    peer.event(json!({"ev": "idle"}));
    peer.sync();
    works_again(&chat, &mut peer);
}

#[test]
fn an_answer_that_starts_over_is_not_glued_together() {
    let fake = Fake::new();
    let (_chat, mut peer, mut reply) = fake.running();
    // Nothing said yet: nothing to take back.
    peer.stream(json!({"kind": "llm", "llm": "response_reset"}));
    peer.stream(json!({"kind": "llm", "llm": "response_start"}));
    peer.text("Once");
    peer.stream(json!({"kind": "llm", "llm": "response_reset"}));
    peer.text("Once upon");
    assert_eq!(rest(&mut reply), ("Once".into(), Err(Error::Restarted)));
    peer.command("cancel");
}

#[test]
fn a_turn_that_ends_without_done_is_an_error() {
    let fake = Fake::new();
    let (_chat, mut peer, mut reply) = fake.running();
    peer.text("Hm");
    peer.event(json!({"ev": "idle"}));
    let (text, last) = rest(&mut reply);
    assert!(text == "Hm" && matches!(last, Err(Error::Turn(_))), "{last:?}");
}

#[test]
fn a_reply_nobody_reads_is_stopped() {
    let fake = Fake::new();
    let (_chat, mut peer, mut reply) = fake.running();
    let mib = "x".repeat(1024 * 1024);
    for _ in 0..5 {
        peer.text(&mib);
    }
    peer.command("cancel");
    let (text, last) = rest(&mut reply);
    assert_eq!((text.len(), last), (4 * mib.len(), Err(Error::TooSlow)));
}

#[test]
fn a_message_that_joined_another_turn_is_not_a_reply() {
    let fake = Fake::new();
    let (chat, mut peer) = fake.open();
    let op = chat.send("hi");
    peer.command("submit");
    peer.event(json!({"ev": "turn_started", "turn_baseline": 1, "trigger": "event_auto"}));
    assert!(matches!(failed(op), Error::Disconnected { may_have_run: true, .. }));
    assert!(peer.hung_up(), "the daemon ends it");
}

// ── losing the daemon ───────────────────────────────────────────────────────

#[test]
fn a_lost_daemon_says_whether_the_message_may_have_run() {
    let fake = Fake::new();
    let (chat, mut peer, mut reply) = fake.running();
    peer.text("Half");
    drop(peer);
    let (text, last) = rest(&mut reply);
    assert_eq!(text, "Half");
    assert!(matches!(last, Err(Error::Disconnected { may_have_run: true, .. })), "{last:?}");
    assert!(matches!(failed(chat.send("hi")), Error::Disconnected { may_have_run: false, .. }));
}

#[test]
fn the_daemons_own_goodbye_is_passed_on() {
    for (frame, says) in [
        (json!({"type": "bye", "reason": {"bye": "reloading", "generation": 2, "retry_after_ms": 1}}), "reloading"),
        (json!({"type": "bye", "reason": {"bye": "owner_lagged", "dropped": 3}}), "fell behind"),
        (json!({"type": "bye", "reason": null}), "ended the connection"),
        (json!({"type": "event", "session_id": SID, "event": {"ev": "ended", "reason": "host_shutdown"}}), "host_shutdown"),
    ] {
        let fake = Fake::new();
        let (_chat, mut peer, mut reply) = fake.running();
        peer.send(frame);
        let why = rest(&mut reply).1.unwrap_err().to_string();
        assert!(why.contains(says) && why.contains("may have run"), "{why}");
    }
}

// ── leaving ─────────────────────────────────────────────────────────────────

#[test]
fn close_waits_for_the_daemon() {
    let fake = Fake::new();
    let (chat, mut peer) = fake.open();
    let mut op = chat.close();
    assert_eq!(peer.recv()["type"], "bye");
    assert!(op.try_take().is_pending());
    peer.send(json!({"type": "bye", "reason": null}));
    take(op).unwrap();
    assert!(peer.hung_up());
}

#[test]
fn letting_go_of_everything_ends_the_session() {
    let fake = Fake::new();
    let (chat, mut peer, reply) = fake.running();
    drop(chat);
    // The reply still holds it.
    peer.sync();
    drop(reply);
    peer.command("cancel");
    assert_eq!(peer.recv()["type"], "bye");
    peer.send(json!({"type": "bye", "reason": null}));
    assert!(peer.hung_up());
}

// ── any async runtime ───────────────────────────────────────────────────────

#[tokio::test]
async fn it_can_be_awaited() {
    let fake = Fake::new();
    let path = fake.path.clone();
    let daemon = std::thread::spawn(move || {
        fake.accept().0.send(welcome());
        let (mut peer, _) = fake.accept();
        peer.send(welcome());
        peer.recv();
        peer.send(attached());
        peer.command("submit");
        peer.start();
        for word in ["a", "b", "c"] {
            std::thread::sleep(Duration::from_millis(10));
            peer.text(word);
        }
        peer.done();
        assert_eq!(peer.recv()["type"], "bye");
        peer.send(json!({"type": "bye", "reason": null}));
    });
    let synaps = Synaps::connect_socket(path).await.unwrap();
    let chat = synaps.new_session("/tmp").open().await.unwrap();
    let mut reply = chat.send("hi").await.unwrap();
    let mut text = String::new();
    while let Some(event) = reply.next().await {
        if let Event::Text(t) = event.unwrap() {
            text.push_str(&t);
        }
    }
    assert_eq!(text, "abc");
    chat.close().await.unwrap();
    daemon.join().unwrap();
}
