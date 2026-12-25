//! The part of the daemon's protocol (v3, one JSON object per line) that the
//! SDK sends and reads. A mirror of `agent_engine::session::wire`, kept honest
//! by `tests/sdk_contract.rs` in the workspace root. Not a public API.
//!
//! What the SDK reads is lenient: fields it doesn't use are left out, and a
//! variant it doesn't know is `Unknown`, so a newer daemon can add both.
#![allow(missing_docs)]

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub const PROTOCOL_VERSION: u32 = 3;
/// The daemon ends a session when the app that owns it goes away.
pub const FEATURE_OWNED_SESSIONS: &str = "owned_sessions";
/// The daemon's own cap on one line, newline included.
pub const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;

// ── SDK → daemon ────────────────────────────────────────────────────────────

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientFrame {
    Hello(Hello),
    Attach(Attach),
    Cmd { session_id: String, cmd: Command },
    Bye,
}

#[derive(Debug, Serialize)]
pub struct Hello {
    pub protocol_version: u32,
    pub client: ClientMeta,
    pub cwd: PathBuf,
    pub client_version: String,
    pub env: Vec<(String, String)>,
}

#[derive(Debug, Serialize)]
pub struct ClientMeta {
    pub kind: &'static str,
    pub instance: String,
    /// `digest`: the daemon doesn't send the whole conversation every round.
    pub history: &'static str,
    /// 0 would mean all of it.
    pub tail_items: usize,
    pub capabilities: Capabilities,
    pub name: &'static str,
}

#[derive(Debug, Serialize)]
pub struct Capabilities {
    pub owner_reason_input: bool,
    pub owner_gone: bool,
}

#[derive(Debug, Serialize)]
#[serde(tag = "attach", rename_all = "snake_case")]
pub enum Attach {
    Create { config: SessionConfig, mode: &'static str, owned: Owned },
}

/// `{}`: owned, and no secrets forwarded.
#[derive(Debug, Serialize)]
pub struct Owned {}

/// No `continue_session` at all: any value there, even null, asks the daemon
/// to look for an old conversation.
#[derive(Debug, Serialize)]
pub struct SessionConfig {
    pub cwd: PathBuf,
    /// Always sent: without it the tools get the daemon's environment.
    pub env: Vec<(String, String)>,
    pub client_input: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_override: Option<String>,
}

#[derive(Serialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Command {
    Submit { text: String },
    Cancel,
    /// `None` = no answer, which the daemon takes as a denial.
    Answer { prompt_id: u64, value: Option<String> },
}

/// Never the text: commands can end up in logs.
impl std::fmt::Debug for Command {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Submit { .. } => "Submit(<redacted>)",
            Self::Cancel => "Cancel",
            Self::Answer { .. } => "Answer(<redacted>)",
        })
    }
}

// ── daemon → SDK ────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DaemonFrame {
    Welcome(Welcome),
    Refused {
        message: String,
    },
    Attached(Box<Attached>),
    Event {
        session_id: String,
        event: SessionEvent,
    },
    Error {
        message: String,
    },
    Bye {
        #[serde(default)]
        reason: Option<Bye>,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Deserialize)]
pub struct Welcome {
    pub protocol_version: u32,
    pub daemon_version: String,
    #[serde(default)]
    pub features: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "bye", rename_all = "snake_case")]
pub enum Bye {
    Reloading,
    Shutdown,
    Detached,
    OwnerLagged,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Deserialize)]
pub struct Attached {
    pub client: u64,
    pub meta: SessionMeta,
    pub streaming: bool,
    #[serde(default)]
    pub client_input: Option<String>,
    #[serde(default)]
    pub input_owner: Option<u64>,
    /// Only the owner of an owned session gets one.
    #[serde(default)]
    pub owner_token: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct SessionMeta {
    pub id: String,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "ev", rename_all = "snake_case")]
pub enum SessionEvent {
    Stream { event: StreamEvent },
    /// `trigger`: `user` for a message the app sent.
    TurnStarted { trigger: String },
    Conversation {},
    Prompt { request: PromptRequest },
    /// Nothing is running, and the last turn is saved.
    Idle,
    Aborted {},
    Refused { command: String, reason: String },
    AttachRefused { message: String },
    Ended { reason: String },
    Reloading {},
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Deserialize)]
pub struct PromptRequest {
    pub id: u64,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StreamEvent {
    Llm(LlmEvent),
    Session(TurnEvent),
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "llm", rename_all = "snake_case")]
pub enum LlmEvent {
    Text { text: String },
    /// A model request starts.
    ResponseStart,
    /// It starts over: what it said since `ResponseStart` doesn't count.
    ResponseReset,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "session", rename_all = "snake_case")]
pub enum TurnEvent {
    Usage {
        input_tokens: u64,
        output_tokens: u64,
        cache_read_input_tokens: u64,
        cache_creation_input_tokens: u64,
    },
    Done,
    Error { message: String },
    #[serde(other)]
    Unknown,
}

/// One frame as a line, newline included.
pub fn encode(frame: &ClientFrame) -> Result<String, String> {
    let mut line = serde_json::to_string(frame).map_err(|e| e.to_string())?;
    if line.len() >= MAX_FRAME_BYTES {
        return Err(format!("the message is over the daemon's limit of {} MiB", MAX_FRAME_BYTES >> 20));
    }
    line.push('\n');
    Ok(line)
}

/// One line as a frame. The error never quotes the line: it holds the
/// conversation.
pub fn decode(line: &[u8]) -> Result<DaemonFrame, String> {
    serde_json::from_slice(line).map_err(|e| format!("unreadable message (column {}, {:?})", e.column(), e.classify()))
}
