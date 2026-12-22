//! `ClientTransport` + `LocalTransport` (PLAN-phase2 §2.7).
//!
//! `LocalTransport` is the in-process client: same `Runtime`, same
//! `StreamEvent` values moved through a channel, never serialised. The
//! socket flavour (`SocketTransport`, B2) implements the same trait.

use std::sync::Arc;

use tokio::sync::broadcast;

use super::handle::SessionHandle;
use super::types::{
    deliver, Addressed, AttachMode, AttachSnapshot, AttachTicket, Audience, ClientId, ClientInput, ClientMeta,
    Envelope, Roster, SessionCommand, SessionEventWire, SessionId, SessionMeta, Subscriber,
};
use super::view::RuntimeView;

#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    #[error("session closed")]
    Closed,
    #[error("backpressure")]
    Backpressure,
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("protocol: {0}")]
    Protocol(String),
    #[error("version: client {client} daemon {daemon}")]
    Version { client: u32, daemon: u32 },
    /// The operation does not exist on this transport (e.g. `reconnect` on
    /// `LocalTransport`).
    #[error("unsupported: {0}")]
    Unsupported(&'static str),
    /// The daemon announced a reload and closed; `reconnect` applies.
    #[error("daemon reloading (generation {generation})")]
    Reloading { generation: u64 },
    /// The daemon/actor refused the attach or command (`AttachRefused`,
    /// `DaemonFrame::Error` during attach).
    #[error("refused: {0}")]
    Refused(String),
    /// The daemon has no live session under that id
    /// (`Refused{UnknownSession}` to a control request such as `Close`).
    #[error("unknown session: {0}")]
    UnknownSession(String),
    /// The daemon predates this control request: it answered the frame
    /// with `Error{"malformed frame: unknown variant …"}`. A
    /// `synaps daemon reload` brings it up to this binary.
    #[error("daemon {daemon_version} predates `{request}`; run `synaps daemon reload`")]
    DaemonTooOld { daemon_version: String, request: &'static str },
    /// Owned sessions: this connection, the owner, fell behind the event
    /// stream; the daemon closed it (`Bye{owner_lagged}`) and the session
    /// ended rather than lose frames silently.
    #[error("owner connection lagged: {dropped} event(s) dropped; the daemon closed it and ended the session")]
    OwnerLagged { dropped: u64 },
}

#[async_trait::async_trait]
pub trait ClientTransport: Send {
    fn session_id(&self) -> &SessionId;
    fn meta(&self) -> &SessionMeta;
    /// Send as this attachment: the command is stamped with its client id,
    /// so input ownership applies (B1) and replies come back to it alone.
    /// Over a socket the daemon stamps every frame; `LocalTransport` stamps
    /// its attachment (≡ [`Self::send_from_self`]). A host action that must
    /// bypass ownership uses `SessionHandle::send` and a host subscriber
    /// (its replies never reach an attachment).
    async fn send(&self, cmd: SessionCommand) -> Result<(), TransportError>;
    /// Send stamped with this client's id (the TUI uses this; ownership is
    /// enforced by the actor, B1).
    async fn send_from_self(&self, cmd: SessionCommand) -> Result<(), TransportError>;
    /// Next envelope, or `None` when the session ended / socket closed.
    async fn next_event(&mut self) -> Option<Envelope>;
    /// Sync, cheap, never stale by more than one `SettingChanged`: what the
    /// TUI's getters read on day 2.
    fn view(&self) -> Arc<RuntimeView>;
    /// Client id assigned at Attach (needed for Detach/Resync).
    fn client_id(&self) -> ClientId;
    /// The mode this transport attached with.
    fn mode(&self) -> AttachMode;
    /// Current input owner — updated from `Attached` / `InputOwnerChanged`.
    fn input_owner(&self) -> Option<ClientId>;
    /// Attached clients, named — updated from `Attached` / `ClientJoined` /
    /// `ClientLeft`. Empty for a transport that doesn't track them.
    fn roster(&self) -> Roster {
        Roster::default()
    }
    /// Who may drive (from the attach snapshot). `Exclusive` for a
    /// transport that doesn't know.
    fn client_input(&self) -> ClientInput {
        ClientInput::wire_default()
    }
    /// Socket only (Local returns `Err(Unsupported)`): after `Reloading`/EOF,
    /// reconnect with backoff and re-attach with `mode` (C3/A4).
    async fn reconnect(&mut self, mode: AttachMode) -> Result<AttachSnapshot, TransportError>;
    /// F9: single reconnect attempt (no retry loop). Socket only.
    async fn reconnect_once(&mut self, mode: AttachMode) -> Result<AttachSnapshot, TransportError> {
        self.reconnect(mode).await
    }
    /// `true` if the daemon announced a reload before EOF (graceful). Always
    /// `false` on `LocalTransport`.
    fn is_reload_pending(&self) -> bool {
        false
    }
    /// The daemon pid from `Welcome`. Returns `0` on `LocalTransport`.
    fn daemon_pid(&self) -> u32 {
        0
    }
    /// The daemon's binary from the latest `Welcome` (it changes across
    /// `daemon reload`). `None` on `LocalTransport`: same binary.
    fn daemon_binary(&self) -> Option<BinaryId> {
        None
    }
    /// The daemon control socket this transport talks to. `None` on
    /// `LocalTransport` (no daemon). Lets a client open its own control
    /// connections (session list, pin, close) to the same daemon.
    fn socket_path(&self) -> Option<&std::path::Path> {
        None
    }
    /// Whether replies reach only the client that asked (`Welcome.features`
    /// lists [`addressed_replies`](super::wire::FEATURE_ADDRESSED_REPLIES)).
    /// An older daemon broadcasts every reply, so a client that can tell
    /// keeps its request ids apart from other clients' (`SessionLink` draws
    /// them from a random base). Always `true` in-process (same build).
    fn addressed_replies(&self) -> bool {
        true
    }
    /// Whether the session runs interactive (extension-backed) plugin
    /// commands sent as `PluginCommand` (`Welcome.features` lists
    /// [`interactive_plugin_commands`](super::wire::FEATURE_INTERACTIVE_PLUGIN_COMMANDS)).
    /// An older daemon answers them with an error. Always `true`
    /// in-process (same build; the TUI runs them itself there).
    fn interactive_plugin_commands(&self) -> bool {
        true
    }
}

/// Which binary a process runs: its version and build
/// ([`binary_version`](super::wire::binary_version),
/// [`build_id`](super::wire::build_id)); the build is empty when unknown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BinaryId {
    pub version: String,
    pub build: String,
}

