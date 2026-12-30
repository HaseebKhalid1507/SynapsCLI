//! Identity, configuration, commands, events and the envelope — the entire
//! client↔session contract (PLAN-phase2 §2.1–§2.4). Everything a client can
//! send is serde-able from day one; `SessionEventWire::Stream` deliberately
//! is not (it carries the un-serialised `StreamEvent` in-process).

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::view::RuntimeView;

// ── identity + configuration ──────────────────────────────────────────────────

/// Conversation session id — the `Session.id` string (`{name}-{ts}-{pid}`; see
/// events/registry.rs sanitize rules). NOT the tools::activation::SessionId
/// (that is the per-runtime gate identity minted at Runtime::from_parts).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SessionId(pub String);

impl SessionId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for SessionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<String> for SessionId {
    fn from(s: String) -> Self {
        Self(s)
    }
}

impl From<&str> for SessionId {
    fn from(s: &str) -> Self {
        Self(s.to_string())
    }
}

/// Ordered key-value snapshot of a client's environment.
pub type SessionEnv = Vec<(String, String)>;

/// Secret env vars an OWNED session's creator forwards (`forward_secrets`):
/// exactly the vars [`capture_client_env`] strips as secrets. Held in the
/// daemon's memory for the session's lifetime only, applied to its tools'
/// env and never to `SessionConfig`, the journal, the reload record or any
/// log. `Debug` prints names only.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SecretEnv(pub SessionEnv);

impl std::fmt::Debug for SecretEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<&str> = self.0.iter().map(|(k, _)| k.as_str()).collect();
        write!(f, "SecretEnv({names:?})")
    }
}

/// What a session's tools spawn with: the session env snapshot, plus (owned
/// sessions with `forward_secrets` only) the forwarded secrets, kept apart
/// so no `Debug` of the runtime, the tool capabilities or a worker's
/// workspace can print them. Merged into a child's env only at spawn
/// ([`ToolEnv::spawn_vars`]).
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ToolEnv {
    pub vars: SessionEnv,
    secrets: Option<std::sync::Arc<SecretEnv>>,
}

impl ToolEnv {
    pub fn with_secrets(vars: SessionEnv, secrets: SecretEnv) -> Self {
        Self { vars, secrets: (!secrets.0.is_empty()).then(|| std::sync::Arc::new(secrets)) }
    }

    fn secret_vars(&self) -> &[(String, String)] {
        self.secrets.as_deref().map(|s| s.0.as_slice()).unwrap_or(&[])
    }

    /// One var as a child would see it.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.secret_vars()
            .iter()
            .chain(self.vars.iter())
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    /// The child's env, at spawn only: the session vars, each forwarded
    /// secret in place of a var of the same name.
    pub fn spawn_vars(&self) -> impl Iterator<Item = (&str, &str)> + '_ {
        let secrets = self.secret_vars();
        self.vars
            .iter()
            .filter(move |(k, _)| !secrets.iter().any(|(s, _)| s == k))
            .chain(secrets.iter())
            .map(|(k, v)| (k.as_str(), v.as_str()))
    }
}

impl From<SessionEnv> for ToolEnv {
    fn from(vars: SessionEnv) -> Self {
        Self { vars, secrets: None }
    }
}

impl std::fmt::Debug for ToolEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolEnv").field("vars", &self.vars).field("secrets", &self.secrets).finish()
    }
}

/// The capability that binds an owned session to its owner: minted by the
/// daemon at create, returned only to the creating connection, presented
/// again to re-bind after a daemon reload. `Debug` is redacted.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct OwnerToken(pub String);

impl OwnerToken {
    pub fn mint() -> Self {
        Self(uuid::Uuid::new_v4().simple().to_string())
    }
}

impl std::fmt::Debug for OwnerToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OwnerToken(<redacted>)")
    }
}

impl OwnerToken {
    /// Constant-time: how long a wrong token takes to refuse says nothing
    /// about how much of it was right.
    pub fn matches(&self, other: &OwnerToken) -> bool {
        let (a, b) = (self.0.as_bytes(), other.0.as_bytes());
        a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
    }
}

/// Daemon-set (`SessionConfig::owned`): the session is owned, bound to the
/// connection that presents `token`.
#[derive(Clone, Debug)]
pub struct OwnedConfig {
    pub token: OwnerToken,
    /// Restored by a reload's rehydrate: the session waits, unbound and
    /// holding its autonomous work, until the host arms the re-bind grace
    /// (`SessionCommand::ArmOwnerRebind`, once the new image accepts
    /// connections) and its owner re-binds. A fresh create arms the grace
    /// at once: its creator is attaching right now.
    pub restored: bool,
}

/// Host-side (never wire): an owner claim plus the claiming connection's
/// liveness. The connection task holds a drop guard on `alive` for as long
/// as it serves, so the actor learns its owner is gone when the task ends
/// for ANY reason (EOF, error, panic, an attach that timed out after this
/// was queued), even if no `Detach` ever arrives.
pub struct OwnerBind {
    pub claim: OwnerClaim,
    pub alive: tokio_util::sync::CancellationToken,
}

/// Host-side (never wire): ties one `SessionCommand::Attach` to its answer.
/// The ticket travels beside the command on the private actor queue. Its
/// reply address is unique per process and is never a real client ID.
///
/// It also settles a waiter that gives up: giving up and answering race on
/// one flag, so either the session attaches nobody for it, or it is
/// answered and the ticket says which client was attached
/// ([`client`](Self::client)), so a waiter that never reads the answer can
/// still detach it.
#[derive(Clone, Debug)]
pub struct AttachTicket {
    id: u64,
    state: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl AttachTicket {
    // `state` = phase (top 2 bits) | the attached client's id (the rest,
    // 0 = none), so answering sets both in one step.
    const SHIFT: u32 = 62;
    const WAITING: u64 = 0;
    const ANSWERED: u64 = 1;
    const ABANDONED: u64 = 2;
    /// Answered, and the answer is on the event stream.
    const SENT: u64 = 3;

    #[allow(clippy::new_without_default)] // each one is unique: not a default value
    pub fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self {
            id: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            state: Default::default(),
        }
    }

    /// The audience of this ticket's answer.
    pub(crate) fn audience(&self) -> Audience {
        // Real IDs fit in the low 62 bits (see `state`). Reserve the high
        // bit for host-only return addresses; no subscriber can claim one.
        Audience::Client(ClientId(self.id | ATTACH_ADDRESS))
    }

    fn phase(&self) -> u64 {
        self.state.load(std::sync::atomic::Ordering::SeqCst) >> Self::SHIFT
    }

    /// From `WAITING` only: a ticket is settled once.
    fn settle(&self, phase: u64, client: u64) -> bool {
        use std::sync::atomic::Ordering::SeqCst;
        let to = phase << Self::SHIFT | (client & ((1 << Self::SHIFT) - 1));
        self.state.compare_exchange(Self::WAITING, to, SeqCst, SeqCst).is_ok()
    }

    /// The session, about to answer: with `Attached` for `client`, or with
    /// a refusal (`None`). `false` when the waiter already gave up (or the
    /// ticket was answered before), and then it must not attach anyone.
    /// After `true` it emits the answer without awaiting anything, then
    /// calls [`sent`](Self::sent).
    #[must_use]
    pub(crate) fn answer(&self, client: Option<ClientId>) -> bool {
        self.settle(Self::ANSWERED, client.map_or(0, |c| c.0))
    }

    /// The session: the answer is on the event stream.
    pub(crate) fn sent(&self) {
        use std::sync::atomic::Ordering::SeqCst;
        // ANSWERED (01) -> SENT (11); the client bits stay.
        let _ = self.state.fetch_update(SeqCst, SeqCst, |s| {
            (s >> Self::SHIFT == Self::ANSWERED).then_some(s | Self::SENT << Self::SHIFT)
        });
    }

    /// The waiter, giving up: `false` when the session answered first.
    #[must_use]
    pub fn abandon(&self) -> bool {
        self.settle(Self::ABANDONED, 0) || self.phase() == Self::ABANDONED
    }

    /// The client the session attached for this ticket: `None` until it
    /// answers, and for a refused or abandoned attach.
    pub fn client(&self) -> Option<ClientId> {
        let s = self.state.load(std::sync::atomic::Ordering::SeqCst);
        let client = s & ((1 << Self::SHIFT) - 1);
        (matches!(s >> Self::SHIFT, Self::ANSWERED | Self::SENT) && client != 0).then_some(ClientId(client))
    }

    /// The answer is on the event stream: a waiter that reads to the end of
    /// its subscription without finding it has lost it (it lagged).
    pub fn is_sent(&self) -> bool {
        self.phase() == Self::SENT
    }
}

/// A connection's claim to be an owned session's owner: the token, plus the
/// secrets it forwards (`None` = forward none).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerClaim {
    pub token: OwnerToken,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forward_secrets: Option<SecretEnv>,
}

/// The secrets [`capture_client_env`] strips from this process's env, with
/// their values: what an owned create with `forward_secrets` sends.
pub fn capture_client_secrets() -> SecretEnv {
    client_secret_env(std::env::vars())
}

/// The pure part of [`capture_client_secrets`]: the vars `strip_client_env`
/// records as stripped secrets. Client-only `SYNAPS_*` knobs never go, even
/// with a secret-looking name.
pub fn client_secret_env(vars: impl IntoIterator<Item = (String, String)>) -> SecretEnv {
    let mut out: SessionEnv = vars
        .into_iter()
        .filter(|(k, v)| {
            let upper = k.to_ascii_uppercase();
            let client_only = ENV_STRIP_PREFIXES.iter().any(|p| upper.starts_with(p));
            !client_only && (is_secret_key(k) || agent_core::core::config::is_secret_env_value(v))
        })
        .collect();
    out.sort_by(|(a, _), (b, _)| a.cmp(b));
    SecretEnv(out)
}

/// Prefixes stripped from the client env before it enters the session.
/// These are client-only or daemon-only knobs — never session identity.
const ENV_STRIP_PREFIXES: &[&str] = &[
    "SYNAPS_CLIENT_",
    "SYNAPS_TUI_",
    "SYNAPS_DAEMON_",
    "SYNAPS_MEM_TRACE",
];

/// Secret patterns (case-insensitive suffix/infix) stripped at the client.
/// Secrets never reach the daemon — the broker owns credentials.
/// Build a [`SessionEnv`] from the current process environment, stripping
/// client-only prefixes and secrets. Returns `(kept_env, stripped_secret_names)`.
/// The stripped names are ONLY the secrets (not `SYNAPS_*` prefixes, those are noise).
/// Used by thin clients before `Hello`.
pub fn capture_client_env() -> (SessionEnv, Vec<String>) {
    strip_client_env(std::env::vars())
}

/// The pure part of [`capture_client_env`]: filter `vars` (unit-testable
/// without touching the process environment).
pub fn strip_client_env(
    vars: impl IntoIterator<Item = (String, String)>,
) -> (SessionEnv, Vec<String>) {
    let mut env: SessionEnv = Vec::new();
    let mut stripped: Vec<String> = Vec::new();
    for (k, v) in vars {
        // A credential VALUE is stripped whatever its key is called
        // (`DATABASE_URL=postgres://u:p@h`): the name denylist alone let it
        // through to the daemon and the session files.
        let secret_value = agent_core::core::config::is_secret_env_value(&v);
        if should_strip_env(&k) || secret_value {
            // Only record secret names, not SYNAPS_* prefix noise.
            if is_secret_key(&k) || secret_value {
                stripped.push(k);
            }
        } else {
            env.push((k, v));
        }
    }
    env.sort_by(|(a, _), (b, _)| a.cmp(b));
    stripped.sort();
    (env, stripped)
}

/// Whether a key should be stripped from the client env snapshot.
pub fn should_strip_env(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    for prefix in ENV_STRIP_PREFIXES {
        if upper.starts_with(prefix) {
            return true;
        }
    }
    is_secret_key(&upper)
}

/// Whether a key matches the secret denylist (case-insensitive).
/// Delegates to the canonical implementation in `agent_core::core::config`.
pub fn is_secret_key(key: &str) -> bool {
    agent_core::core::config::is_secret_key(key)
}

