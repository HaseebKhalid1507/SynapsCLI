//! One conversation: a connection of its own and the task that serves it.
//!
//! The daemon's session is *owned* by this connection: nobody else can type
//! into it, and it ends when the connection does. Reading the socket never
//! waits for the app, because the daemon closes an owner that falls behind.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

use crate::conn::{self, Reader, Writer};
use crate::synaps::{Core, Op};
use crate::error::{Error, Result};
use crate::reply::{Feed, Reply, Usage};
use crate::wire::{self, ClientFrame, Command, DaemonFrame, LlmEvent, SessionEvent, StreamEvent, TurnEvent};

/// The daemon loads its plugins before a session's first turn.
const OPEN_TIMEOUT: Duration = Duration::from_secs(60);
const BYE_TIMEOUT: Duration = Duration::from_secs(3);

/// Settings for a new [`Session`].
#[must_use = "call `open`"]
pub struct SessionBuilder {
    core: Arc<Core>,
    folder: PathBuf,
    model: Option<String>,
}

impl SessionBuilder {
    pub(crate) fn new(core: Arc<Core>, folder: PathBuf) -> Self {
        Self { core, folder, model: None }
    }

    /// The model, as `provider/name`. The daemon's own choice otherwise.
    pub fn model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }

    /// Start the conversation.
    pub fn open(self) -> Op<Session> {
        let core = Arc::clone(&self.core);
        core.op(self.opened())
    }

    async fn opened(self) -> Result<Session> {
        let (mut reader, writer) = conn::connect(&self.core.socket, &self.folder).await?;
        let create = ClientFrame::Attach(wire::Attach::Create {
            config: wire::SessionConfig {
                cwd: self.folder,
                env: conn::tool_env(),
                client_input: "exclusive",
                model_override: self.model,
            },
            mode: "mirror",
            owned: wire::Owned {},
        });
        writer.send(&create).map_err(Error::Refused)?;
        let id = timeout(OPEN_TIMEOUT, attached(&mut reader))
            .await
            .map_err(|_| Error::gone("the daemon didn't open the session in time"))??;
        let (tx, cmds) = mpsc::unbounded_channel();
        let closed = Arc::new(OnceLock::new());
        let worker = Worker { id, reader, writer, closed: Arc::clone(&closed), turn: Turn::Idle, turns: 0 };
        let handle = Handle { cmds: tx, closed, core: self.core };
        handle.core.spawn(worker.run(cmds));
        Ok(Session { handle })
    }
}

/// Wait for the new session, and check that it is ours alone.
async fn attached(reader: &mut Reader) -> Result<String> {
    loop {
        match reader.next().await? {
            Some(DaemonFrame::Attached(a)) => {
                let ours = a.owner_token.is_some()
                    && a.input_owner == Some(a.client)
                    && a.client_input.as_deref() == Some("exclusive")
                    && !a.streaming;
                return if ours {
                    Ok(a.meta.id)
                } else {
                    Err(Error::Incompatible("it didn't give this app a session of its own".into()))
                };
            }
            Some(DaemonFrame::Refused { message } | DaemonFrame::Error { message }) => {
                return Err(Error::Refused(message));
            }
            Some(DaemonFrame::Event { event: SessionEvent::AttachRefused { message }, .. }) => {
                return Err(Error::Refused(message));
            }
            Some(DaemonFrame::Bye { .. }) | None => return Err(Error::gone("the daemon closed the connection")),
            Some(_) => {}
        }
    }
}

/// One conversation with the agent. Dropping it, and every reply from it,
/// ends it in the daemon; what was said stays saved there.
pub struct Session {
    handle: Handle,
}

impl Session {
    /// Send a message. Ready once the agent has started on it.
    ///
    /// One at a time: [`Error::Busy`] until the last reply is done, and for
    /// a moment after one was dropped.
    pub fn send(&self, text: impl Into<String>) -> Op<Reply> {
        let (tx, op) = Op::new();
        self.handle.send(Cmd::Send { text: text.into(), handle: self.handle.clone(), tx });
        op
    }

    /// End the conversation, and wait until the daemon has let go of it.
    pub fn close(self) -> Op<()> {
        let (tx, op) = Op::new();
        self.handle.send(Cmd::Close { tx });
        op
    }
}

/// How the app's side reaches the session's task.
#[derive(Clone)]
pub(crate) struct Handle {
    cmds: mpsc::UnboundedSender<Cmd>,
    /// Why the session ended, if it did by itself.
    closed: Arc<OnceLock<Error>>,
    core: Arc<Core>,
}

impl Handle {
    pub(crate) fn send(&self, cmd: Cmd) {
        if let Err(mpsc::error::SendError(cmd)) = self.cmds.send(cmd) {
            cmd.fail(self.closed.get().cloned().unwrap_or_else(closed_by_app));
        }
    }
}

fn closed_by_app() -> Error {
    Error::gone("the session is closed")
}

pub(crate) enum Cmd {
    Send { text: String, handle: Handle, tx: oneshot::Sender<Result<Reply>> },
    /// The reply to this turn was dropped.
    Cancel { turn: u64 },
    Close { tx: oneshot::Sender<Result<()>> },
}