impl BinaryId {
    /// This process's own binary.
    pub fn this() -> Self {
        Self { version: super::wire::binary_version(), build: super::wire::build_id().to_string() }
    }

    /// The daemon's, from its handshake.
    pub fn of(welcome: &super::wire::Welcome) -> Self {
        Self { version: welcome.daemon_version.clone(), build: welcome.daemon_build.clone() }
    }

    fn label(&self, show_build: bool) -> String {
        if show_build && !self.build.is_empty() {
            format!("{} ({})", self.version, self.build)
        } else {
            self.version.clone()
        }
    }
}

/// When a client binary differs from the daemon it talks to: what to tell
/// the user, else `None`. An attached TUI keeps its own binary across
/// `daemon reload` (only the daemon re-execs), so after an upgrade it lacks
/// every client-side change — new slash commands, tray fixes, new events —
/// until it is restarted. Builds count, not just versions: a reload onto a
/// newer build of the same release is the common case. An unknown build
/// (empty: older daemon, packaged build) compares by version only.
///
/// The remedy depends on which side is behind. A client older than the
/// daemon restarts to match it. A client newer than the daemon (a new
/// install with the old daemon still running, the usual upgrade path) must
/// not be told to restart, which relaunches the same binary: the daemon is
/// moved onto this build with `synaps daemon reload`. Same version on
/// another build: which one is newer is unknown, so both remedies.
pub fn version_skew_notice(client: &BinaryId, daemon: &BinaryId, session: &str) -> Option<String> {
    let builds_differ = !client.build.is_empty() && !daemon.build.is_empty() && client.build != daemon.build;
    if client.version == daemon.version && !builds_differ {
        return None;
    }
    let show_build = client.version == daemon.version;
    let (c, d) = (client.label(show_build), daemon.label(show_build));
    Some(match compare_versions(&client.version, &daemon.version) {
        Some(std::cmp::Ordering::Less) => format!(
            "this client is synaps {c} but the daemon is {d} — this client is older, so some \
             commands and fixes are unavailable here. Restart the client to match the daemon: \
             synaps --attach {session}"
        ),
        Some(std::cmp::Ordering::Greater) => format!(
            "this client is synaps {c} but the daemon is {d} — the daemon is older than this \
             client, so some commands and fixes are unavailable. To move it onto this build, \
             run `synaps daemon reload`"
        ),
        _ => format!(
            "this client is synaps {c} but the daemon is {d} — different builds, so some commands \
             and fixes may be unavailable. If this client is the newer one, run `synaps daemon \
             reload`; otherwise restart the client to match the daemon: synaps --attach {session}"
        ),
    })
}

/// Compare dotted numeric versions (`0.10.2`, a `-pre`/`+build` suffix
/// ignored); `None` when either doesn't parse.
fn compare_versions(a: &str, b: &str) -> Option<std::cmp::Ordering> {
    fn parts(v: &str) -> Option<Vec<u64>> {
        let core = v.trim().trim_start_matches('v').split(['-', '+']).next()?;
        core.split('.').map(|p| p.parse().ok()).collect()
    }
    Some(parts(a)?.cmp(&parts(b)?))
}

/// Attach handshake budget.
pub const ATTACH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
/// Attach budget when the listed lifecycle is `Parked` (unpark ≤ 20 s, B3).
pub const ATTACH_TIMEOUT_PARKED: std::time::Duration = std::time::Duration::from_secs(25);

pub struct LocalTransport {
    handle: SessionHandle,
    rx: broadcast::Receiver<Envelope>,
    client: ClientId,
    meta: SessionMeta,
    mode: AttachMode,
    input_owner: Option<ClientId>,
    roster: Roster,
    client_input: ClientInput,
    /// Set after `Ended` (or actor gone): `next_event` returns `None` from then on.
    ended: bool,
}

/// How long [`await_attach`] still waits for an answer the session had
/// already begun when the attach budget ran out. The session emits it
/// without awaiting, so this only runs out if the session died there.
pub(crate) const ATTACH_ANSWER_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// [`await_attach`] retrying the `Detach` of a client it gave up on, while
/// the session's command queue is full.
const DETACH_RETRIES: u32 = 5;
const DETACH_RETRY_EVERY: std::time::Duration = std::time::Duration::from_millis(100);

/// How an Attach was answered ([`await_attach`]).
#[allow(clippy::large_enum_variant)] // one, short-lived, moved straight out (as `SessionEventWire::Attached`)
pub(crate) enum AttachAnswer {
    Attached(ClientId, AttachSnapshot),
    Refused(String),
    /// The session's event stream closed first.
    Closed,
    /// No answer within the budget; the session attaches nobody for it.
    TimedOut,
    /// The session answered, but this waiter never read the answer: it
    /// lagged past it, or the session died while answering.
    Lost,
}