/// Everything `EngineHost::create_session` needs. Serializable: it is the
/// payload of the wire `Attach::Create`. Mirrors `EngineOpts` minus the
/// host-level fields (profile, no_extensions), plus the per-session facts a
/// daemon cannot inherit from its own process (cwd, env overlay).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionConfig {
    /// `EngineOpts.continue_session`. `Some(None)` = bare `--continue` (most
    /// recent journal). Plain serde encodes `Some(None)` as `null` and decodes
    /// that as `None`, so the daemon could never receive a bare `--continue`
    /// (soak F21) — `double_option` keeps the two levels apart on the wire.
    #[serde(default, with = "double_option", skip_serializing_if = "Option::is_none")]
    pub continue_session: Option<Option<String>>,
    /// `EngineOpts.system`.
    #[serde(default)]
    pub system: Option<String>,
    /// `EngineOpts.prompt_manifest`.
    #[serde(default)]
    pub prompt_manifest: Option<PathBuf>,
    /// Per-session working directory. `None` = process cwd (in-process hosts
    /// pass `None` today → byte-identical). The daemon ALWAYS fills it from
    /// `Hello.cwd`.
    #[serde(default)]
    pub cwd: Option<PathBuf>,
    /// Per-session environment snapshot. `None` = inherit process env
    /// (in-process hosts). The daemon fills it from `Hello.env` on
    /// `Attach::Create` only; attaching to an existing session does not
    /// change the creator's env.
    #[serde(default)]
    pub env: Option<SessionEnv>,
    /// Names of environment variables stripped as secrets at the client
    /// (e.g. `GH_TOKEN`, `AWS_SECRET_ACCESS_KEY`). NOT the `SYNAPS_*`
    /// prefixes (those are noise). Used for loud notices when a tool fails
    /// referencing a stripped secret. Persisted in the journal (names only,
    /// never values).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_stripped: Vec<String>,
    /// `Confirm` hook results auto-approved (server `--auto-approve-confirms`).
    /// Interactive hosts: false.
    #[serde(default)]
    pub auto_approve_confirms: bool,
    /// CLI `--model` override applied after session resolution.
    #[serde(default)]
    pub model_override: Option<String>,
    /// Save policy: only "save at all" — the TUI/chat/rpc always save; tests
    /// may disable. Default `true`.
    #[serde(default = "default_true")]
    pub persist: bool,
    /// Headless-chat policy: after every turn, save + `assess_context` and
    /// auto-compact when the engine budget says so (chat.rs post-turn block).
    /// The TUI does its own compaction; default `false`.
    #[serde(default)]
    pub auto_compact: bool,
    /// Compaction transition policy: `InPlace` (default; chat, today's
    /// actor) or `LinkedSuccessor` (the TUI's successor-session chain).
    #[serde(default)]
    pub compaction_policy: CompactionPolicyWire,
    /// Block `create` on process-level extension discovery before emitting
    /// `on_session_start` (chat/daemon). The TUI passes `false`: the actor
    /// emits it from a spawned waiter so boot never blocks on discovery.
    #[serde(default = "default_true")]
    pub await_extensions: bool,
    /// Never `Park` this session (`--keep-warm`). Default `false`.
    #[serde(default)]
    pub keep_warm: bool,
    /// Who may drive this session ([`ClientInput`]); `None` = config
    /// `client_input`. An older daemon ignores it (and enforces the owner).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_input: Option<ClientInput>,
    /// `--name`: name the session at create (same rules as `/cmd saveas`;
    /// must be unique among saved sessions). Applied before the registry
    /// entry is written so `synaps send --session <name>` resolves at once.
    #[serde(default)]
    pub name: Option<String>,
    /// (E-P7, §S3) Hard per-session spend ceiling in USD. `None` = unbounded.
    /// Checked after every `Usage` stream event; a breach cancels the turn,
    /// revokes any armed driver, and emits `CostCapReached`. This is the
    /// host-owned circuit breaker for an actor-resident autonomous driver.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_session_cost: Option<f64>,
    /// Set by a daemon reload for a session it restores Parked (never on
    /// the wire): with `await_extensions=false`, `on_session_start` waits
    /// until the session is unparked instead of running right after create.
    #[serde(skip)]
    pub restore_parked: bool,
    /// Where this session's message times come from (never on the wire).
    /// `None` = the wall clock; tests inject a clock to advance time.
    #[serde(skip)]
    pub message_clock: Option<crate::runtime::message_time::MessageClock>,
    /// Set by the daemon (never on the wire, never in the reload record's
    /// config): this session is OWNED, bound to the connection that
    /// presents its token (see `docs/daemon-mode.md`, "Owned sessions").
    #[serde(skip)]
    pub owned: Option<OwnedConfig>,
    /// Set by a daemon reload (never on the wire; the reload record carries
    /// it beside the config): what the old image's actor held besides its
    /// journal, restored into the new actor's conversation cell.
    #[serde(skip)]
    pub restore_conversation: Option<RestoredConversation>,
}

/// A reloaded actor's conversation cell (`SessionConfig::restore_conversation`).
#[derive(Clone, Debug, PartialEq)]
pub struct RestoredConversation {
    /// Applied only when the new actor continues this journal.
    pub journal_id: String,
    pub supersedes: Vec<String>,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

fn default_true() -> bool {
    true
}

/// Serializable mirror of `runtime::compaction::CompactionPolicy`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactionPolicyWire {
    #[default]
    InPlace,
    LinkedSuccessor,
}

impl From<CompactionPolicyWire> for crate::runtime::compaction::CompactionPolicy {
    fn from(p: CompactionPolicyWire) -> Self {
        match p {
            CompactionPolicyWire::InPlace => Self::InPlace,
            CompactionPolicyWire::LinkedSuccessor => Self::LinkedSuccessor,
        }
    }
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            continue_session: None,
            system: None,
            prompt_manifest: None,
            cwd: None,
            env: None,
            env_stripped: Vec::new(),
            auto_approve_confirms: false,
            model_override: None,
            persist: true,
            auto_compact: false,
            compaction_policy: CompactionPolicyWire::InPlace,
            await_extensions: true,
            keep_warm: false,
            client_input: None,
            name: None,
            max_session_cost: None,
            restore_parked: false,
            message_clock: None,
            owned: None,
            restore_conversation: None,
        }
    }
}

/// Serializable copy of `engine::setup::ContinueInfo`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContinueInfoWire {
    pub session_id: String,
    /// "chain", "name", "compacted", or None.
    pub resolved_via: Option<String>,
    pub query: String,
    /// F24: notice when the session was followed through a compaction chain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction_notice: Option<String>,
}

impl From<&crate::engine::setup::ContinueInfo> for ContinueInfoWire {
    fn from(c: &crate::engine::setup::ContinueInfo) -> Self {
        Self {
            session_id: c.session_id.clone(),
            resolved_via: c.resolved_via.clone(),
            query: c.query.clone(),
            compaction_notice: c.compaction_notice.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionMeta {
    /// The actor (what `Attach::Existing` takes). Not a conversation: see
    /// `journal_id`.
    pub id: SessionId,
    pub name: Option<String>,
    pub model: String,
    pub cwd: Option<PathBuf>,
    /// When the conversation this actor holds began. Kept across a
    /// compaction (the chain's start) and a reload; moves with `/clear` and
    /// an in-session `/resume` (in listings; `Attached.meta` is the record
    /// at create).
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub continued: bool,
    pub continue_info: Option<ContinueInfoWire>,
    /// Daemon pid (in-process: this process).
    pub host_pid: u32,
    // ── filled at list time from the handle's cells (meta itself is frozen) ──
    #[serde(default)]
    pub lifecycle: SessionLifecycle,
    #[serde(default)]
    pub clients: usize,
    #[serde(default)]
    pub input_owner: Option<ClientId>,
    #[serde(default)]
    pub awaiting_input: usize,
    /// Every attached client, named. Empty from an older daemon.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roster: Vec<ClientInfo>,
    /// Who may drive ([`ClientInput`]); `None` from an older daemon (which
    /// enforces the owner: `Exclusive`). With `Shared`, `input_owner` is the
    /// active client, not the only one that may type.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_input: Option<ClientInput>,
    /// `conv.session.id`: the conversation this actor holds now. Key
    /// conversations by this, never by `id`. It differs from `id` after a
    /// LinkedSuccessor compaction, a `/clear`, an in-session `/resume`, and
    /// on an actor created while another live actor had the journal's id
    /// (it took a minted id). Empty from a very old daemon.
    #[serde(default)]
    pub journal_id: String,
    /// Set when the session's journal is locked by another process (F23):
    /// `"pid N (kind)"`. Shown in `daemon sessions`; cleared on unpark.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locked_by: Option<String>,
    /// Pinned (`KeepWarm{on}`, `/pin`): never parked, never idle-ended, and
    /// the daemon does not idle-exit while it is set. An older daemon omits
    /// it (→ false); an older client ignores it.
    #[serde(default)]
    pub pinned: bool,
    // ── state for the `/sessions` modal, published by the actor. An older
    //    daemon omits them (→ defaults); an older client ignores them. ──
    /// A turn or a compaction is running.
    #[serde(default)]
    pub busy: bool,
    /// When the session entered its current state (turn/compaction start,
    /// idle start, park time).
    #[serde(default)]
    pub state_since: Option<chrono::DateTime<chrono::Utc>>,
    /// When the idle park fires (Live, zero clients, grace armed). `None`
    /// when not armed — a worker re-check is not a park due.
    #[serde(default)]
    pub park_due: Option<chrono::DateTime<chrono::Utc>>,
    /// When a Parked session is evicted; `None` if not parked or never.
    #[serde(default)]
    pub evict_due: Option<chrono::DateTime<chrono::Utc>>,
    /// The live conversation's title, as of the last publish.
    #[serde(default)]
    pub title: Option<String>,
    /// Session cost in USD, as of the last publish.
    #[serde(default)]
    pub cost_usd: f64,
    /// API message count, as of the last publish.
    #[serde(default)]
    pub messages: usize,
    /// The workers that hold this session's park. Empty when none, when
    /// parked or ending, and from a daemon without `session_workers`
    /// (`wire::FEATURE_SESSION_WORKERS`). Filled in listings (`meta_live`:
    /// `Welcome.sessions`, `SessionList`) only. `Attached.meta` is the
    /// create-time record and never carries them, like the presence fields
    /// (design Q14): a client keeps workers from the listing, never from an
    /// attach. `busy` stays a turn or a compaction: clients combine the two.
    #[serde(default, skip_serializing_if = "SessionWorkers::is_empty")]
    pub workers: SessionWorkers,
    /// Saved rows only (`lifecycle: saved`, `CatalogPage`): the head
    /// journal's `updated_at`. Absent on held rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl SessionMeta {
    /// ` · 2 workers` while background workers run, else empty: listings
    /// append it to the state so idle-with-workers never reads as idle.
    pub fn workers_tag(&self) -> String {
        match self.workers.running {
            0 => String::new(),
            1 => " · 1 worker".into(),
            n => format!(" · {n} workers"),
        }
    }
}

/// How many worker rows a [`SessionMeta`] carries ([`SessionWorkers::more`]
/// counts the rest).
pub const SESSION_WORKER_ROWS: usize = 8;

/// A session's workers as listings see them: exactly the ones that hold its
/// park (`SubagentRegistry::holds_park`), the same predicate that keeps it
/// from parking.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionWorkers {
    /// Running and not stopping (a cancelled worker is not counted).
    #[serde(default)]
    pub running: u32,
    /// Running first (oldest first), then finished with an uncollected
    /// result (newest first). At most [`SESSION_WORKER_ROWS`].
    #[serde(default)]
    pub rows: Vec<WorkerRow>,
    /// Workers that hold the park but did not fit in `rows`.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub more: u32,
}

impl SessionWorkers {
    pub fn is_empty(&self) -> bool {
        self.running == 0 && self.rows.is_empty() && self.more == 0
    }
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// One worker in [`SessionWorkers`]. Field names match `SubagentDisplayRow`
/// and the status labels `WatchPage::status`, so a client keys both by
/// `handle_id`. Times are wall clock, stamped once.
///
/// Append-only: fields are only ever added, with `#[serde(default)]`; an
/// existing one is never removed, renamed or retyped. Rust clients (TUI,
/// `synaps daemon sessions`) decode a whole `SessionList` / `Welcome` as one
/// frame, so one row they cannot read would fail the entire listing.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorkerRow {
    /// `sa_12`: what `SessionQuery::SubagentWatch` and `subagent_*` take.
    pub handle_id: String,
    pub subagent_id: u64,
    pub agent_name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    /// `running` | `completed` | `cancelled` | `timed_out` | `failed`: a
    /// string, so a new status never breaks a client.
    pub status: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cancel_requested: bool,
    pub started_at: chrono::DateTime<chrono::Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Latest progress line. Not sampled yet: always empty.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub step: String,
    /// Tool calls so far; sent with `step`, under the same condition.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub tools: u32,
}

/// Where a session is in its park/unpark life (`SessionHandle::lifecycle`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionLifecycle {
    #[default]
    Live = 0,
    Parking = 1,
    Parked = 2,
    Ending = 3,
    /// A conversation on disk that this daemon does not hold. Sent only in
    /// `CatalogPage` replies (feature `session_page`); never in
    /// `Welcome.sessions`, `SessionList` or `Attached.meta`, whose 0.12.0
    /// readers have no fallback variant. Never stored by an actor.
    Saved = 4,
    /// A lifecycle this build does not know (from a newer daemon). Never
    /// stored by an actor, never sent.
    #[serde(other)]
    Unknown = 255,
}

impl SessionLifecycle {
    /// The handle's lifecycle cell. Never [`Self::Saved`]: a held session
    /// is not saved, so a listing built from handles cannot carry it.
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Parking,
            2 => Self::Parked,
            3 => Self::Ending,
            255 => Self::Unknown,
            _ => Self::Live,
        }
    }
}

pub use crate::core::config::ClientInput;

/// Minted by the actor per Attach.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ClientId(pub u64);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClientMeta {
    pub kind: ClientKind,
    /// `$TERM`, informational.
    pub terminal: Option<String>,
    /// Client-generated uuid; reattach dedup (day 3).
    pub instance: String,
    /// How much history this client wants mirrored (phase 4).
    #[serde(default)]
    pub history: HistoryMode,
    /// Display items in `Attached.display_tail` / `DisplayTail` queries (phase 4).
    #[serde(default = "default_tail_items")]
    pub tail_items: usize,
    /// Additive stream events this client can decode. Absent from older
    /// clients (all `false`), so a newer daemon never sends them one; an
    /// older daemon ignores the unknown field.
    #[serde(default, skip_serializing_if = "ClientCapabilities::is_none")]
    pub capabilities: ClientCapabilities,
    /// What this client asks to be called (`--as`, `SYNAPS_CLIENT_NAME`):
    /// a label, not a login — every client is the daemon's own user. The
    /// session resolves it ([`resolve_client_name`]) and reports the result
    /// in `ClientJoined`/`roster`. Absent = the kind's name. An older
    /// daemon ignores it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// Longest client name ([`validate_client_name`]).
