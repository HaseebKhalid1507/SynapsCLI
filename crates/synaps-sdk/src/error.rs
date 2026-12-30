use std::fmt;
use std::path::PathBuf;

/// What the SDK's calls return.
pub type Result<T> = std::result::Result<T, Error>;

/// Why a call or a reply failed.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// No daemon answers on this socket.
    NotRunning {
        /// Where the SDK looked.
        socket: PathBuf,
    },
    /// A daemon answered, but this SDK can't use it.
    Incompatible(String),
    /// The daemon said no.
    Refused(String),
    /// The session is still working on a message, or still stopping one.
    Busy,
    /// The turn failed in the daemon: the model, a limit, or a stop from
    /// outside. The session stays usable.
    Turn(String),
    /// The model started its answer over after some of it had been read.
    /// The turn was stopped; send the message again. (Later versions will
    /// tell the app to take the text back instead.)
    Restarted,
    /// The app left too much of the reply unread. The turn was stopped.
    TooSlow,
    /// The connection is gone, and the session with it. Nothing is sent
    /// again by itself.
    Disconnected {
        /// What happened.
        reason: String,
        /// The message had been sent: the agent may have acted on it.
        may_have_run: bool,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotRunning { socket } => {
                write!(f, "no Synaps daemon is running at {} (start one with `synaps daemon start`)", socket.display())
            }
            Self::Incompatible(why) => write!(f, "this Synaps daemon can't be used: {why}"),
            Self::Refused(why) => write!(f, "the Synaps daemon refused: {why}"),
            Self::Busy => f.write_str("the session is still busy with the last message"),
            Self::Turn(why) => write!(f, "the turn failed: {why}"),
            Self::Restarted => f.write_str("the model started its answer over; the turn was stopped"),
            Self::TooSlow => f.write_str("too much of the reply was left unread; the turn was stopped"),
            Self::Disconnected { reason, may_have_run: true } => {
                write!(f, "disconnected from the Synaps daemon: {reason} (the message may have run)")
            }
            Self::Disconnected { reason, may_have_run: false } => {
                write!(f, "disconnected from the Synaps daemon: {reason}")
            }
        }
    }
}

impl std::error::Error for Error {}

impl Error {
    pub(crate) fn gone(reason: impl Into<String>) -> Self {
        Self::Disconnected { reason: reason.into(), may_have_run: false }
    }
}
