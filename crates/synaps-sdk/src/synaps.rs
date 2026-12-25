//! The SDK's own thread, and the calls that run on it.
//!
//! One thread per [`Synaps`], with a small Tokio runtime inside. The app
//! never needs Tokio: an [`Op`] or a reply can be awaited from any async
//! runtime, or polled from a frame loop.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;

use crate::conn;
use crate::error::{Error, Result};
use crate::session::SessionBuilder;

type Job = Pin<Box<dyn Future<Output = ()> + Send>>;

/// How long sessions get to say goodbye once the app has let go of everything.
const GOODBYE: Duration = Duration::from_secs(3);

/// Held by everything the app holds. The thread ends when the last one goes.
pub(crate) struct Core {
    pub(crate) socket: PathBuf,
    jobs: mpsc::UnboundedSender<Job>,
}

impl Core {
    fn start(socket: PathBuf) -> Result<Arc<Self>> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| Error::gone(format!("the SDK's thread didn't start: {e}")))?;
        let (jobs, rx) = mpsc::unbounded_channel();
        std::thread::Builder::new()
            .name("synaps-sdk".into())
            .spawn(move || rt.block_on(run(rx)))
            .map_err(|e| Error::gone(format!("the SDK's thread didn't start: {e}")))?;
        Ok(Arc::new(Self { socket, jobs }))
    }

    pub(crate) fn spawn(&self, job: impl Future<Output = ()> + Send + 'static) {
        let _ = self.jobs.send(Box::pin(job));
    }

    /// Start `work` now; its result is the [`Op`]'s.
    pub(crate) fn op<T: Send + 'static>(&self, work: impl Future<Output = Result<T>> + Send + 'static) -> Op<T> {
        let (tx, op) = Op::new();
        self.spawn(async move {
            let _ = tx.send(work.await);
        });
        op
    }
}

async fn run(mut jobs: mpsc::UnboundedReceiver<Job>) {
    let mut running = JoinSet::new();
    loop {
        tokio::select! {
            job = jobs.recv() => match job {
                Some(job) => {
                    running.spawn(job);
                }
                None => break,
            },
            Some(_) = running.join_next(), if !running.is_empty() => {}
        }
    }
    let _ = tokio::time::timeout(GOODBYE, async { while running.join_next().await.is_some() {} }).await;
}

/// Something the SDK has started. Await it, or ask with [`try_take`].
///
/// It runs whether or not anyone asks; dropping it throws the result away.
///
/// [`try_take`]: Op::try_take
#[must_use = "await it, or poll it with `try_take`"]
pub struct Op<T>(oneshot::Receiver<Result<T>>);

impl<T> Op<T> {
    pub(crate) fn new() -> (oneshot::Sender<Result<T>>, Self) {
        let (tx, rx) = oneshot::channel();
        (tx, Self(rx))
    }

    pub(crate) fn failed(why: Error) -> Self {
        let (tx, op) = Self::new();
        let _ = tx.send(Err(why));
        op
    }

    /// The result, if there is one yet. For a frame loop. Once it has been
    /// taken, another call is an error.
    pub fn try_take(&mut self) -> Poll<Result<T>> {
        match self.0.try_recv() {
            Ok(r) => Poll::Ready(r),
            Err(oneshot::error::TryRecvError::Empty) => Poll::Pending,
            Err(oneshot::error::TryRecvError::Closed) => Poll::Ready(Err(Error::gone("nothing left to take"))),
        }
    }
}

impl<T> Future for Op<T> {
    type Output = Result<T>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        Pin::new(&mut self.0).poll(cx).map(|r| r.unwrap_or_else(|_| Err(Error::gone("the SDK's thread is gone"))))
    }
}

/// A Synaps daemon the app talks to. Cheap to clone.
#[derive(Clone)]
pub struct Synaps {
    core: Arc<Core>,
}

impl Synaps {
    /// The user's own daemon, which must be running already.
    pub fn connect_running() -> Op<Self> {
        match conn::default_socket() {
            Ok(socket) => Self::connect_socket(socket),
            Err(why) => Op::failed(why),
        }
    }

    /// The daemon listening on `socket`.
    pub fn connect_socket(socket: impl Into<PathBuf>) -> Op<Self> {
        let core = match Core::start(socket.into()) {
            Ok(core) => core,
            Err(why) => return Op::failed(why),
        };
        let synaps = Self { core: Arc::clone(&core) };
        core.op(async move {
            // Only to see that it is there and usable: every session has a
            // connection of its own.
            conn::connect(&synaps.core.socket, Path::new("/")).await?;
            Ok(synaps)
        })
    }

    /// A new conversation that works in `folder`, an existing folder given
    /// as an absolute path.
    pub fn new_session(&self, folder: impl Into<PathBuf>) -> SessionBuilder {
        SessionBuilder::new(Arc::clone(&self.core), folder.into())
    }
}