pub const CLIENT_NAME_MAX: usize = 32;

/// A client name is 1–32 ASCII letters, digits, `-` or `_`, starting with
/// a letter or digit. The client checks before connecting; the daemon
/// checks again and refuses the handshake.
pub fn validate_client_name(name: &str) -> Result<(), String> {
    let ok_first = name.chars().next().is_some_and(|c| c.is_ascii_alphanumeric());
    let ok_rest = name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if name.is_empty() || name.len() > CLIENT_NAME_MAX || !ok_first || !ok_rest {
        return Err(format!(
            "invalid client name {name:?}: use 1-{CLIENT_NAME_MAX} letters, digits, '-' or '_', starting with a letter or digit"
        ));
    }
    Ok(())
}

/// `SYNAPS_CLIENT_NAME`, trimmed; `None` when unset or empty. Not
/// validated here: the caller reports a bad one.
pub fn client_name_from_env() -> Option<String> {
    std::env::var("SYNAPS_CLIENT_NAME")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// The name a joining client gets in a session: its requested name, or its
/// kind's name if it asked for none (or an invalid one), with the lowest
/// free `-N` suffix (N ≥ 2) if another client already has it. Names
/// compare case-insensitively.
pub fn resolve_client_name<'a>(
    requested: Option<&str>,
    kind: ClientKind,
    taken: impl IntoIterator<Item = &'a str>,
) -> String {
    let base = requested
        .filter(|n| validate_client_name(n).is_ok())
        .unwrap_or(kind.default_name());
    let taken: std::collections::HashSet<String> = taken.into_iter().map(str::to_ascii_lowercase).collect();
    if !taken.contains(&base.to_ascii_lowercase()) {
        return base.to_string();
    }
    (2..)
        .map(|n| format!("{base}-{n}"))
        .find(|c| !taken.contains(&c.to_ascii_lowercase()))
        .expect("an unbounded range always has a free suffix")
}

/// One attached client as every client sees it (`AttachSnapshot.roster`,
/// `ClientJoined`, `/clients`, `synaps daemon sessions`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientInfo {
    pub id: ClientId,
    /// Resolved by the session ([`resolve_client_name`]); unique in it.
    pub name: String,
    pub kind: ClientKind,
    pub mode: AttachMode,
    /// Unix ms.
    pub attached_at_ms: u64,
}

impl ClientInfo {
    /// `discord (#3)`: the name for people, the id for scripts that grep.
    pub fn label(&self) -> String {
        format!("{} (#{})", self.name, self.id.0)
    }
}

/// A client-side copy of the session's roster, kept current from the
/// attach snapshot, `ClientJoined` and `ClientLeft` (each transport owns
/// one).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Roster(Vec<ClientInfo>);

impl Roster {
    pub fn from_snapshot(snapshot: &AttachSnapshot) -> Self {
        let mut r = Self(snapshot.roster.clone());
        // An older daemon sends no roster: fall back to ids and kinds.
        if r.0.is_empty() {
            r.0 = snapshot
                .clients
                .iter()
                .map(|(id, kind)| ClientInfo {
                    id: *id,
                    name: kind.default_name().to_string(),
                    kind: *kind,
                    mode: AttachMode::Mirror,
                    attached_at_ms: 0,
                })
                .collect();
        }
        r
    }

    pub fn apply(&mut self, event: &SessionEventWire) {
        match event {
            SessionEventWire::ClientJoined { client, kind, name, mode } => {
                self.0.retain(|c| c.id != *client);
                self.0.push(ClientInfo {
                    id: *client,
                    name: if name.is_empty() { kind.default_name().to_string() } else { name.clone() },
                    kind: *kind,
                    mode: *mode,
                    // The event carries no time: it just happened.
                    attached_at_ms: chrono::Utc::now().timestamp_millis().max(0) as u64,
                });
                self.0.sort_by_key(|c| c.id.0);
            }
            SessionEventWire::ClientLeft { client } => self.0.retain(|c| c.id != *client),
            _ => {}
        }
    }

    pub fn clients(&self) -> &[ClientInfo] {
        &self.0
    }

    pub fn get(&self, id: ClientId) -> Option<&ClientInfo> {
        self.0.iter().find(|c| c.id == id)
    }

    /// `discord (#3)`, or `client #3` for an id not in the roster.
    pub fn label(&self, id: ClientId) -> String {
        self.get(id).map(ClientInfo::label).unwrap_or_else(|| format!("client #{}", id.0))
    }
}

/// Opt-in stream signals (see [`ClientMeta::capabilities`]). The daemon's
/// event enums nested under `Stream` (`WireLlmEvent`, ...) have no
/// `#[serde(other)]`: an older client fails the whole frame on an unknown
/// variant — and a failed frame reads as a dead socket (the TUI drops into
/// reconnect, whose `Attached` replay would carry the same variant). So
/// every new nested variant is sent only to a client that declares it here.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientCapabilities {
    /// `LlmEvent::ToolQueued` / `ToolStarted` (scheduler lane waits).
    #[serde(default)]
    pub tool_queue: bool,
    /// Knows `client_input = shared`: `OwnerChangeReason::Input` and
    /// `Attached.client_input`. Without it, a shared session is presented
    /// in owner terms (`wire::legacy_shared`).
    #[serde(default)]
    pub owner_reason_input: bool,
    /// Knows `EndReason::OwnerGone`. Without it, an observer of an owned
    /// session is told `Ended{ClientQuit}` (`wire::ended_for`).
    #[serde(default)]
    pub owner_gone: bool,
}

impl ClientCapabilities {
    /// What this build decodes.
    pub fn current() -> Self {
        Self { tool_queue: true, owner_reason_input: true, owner_gone: true }
    }

    fn is_none(&self) -> bool {
        *self == Self::default()
    }
}

/// Default for `ClientMeta.tail_items`: matches the TUI's resumed-display cap.
pub const DEFAULT_TAIL_ITEMS: usize = 120;

fn default_tail_items() -> usize {
    DEFAULT_TAIL_ITEMS
}

/// `SYNAPS_ATTACH_TAIL_ITEMS` (client side): display items requested in
/// `Attached.display_tail`; `DEFAULT_TAIL_ITEMS` when unset/invalid.
pub fn tail_items_from_env() -> usize {
    std::env::var("SYNAPS_ATTACH_TAIL_ITEMS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(DEFAULT_TAIL_ITEMS)
}

impl ClientMeta {
    /// Fresh meta with a random instance id and no terminal.
    pub fn new(kind: ClientKind) -> Self {
        Self {
            kind,
            terminal: None,
            instance: uuid::Uuid::new_v4().to_string(),
            history: HistoryMode::default(),
            tail_items: tail_items_from_env(),
            capabilities: ClientCapabilities::current(),
            name: None,
        }
    }

    /// With a requested name (see [`ClientMeta::name`]).
    pub fn named(mut self, name: Option<String>) -> Self {
        self.name = name;
        self
    }
}

/// What a client wants in `Attached` / `Conversation`: the full
/// `api_messages` mirror (`Full`, the 741b6b60 behaviour) or only the
/// digest + a daemon-side display tail (`Digest`, phase 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum HistoryMode {
    #[default]
    Full,
    Digest,
}

impl HistoryMode {
    /// `SYNAPS_CLIENT_HISTORY=full|digest`; `default` wins when unset or
    /// unrecognised.
    pub fn from_env_or(default: Self) -> Self {
        match std::env::var("SYNAPS_CLIENT_HISTORY").ok().as_deref().map(str::trim) {
            Some(v) if v.eq_ignore_ascii_case("full") => Self::Full,
            Some(v) if v.eq_ignore_ascii_case("digest") => Self::Digest,
            _ => default,
        }
    }

    /// What `synaps --attach` asks for (phase 4 B7: `Digest`).
    /// `SYNAPS_CLIENT_HISTORY=full` restores the 741b6b60 mirror wholesale.
    pub fn attach_client_default() -> Self {
        Self::Digest
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientKind {
    Tui,
    Chat,
    Attach,
    Rpc,
    Server,
    Test,
}

impl ClientKind {
    /// The name a client of this kind gets when it asks for none.
    pub fn default_name(self) -> &'static str {
        match self {
            Self::Tui => "tui",
            Self::Chat => "chat",
            Self::Attach => "attach",
            Self::Rpc => "rpc",
            Self::Server => "server",
            Self::Test => "test",
        }
    }
}

/// Attach mode. Ownership (B1): `Mirror` owns input iff nobody does,
/// `Takeover` steals it, `Observe` never owns it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachMode {
    Mirror,
    Takeover,
    Observe,
}

/// Actor-side client accounting (§8): `Detached` never cancels a stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttachState {
    Attached(usize),
    Detached { running: bool },
    /// Save + PTY teardown in progress (B3).
    Parking,
    /// `runtime`/`conv` dropped; `background` alive; unpark on Attach/wake (B3).
    Parked,
}

// ── prompts ───────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptKind {
    Secret,
    Confirm,
}

/// Fixed title `resolve_before_tool_call_result` uses for Confirm prompts
/// (runtime/mod.rs).
pub const CONFIRM_PROMPT_TITLE: &str = "Confirm tool call";
/// Fixed title `confirm_activation_with_host` uses for the `activate_tools`
/// y/yes gate (tools/discovery.rs). Everything not in the confirm set is
/// `Secret` (masked input).
pub const CONFIRM_ACTIVATION_PROMPT_TITLE: &str = "Confirm tool activation";

/// Which gate a `Confirm` prompt opens. Chosen where the prompt is raised
/// (`SecretPromptHandle::confirm_tool_call` / `confirm_activation`), never
/// read back from its title, and never on the wire: the gates differ in
/// what they take, so the answer's meaning is the gate's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfirmGate {
    /// The runtime's per-tool-call gate (`resolve_before_tool_call_result`):
    /// Allow, Allow all, Deny.
    ToolCall,
    /// The `activate_tools` gate (`tools::discovery`): Allow or Deny. Allow
    /// all is not an answer here.
    Activation,
}

/// What a raised prompt is, kept by the session beside the pending
/// [`PromptRequest`]. Its title and [`PromptKind`] are derived from it for
/// display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptPolicy {
    Confirm(ConfirmGate),
    /// A masked value (an API key, a sudo password): never trimmed or parsed.
    Secret,
}

/// What a `Confirm` answer decides, read by [`ConfirmGate::decide`]: the
/// one reading the gates, the session's notices and the outcome share.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfirmDecision {
    /// Allow this call.
    Allow,
    /// Allow this call and latch its source extensions (tool-call gate
    /// only; with no latch scope it allows this call only).
    AllowAll,
    Deny,
}

impl ConfirmGate {
    /// The dialog title for this gate.
    pub fn title(self) -> &'static str {
        match self {
            Self::ToolCall => CONFIRM_PROMPT_TITLE,
            Self::Activation => CONFIRM_ACTIVATION_PROMPT_TITLE,
        }
    }

    /// What `answer` decides at this gate. Trimmed, ASCII case-insensitive:
    /// `y` / `yes` allow; at the tool-call gate
    /// [`crate::tools::CONFIRM_ANSWER_ALLOW_ALL`] allows all; anything
    /// else, or no answer, denies. At the activation gate Allow all denies.
    pub fn decide(self, answer: Option<&str>) -> ConfirmDecision {
        let Some(answer) = answer.map(str::trim) else {
            return ConfirmDecision::Deny;
        };
        if answer.eq_ignore_ascii_case("y") || answer.eq_ignore_ascii_case("yes") {
            ConfirmDecision::Allow
        } else if self == Self::ToolCall && answer.eq_ignore_ascii_case(crate::tools::CONFIRM_ANSWER_ALLOW_ALL) {
            ConfirmDecision::AllowAll
        } else {
            ConfirmDecision::Deny
        }
    }
}

impl ConfirmDecision {
    /// Whether the gate opens for this call.
    pub fn allows(self) -> bool {
        self != Self::Deny
    }
}

impl PromptPolicy {
    pub fn kind(self) -> PromptKind {
        match self {
            Self::Confirm(_) => PromptKind::Confirm,
            Self::Secret => PromptKind::Secret,
        }
    }

    /// What answering `value` applies once the waiting call has it. A
    /// Secret's value is taken as given: `Some` (even empty) is
    /// `Answered`, `None` is `Denied`. `Allowed` means the gate opened, not
    /// that the tool then succeeded.
    pub fn outcome(self, value: Option<&str>) -> PromptOutcome {
        match self {
            Self::Confirm(gate) if gate.decide(value).allows() => PromptOutcome::Allowed,
            Self::Confirm(_) => PromptOutcome::Denied,
            Self::Secret if value.is_some() => PromptOutcome::Answered,
            Self::Secret => PromptOutcome::Denied,
        }
    }
}