/// The answer to the Attach sent with `ticket`, read off `rx` (subscribed
/// before the send): the one event addressed to that ticket. Everything
/// before it is dropped (the snapshot covers it); `rx` is left right after
/// it. Another attach's answer is never taken.
///
/// Returns within `budget` + [`ATTACH_ANSWER_GRACE`]. Whenever it does not
/// return `Attached` (and when the caller drops this future), nobody stays
/// attached for this ticket: before the session answers, the ticket is
/// abandoned and the session attaches nobody for it; after, the client the
/// ticket names is sent a `Detach`. If the session's command queue is full,
/// that `Detach` is retried for [`DETACH_RETRIES`] x [`DETACH_RETRY_EVERY`];
/// if the queue stays full that long, the client stays.
pub(crate) async fn await_attach(
    handle: &SessionHandle,
    rx: &mut broadcast::Receiver<Envelope>,
    ticket: &AttachTicket,
    budget: std::time::Duration,
) -> AttachAnswer {
    struct GiveUp<'a> {
        handle: &'a SessionHandle,
        ticket: &'a AttachTicket,
        taken: bool,
    }
    impl Drop for GiveUp<'_> {
        fn drop(&mut self) {
            if self.taken || self.ticket.abandon() {
                return;
            }
            let Some(client) = self.ticket.client() else { return };
            let detach = move || Addressed { from: None, cmd: SessionCommand::Detach { client } };
            match (self.handle.send_addressed(detach()), tokio::runtime::Handle::try_current()) {
                // The session is gone, and its clients with it.
                (Ok(()) | Err(TransportError::Closed), _) => {}
                // Its command queue is full: try again for a moment.
                (Err(TransportError::Backpressure), Ok(rt)) => {
                    let handle = self.handle.clone();
                    rt.spawn(async move {
                        for _ in 0..DETACH_RETRIES {
                            tokio::time::sleep(DETACH_RETRY_EVERY).await;
                            match handle.send_addressed(detach()) {
                                Err(TransportError::Backpressure) => {}
                                _ => return,
                            }
                        }
                        tracing::warn!(session = %handle.id, ?client, "attach: given up on after the session attached it, and the detach was not sent: its command queue stayed full");
                    });
                }
                (Err(e), _) => {
                    tracing::warn!(session = %self.handle.id, ?client, "attach: given up on after the session attached it, and the detach was not sent: {e}");
                }
            }
        }
    }
    fn mine(env: Envelope, to: Option<Audience>) -> Option<AttachAnswer> {
        if to.is_some_and(|address| env.audience != address) {
            return None;
        }
        match env.event {
            SessionEventWire::Attached { client, snapshot } => Some(AttachAnswer::Attached(client, snapshot)),
            SessionEventWire::AttachRefused { message } => Some(AttachAnswer::Refused(message)),
            _ => None,
        }
    }
    use broadcast::error::{RecvError, TryRecvError};
    let to = handle.external_attach_lock().is_none().then(|| ticket.audience());
    let mut give_up = GiveUp { handle, ticket, taken: false };
    let mut deadline = tokio::time::Instant::now() + budget;
    let mut answering = false;
    let answer = loop {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Ok(env)) => {
                if let Some(a) = mine(env, to) {
                    break a;
                }
            }
            // Events were dropped. An answer already on the stream may be
            // among them: it is in what is left to read now, or it is gone.
            // (One not sent yet comes after everything dropped.)
            Ok(Err(RecvError::Lagged(_))) if ticket.is_sent() => loop {
                match rx.try_recv() {
                    Ok(env) => {
                        if let Some(a) = mine(env, to) {
                            give_up.taken = matches!(a, AttachAnswer::Attached(..));
                            return a;
                        }
                    }
                    Err(TryRecvError::Lagged(_)) => {}
                    Err(TryRecvError::Empty) => return AttachAnswer::Lost,
                    Err(TryRecvError::Closed) => return AttachAnswer::Closed,
                }
            },
            Ok(Err(RecvError::Lagged(_))) => {}
            Ok(Err(RecvError::Closed)) => break AttachAnswer::Closed,
            Err(_) if answering => break AttachAnswer::Lost,
            Err(_) if ticket.abandon() => break AttachAnswer::TimedOut,
            // Already answering: the answer is emitted without awaiting.
            Err(_) => {
                answering = true;
                deadline = tokio::time::Instant::now() + ATTACH_ANSWER_GRACE;
            }
        }
    };
    give_up.taken = matches!(answer, AttachAnswer::Attached(..));
    answer
}

impl LocalTransport {
    /// Attach in-process as a `Mirror` (= `attach_with(.., Mirror)`).
    pub async fn attach(
        handle: SessionHandle,
        meta: ClientMeta,
    ) -> Result<(Self, AttachSnapshot), TransportError> {
        Self::attach_with(handle, meta, AttachMode::Mirror).await
    }