impl Cmd {
    /// The session is over. What never left the SDK never ran.
    fn fail(self, why: Error) {
        let why = match why {
            Error::Disconnected { reason, .. } => Error::gone(reason),
            other => other,
        };
        match self {
            Self::Send { tx, .. } => drop(tx.send(Err(why))),
            Self::Cancel { .. } => {}
            // Closed is what was asked for.
            Self::Close { tx } => drop(tx.send(Ok(()))),
        }
    }
}

/// Where the session is with the app's message.
enum Turn {
    Idle,
    /// Sent; the daemon hasn't started on it.
    Sent { handle: Handle, tx: oneshot::Sender<Result<Reply>> },
    Running(Running),
    /// The app has its answer, or its error; the daemon isn't idle yet.
    Settling,
}

struct Running {
    feed: Arc<Feed>,
    usage: Usage,
    /// The current model request has said something already.
    said: bool,
    done: bool,
    /// The daemon told us about the finished turn's conversation.
    recorded: bool,
}

struct Worker {
    id: String,
    reader: Reader,
    writer: Writer,
    closed: Arc<OnceLock<Error>>,
    turn: Turn,
    /// Counts the turns: the current one's number.
    turns: u64,
}

impl Worker {
    async fn run(mut self, mut cmds: mpsc::UnboundedReceiver<Cmd>) {
        let why = loop {
            tokio::select! {
                cmd = cmds.recv() => match cmd {
                    Some(Cmd::Close { tx }) => {
                        cmds.close();
                        self.bye(closed_by_app()).await;
                        let _ = tx.send(Ok(()));
                        break closed_by_app();
                    }
                    Some(cmd) => self.command(cmd),
                    // The app let go of the session and of every reply.
                    None => return self.bye(closed_by_app()).await,
                },
                frame = self.reader.next() => match frame {
                    Ok(Some(frame)) => if let Err(why) = self.frame(frame) { break why },
                    Ok(None) => break Error::gone("the daemon closed the connection"),
                    Err(why) => break why,
                },
            }
        };
        // Leaving drops the connection, and the daemon ends the session.
        let _ = self.closed.set(why.clone());
        self.lose_turn(&why);
        cmds.close();
        while let Ok(cmd) = cmds.try_recv() {
            cmd.fail(why.clone());
        }
    }

    /// Say goodbye, and wait for the daemon to say it back.
    async fn bye(&mut self, why: Error) {
        self.lose_turn(&why);
        let _ = self.writer.send(&ClientFrame::Bye);
        let _ = timeout(BYE_TIMEOUT, async {
            while let Ok(Some(frame)) = self.reader.next().await {
                if matches!(frame, DaemonFrame::Bye { .. }) {
                    return;
                }
            }
        })
        .await;
    }

    /// The session is over: so is whatever the app is waiting for.
    fn lose_turn(&mut self, why: &Error) {
        let why = match why {
            Error::Disconnected { reason, .. } => Error::Disconnected { reason: reason.clone(), may_have_run: true },
            other => other.clone(),
        };
        match std::mem::replace(&mut self.turn, Turn::Settling) {
            Turn::Sent { tx, .. } => drop(tx.send(Err(why))),
            Turn::Running(run) => run.feed.end(Err(why)),
            Turn::Idle | Turn::Settling => {}
        }
    }

    fn tell(&self, cmd: Command) -> std::result::Result<(), String> {
        self.writer.send(&ClientFrame::Cmd { session_id: self.id.clone(), cmd })
    }

    fn cancel(&mut self) {
        let _ = self.tell(Command::Cancel);
        self.turn = Turn::Settling;
    }

    fn command(&mut self, cmd: Cmd) {
        match cmd {
            // The daemon would take a second message as a remark on the
            // first one, not as a turn of its own.
            Cmd::Send { tx, .. } if !matches!(self.turn, Turn::Idle) => drop(tx.send(Err(Error::Busy))),
            Cmd::Send { text, handle, tx } => match self.tell(Command::Submit { text }) {
                Ok(()) => {
                    self.turns += 1;
                    self.turn = Turn::Sent { handle, tx };
                }
                Err(why) => drop(tx.send(Err(Error::Refused(why)))),
            },
            Cmd::Cancel { turn } if turn == self.turns && matches!(self.turn, Turn::Running(_)) => self.cancel(),
            Cmd::Cancel { .. } => {}
            Cmd::Close { .. } => unreachable!("handled by `run`"),
        }
    }

    /// `Err`: the session can't go on.
    fn frame(&mut self, frame: DaemonFrame) -> Result<()> {
        match frame {
            DaemonFrame::Event { session_id, event } if session_id == self.id => self.event(event),
            DaemonFrame::Bye { reason } => Err(Error::gone(match reason {
                Some(wire::Bye::Reloading) => "the daemon is reloading",
                Some(wire::Bye::Shutdown) => "the daemon shut down",
                Some(wire::Bye::OwnerLagged) => "the SDK fell behind the daemon",
                _ => "the daemon ended the connection",
            })),
            DaemonFrame::Error { message } => match std::mem::replace(&mut self.turn, Turn::Idle) {
                Turn::Sent { tx, .. } => {
                    let _ = tx.send(Err(Error::Refused(message)));
                    Ok(())
                }
                // A stop or a denial that didn't arrive: let the closed
                // connection stop the turn instead.
                turn => {
                    self.turn = turn;
                    Err(Error::gone(message))
                }
            },
            _ => Ok(()),
        }
    }