/// What the session applied when a prompt left the pending set, carried on
/// `PromptResolved` and `AnswerRefused`. An older daemon sends none; a newer
/// one may send an outcome this build does not know, read as
/// [`PromptOutcome::Unknown`] rather than failing the event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptOutcome {
    /// A Confirm's gate opened (Allow, or Allow all at the tool-call gate).
    Allowed,
    /// A Confirm's gate stayed shut (any other answer), or a Secret was
    /// answered with no value.
    Denied,
    /// A Secret prompt's value was handed to the waiting call.
    Answered,
    /// No answer was applied: the turn was cancelled, revoked or
    /// checkpointed, or the session ended, while the prompt waited; or an
    /// answer came after the waiting call had already gone. The call never
    /// passed its gate.
    Cancelled,
    /// Nobody was attached to answer before the abandonment deadline
    /// (`SYNAPS_DAEMON_PROMPT_ABANDON_SECS`): the session denied it.
    TimedOut,
    /// An outcome this build does not know (a newer daemon's).
    #[serde(other)]
    Unknown,
}

impl PromptOutcome {
    /// Its wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allowed => "allowed",
            Self::Denied => "denied",
            Self::Answered => "answered",
            Self::Cancelled => "cancelled",
            Self::TimedOut => "timed_out",
            Self::Unknown => "unknown",
        }
    }
}

/// Who raised an extension tool-call Confirm and what "Allow all" would
/// cover. Built host-side from the hook chain (`HookBus::emit` stamps the
/// extension ids; an extension cannot name itself or another extension), so
/// the dialog can show the exact scope BEFORE the user answers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfirmScope {
    /// Extension ids whose `Confirm` this prompt resolves; "Allow all"
    /// latches exactly these.
    pub extensions: Vec<String>,
    /// Tool the call targets (display only; the latch is per extension).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// Extensions whose `Modify` rewrote the input this prompt approves
    /// (empty = the model's own input). Lets the session record, for every
    /// client's transcript, that an approved call ran rewritten input.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rewritten_by: Vec<String>,
}

impl ConfirmScope {
    /// `a` or `a, b`.
    pub fn extensions_label(&self) -> String {
        self.extensions.join(", ")
    }

    /// Text of the "Allow all" button (without the key hint).
    pub fn allow_all_label(&self) -> String {
        format!("Allow all from {} this session", self.extensions_label())
    }

    /// The exact reach of "Allow all", shown before the user answers.
    pub fn allow_all_scope(&self) -> String {
        format!(
            "Allow all: later confirms from {} (any tool) are approved without asking until \
             /new or /confirms reset. Other extensions still ask.",
            self.extensions_label()
        )
    }
}

/// Make prompt text safe to print in any client (prA I-R4-3, I-R5): drop
/// C0/C1 control characters except `\n` (a `\t` becomes a space); the
/// zero-width space and the LRM/RLM marks (U+200B, U+200E, U+200F); bidi
/// embeddings/overrides/isolates (U+202A–U+202E, U+2066–U+2069) and the
/// Arabic letter mark (U+061C); and the line/paragraph separators (U+2028,
/// U+2029), which some terminals treat as line breaks. ZWNJ / ZWJ
/// (U+200C, U+200D) are KEPT: emoji sequences and several scripts need
/// them. Prevents an extension's text from moving the cursor (`\x1b[3A`,
/// `\r`) over the host-built header, or disguising text with direction
/// overrides.
pub fn sanitize_prompt_text(text: &str) -> String {
    text.chars()
        .filter_map(|c| match c {
            '\n' => Some('\n'),
            '\t' => Some(' '),
            c if c.is_control() => None,
            '\u{200B}' | '\u{200E}' | '\u{200F}' | '\u{061C}' | '\u{2028}' | '\u{2029}' => None,
            '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' => None,
            c => Some(c),
        })
        .collect()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PromptRequest {
    /// Per-session monotonic; actor dedups answers on it.
    pub id: u64,
    pub kind: PromptKind,
    pub title: String,
    pub prompt: String,
    pub raised_at: chrono::DateTime<chrono::Utc>,
    /// Extension tool-call confirms only: the source extension(s) and tool.
    /// Absent → "Allow all" is not offered (it could not be scoped).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm_scope: Option<ConfirmScope>,
}

// ── commands, settings, queries ───────────────────────────────────────────────

/// A command with its origin. `from: None` = host-originated (router,
/// lifecycle, idle probe) and bypasses input ownership (B1).
#[derive(Debug)]
pub struct Addressed {
    pub from: Option<ClientId>,
    pub cmd: SessionCommand,
}

/// Why a `Checkpoint` was requested.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckpointReason {
    Reload,
    HostRequest,
}

/// The entire client→session control surface (SEAMS §5.2/§5.3).
///
/// `Debug` is manual: `Submit`/`Steer`/`SubmitPrepared`/`Answer`/`Resume`
/// print `<redacted>` (no lengths) so a command can be traced by *type*.
#[derive(Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum SessionCommand {
    /// User-authored prompt. Actor: reset auto-turn counter, push user msg
    /// verbatim, start turn.
    Submit {
        text: String,
        /// Pre-built canonical user content blocks (images, documents)
        /// produced by `PendingAttachments::build_content` on the client.
        /// Empty ⇔ text-only (backward compatible).
        #[serde(default)]
        attachments: Vec<serde_json::Value>,
    },
    /// Text typed while streaming. Actor: steer if a steer_tx is live else
    /// queue; ALWAYS also sets queued_message.
    Steer { text: String },
    /// Steer one of this session's running subagents (`sa_N`) from its watch
    /// view. Owner-only like `Steer`. The note also enters the MAIN
    /// conversation as an event (no auto-turn), so the main agent knows the
    /// user redirected its worker. Failure → `Refused`.
    SubagentSteer { handle_id: String, text: String },
    /// Esc. Cancel, adopt the turn's partial history + append the
    /// interruption marker (`engine::interrupt`), dequeue, flush pending
    /// events, cancel subagents, save.
    Cancel,
    /// Answer to a PromptRequest. `None` = cancelled.
    /// NEVER journaled, NEVER replayed, NEVER traced.
    Answer { prompt_id: u64, value: Option<String> },
    /// `id` is client-chosen and echoed in `SettingChanged.id`.
    Set { id: u64, setting: SessionSetting },
    Compact { instructions: Option<String> },
    /// `/new`: ConversationState::clear.
    NewSession,
    Save,
    /// Reply = `SessionEventWire::QueryResult { id, value }`.
    Query { id: u64, query: SessionQuery },
    /// Reply = `Attached { client_id, … }` on THIS client's channel only.
    Attach {
        client: ClientMeta,
        mode: AttachMode,
        /// Host-set (never wire): the connection claims to own the session
        /// (an owned create, or a re-bind after a reload).
        #[serde(skip)]
        owner: Option<OwnerBind>,
    },
    Detach { client: ClientId },
    /// Host shutdown of this session: save → on_session_end → leases → Ended.
    End { reason: EndReason },
    /// Resync after Lagged (B, day 3): actor re-sends history + turn_replay.
    Resync { client: ClientId, since_seq: u64 },
    /// Runtime-backed slash command (`engine::commands::handle_engine_command`:
    /// /model /thinking /context /trace /compact …). Reply =
    /// `QueryResult { id, value: {"kind": .., "text": ..} }`.
    EngineCommand { id: u64, name: String, arg: String },
    /// (A3) dispatch.rs LoadSkill — pre-built tool_use/tool_result pair
    /// (+ optional user text) then a turn. Does NOT reset
    /// consecutive_auto_turns.
    SubmitPrepared {
        messages: Vec<crate::SharedMessage>,
        #[serde(default)]
        user_text: Option<String>,
    },
    /// (A3) tools-backed (non-interactive) plugin command on THE runtime's
    /// tool set. Reply = `QueryResult{id, {kind:"plugin_output", ..}}`.
    PluginCommand { id: u64, plugin: String, name: String, arg: String },
    /// (A3) `/resume`: save current, load `query`, restore model/reasoning/
    /// system prompt, swap conversation. Reply = `Resumed{id, ..}`.
    Resume { id: u64, query: String },
    /// (B1, used by C3 reload) cancel any turn (partial history + marker),
    /// abort compaction, save, close PTYs, emit Notice. Never ends the
    /// session. Reply = `QueryResult{id: CHECKPOINT_QUERY_ID, {ok:true}}`.
    Checkpoint { reason: CheckpointReason },
    /// (B3) pin/unpin (`/pin on|off`, `--keep-warm`, `/keep-warm on|off`,
    /// `synaps daemon pin`). Published on `SessionHandle::pinned()`.
    KeepWarm { on: bool },
    /// (B1) `/takeover`: the sending client takes input ownership in place,
    /// like an `--takeover` attach without re-attaching. Not an input
    /// command (a read-only client sends it); refused from an `Observe`
    /// client, a no-op from the owner. Emits `InputOwnerChanged{Takeover}`
    /// (`Attach` when nobody owned input).
    TakeInput,
    /// Host-only (never wire): park now if `can_park()` (reload rehydrates
    /// a Parked session Parked). A no-op otherwise.
    #[serde(skip)]
    Park,
    /// Host-only (never wire): reload's rehydrate hands the new image the
    /// workers the old image stopped or still owed a wake
    /// (`SessionReloadRecord::workers`). The actor re-registers their ids
    /// against their archives and wakes the parent once per worker.
    #[serde(skip)]
    AdoptWorkers { workers: Vec<crate::runtime::subagent::CarriedWorker> },
    /// Host-only (never wire): the daemon accepts connections again after a
    /// reload; a restored owned session that still waits for its owner
    /// starts the re-bind grace now (a no-op for any other session).
    #[serde(skip)]
    ArmOwnerRebind,
    /// Host-only (never wire): reload's rehydrate hands the new image the
    /// exact tool activations the session held in the previous image
    /// (`SessionReloadRecord::tool_activations`). The runtime re-validates
    /// and restores them at its first turn start; a parked session keeps
    /// them for its unpark. Sent before anything can start a turn.
    #[serde(skip)]
    RestoreToolActivations {
        activations: Vec<crate::tools::activation::CarriedActivation>,
    },
    /// Host-only (never wire): reload's rehydrate, last, for a session that
    /// comes back Live. The old image's park timer did not survive the exec
    /// and only an attach or detach arms a new one, so a session no client
    /// reconnects to stayed Live with zero clients forever. Arms the park
    /// grace as a detach does; a client reconnecting within it clears it.
    /// A no-op on a parked session.
    #[serde(skip)]
    ArmPark,
    /// Host-only (never wire): the reload this session checkpointed for
    /// did not exec (the exec failed, or the reload stopped after the
    /// checkpoints). The checkpoint's reload fence lifts, and the workers
    /// the reload stopped are announced to this same image.
    #[serde(skip)]
    ReloadAborted,
    /// Host→session (never wire): the actor re-emits as `SessionEventWire`.
    #[serde(skip)]
    HostEvent(HostEvent),
    /// (E-P0) Start or re-arm the session driver for `plugin`.
    /// `command` is the interactive command name (e.g. "auto");
    /// `arg` is everything after the command ("start -- do X").
    /// No `DriverStop` — `Cancel` handles that (§2).
    DriverStart {
        plugin: String,
        command: String,
        arg: String,
    },
}

/// What `Checkpoint{Reload}` reports so `daemon reload` can rebuild the
/// session as it IS (not as it was created): the actor's config, keep-warm
/// pin, lifecycle, the non-persisted knobs (`settings_replay`, incl.
/// `/system`), the CURRENT model/thinking, and its tool activations.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionReloadRecord {
    pub config: SessionConfig,
    pub keep_warm: bool,
    pub lifecycle: SessionLifecycle,
    #[serde(default)]
    pub settings_replay: Vec<SessionSetting>,
    /// Per-session `/keepwarm` override (`off`/`auto`/`<N>h`), if any.
    #[serde(default)]
    pub cache_keepwarm: Option<String>,
    pub model: String,
    pub thinking_level: String,
    /// Workers a reload stopped (or that still owed a completion wake), so
    /// the next image can re-register their ids and wake the parent.
    #[serde(default)]
    pub workers: Vec<crate::runtime::subagent::CarriedWorker>,
    /// The session's exact tool activations (`activate_tools` grants), so
    /// the next image's runtime keeps the tools array the cached prompt
    /// prefix starts with. Pins only, re-validated on restore.
    #[serde(default)]
    pub tool_activations: Vec<crate::tools::activation::CarriedActivation>,
}

/// What a session tells a client whose command a daemon reload refused.
pub const RELOADING_REFUSAL: &str = "daemon reloading; retry in a moment";

impl SessionCommand {
    /// Refused while a daemon reload has checkpointed the session (its
    /// reload fence is up) until the exec, or until the daemon reports the
    /// exec failed: anything that starts a turn (a `Steer` with no turn
    /// running is a `Submit`), changes the conversation or journal the
    /// record points at, launches or steers work, or changes a setting the
    /// record already carries. Cancel, answers, queries, saves and
    /// attach/detach stay open.
    pub fn refused_while_reloading(&self) -> bool {
        matches!(
            self,
            Self::Submit { .. }
                | Self::SubmitPrepared { .. }
                | Self::Steer { .. }
                | Self::SubagentSteer { .. }
                | Self::Compact { .. }
                | Self::NewSession
                | Self::Resume { .. }
                | Self::EngineCommand { .. }
                | Self::PluginCommand { .. }
                | Self::DriverStart { .. }
                | Self::Set { .. }
                | Self::KeepWarm { .. }
        )
    }
}