    /// Attach in-process: serialize untagged custom-actor handshakes, then
    /// send Attach and wait for the snapshot. Built-in actors run concurrently.
    pub async fn attach_with(
        handle: SessionHandle,
        meta: ClientMeta,
        mode: AttachMode,
    ) -> Result<(Self, AttachSnapshot), TransportError> {
        let legacy = match handle.external_attach_lock() {
            Some(lock) => Some(tokio::time::timeout(ATTACH_TIMEOUT_PARKED, lock.lock()).await
                .map_err(|_| TransportError::Protocol("attach queue timed out".into()))?),
            None => None,
        };
        // Subscribe BEFORE sending so the Attached reply cannot be missed.
        // The answer is addressed to this Attach's ticket: other attaches
        // may be in flight on the same handle (the daemon's connections).
        let mut rx = handle.subscribe();
        let ticket = AttachTicket::new();
        handle.send_attach(meta, mode, None, ticket.clone())?;

        let timeout = if handle.lifecycle() == super::types::SessionLifecycle::Parked {
            ATTACH_TIMEOUT_PARKED
        } else {
            ATTACH_TIMEOUT
        };
        let (client, snapshot) = match await_attach(&handle, &mut rx, &ticket, timeout).await {
            AttachAnswer::Attached(client, snapshot) => (client, snapshot),
            AttachAnswer::Refused(message) => return Err(TransportError::Refused(message)),
            AttachAnswer::Closed => return Err(TransportError::Closed),
            AttachAnswer::TimedOut => return Err(TransportError::Protocol("attach timed out".into())),
            AttachAnswer::Lost => return Err(TransportError::Protocol("attach: the answer was lost".into())),
        };
        drop(legacy);
        let meta = snapshot.meta.clone();
        Ok((
            Self {
                handle,
                rx,
                client,
                meta,
                mode,
                input_owner: snapshot.input_owner,
                roster: Roster::from_snapshot(&snapshot),
                client_input: snapshot.client_input,
                ended: false,
            },
            snapshot,
        ))
    }

    pub fn handle(&self) -> &SessionHandle {
        &self.handle
    }
}

#[async_trait::async_trait]
impl ClientTransport for LocalTransport {
    fn session_id(&self) -> &SessionId {
        &self.handle.id
    }

    fn meta(&self) -> &SessionMeta {
        &self.meta
    }

    /// Stamped with this attachment, like a socket client's frames: its
    /// replies come back here and ownership applies. A host action goes
    /// through [`LocalTransport::handle`]`.send()`.
    async fn send(&self, cmd: SessionCommand) -> Result<(), TransportError> {
        self.handle.send_from(self.client, cmd).await
    }

    async fn send_from_self(&self, cmd: SessionCommand) -> Result<(), TransportError> {
        self.handle.send_from(self.client, cmd).await
    }

    async fn next_event(&mut self) -> Option<Envelope> {
        if self.ended {
            return None;
        }
        // The handle itself holds a broadcast sender, so `Closed` never
        // fires on its own: end-of-stream is `Ended` or the actor going away
        // (drain what it left behind first). Another attachment's reply, or
        // the host's, is not ours: skip it; a shared reply arrives projected
        // for this attachment.
        let recv = loop {
            let recv = tokio::select! {
                biased;
                r = self.rx.recv() => r,
                _ = self.handle.closed() => match self.rx.try_recv() {
                    Ok(env) => Ok(env),
                    Err(broadcast::error::TryRecvError::Lagged(n)) => {
                        Err(broadcast::error::RecvError::Lagged(n))
                    }
                    Err(_) => Err(broadcast::error::RecvError::Closed),
                },
            };
            match recv {
                Ok(env) => match deliver(env, Subscriber::Attachment(self.client)) {
                    Some(env) => break Ok(env),
                    None => continue,
                },
                Err(e) => break Err(e),
            }
        };
        match recv {
            Ok(env) => {
                match &env.event {
                    SessionEventWire::Ended { .. } => self.ended = true,
                    SessionEventWire::InputOwnerChanged { to, .. } => self.input_owner = *to,
                    other => self.roster.apply(other),
                }
                Some(env)
            }
            Err(broadcast::error::RecvError::Lagged(n)) => {
                // server.rs Lagged pattern: warn, tell the client once, keep going.
                tracing::warn!(session = %self.handle.id, dropped = n, "session event stream lagged");
                Some(Envelope::new(
                    self.handle.id.clone(),
                    u64::MAX,
                    chrono::Utc::now(),
                    SessionEventWire::SystemNotice(format!("event stream lagged; {n} dropped")),
                ))
            }
            Err(broadcast::error::RecvError::Closed) => {
                self.ended = true;
                None
            }
        }
    }

    fn view(&self) -> Arc<RuntimeView> {
        Arc::clone(&self.handle.view())
    }

    fn client_id(&self) -> ClientId {
        self.client
    }

    fn mode(&self) -> AttachMode {
        self.mode
    }

    fn input_owner(&self) -> Option<ClientId> {
        self.input_owner
    }

    fn roster(&self) -> Roster {
        self.roster.clone()
    }

    fn client_input(&self) -> ClientInput {
        self.client_input
    }