    fn event(&mut self, event: SessionEvent) -> Result<()> {
        match event {
            SessionEvent::TurnStarted { trigger } => return self.started(&trigger),
            SessionEvent::Stream { event } => self.stream(event),
            SessionEvent::Conversation {} => {
                if let Turn::Running(run) = &mut self.turn {
                    run.recorded = run.done;
                }
            }
            // Nobody to ask yet, so the answer is no.
            SessionEvent::Prompt { request } => {
                let _ = self.tell(Command::Answer { prompt_id: request.id, value: None });
            }
            SessionEvent::Idle => self.idle(),
            SessionEvent::Aborted {} => {
                if let Turn::Running(run) = &self.turn {
                    run.feed.end(Err(Error::Turn("it was stopped from outside the app".into())));
                    self.turn = Turn::Settling;
                }
            }
            SessionEvent::Refused { command, reason } if command == "submit" => {
                if let Turn::Sent { tx, .. } = std::mem::replace(&mut self.turn, Turn::Idle) {
                    let _ = tx.send(Err(Error::Refused(reason)));
                }
            }
            SessionEvent::Ended { reason } => {
                return Err(Error::gone(format!("the daemon ended the session ({reason})")));
            }
            SessionEvent::Reloading {} => return Err(Error::gone("the daemon is reloading")),
            SessionEvent::Refused { .. } | SessionEvent::AttachRefused { .. } | SessionEvent::Unknown => {}
        }
        Ok(())
    }

    fn started(&mut self, trigger: &str) -> Result<()> {
        match std::mem::replace(&mut self.turn, Turn::Settling) {
            Turn::Sent { handle, tx } if trigger == "user" => {
                let feed = Arc::new(Feed::default());
                self.turn = Turn::Running(Running {
                    feed: Arc::clone(&feed),
                    usage: Usage::default(),
                    said: false,
                    done: false,
                    recorded: false,
                });
                // If nobody waits for it any more, dropping it here stops
                // the turn.
                let _ = tx.send(Ok(Reply::new(feed, self.turns, handle)));
                Ok(())
            }
            // The daemon began a turn of its own first (a plugin's event),
            // so our message became part of that one.
            Turn::Sent { tx, .. } => {
                let why = Error::Disconnected { reason: "the daemon started another turn first".into(), may_have_run: true };
                let _ = tx.send(Err(why.clone()));
                Err(why)
            }
            // The next turn of the daemon's own: ours is over.
            Turn::Running(run) => {
                self.finish(&run);
                Ok(())
            }
            Turn::Idle | Turn::Settling => Ok(()),
        }
    }

    fn idle(&mut self) {
        match std::mem::replace(&mut self.turn, Turn::Idle) {
            // The answer to a stop that came too late for the last turn.
            sent @ Turn::Sent { .. } => self.turn = sent,
            Turn::Running(run) => self.finish(&run),
            Turn::Idle | Turn::Settling => {}
        }
    }

    fn finish(&self, run: &Running) {
        run.feed.end(if run.done && run.recorded {
            Ok(run.usage)
        } else {
            Err(Error::Turn("the daemon didn't say how it ended".into()))
        });
    }

    fn stream(&mut self, event: StreamEvent) {
        let Turn::Running(run) = &mut self.turn else { return };
        let stop = match event {
            StreamEvent::Llm(LlmEvent::Text { text }) => {
                run.said |= !text.is_empty();
                if text.is_empty() || run.feed.text(text) {
                    return;
                }
                Error::TooSlow
            }
            StreamEvent::Llm(LlmEvent::ResponseStart) => {
                run.said = false;
                return;
            }
            StreamEvent::Llm(LlmEvent::ResponseReset) if run.said => Error::Restarted,
            StreamEvent::Session(TurnEvent::Usage {
                input_tokens,
                output_tokens,
                cache_read_input_tokens,
                cache_creation_input_tokens,
            }) => {
                run.usage.input_tokens += input_tokens + cache_read_input_tokens + cache_creation_input_tokens;
                run.usage.output_tokens += output_tokens;
                return;
            }
            StreamEvent::Session(TurnEvent::Done) => {
                run.done = true;
                return;
            }
            // Over in the daemon already: nothing to stop.
            StreamEvent::Session(TurnEvent::Error { message }) => {
                run.feed.end(Err(Error::Turn(message)));
                self.turn = Turn::Settling;
                return;
            }
            StreamEvent::Llm(_) | StreamEvent::Session(_) | StreamEvent::Unknown => return,
        };
        run.feed.end(Err(stop));
        self.cancel();
    }
}