impl std::fmt::Debug for SessionCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Submit { attachments, .. } => {
                let kinds: Vec<&str> = attachments
                    .iter()
                    .filter_map(|b| b.get("type").and_then(|v| v.as_str()))
                    .collect();
                f.debug_struct("Submit")
                    .field("text", &format_args!("<redacted>"))
                    .field("attachments", &format_args!("{}:{:?}", attachments.len(), kinds))
                    .finish()
            }
            Self::Steer { .. } => f
                .debug_struct("Steer")
                .field("text", &format_args!("<redacted>"))
                .finish(),
            Self::SubagentSteer { handle_id, .. } => f
                .debug_struct("SubagentSteer")
                .field("handle_id", handle_id)
                .field("text", &format_args!("<redacted>"))
                .finish(),
            Self::SubmitPrepared { .. } => f
                .debug_struct("SubmitPrepared")
                .field("messages", &format_args!("<redacted>"))
                .field("user_text", &format_args!("<redacted>"))
                .finish(),
            Self::Answer { prompt_id, .. } => f
                .debug_struct("Answer")
                .field("prompt_id", prompt_id)
                .field("value", &format_args!("<redacted>"))
                .finish(),
            Self::Resume { id, .. } => f
                .debug_struct("Resume")
                .field("id", id)
                .field("query", &format_args!("<redacted>"))
                .finish(),
            Self::Cancel => f.write_str("Cancel"),
            Self::Set { id, setting } => {
                f.debug_struct("Set").field("id", id).field("setting", setting).finish()
            }
            Self::Compact { instructions } => {
                f.debug_struct("Compact").field("instructions", instructions).finish()
            }
            Self::NewSession => f.write_str("NewSession"),
            Self::Save => f.write_str("Save"),
            Self::TakeInput => f.write_str("TakeInput"),
            Self::Park => f.write_str("Park"),
            Self::ArmOwnerRebind => f.write_str("ArmOwnerRebind"),
            Self::AdoptWorkers { workers } => f
                .debug_struct("AdoptWorkers")
                .field("workers", &workers.iter().map(|w| w.id.as_str()).collect::<Vec<_>>())
                .finish(),
            Self::RestoreToolActivations { activations } => f
                .debug_struct("RestoreToolActivations")
                .field(
                    "tools",
                    &activations.iter().map(|a| a.tool_id.as_str()).collect::<Vec<_>>(),
                )
                .finish(),
            Self::ReloadAborted => f.write_str("ReloadAborted"),
            Self::ArmPark => f.write_str("ArmPark"),
            Self::Query { id, query } => {
                f.debug_struct("Query").field("id", id).field("query", query).finish()
            }
            Self::Attach { client, mode, owner } => {
                f.debug_struct("Attach")
                    .field("client", client)
                    .field("mode", mode)
                    .field("owner_claim", &owner.is_some())
                    .finish()
            }
            Self::Detach { client } => f.debug_struct("Detach").field("client", client).finish(),
            Self::End { reason } => f.debug_struct("End").field("reason", reason).finish(),
            Self::Resync { client, since_seq } => f
                .debug_struct("Resync")
                .field("client", client)
                .field("since_seq", since_seq)
                .finish(),
            Self::EngineCommand { id, name, arg } => f
                .debug_struct("EngineCommand")
                .field("id", id)
                .field("name", name)
                .field("arg", arg)
                .finish(),
            Self::PluginCommand { id, plugin, name, arg } => f
                .debug_struct("PluginCommand")
                .field("id", id)
                .field("plugin", plugin)
                .field("name", name)
                .field("arg", arg)
                .finish(),
            Self::Checkpoint { reason } => {
                f.debug_struct("Checkpoint").field("reason", reason).finish()
            }
            Self::KeepWarm { on } => f.debug_struct("KeepWarm").field("on", on).finish(),
            Self::HostEvent(ev) => f.debug_tuple("HostEvent").field(ev).finish(),
            Self::DriverStart { plugin, command, .. } => f
                .debug_struct("DriverStart")
                .field("plugin", plugin)
                .field("command", command)
                .field("arg", &format_args!("<redacted>"))
                .finish(),
        }
    }
}

/// Host-originated events pushed into a session (C3 router, loader).
#[derive(Debug, Clone)]
pub enum HostEvent {
    ExtensionNotification {
        extension_id: String,
        method: String,
        params: serde_json::Value,
    },
    LoaderProgress(crate::extensions::loader::ExtensionLoaderEvent),
}