    async fn reconnect(&mut self, _mode: AttachMode) -> Result<AttachSnapshot, TransportError> {
        Err(TransportError::Unsupported("reconnect: in-process transport"))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn skew_notice_only_when_the_binaries_differ() {
        use super::{version_skew_notice, BinaryId};
        let bin = |version: &str, build: &str| BinaryId { version: version.into(), build: build.into() };
        assert_eq!(version_skew_notice(&bin("0.10.2", "cd1fbf50"), &bin("0.10.2", "cd1fbf50"), "s"), None);
        // An older release.
        let n = version_skew_notice(&bin("0.10.1", "be670c09"), &bin("0.10.2", "cd1fbf50"), "20261011-041552-79cc")
            .unwrap();
        assert!(n.starts_with("this client is synaps 0.10.1 but the daemon is 0.10.2 —"), "{n}");
        assert!(n.ends_with("synaps --attach 20261011-041552-79cc"), "{n}");
        // Same release, another build (a reload onto a newer merge batch).
        let n = version_skew_notice(&bin("0.10.2", "ae490b32"), &bin("0.10.2", "cd1fbf50"), "s").unwrap();
        assert!(n.starts_with("this client is synaps 0.10.2 (ae490b32) but the daemon is 0.10.2 (cd1fbf50)"), "{n}");
        // Unknown build on either side (an older daemon, a packaged build):
        // versions only.
        assert_eq!(version_skew_notice(&bin("0.10.2", "ae490b32"), &bin("0.10.2", ""), "s"), None);
        assert_eq!(version_skew_notice(&bin("0.10.2", ""), &bin("0.10.2", "cd1fbf50"), "s"), None);
    }

    /// 04-tui I3: a client NEWER than the daemon was told to restart itself,
    /// which relaunches the same new binary. It must say to reload the daemon.
    #[test]
    fn skew_notice_names_the_side_that_is_behind() {
        use super::{version_skew_notice, BinaryId};
        let bin = |version: &str, build: &str| BinaryId { version: version.into(), build: build.into() };
        // Client newer (the usual upgrade path): reload the daemon.
        let n = version_skew_notice(&bin("0.10.3", "be670c09"), &bin("0.10.2", "cd1fbf50"), "s").unwrap();
        assert!(n.starts_with("this client is synaps 0.10.3 but the daemon is 0.10.2 —"), "{n}");
        assert!(n.contains("run `synaps daemon reload`"), "{n}");
        assert!(!n.to_lowercase().contains("restart the client"), "{n}");
        assert!(!n.contains("synaps --attach"), "{n}");
        // Numeric, not lexical: 0.10.0 is newer than 0.9.9.
        let n = version_skew_notice(&bin("0.10.0", ""), &bin("0.9.9", ""), "s").unwrap();
        assert!(n.contains("run `synaps daemon reload`"), "{n}");
        // Client older: restart the client, as before.
        let n = version_skew_notice(&bin("0.9.9", ""), &bin("0.10.0", ""), "s").unwrap();
        assert!(n.contains("Restart the client"), "{n}");
        assert!(!n.contains("daemon reload"), "{n}");
        // Same version, another build: which is newer is unknown; both remedies.
        let n = version_skew_notice(&bin("0.10.2", "ae490b32"), &bin("0.10.2", "cd1fbf50"), "s").unwrap();
        assert!(n.contains("run `synaps daemon reload`"), "{n}");
        assert!(n.contains("restart the client"), "{n}");
        assert!(n.contains("synaps --attach s"), "{n}");
    }

    /// An older daemon's `Welcome` has no build: it parses, build unknown.
    #[test]
    fn welcome_without_a_build_parses() {
        let w: super::super::wire::Welcome = serde_json::from_value(serde_json::json!({
            "protocol_version": 3, "daemon_version": "0.10.1", "pid": 7, "profile": null,
            "sessions": [], "progressive_tool_disclosure": true, "generation": 2
        }))
        .unwrap();
        assert_eq!(super::BinaryId::of(&w), super::BinaryId { version: "0.10.1".into(), build: String::new() });
    }

    use super::*;
    use crate::session::types::*;
    use crate::{LlmEvent, SessionEvent, StreamEvent};

    async fn next(t: &mut LocalTransport) -> Envelope {
        tokio::time::timeout(std::time::Duration::from_secs(2), t.next_event())
            .await
            .expect("timely")
            .expect("open")
    }

    /// Debug strings of every `Stream(_)` up to and including the next `Conversation`.
    async fn collect(t: &mut LocalTransport) -> Vec<String> {
        let mut out = Vec::new();
        loop {
            let env = next(t).await;
            let done = matches!(env.event, SessionEventWire::Conversation(_));
            if matches!(env.event, SessionEventWire::Stream(_)) {
                out.push(format!("{:?}", env.event));
            }
            if done {
                break;
            }
        }
        out
    }

    fn digest_meta() -> ClientMeta {
        let mut m = ClientMeta::new(ClientKind::Attach);
        m.history = HistoryMode::Digest;
        m
    }

    /// A 0.13.0 custom actor receives Addressed and replies without tickets.
    /// Two transports must not both accept the first broadcast refusal.
    #[tokio::test]
    async fn custom_actor_attach_replies_remain_unambiguous() {
        use crate::session::handle::echo;
        let id = SessionId::from("custom");
        let (handle, mut ep) = SessionHandle::new(echo::meta_for(&id), echo::view_for());
        let first = LocalTransport::attach(handle.clone(), ClientMeta::new(ClientKind::Tui));
        let second = LocalTransport::attach(handle.clone(), ClientMeta::new(ClientKind::Attach));
        let actor = async {
            for seq in 0..2 {
                let Addressed { from: None, cmd: SessionCommand::Attach { client, mode: _, owner: None } } =
                    ep.cmd_rx.recv().await.unwrap() else { panic!("expected a host attach") };
                tokio::task::yield_now().await;
                assert!(ep.cmd_rx.is_empty());
                let message = format!("{:?}", client.kind);
                let reply = SessionEventWire::AttachRefused { message };
                ep.events.send(Envelope::new(id.clone(), seq, chrono::Utc::now(), reply)).unwrap();
            }
        };
        let (a, b, ()) = tokio::join!(first, second, actor);
        assert!(matches!(a, Err(TransportError::Refused(m)) if m == "Tui"));
        assert!(matches!(b, Err(TransportError::Refused(m)) if m == "Attach"));
    }

    /// #457: a waiter takes the answer to its own Attach. `b` subscribed
    /// before `a`'s answer was emitted, so that answer is the first one on
    /// its stream; it is another client's id and a snapshot built for
    /// another `ClientMeta`.
    #[tokio::test]
    async fn a_waiter_skips_another_attachs_answer() {
        let (handle, task) = SessionHandle::echo_for_test(SessionId::from("lt-race"));
        let mut rx_b = handle.subscribe();
        let (mut a, snap_a) = LocalTransport::attach(handle.clone(), ClientMeta::new(ClientKind::Tui)).await.unwrap();
        assert!(snap_a.display_tail.is_none(), "a full client's snapshot");

        let ticket = AttachTicket::new();
        handle.send_attach(digest_meta(), AttachMode::Mirror, None, ticket.clone())
            .unwrap();
        let AttachAnswer::Attached(b, snap_b) = await_attach(&handle, &mut rx_b, &ticket, ATTACH_TIMEOUT).await else {
            panic!("b's attach is answered");
        };
        assert_ne!(b, a.client_id(), "b got its own client id, not a's");
        assert!(snap_b.display_tail.is_some(), "b got the digest snapshot built for it, not a's");
        // What follows b's own answer on its stream is kept: its join.
        assert!(matches!(
            rx_b.recv().await.unwrap().event,
            SessionEventWire::ClientJoined { client, .. } if client == b
        ));

        // a, already attached, is never delivered b's answer.
        handle.send(SessionCommand::Detach { client: b }).await.unwrap();
        loop {
            match next(&mut a).await.event {
                SessionEventWire::Attached { .. } => panic!("another attach's answer reached an attached client"),
                SessionEventWire::ClientLeft { client } if client == b => break,
                _ => {}
            }
        }
        drop(a);
        drop(handle);
        let _ = task.await;
    }

    /// #457, the journal-locked endpoint: its refusal reaches the attach
    /// that asked, not another waiter on the same handle, and no subscriber.
    #[tokio::test]
    async fn a_refusal_reaches_only_its_asker() {
        let id = SessionId::from("lt-locked");
        let (handle, _task) =
            crate::session::handle::locked_placeholder::spawn(id, SessionConfig::default(), "pid 1 (tui)".into());
        // b waits on the same handle; its own Attach is not answered yet.
        let mut rx_b = handle.subscribe();
        let mut watch = handle.subscribe();
        let ticket_b = AttachTicket::new();

        let refused = LocalTransport::attach(handle.clone(), ClientMeta::new(ClientKind::Tui)).await;
        assert!(matches!(refused, Err(TransportError::Refused(ref m)) if m.contains("journal locked")), "a is refused");

        let env = loop {
            let env = watch.recv().await.unwrap();
            if matches!(env.event, SessionEventWire::AttachRefused { .. }) {
                break env;
            }
        };
        assert!(delivers(&env, Subscriber::Attachment(ClientId(1))).is_none(), "not for an attachment");
        assert!(delivers(&env, Subscriber::Host).is_none(), "not for a host listener");

        let waited = await_attach(&handle, &mut rx_b, &ticket_b, std::time::Duration::from_millis(200)).await;
        assert!(matches!(waited, AttachAnswer::TimedOut), "b did not take a's refusal");

        // b's own Attach gets its own refusal.
        let ticket_b = AttachTicket::new();
        handle.send_attach(digest_meta(), AttachMode::Mirror, None, ticket_b.clone())
            .unwrap();
        assert!(matches!(await_attach(&handle, &mut rx_b, &ticket_b, ATTACH_TIMEOUT).await, AttachAnswer::Refused(_)));
        assert!(ticket_b.is_sent() && ticket_b.client().is_none(), "a refusal is marked sent and names no client");
    }

    /// A waiter that gave up leaves nobody attached: the session answers an
    /// abandoned ticket with nothing. A ticket the session is already
    /// answering cannot be abandoned: the answer is there to take.
    #[tokio::test]
    async fn an_abandoned_attach_attaches_nobody() {
        let (handle, task) = SessionHandle::echo_for_test(SessionId::from("lt-gone"));
        let mut rx = handle.subscribe();
        let gone = AttachTicket::new();
        assert!(gone.abandon());
        assert!(!gone.answer(Some(ClientId(1))), "abandoned first: never answered");
        assert_eq!(gone.client(), None);
        handle.send_attach(ClientMeta::new(ClientKind::Tui), AttachMode::Mirror, None, gone)
            .unwrap();
        // The next attach is the session's first client.
        let (t, _) = LocalTransport::attach(handle.clone(), ClientMeta::new(ClientKind::Tui)).await.unwrap();
        assert_eq!(t.client_id(), ClientId(1), "the abandoned attach minted no client");
        while let Ok(env) = rx.try_recv() {
            assert!(
                !matches!(env.event, SessionEventWire::ClientJoined { client, .. } if client != t.client_id()),
                "nobody joined for the abandoned attach"
            );
        }

        let answering = AttachTicket::new();
        assert!(answering.answer(Some(ClientId(7))));
        assert!(!answering.abandon(), "the answer is on its way: the waiter takes it");
        assert_eq!(answering.client(), Some(ClientId(7)), "and the ticket names the client meanwhile");
        drop(t);
        drop(handle);
        let _ = task.await;
    }

    /// Attach on `handle` with a ticket and let the session answer it,
    /// read by nobody: the ticket's client is attached.
    async fn answered_unread(handle: &SessionHandle) -> (AttachTicket, ClientId) {
        let mut watch = handle.subscribe();
        let ticket = AttachTicket::new();
        handle.send_attach(ClientMeta::new(ClientKind::Tui), AttachMode::Mirror, None, ticket.clone())
            .unwrap();
        loop {
            if let SessionEventWire::ClientJoined { client, .. } = watch.recv().await.unwrap().event {
                assert_eq!(ticket.client(), Some(client), "the ticket names the attached client");
                assert!(ticket.is_sent());
                return (ticket, client);
            }
        }
    }

    /// `client` left, and the next attach finds the session empty.
    async fn left_nobody_attached(handle: &SessionHandle, watch: &mut broadcast::Receiver<Envelope>, client: ClientId) {
        loop {
            let env = tokio::time::timeout(std::time::Duration::from_secs(5), watch.recv())
                .await
                .expect("the lost attach's client is detached");
            match env {
                Ok(env) if matches!(env.event, SessionEventWire::ClientLeft { client: c } if c == client) => break,
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(e) => panic!("{e}"),
            }
        }
        let (_t, snap) = LocalTransport::attach(handle.clone(), ClientMeta::new(ClientKind::Test)).await.unwrap();
        assert_eq!(snap.clients.len(), 1, "only the new client is attached: {:?}", snap.clients);
    }

    /// The waiter lagged past its own answer: the stream dropped it. It
    /// does not wait for an event that will never come: it fails at once,
    /// and the client the session attached for it is detached.
    #[tokio::test(start_paused = true)]
    async fn a_waiter_that_lagged_past_its_answer_fails_and_detaches() {
        let (handle, task) = SessionHandle::echo_for_test(SessionId::from("lt-lag"));
        let mut rx = handle.subscribe();
        let mut watch = handle.subscribe();
        let (ticket, client) = answered_unread(&handle).await;
        // Flood the stream past its capacity; `rx` reads none of it.
        let flood = crate::session::handle::events_cap() as u64 + 8;
        for id in 0..flood {
            handle.send(SessionCommand::Query { id, query: SessionQuery::View }).await.unwrap();
            loop {
                match watch.recv().await {
                    Ok(env) if matches!(env.event, SessionEventWire::QueryResult { id: got, .. } if got == id) => break,
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(e) => panic!("{e}"),
                }
            }
        }
        let mut watch = handle.subscribe();
        let t0 = tokio::time::Instant::now();
        let got = await_attach(&handle, &mut rx, &ticket, ATTACH_TIMEOUT).await;
        assert!(matches!(got, AttachAnswer::Lost), "the answer was dropped from the stream");
        assert_eq!(t0.elapsed(), std::time::Duration::ZERO, "known at once, not after a wait");
        left_nobody_attached(&handle, &mut watch, client).await;
        drop(handle);
        let _ = task.await;
    }

    /// Lagging before the answer is sent loses nothing: the answer comes
    /// after everything that was dropped.
    #[tokio::test(start_paused = true)]
    async fn a_waiter_that_lagged_before_its_answer_still_takes_it() {
        let (handle, task) = SessionHandle::echo_for_test(SessionId::from("lt-lag-early"));
        let mut rx = handle.subscribe();
        let mut watch = handle.subscribe();
        let flood = crate::session::handle::events_cap() as u64 + 8;
        for id in 0..flood {
            handle.send(SessionCommand::Query { id, query: SessionQuery::View }).await.unwrap();
            while !matches!(watch.recv().await, Ok(env) if matches!(env.event, SessionEventWire::QueryResult { id: got, .. } if got == id)) {}
        }
        let (ticket, client) = answered_unread(&handle).await;
        let got = await_attach(&handle, &mut rx, &ticket, ATTACH_TIMEOUT).await;
        assert!(matches!(got, AttachAnswer::Attached(c, _) if c == client));
        assert!(matches!(rx.recv().await.unwrap().event, SessionEventWire::ClientJoined { client: c, .. } if c == client));
        drop(handle);
        let _ = task.await;
    }

    /// The budget runs out with the ticket already answered, and the answer
    /// never reaches this waiter (here: it subscribed too late to see it,
    /// standing in for a session that died while answering). The wait is
    /// bounded by the grace, and the client is detached.
    #[tokio::test(start_paused = true)]
    async fn an_answer_that_never_arrives_is_waited_for_only_so_long() {
        let (handle, task) = SessionHandle::echo_for_test(SessionId::from("lt-noanswer"));
        let (ticket, client) = answered_unread(&handle).await;
        let mut rx = handle.subscribe();
        let mut watch = handle.subscribe();
        let budget = std::time::Duration::from_millis(50);
        let t0 = tokio::time::Instant::now();
        let got = tokio::time::timeout(std::time::Duration::from_secs(60), await_attach(&handle, &mut rx, &ticket, budget))
            .await
            .expect("bounded");
        assert!(matches!(got, AttachAnswer::Lost));
        assert_eq!(t0.elapsed(), budget + ATTACH_ANSWER_GRACE);
        left_nobody_attached(&handle, &mut watch, client).await;
        drop(handle);
        let _ = task.await;
    }

    /// The caller drops the wait after the session answered: the client it
    /// never learned about is detached all the same.
    #[tokio::test(start_paused = true)]
    async fn a_dropped_wait_detaches_the_client_it_never_took() {
        let (handle, task) = SessionHandle::echo_for_test(SessionId::from("lt-dropped"));
        let (ticket, client) = answered_unread(&handle).await;
        let mut rx = handle.subscribe();
        let mut watch = handle.subscribe();
        let wait = await_attach(&handle, &mut rx, &ticket, ATTACH_TIMEOUT);
        assert!(tokio::time::timeout(std::time::Duration::from_millis(10), wait).await.is_err());
        left_nobody_attached(&handle, &mut watch, client).await;
        drop(handle);
        let _ = task.await;
    }

    /// A ticket is settled once: answering it again (or after it was
    /// abandoned) changes nothing, so it never names a client that was not
    /// attached for it.
    #[test]
    fn a_settled_ticket_keeps_the_client_it_was_answered_with() {
        let t = AttachTicket::new();
        assert!(t.answer(Some(ClientId(7))));
        assert!(!t.answer(Some(ClientId(9))));
        assert_eq!(t.client(), Some(ClientId(7)));
        t.sent();
        assert!(!t.answer(None));
        assert_eq!(t.client(), Some(ClientId(7)));
        assert!(t.is_sent());

        let refused = AttachTicket::new();
        assert!(refused.answer(None));
        assert!(!refused.answer(Some(ClientId(3))));
        assert_eq!(refused.client(), None);
    }

    /// The session's command queue is full when the wait gives up on an
    /// attached client: the Detach is retried until it fits.
    #[tokio::test(start_paused = true)]
    async fn a_detach_that_does_not_fit_the_queue_is_retried() {
        use crate::session::handle::{echo, CMD_CHAN_CAP};
        let (handle, mut ep) = SessionHandle::new(echo::meta_for(&SessionId::from("lt-full")), echo::view_for());
        let ticket = AttachTicket::new();
        assert!(ticket.answer(Some(ClientId(5))));
        for _ in 0..CMD_CHAN_CAP {
            handle.send(SessionCommand::Cancel).await.unwrap();
        }
        assert!(matches!(handle.send(SessionCommand::Cancel).await, Err(TransportError::Backpressure)));
        let mut rx = handle.subscribe();
        let wait = await_attach(&handle, &mut rx, &ticket, ATTACH_TIMEOUT);
        assert!(tokio::time::timeout(std::time::Duration::from_millis(10), wait).await.is_err());
        // Still full for two retries, then the session catches up.
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        for _ in 0..CMD_CHAN_CAP {
            assert!(matches!(ep.cmd_rx.recv().await.unwrap().cmd, SessionCommand::Cancel));
        }
        let next = tokio::time::timeout(std::time::Duration::from_secs(5), ep.cmd_rx.recv()).await.expect("retried");
        assert!(matches!(next.unwrap().cmd, SessionCommand::Detach { client: ClientId(5) }));
    }

    #[tokio::test]
    async fn local_transport_round_trip_over_echo() {
        let (handle, task) = SessionHandle::echo_for_test(SessionId::from("lt-1"));
        let (mut t, snap) = LocalTransport::attach(handle, ClientMeta::new(ClientKind::Test))
            .await
            .unwrap();
        assert_eq!(t.session_id().as_str(), "lt-1");
        assert_eq!(t.client_id(), ClientId(1));
        assert_eq!(t.mode(), AttachMode::Mirror);
        assert!(t.input_owner().is_none());
        assert!(matches!(t.reconnect(AttachMode::Mirror).await, Err(TransportError::Unsupported(_))));
        assert_eq!(snap.meta.model, "echo");
        assert_eq!(t.view().model, "echo");
        assert!(snap.conversation.api_messages.is_empty());

        // ClientJoined follows Attached on the shared channel.
        let joined = next(&mut t).await;
        assert!(matches!(
            joined.event,
            SessionEventWire::ClientJoined {
                client: ClientId(1),
                kind: ClientKind::Test,
                ..
            }
        ));

        t.send(SessionCommand::Submit {
            text: "ping".into(),
            attachments: vec![],
        })
        .await
        .unwrap();

        let mut seen = Vec::new();
        loop {
            let env = next(&mut t).await;
            let done = matches!(env.event, SessionEventWire::Conversation(_));
            seen.push(env);
            if done {
                break;
            }
        }
        assert!(matches!(seen[0].event, SessionEventWire::TurnStarted { .. }));
        match &seen[1].event {
            SessionEventWire::Stream(StreamEvent::Llm(LlmEvent::Text(t))) => assert_eq!(t, "ping"),
            other => panic!("unexpected {other:?}"),
        }
        assert!(matches!(
            seen[3].event,
            SessionEventWire::Stream(StreamEvent::Session(SessionEvent::Done))
        ));
        let seqs: Vec<u64> = seen.iter().map(|e| e.seq).collect();
        assert!(seqs.windows(2).all(|w| w[1] == w[0] + 1), "gapless: {seqs:?}");

        // Query{View} answered with the published view.
        t.send(SessionCommand::Query {
            id: 7,
            query: SessionQuery::View,
        })
        .await
        .unwrap();
        let q = next(&mut t).await;
        match q.event {
            SessionEventWire::QueryResult { id, value } => {
                assert_eq!(id, 7);
                assert_eq!(value["model"], "echo");
            }
            other => panic!("unexpected {other:?}"),
        }

        // Detach does not end the session; End does.
        t.send(SessionCommand::Detach { client: t.client_id() })
            .await
            .unwrap();
        let left = next(&mut t).await;
        assert!(matches!(left.event, SessionEventWire::ClientLeft { client: ClientId(1) }));
        assert!(t.handle().is_alive());

        t.send(SessionCommand::End {
            reason: EndReason::HostShutdown,
        })
        .await
        .unwrap();
        let ended = next(&mut t).await;
        assert!(matches!(ended.event, SessionEventWire::Ended { .. }));
        task.await.unwrap();
        assert!(t.next_event().await.is_none());
        assert!(matches!(
            t.send(SessionCommand::Save).await,
            Err(TransportError::Closed)
        ));
    }

    #[tokio::test]
    async fn two_local_clients_see_the_same_stream() {
        let (handle, task) = SessionHandle::echo_for_test(SessionId::from("lt-2"));
        let (mut a, _) = LocalTransport::attach(handle.clone(), ClientMeta::new(ClientKind::Tui))
            .await
            .unwrap();
        let (mut b, snap_b) = LocalTransport::attach(handle.clone(), ClientMeta::new(ClientKind::Attach))
            .await
            .unwrap();
        assert_ne!(a.client_id(), b.client_id());
        assert_eq!(snap_b.clients.len(), 2);

        a.send(SessionCommand::Submit {
            text: "x".into(),
            attachments: vec![],
        })
        .await
        .unwrap();

        let sa = collect(&mut a).await;
        let sb = collect(&mut b).await;
        assert_eq!(sa, sb);
        assert_eq!(sa.len(), 3);

        drop((a, b, handle));
        task.await.unwrap();
    }
}