/// The `&mut Runtime` setters the TUI/rpc/server call (SEAMS §5.3).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "setting", rename_all = "snake_case")]
pub enum SessionSetting {
    /// try_set_model → SettingApplied::Model{applied, thinking_level}
    Model { model: String },
    /// set_reasoning_level_checked
    ReasoningLevel {
        #[serde(with = "reasoning_level_serde")]
        level: agent_core::reasoning::ReasoningLevel,
    },
    /// set_context_window
    ContextWindow { tokens: Option<u64> },
    CompactionModel { model: Option<String> },
    ApiRetries { n: u32 },
    SubagentTimeout { secs: u64 },
    MaxToolOutput { bytes: usize },
    BashTimeout { secs: u64 },
    BashMaxTimeout { secs: u64 },
    /// set_system_prompt
    SystemPrompt { text: String },
    /// reload_prompt() → SettingApplied::PromptReloaded{generation, source}
    ReloadPrompt,
    /// grant_worker_model
    GrantWorkerModel { model: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SettingApplied {
    /// Correlates with `Set{id}`.
    #[serde(default)]
    pub id: u64,
    pub setting: String,
    pub ok: bool,
    pub message: Option<String>,
    pub view: RuntimeView,
    /// `{from, to}` when a model change clamped the reasoning level, so the
    /// TUI renders `reasoning_clamp_notice` byte-for-byte.
    #[serde(default)]
    pub clamp: Option<ReasoningClampWire>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReasoningClampWire {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "query", rename_all = "snake_case")]
pub enum SessionQuery {
    /// {session, model, tokens, cost, streaming, auto_turns, attached, pending_prompts}
    Status,
    /// Vec<SharedMessage> (api_messages)
    Messages,
    /// Vec<SubagentDisplayRow>
    SubagentRows,
    /// runtime.prompt_inspection_json()
    PromptInspection,
    /// rpc_dispatch::build_tools_list_body input
    ToolsSchema,
    /// RuntimeView (cheap; LocalTransport answers without a hop)
    View,
    /// assess_context
    ContextAssessment,
    /// `engine::commands::context_command(runtime, Some(api_messages))` text.
    ContextReport,
    /// `display::DisplayTail` of the last `items` display items (phase 4).
    DisplayTail { items: usize },
    /// `runtime::subagent_watch::WatchPage`: one of this session's workers,
    /// its journal from `since` (the previous page's `next_seq`; 0 = all).
    /// Unknown handle → `{"error": ..}`. `tool_queue`: include
    /// `WatchEvent::ToolQueued`/`ToolStarted` entries (an older client
    /// omits it and would fail to decode a page that had them; an older
    /// daemon ignores it and never records them).
    SubagentWatch {
        handle_id: String,
        since: u64,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        tool_queue: bool,
    },
    /// [`CacheExpiry`](super::CacheExpiry): what
    /// this session's own requests show about its prompt cache, or a
    /// [`QueryError`](super::query::QueryError) (`busy`, `timeout`,
    /// `superseded`, `stale`). Never wakes a parked session. Gated on
    /// [`FEATURE_CACHE_EXPIRY`](super::wire::FEATURE_CACHE_EXPIRY): an
    /// older daemon cannot decode it.
    CacheExpiry,
    /// Non-secret login status of one provider for THIS session's credential
    /// source: `{provider, source:"local", present, kind, refreshable,
    /// access_expired, expires_at_ms, verdict}` from the local `auth.json`, or
    /// `{provider, source:"remote"}` when a broker serves credentials. Never
    /// carries a token, key, account id or path (auth::local_status).
    AuthStatus { provider: String },
    /// Start a code sign-in for `provider` (only `openai-codex`) or return the
    /// running one: `{login_id, provider, state:"starting"}`, at once. One per
    /// daemon, shared by its sessions, and it outlives the one that asked.
    /// Refusals: `{error: "not_owner" | "unsupported_provider" |
    /// "remote_source"}` (`auth::codex_code_login`).
    AuthLoginStart { provider: String },
    /// `{login_id, provider, state}`: `starting`, `pending` (with `user_code`,
    /// `verification_url`, `expires_at_ms`), `signed_in`, `expired`,
    /// `cancelled` or `failed` (with `reason`); else `{error:"unknown_login"}`.
    AuthLoginStatus { login_id: String },
    /// Cancel a running sign-in; answers like [`Self::AuthLoginStatus`].
    AuthLoginCancel { login_id: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndReason {
    ClientQuit,
    HostShutdown,
    Evicted,
    Error,
    /// F18: zero turns, zero clients, park grace elapsed. There is nothing
    /// to journal, so the session cannot park; it ends instead of holding a
    /// Runtime resident forever.
    Idle,
    /// An owned session's owner went away (detach, EOF, socket error, its
    /// process killed) or did not re-bind within the grace after a daemon
    /// reload. Any turn was cancelled as `Cancel` does; the journal stays.
    OwnerGone,
}

// ── events + envelope ─────────────────────────────────────────────────────────

/// What a session tells its clients. `Stream` carries the un-serialised
/// StreamEvent in-process (LocalTransport) — that IS the byte-identical
/// contract. The socket boundary converts to `wire::WireSessionEvent`.
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)] // Attached carries the full snapshot by design (§2.4)
pub enum SessionEventWire {
    Stream(crate::StreamEvent),
    /// Actor bookkeeping the client needs to mirror `App` fields exactly.
    /// `user_text` = the prompt that started the turn: the queued text on
    /// `QueuedAuto` (every client pushes the User card + scroll), the
    /// submitted text on `User` (clients OTHER than the submitter push the
    /// card; the submitter drew it at submit); `None` otherwise. The attach
    /// replay ring stores it as `None` (the snapshot's history has it).
    TurnStarted {
        turn_baseline: usize,
        trigger: TurnTrigger,
        user_text: Option<String>,
    },
    /// Emitted after every MessageHistory / Done / Error / Cancel / Compact so
    /// mirrors never diverge: the actor's api_messages IS the truth.
    Conversation(ConversationSnapshot),
    Prompt(PromptRequest),
    /// So mirrors dismiss the modal. `outcome`: what the session applied;
    /// `None` only from an older daemon over the wire.
    PromptResolved { prompt_id: u64, outcome: Option<PromptOutcome> },
    /// To its sender only, never replayed: an `Answer` to a prompt that is
    /// not pending changed nothing. `outcome`: what applied when it closed;
    /// `None` = not remembered (an id never raised, or older than the last
    /// 64 closed), never "denied". Refusals of a pending prompt's answer by
    /// policy (an observer, Allow all from a non-owner) stay `Refused`.
    AnswerRefused { prompt_id: u64, outcome: Option<PromptOutcome> },
    /// Drained event card — presentation only.
    External(crate::events::types::Event),
    AutoTurnCapReached { cap: u32 },
    /// The turn machine is idle: a stream ended (Done/Error/Cancel) and NO
    /// auto-turn followed. Headless hosts gate stdin on this so a queued
    /// auto-turn is never raced by the next line.
    Idle,
    /// "→ steering:" vs "queued:".
    Steered { text: String, delivered: bool },
    Dequeued { text: String },
    /// Any ChatMessage::System the actor would have pushed.
    SystemNotice(String),
    LoaderProgress(crate::extensions::loader::ExtensionLoaderEvent),
    ExtensionNotification {
        extension_id: String,
        method: String,
        params: serde_json::Value,
    },
    SettingChanged(SettingApplied),
    QueryResult { id: u64, value: serde_json::Value },
    /// Only to the attaching client.
    Attached {
        client: ClientId,
        snapshot: AttachSnapshot,
    },
    /// `name`: resolved by the session (unique in it).
    ClientJoined { client: ClientId, kind: ClientKind, name: String, mode: AttachMode },
    ClientLeft { client: ClientId },
    Ended { reason: EndReason },
    /// Cancel landed. TUI: drop_empty_thinking, push Error(abort_msg),
    /// subagents.clear(), streaming=false. `context_saved` (name kept for
    /// protocol v3): the interrupted turn's partial work is kept in history.
    Aborted { context_saved: bool },
    /// `/clear`. TUI: transcript.clear, counters=0, "new session started".
    Cleared { session_id: String },
    /// (B2) `disclosure` = preview_compaction_request().render_line().
    CompactionStarted { source: String, disclosure: String },
    CompactionApplied {
        previous_session_id: String,
        session_id: String,
        chains_advanced: Vec<String>,
        queued_restored: Option<String>,
        msg_count: usize,
    },
    /// "compaction failed: {e}" vs "compaction task panicked: {e}".
    CompactionFailed { message: String, panicked: bool },
    CompactionCancelled,
    /// `runtime.subagent_registry().display_rows()` — at Done/Error and at
    /// 1 Hz while any row is non-terminal.
    SubagentRows(Vec<crate::runtime::subagent::SubagentDisplayRow>),
    /// `/resume` reply (`Resume{id}`).
    Resumed {
        id: u64,
        old_id: String,
        new_id: String,
        via: Option<String>,
        clamp_notice: Option<String>,
    },
    /// (B1) sent to the previous owner on takeover, and to everyone on any
    /// owner change.
    InputOwnerChanged {
        from: Option<ClientId>,
        to: Option<ClientId>,
        reason: OwnerChangeReason,
    },
    /// (B1) a non-owner sent an input command. Only the sender renders it.
    Refused { client: ClientId, command: String, reason: String },
    /// (B3) targeted like `Attached`: the attach could not be honoured.
    AttachRefused { message: String },
    /// (B3) lifecycle transitions for mirrors and `sessions` listings.
    Lifecycle(SessionLifecycle),
    /// (C3) daemon is about to exec itself; clients reconnect.
    Reloading { generation: u64, retry_after_ms: u64 },
    /// (E-P0) Driver armed on this session.
    DriverArmed {
        plugin_id: String,
        run_id: String,
        models: Vec<crate::extensions::session_driver::Selection>,
        selection: crate::extensions::session_driver::Selection,
        /// Remaining ms, not absolute Instant.
        deadline_ms: Option<u64>,
        notice: String,
    },
    /// (E-P0) Driver revoked.
    DriverRevoked {
        reason: String,
        undelivered_steering: Vec<String>,
    },
    /// (E-P0) One driver turn completed.
    DriverTurnOutcome {
        outcome: crate::extensions::session_driver::Outcome,
        selection: crate::extensions::session_driver::Selection,
        feedback: Option<String>,
    },
    /// (E-P7, §S3) A spend ceiling was breached: the turn was cancelled and any
    /// armed driver revoked. `scope` is "session" (config cap) or "run" (the
    /// driver grant's per-run cap). Additive v3 driver event — old clients skip
    /// it via `#[serde(other)]`.
    CostCapReached {
        scope: String,
        cost: f64,
        cap: f64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnerChangeReason {
    Attach,
    Takeover,
    OwnerDetached,
    Reload,
    /// `client_input = shared`: this client sent input, so it is now the
    /// active one. Sent only to clients declaring
    /// `ClientCapabilities::owner_reason_input`: an older one never sees an
    /// owner change on a shared session (`wire::legacy_shared`).
    Input,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnTrigger {
    User,
    QueuedAuto,
    EventAuto,
    PluginCommand,
    Compaction,
    /// (E-P0) Turn initiated by the session driver.
    DriverAuto,
}

/// Per-session, gapless `seq` assigned at the single emit site
/// (`SessionActor::emit`); `ts` from the host clock. `audience` says who
/// may receive it ([`delivers`]); it is never serialized, so the v3 wire is
/// unchanged. Envelopes built anywhere but the actor, and every envelope
/// decoded off a socket (the daemon already routed it), are [`Audience::All`].
#[derive(Debug, Clone)]
pub struct Envelope {
    pub session_id: SessionId,
    pub seq: u64,
    pub ts: chrono::DateTime<chrono::Utc>,
    pub event: SessionEventWire,
    pub audience: Audience,
}

impl Envelope {
    /// An envelope for everyone ([`Audience::All`]).
    pub fn new(
        session_id: SessionId,
        seq: u64,
        ts: chrono::DateTime<chrono::Utc>,
        event: SessionEventWire,
    ) -> Self {
        Self { session_id, seq, ts, event, audience: Audience::All }
    }

    /// The same envelope for `audience`.
    pub fn to(mut self, audience: Audience) -> Self {
        self.audience = audience;
        self
    }
}

/// Who an [`Envelope`] is for. Set by the actor at emit, from the command's
/// trusted origin (`Addressed.from`: the daemon stamps every client frame,
/// `LocalTransport` stamps its attachment; `None` only from in-process host
/// callers via `SessionHandle::send`). Never client-supplied, never on the
/// wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Audience {
    /// Shared state: every subscriber.
    #[default]
    All,
    /// A reply to that attachment's request: it alone receives it.
    Client(ClientId),
    /// A reply to an in-process host caller (idle probe, reload checkpoint,
    /// `daemon close`/`rename`): no attachment receives it.
    Host,
    /// Shared state that also answers `reply_to`'s request (`SettingChanged`
    /// for a `Set`, `Resumed` for a `Resume`): everyone receives it, and
    /// every recipient but `reply_to` sees its id as
    /// [`VIEW_CHANGED_SETTING_ID`](super::wire::VIEW_CHANGED_SETTING_ID)
    /// ("answers no request of yours").
    Shared { reply_to: ClientId },
}

const ATTACH_ADDRESS: u64 = 1 << 63;

/// For a session answering an Attach: `None` when the ticket's waiter gave
/// up (answer nothing, attach nobody); else the ticket's audience, or
/// `Some(None)` for an Attach without a ticket (an in-process caller that
/// reads the raw stream), which the session addresses as best it can
/// (`Attached` to the new client, a refusal to the host).
pub(crate) fn attach_audience(ticket: Option<&AttachTicket>, client: Option<ClientId>) -> Option<Option<Audience>> {
    match ticket {
        Some(t) => t.answer(client).then(|| Some(t.audience())),
        None => Some(None),
    }
}

/// Who is reading an event stream, for [`delivers`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Subscriber {
    /// An attached client (the daemon's per-connection pump, `LocalTransport`).
    Attachment(ClientId),
    /// An in-process host listener that sent with `SessionHandle::send`.
    Host,
}

/// `env` as `to` may receive it, or `None` when it isn't for `to`. Every
/// subscriber applies this BEFORE any wire conversion or capability
/// projection, so the original envelope is never what a non-recipient
/// gets: a [`Audience::Shared`] reply is projected per recipient
/// (borrowed for its asker, an owned copy with the view-only id for
/// everyone else).
pub fn delivers(env: &Envelope, to: Subscriber) -> Option<std::borrow::Cow<'_, Envelope>> {
    use std::borrow::Cow;
    Some(match seen_as(env.audience, to)? {
        Seen::AsIs => Cow::Borrowed(env),
        Seen::ViewOnly => Cow::Owned(projected(env.clone())),
    })
}

/// [`delivers`] for an envelope the subscriber already owns (its broadcast
/// copy): no second copy.
pub fn deliver(env: Envelope, to: Subscriber) -> Option<Envelope> {
    Some(match seen_as(env.audience, to)? {
        Seen::AsIs => env,
        Seen::ViewOnly => projected(env),
    })
}

enum Seen {
    AsIs,
    ViewOnly,
}

fn seen_as(audience: Audience, to: Subscriber) -> Option<Seen> {
    match (audience, to) {
        (Audience::All, _) => Some(Seen::AsIs),
        (Audience::Client(c), _) if c.0 & ATTACH_ADDRESS != 0 => None,
        (Audience::Client(c), Subscriber::Attachment(me)) if c == me => Some(Seen::AsIs),
        (Audience::Client(_), _) => None,
        (Audience::Host, Subscriber::Host) => Some(Seen::AsIs),
        (Audience::Host, _) => None,
        (Audience::Shared { reply_to }, Subscriber::Attachment(me)) if reply_to == me => Some(Seen::AsIs),
        (Audience::Shared { .. }, _) => Some(Seen::ViewOnly),
    }
}

fn projected(mut env: Envelope) -> Envelope {
    env.audience = Audience::All;
    view_only(&mut env.event);
    env
}

/// A shared reply's request id, as a recipient that did not ask sees it.
pub(crate) fn view_only(event: &mut SessionEventWire) {
    let view = super::wire::VIEW_CHANGED_SETTING_ID;
    match event {
        SessionEventWire::SettingChanged(applied) => applied.id = view,
        SessionEventWire::Resumed { id, .. } => *id = view,
        _ => {}
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationTokens {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_creation: u64,
}

/// Memo of `wire::messages_hash(api_messages)` shared by every clone of one
/// snapshot: the daemon converts a `Conversation` to its wire digest once
/// per socket client, and hashing serialises the whole history — now once
/// per event, not once per client. Keyed on the history's length and last
/// message identity (histories only grow), so a snapshot whose messages are
/// replaced afterwards recomputes instead of reusing a stale hash.
#[derive(Clone, Default)]
pub struct MessagesHashMemo(pub(crate) std::sync::Arc<std::sync::Mutex<Option<HashedHistory>>>);

/// `(len, last message, hash)` of the history a memo was computed for.
type HashedHistory = (usize, Option<crate::SharedMessage>, u64);

impl MessagesHashMemo {
    pub fn hash(&self, messages: &[crate::SharedMessage]) -> u64 {
        let mut memo = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((len, last, hash)) = memo.as_ref() {
            let same_last = match (last, messages.last()) {
                (Some(a), Some(b)) => std::sync::Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            };
            if *len == messages.len() && same_last {
                return *hash;
            }
        }
        let hash = super::wire::messages_hash(messages);
        *memo = Some((messages.len(), messages.last().cloned(), hash));
        hash
    }
}

impl std::fmt::Debug for MessagesHashMemo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MessagesHashMemo")
    }
}

/// Serializable mirror of `ConversationState` (+ the actor's auto-turn
/// counter). Clients MUST replace, never merge, on `Conversation(_)`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ConversationSnapshot {
    /// The TUI's `App.session` mirror (never `api_messages`).
    #[serde(default)]
    pub header: SessionHeader,
    pub api_messages: Vec<crate::SharedMessage>,
    /// `api_messages.len()` on the daemon — always filled by the actor;
    /// `api_messages` itself may be empty for `HistoryMode::Digest` clients.
    #[serde(default)]
    pub messages_len: usize,
    pub tokens: ConversationTokens,
    pub cost: f64,
    /// Prompt-cache keep-warm spend, already included in `cost` (task #444).
    #[serde(default)]
    pub keepwarm_cost: f64,
    /// Keep-warm ping tokens, already included in `tokens` (task #444).
    #[serde(default)]
    pub keepwarm_tokens: ConversationTokens,
    /// Legacy (protocol v3 shape kept): always `None` — an interrupted turn
    /// is recorded in `api_messages` (`engine::interrupt`), never as a recap.
    pub abort_context: Option<String>,
    pub queued_message: Option<String>,
    pub pending_events_len: usize,
    pub consecutive_auto_turns: u32,
    /// Never serialised; see `MessagesHashMemo`.
    #[serde(skip)]
    pub messages_hash_memo: MessagesHashMemo,
}

/// `Session` minus `api_messages` and accounting: what a client mirrors.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionHeader {
    pub id: String,
    pub title: String,
    pub name: Option<String>,
    pub model: String,
    pub thinking_level: String,
    pub system_prompt: Option<String>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    pub parent_session: Option<String>,
}

impl From<&crate::Session> for SessionHeader {
    fn from(s: &crate::Session) -> Self {
        Self {
            id: s.id.clone(),
            title: s.title.clone(),
            name: s.name.clone(),
            model: s.model.clone(),
            thinking_level: s.thinking_level.clone(),
            system_prompt: s.system_prompt.clone(),
            created_at: s.created_at,
            updated_at: s.updated_at,
            parent_session: s.parent_session.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct AttachSnapshot {
    pub meta: SessionMeta,
    pub view: RuntimeView,
    pub conversation: ConversationSnapshot,
    pub streaming: bool,
    /// Current-turn events since TurnStarted (bounded ring) so a mid-turn
    /// attach can rebuild partial text/tool cards.
    pub replay: Vec<Envelope>,
    pub pending_prompts: Vec<PromptRequest>,
    pub clients: Vec<(ClientId, ClientKind)>,
    /// Every attached client with its resolved name (`clients` stays for
    /// older clients). Empty from an older daemon.
    pub roster: Vec<ClientInfo>,
    /// Who may drive ([`ClientInput`]); `Exclusive` from an older daemon.
    pub client_input: ClientInput,
    /// Who owns input right now (B1) — so a joiner knows immediately
    /// whether its keystrokes will be honoured.
    pub input_owner: Option<ClientId>,
    /// Daemon-projected display tail — `Some` iff the client attached with
    /// `HistoryMode::Digest` (`conversation.api_messages` is then empty).
    pub display_tail: Option<crate::session::display::DisplayTail>,
}

impl AttachSnapshot {
    /// For the client this snapshot was made for (`me`): who owns input, if
    /// someone else does — "input is owned by tui (#1); attach with
    /// --takeover to steal it". Rendered by each client from its OWN
    /// snapshot; the actor used to broadcast it as a `SystemNotice`, which
    /// every attached client (the owner included) and later attach replays
    /// showed.
    /// `None` with `client_input = shared`: every drive client may type.
    pub fn input_owned_elsewhere(&self, me: ClientId) -> Option<String> {
        if self.client_input == ClientInput::Shared {
            return None;
        }
        let owner = self.input_owner.filter(|o| *o != me)?;
        let who = Roster::from_snapshot(self).label(owner);
        Some(format!("input is owned by {who}; attach with --takeover to steal it"))
    }
}

/// `ReasoningLevel` has no serde impls in agent-core; go through its
/// canonical string form.
pub mod reasoning_level_serde {
    use agent_core::reasoning::ReasoningLevel;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(level: &ReasoningLevel, s: S) -> Result<S::Ok, S::Error> {
        level.as_str().serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<ReasoningLevel, D::Error> {
        let s = String::deserialize(d)?;
        ReasoningLevel::parse(&s)
            .ok_or_else(|| serde::de::Error::custom(format!("unknown reasoning level `{s}`")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_attach_ticket_is_never_on_the_wire() {
        let cmd = SessionCommand::Attach {
            client: ClientMeta { instance: "i".into(), ..ClientMeta::new(ClientKind::Tui) },
            mode: AttachMode::Mirror,
            owner: None,
        };
        let mut json = serde_json::to_value(cmd).unwrap();
        json["ticket"] = 42.into();
        let cmd: SessionCommand = serde_json::from_value(json).unwrap();
        let encoded = serde_json::to_value(cmd).unwrap();
        let mut keys: Vec<_> = encoded.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["client", "cmd", "mode"]);
        let ticket = AttachTicket::new();
        let env = Envelope::new(SessionId::from("s"), 0, chrono::Utc::now(), SessionEventWire::Idle)
            .to(ticket.audience());
        let Audience::Client(address) = env.audience else { panic!("return address") };
        assert!(delivers(&env, Subscriber::Attachment(address)).is_none());
        assert!(delivers(&env, Subscriber::Attachment(ClientId(1))).is_none());
        assert!(delivers(&env, Subscriber::Host).is_none());
    }

    #[test]
    fn client_names_are_short_plain_labels() {
        for ok in ["tui", "discord", "Dash_2", "a", "9lives", &"x".repeat(CLIENT_NAME_MAX)] {
            assert_eq!(validate_client_name(ok), Ok(()), "{ok}");
        }
        for bad in ["", "-lead", "_lead", "has space", "dots.no", "émoji", &"x".repeat(CLIENT_NAME_MAX + 1)] {
            let err = validate_client_name(bad).unwrap_err();
            assert!(err.starts_with("invalid client name"), "{bad}: {err}");
        }
    }

    #[test]
    fn a_session_resolves_names_to_unique_ones() {
        // Requested, else the kind's name; an invalid request falls back.
        assert_eq!(resolve_client_name(Some("discord"), ClientKind::Rpc, []), "discord");
        assert_eq!(resolve_client_name(None, ClientKind::Tui, []), "tui");
        assert_eq!(resolve_client_name(Some("no spaces"), ClientKind::Attach, []), "attach");
        // Taken (case-insensitively): lowest free suffix from 2.
        assert_eq!(resolve_client_name(None, ClientKind::Tui, ["tui"]), "tui-2");
        assert_eq!(resolve_client_name(Some("TUI"), ClientKind::Tui, ["tui", "tui-2"]), "TUI-3");
        assert_eq!(resolve_client_name(None, ClientKind::Tui, ["tui", "tui-3"]), "tui-2");
        // A freed name is reused.
        assert_eq!(resolve_client_name(None, ClientKind::Tui, ["tui-2"]), "tui");
    }

    #[test]
    fn a_roster_follows_joins_and_leaves_and_labels_by_name() {
        let joined = |id: u64, name: &str, mode: AttachMode| SessionEventWire::ClientJoined {
            client: ClientId(id),
            kind: ClientKind::Attach,
            name: name.to_string(),
            mode,
        };
        let mut r = Roster::default();
        r.apply(&joined(2, "dash", AttachMode::Observe));
        r.apply(&joined(1, "terminal", AttachMode::Mirror));
        // An older daemon's join has no name: the kind's is used.
        r.apply(&joined(3, "", AttachMode::Mirror));
        let ids: Vec<u64> = r.clients().iter().map(|c| c.id.0).collect();
        assert_eq!(ids, [1, 2, 3], "kept in id order");
        assert_eq!(r.get(ClientId(2)).unwrap().mode, AttachMode::Observe);
        assert_eq!(r.label(ClientId(1)), "terminal (#1)");
        assert_eq!(r.label(ClientId(3)), "attach (#3)");
        r.apply(&SessionEventWire::ClientLeft { client: ClientId(1) });
        assert_eq!(r.label(ClientId(1)), "client #1", "gone: id only");
        assert_eq!(r.clients().len(), 2);
    }

    /// prA I-R5 minor: line/paragraph separators and the Arabic letter mark
    /// are stripped with the other format characters; ZWNJ/ZWJ are kept so
    /// emoji sequences and scripts that need them render intact.
    #[test]
    fn sanitize_prompt_text_strips_separators_keeps_zwj_zwnj() {
        let input = "a\u{2028}b\u{2029}c\u{061C}d\u{200B}e\u{200E}f\u{200F}g\u{202E}h\u{2067}i\x1bj\tk\nl";
        assert_eq!(sanitize_prompt_text(input), "abcdefghij k\nl");
        let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}";
        assert_eq!(sanitize_prompt_text(family), family, "ZWJ emoji intact");
        let persian = "\u{0645}\u{06CC}\u{200C}\u{062E}\u{0648}\u{0627}\u{0647}\u{0645}";
        assert_eq!(sanitize_prompt_text(persian), persian, "ZWNJ intact");
    }

    /// One reading for every gate: the tool-call gate takes Allow all, the
    /// activation gate denies it; a Secret's value is never parsed.
    #[test]
    fn each_gate_decides_its_own_answers() {
        use ConfirmDecision::*;
        use ConfirmGate::*;
        for (gate, answer, want) in [
            (ToolCall, Some("y"), Allow),
            (ToolCall, Some(" YES "), Allow),
            (ToolCall, Some("always"), AllowAll),
            (ToolCall, Some(" Always\n"), AllowAll),
            (ToolCall, Some("n"), Deny),
            (ToolCall, Some(""), Deny),
            (ToolCall, Some("yess"), Deny),
            (ToolCall, None, Deny),
            (Activation, Some("y"), Allow),
            (Activation, Some("Yes"), Allow),
            (Activation, Some("always"), Deny),
            (Activation, Some("n"), Deny),
            (Activation, None, Deny),
        ] {
            assert_eq!(gate.decide(answer), want, "{gate:?} {answer:?}");
        }
        use PromptOutcome::*;
        for (policy, value, want) in [
            (PromptPolicy::Confirm(ToolCall), Some("always"), Allowed),
            (PromptPolicy::Confirm(ToolCall), Some("y"), Allowed),
            (PromptPolicy::Confirm(ToolCall), None, Denied),
            (PromptPolicy::Confirm(Activation), Some("always"), Denied),
            (PromptPolicy::Confirm(Activation), Some("yes"), Allowed),
            (PromptPolicy::Secret, Some("hunter2"), Answered),
            (PromptPolicy::Secret, Some(""), Answered),
            (PromptPolicy::Secret, Some(" y "), Answered),
            (PromptPolicy::Secret, None, Denied),
        ] {
            assert_eq!(policy.outcome(value), want, "{policy:?} {value:?}");
        }
        assert_eq!(ToolCall.title(), CONFIRM_PROMPT_TITLE);
        assert_eq!(Activation.title(), CONFIRM_ACTIVATION_PROMPT_TITLE);
    }

    #[test]
    fn auth_status_query_wire_shape() {
        // The frame body a daemon client sends.
        let q: SessionQuery = serde_json::from_str(r#"{"query":"auth_status","provider":"openai-codex"}"#).unwrap();
        match q {
            SessionQuery::AuthStatus { ref provider } => assert_eq!(provider, "openai-codex"),
            other => panic!("wrong variant {other:?}"),
        }
        assert_eq!(
            serde_json::to_value(&q).unwrap(),
            serde_json::json!({"query":"auth_status","provider":"openai-codex"})
        );
    }

    #[test]
    fn auth_login_query_wire_shapes() {
        for body in [
            r#"{"query":"auth_login_start","provider":"openai-codex"}"#,
            r#"{"query":"auth_login_status","login_id":"abc"}"#,
            r#"{"query":"auth_login_cancel","login_id":"abc"}"#,
        ] {
            let q: SessionQuery = serde_json::from_str(body).unwrap();
            assert_eq!(serde_json::to_string(&q).unwrap(), body);
        }
    }

    #[test]
    fn session_config_default_persists() {
        let cfg: SessionConfig = serde_json::from_str("{}").unwrap();
        assert!(cfg.persist);
        assert!(cfg.cwd.is_none());
        assert_eq!(
            serde_json::to_value(SessionConfig::default()).unwrap()["persist"],
            serde_json::Value::Bool(true)
        );
    }

    #[test]
    fn session_config_env_defaults_to_none() {
        let cfg: SessionConfig = serde_json::from_str("{}").unwrap();
        assert!(cfg.env.is_none());
    }

    #[test]
    fn session_config_env_round_trips() {
        let env = vec![("FOO".into(), "bar".into()), ("PATH".into(), "/usr/bin".into())];
        let cfg = SessionConfig { env: Some(env.clone()), ..Default::default() };
        let json = serde_json::to_string(&cfg).unwrap();
        let cfg2: SessionConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(cfg2.env, Some(env));
    }

    #[test]
    fn should_strip_env_client_prefixes() {
        assert!(should_strip_env("SYNAPS_CLIENT_REEXEC"));
        assert!(should_strip_env("SYNAPS_TUI_SCROLLBACK"));
        assert!(should_strip_env("SYNAPS_DAEMON_ADOPT"));
        assert!(should_strip_env("SYNAPS_MEM_TRACE"));
        assert!(should_strip_env("SYNAPS_MEM_TRACE_FOO"));
        // Session env — not stripped
        assert!(!should_strip_env("SYNAPS_ANTHROPIC_BASE_URL"));
        assert!(!should_strip_env("HOME"));
        assert!(!should_strip_env("PATH"));
        assert!(!should_strip_env("VIRTUAL_ENV"));
    }

    #[test]
    fn should_strip_env_secrets() {
        assert!(should_strip_env("ANTHROPIC_API_KEY"));
        assert!(should_strip_env("OPENAI_API_KEY"));
        assert!(should_strip_env("my_secret_token"));
        assert!(should_strip_env("AWS_SECRET_ACCESS_KEY"));
        assert!(should_strip_env("DB_PASSWORD"));
        assert!(should_strip_env("GCP_CREDENTIALS"));
        // Case insensitive
        assert!(should_strip_env("My_Api_Key"));
        // Not a secret
        assert!(!should_strip_env("MY_VALUE"));
        assert!(!should_strip_env("TOKENBUCKET_SIZE"));
        // suffix-anchored: the secret name must END the key
        assert!(!should_strip_env("API_TOKEN_TTL_SECS"));
        assert!(!should_strip_env("KEYBOARD_LAYOUT"));
        assert!(!should_strip_env("SSH_KEY_PATH"));
        assert!(should_strip_env("GH_TOKEN"));
        assert!(should_strip_env("SSH_KEY"));
        assert!(should_strip_env("SECRET_KEY_BASE"));
        assert!(should_strip_env("MY_PASSWD"));
    }

    #[test]
    fn strip_client_env_drops_credential_values_whatever_the_key() {
        let vars = vec![
            ("HOME".to_string(), "/home/u".to_string()),
            (
                "DATABASE_URL".to_string(),
                "postgres://app:hunter2@db/prod".to_string(),
            ),
            (
                "HTTPS_PROXY".to_string(),
                "http://user:pass@proxy:3128".to_string(),
            ),
            (
                "SENTRY_DSN".to_string(),
                "https://abc123@o1.ingest.sentry.io/42".to_string(),
            ),
            ("GITHUB_PAT".to_string(), "ghp_x".to_string()),
            (
                "API_BASE_URL".to_string(),
                "https://api.example.com/v1".to_string(),
            ),
        ];
        let (env, stripped) = strip_client_env(vars);
        let kept: Vec<&str> = env.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(
            kept,
            vec!["API_BASE_URL", "HOME"],
            "only non-secrets survive"
        );
        assert!(env.iter().all(|(_, v)| !v.contains("hunter2")
            && !v.contains("user:pass")
            && !v.contains("abc123")));
        assert_eq!(
            stripped,
            vec!["DATABASE_URL", "GITHUB_PAT", "HTTPS_PROXY", "SENTRY_DSN"],
            "stripped names are recorded"
        );
    }

    /// `forward_secrets` sends exactly what `Hello.env` strips as secrets
    /// (names AND credential-shaped values), never the client-only knobs.
    #[test]
    fn client_secret_env_is_the_stripped_secrets_with_values() {
        let vars = vec![
            ("HOME".to_string(), "/home/u".to_string()),
            ("GH_TOKEN".to_string(), "ghp_dummy".to_string()),
            ("AWS_SECRET_ACCESS_KEY".to_string(), "aws-dummy".to_string()),
            ("DATABASE_URL".to_string(), "postgres://app:hunter2@db/prod".to_string()),
            ("SYNAPS_CLIENT_TOKEN".to_string(), "client-only".to_string()),
        ];
        let (_, stripped) = strip_client_env(vars.clone());
        let secrets = client_secret_env(vars);
        let names: Vec<&str> = secrets.0.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(names, vec!["AWS_SECRET_ACCESS_KEY", "DATABASE_URL", "GH_TOKEN"]);
        // Every stripped secret, but not the client-only knob (stripped too).
        assert!(names.iter().all(|n| stripped.iter().any(|s| s == n)), "{stripped:?}");
        assert!(stripped.iter().any(|s| s == "SYNAPS_CLIENT_TOKEN"), "{stripped:?}");
        assert!(secrets.0.contains(&("GH_TOKEN".to_string(), "ghp_dummy".to_string())));
        // Debug never prints a value; the token never prints at all.
        let dbg = format!("{secrets:?} {:?}", OwnerClaim { token: OwnerToken("tok-123".into()), forward_secrets: Some(secrets.clone()) });
        assert!(!dbg.contains("ghp_dummy") && !dbg.contains("hunter2") && !dbg.contains("tok-123"), "{dbg}");
        assert!(dbg.contains("GH_TOKEN"), "{dbg}");
    }

    /// Forwarded secrets stay apart in a `ToolEnv`: a child gets them (in
    /// place of a same-named session var), a `Debug` never prints them.
    #[test]
    fn tool_env_merges_secrets_at_spawn_and_never_debugs_them() {
        let vars = vec![("GH_TOKEN".to_string(), "session-old".to_string()), ("PATH".into(), "/bin".into())];
        let env = ToolEnv::with_secrets(vars, SecretEnv(vec![("GH_TOKEN".into(), "s3cr3t-value".into())]));
        let spawn: Vec<(&str, &str)> = env.spawn_vars().collect();
        assert_eq!(spawn, [("PATH", "/bin"), ("GH_TOKEN", "s3cr3t-value")]);
        assert_eq!(env.get("GH_TOKEN"), Some("s3cr3t-value"));
        let dbg = format!("{env:?}");
        assert!(!dbg.contains("s3cr3t-value") && dbg.contains("GH_TOKEN"), "{dbg}");
        let plain: ToolEnv = vec![("PATH".to_string(), "/bin".to_string())].into();
        assert_eq!(plain.spawn_vars().collect::<Vec<_>>(), [("PATH", "/bin")]);
    }

    #[test]
    fn owner_tokens_compare_whole() {
        let t = OwnerToken("abcdef".into());
        assert!(t.matches(&OwnerToken("abcdef".into())));
        assert!(!t.matches(&OwnerToken("abcdeg".into())));
        assert!(!t.matches(&OwnerToken("abcde".into())));
        assert!(!t.matches(&OwnerToken(String::new())));
    }

    /// `owned` is daemon-set and never rides the wire or the reload
    /// record's config.
    #[test]
    fn session_config_owned_never_serializes() {
        let cfg = SessionConfig {
            owned: Some(OwnedConfig { token: OwnerToken::mint(), restored: false }),
            ..Default::default()
        };
        let v = serde_json::to_value(&cfg).unwrap();
        assert!(v.get("owned").is_none(), "{v}");
        let back: SessionConfig = serde_json::from_value(v).unwrap();
        assert!(back.owned.is_none());
    }

    #[test]
    fn capture_client_env_is_sorted_and_stripped() {
        // We can't fully control the process env in a unit test, but we can
        // verify the output is sorted and that known strip-list vars are absent.
        let (env, stripped) = capture_client_env();
        // Every stripped name is a secret by our own rule, and none of them
        // survived into the kept env.
        for name in &stripped {
            let by_value = std::env::var(name)
                .map(|v| agent_core::core::config::is_secret_env_value(&v))
                .unwrap_or(false);
            assert!(
                is_secret_key(name) || by_value,
                "stripped non-secret: {name}"
            );
            assert!(
                env.iter().all(|(k, _)| k != name),
                "stripped name leaked: {name}"
            );
        }
        // Sorted
        for w in env.windows(2) {
            assert!(w[0].0 <= w[1].0, "not sorted: {:?} > {:?}", w[0].0, w[1].0);
        }
        // No secrets or client-only vars
        for (k, v) in &env {
            assert!(!should_strip_env(k), "should have been stripped: {k}");
            assert!(
                !agent_core::core::config::is_secret_env_value(v),
                "credential value kept: {k}"
            );
        }
    }

    #[test]
    fn command_json_round_trip() {
        let cmd = SessionCommand::Set {
            id: 7,
            setting: SessionSetting::ReasoningLevel {
                level: agent_core::reasoning::ReasoningLevel::Ultra,
            },
        };
        let json = serde_json::to_string(&cmd).unwrap();
        assert_eq!(
            json,
            r#"{"cmd":"set","id":7,"setting":{"setting":"reasoning_level","level":"ultra"}}"#
        );
        let back: SessionCommand = serde_json::from_str(&json).unwrap();
        assert!(matches!(
            back,
            SessionCommand::Set {
                id: 7,
                setting: SessionSetting::ReasoningLevel {
                    level: agent_core::reasoning::ReasoningLevel::Ultra
                }
            }
        ));

        let submit: SessionCommand = serde_json::from_str(r#"{"cmd":"submit","text":"hi"}"#).unwrap();
        match submit {
            SessionCommand::Submit { text, attachments } => {
                assert_eq!(text, "hi");
                assert!(attachments.is_empty());
            }
            other => panic!("unexpected {other:?}"),
        }

        // Submit with content blocks round-trips.
        let blocks = vec![
            serde_json::json!({"type":"image","source":{"type":"base64","media_type":"image/png","data":"iVBOR"}}),
            serde_json::json!({"type":"text","text":"hello"}),
        ];
        let submit_with = SessionCommand::Submit {
            text: "describe".into(),
            attachments: blocks.clone(),
        };
        let json = serde_json::to_string(&submit_with).unwrap();
        let back: SessionCommand = serde_json::from_str(&json).unwrap();
        match back {
            SessionCommand::Submit { text, attachments } => {
                assert_eq!(text, "describe");
                assert_eq!(attachments.len(), 2);
                assert_eq!(attachments[0]["type"], "image");
                assert_eq!(attachments[1]["type"], "text");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn new_commands_round_trip() {
        let cmds = vec![
            SessionCommand::SubmitPrepared {
                messages: vec![std::sync::Arc::new(serde_json::json!({"role":"user","content":"x"}))],
                user_text: Some("t".into()),
            },
            SessionCommand::PluginCommand { id: 1, plugin: "p".into(), name: "n".into(), arg: "a".into() },
            SessionCommand::Resume { id: 2, query: "q".into() },
            SessionCommand::Checkpoint { reason: CheckpointReason::Reload },
            SessionCommand::KeepWarm { on: true },
            SessionCommand::Query { id: 3, query: SessionQuery::ContextReport },
            SessionCommand::Query {
                id: 4,
                query: SessionQuery::SubagentWatch { handle_id: "sa_2".into(), since: 7, tool_queue: true },
            },
            SessionCommand::SubagentSteer { handle_id: "sa_2".into(), text: "focus on X".into() },
            SessionCommand::DriverStart { plugin: "p".into(), command: "auto".into(), arg: "start -- hi".into() },
            SessionCommand::TakeInput,
        ];
        for cmd in cmds {
            let json = serde_json::to_string(&cmd).unwrap();
            let back: SessionCommand = serde_json::from_str(&json).unwrap();
            assert_eq!(serde_json::to_string(&back).unwrap(), json);
        }
        let take: SessionCommand = serde_json::from_str(r#"{"cmd":"take_input"}"#).unwrap();
        assert!(matches!(take, SessionCommand::TakeInput));
        let cp: SessionCommand = serde_json::from_str(r#"{"cmd":"checkpoint","reason":"host_request"}"#).unwrap();
        assert!(matches!(cp, SessionCommand::Checkpoint { reason: CheckpointReason::HostRequest }));
    }

    #[test]
    fn command_debug_redacts_bodies_without_lengths() {
        let secret = "hunter2-very-secret";
        let cmds = vec![
            SessionCommand::Submit { text: secret.into(), attachments: vec![] },
            SessionCommand::Steer { text: secret.into() },
            SessionCommand::SubagentSteer { handle_id: "sa_1".into(), text: secret.into() },
            SessionCommand::SubmitPrepared {
                messages: vec![std::sync::Arc::new(serde_json::json!({"content": secret}))],
                user_text: Some(secret.into()),
            },
            SessionCommand::Answer { prompt_id: 1, value: Some(secret.into()) },
            SessionCommand::Resume { id: 1, query: secret.into() },
            SessionCommand::DriverStart { plugin: "p".into(), command: "auto".into(), arg: secret.into() },
        ];
        for cmd in cmds {
            let d = format!("{cmd:?}");
            assert!(!d.contains(secret), "{d}");
            assert!(d.contains("<redacted>"), "{d}");
            assert!(!d.contains("chars"), "{d}");
            assert!(!d.contains(&secret.len().to_string()), "{d}");
        }
        let d = format!("{:?}", SessionCommand::Set { id: 4, setting: SessionSetting::ReloadPrompt });
        assert_eq!(d, "Set { id: 4, setting: ReloadPrompt }");

        // Submit debug shows count+kinds, never base64.
        let b64_secret = "aHVudGVyMi12ZXJ5LXNlY3JldA==";
        let cmd = SessionCommand::Submit {
            text: "x".into(),
            attachments: vec![
                serde_json::json!({"type":"image","source":{"type":"base64","media_type":"image/png","data":b64_secret}}),
                serde_json::json!({"type":"document","title":"x.pdf","source":{"type":"base64","media_type":"application/pdf","data":"JVBER"}}),
            ],
        };
        let d = format!("{cmd:?}");
        assert!(d.contains(r#"2:["image", "document"]"#), "{d}");
        assert!(!d.contains(b64_secret), "base64 leaked: {d}");
    }

    #[test]
    fn session_config_new_fields_default() {
        let cfg: SessionConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(cfg.compaction_policy, CompactionPolicyWire::InPlace);
        assert!(cfg.await_extensions);
        assert!(!cfg.keep_warm);
        let cfg: SessionConfig =
            serde_json::from_str(r#"{"compaction_policy":"linked_successor","await_extensions":false}"#).unwrap();
        assert_eq!(cfg.compaction_policy, CompactionPolicyWire::LinkedSuccessor);
        assert!(!cfg.await_extensions);
    }

    #[test]
    fn session_lifecycle_u8_round_trip() {
        for l in [
            SessionLifecycle::Live,
            SessionLifecycle::Parking,
            SessionLifecycle::Parked,
            SessionLifecycle::Ending,
            SessionLifecycle::Unknown,
        ] {
            assert_eq!(SessionLifecycle::from_u8(l as u8), l);
        }
        // No lifecycle cell value reads as `Saved`: a listing built from
        // handles (`meta_live`) never carries it.
        assert!((0..=u8::MAX).all(|v| SessionLifecycle::from_u8(v) != SessionLifecycle::Saved));
        assert_eq!(serde_json::to_string(&SessionLifecycle::Parked).unwrap(), r#""parked""#);
    }

    #[test]
    fn host_event_is_never_serialised() {
        let cmd = SessionCommand::HostEvent(HostEvent::LoaderProgress(
            crate::extensions::loader::ExtensionLoaderEvent::Started,
        ));
        assert!(serde_json::to_string(&cmd).is_err());
    }
}

/// `Option<Option<String>>` on the wire without collapsing `Some(None)`:
/// absent → `None`; `{"latest": true}` → `Some(None)`; `"id"` → `Some(Some(id))`.
/// Older daemons/clients that sent a bare string or `null` still decode.
mod double_option {
    use serde::{de, Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Serialize, Deserialize)]
    #[serde(untagged)]
    enum Wire {
        Latest { latest: bool },
        Id(String),
    }

    pub fn serialize<S: Serializer>(v: &Option<Option<String>>, s: S) -> Result<S::Ok, S::Error> {
        match v {
            None => s.serialize_none(),
            Some(None) => Wire::Latest { latest: true }.serialize(s),
            Some(Some(id)) => Wire::Id(id.clone()).serialize(s),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Option<String>>, D::Error> {
        match Option::<Wire>::deserialize(d)? {
            None => Ok(None),
            Some(Wire::Latest { latest: true }) => Ok(Some(None)),
            Some(Wire::Latest { latest: false }) => Err(de::Error::custom("continue_session: latest must be true")),
            Some(Wire::Id(id)) => Ok(Some(Some(id))),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::super::SessionConfig;

        fn rt(v: Option<Option<String>>) -> Option<Option<String>> {
            let cfg = SessionConfig { continue_session: v, ..Default::default() };
            let j = serde_json::to_string(&cfg).unwrap();
            serde_json::from_str::<SessionConfig>(&j).unwrap().continue_session
        }

        #[test]
        fn continue_session_round_trips_all_three_states() {
            assert_eq!(rt(None), None);
            assert_eq!(rt(Some(None)), Some(None), "bare --continue must survive the wire");
            assert_eq!(rt(Some(Some("abc".into()))), Some(Some("abc".into())));
        }

        #[test]
        fn continue_session_accepts_legacy_encodings() {
            let old_null: SessionConfig = serde_json::from_str(r#"{"continue_session":null}"#).unwrap();
            assert_eq!(old_null.continue_session, None);
            let old_id: SessionConfig = serde_json::from_str(r#"{"continue_session":"xyz"}"#).unwrap();
            assert_eq!(old_id.continue_session, Some(Some("xyz".into())));
            let absent: SessionConfig = serde_json::from_str(r#"{}"#).unwrap();
            assert_eq!(absent.continue_session, None);
        }
    }
}

/// Where a daemon session writes its pin (`daemon::pins::PinBook`). The
/// actor calls it exactly when the pin changes, when a pinned session moves
/// to a new journal or is renamed, and when a pinned session is ended on
/// purpose. Implementations do their own I/O and never fail the caller.
pub trait PinSink: Send + Sync {
    /// The session is pinned: add or refresh its entry (`journal_id` is
    /// current; `id` is the actor id, which may name an older journal).
    /// `cache_keepwarm`: the session's `/keepwarm` override (`off`/`auto`/`<N>h`).
    fn pinned(&self, id: &str, journal_id: &str, name: Option<&str>, cwd: Option<&std::path::Path>, cache_keepwarm: Option<&str>);
    /// Unpinned, or ended on purpose while pinned: drop its entry.
    fn unpinned(&self, id: &str, journal_id: &str);
    /// A pinned session's journal changed (`/clear`, a successor compaction,
    /// resume): the entry follows it.
    fn moved(&self, from: &str, to: &str);
    /// A pinned session was renamed (`/saveas`, `daemon rename`): its entry
    /// takes `name` verbatim, so a cleared name stops resolving.
    fn renamed(&self, journal_id: &str, name: Option<&str>);
}
