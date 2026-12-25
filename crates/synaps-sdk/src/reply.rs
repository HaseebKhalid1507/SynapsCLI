//! What the agent says back, as the app reads it.

use std::collections::VecDeque;
use std::future::poll_fn;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};

use crate::error::Result;
use crate::session::{Cmd, Handle};

/// Unread text a reply may hold before it fails with [`Error::TooSlow`](crate::Error::TooSlow).
/// Far beyond any one answer: only a reply nobody reads gets there.
const UNREAD_MAX: usize = 4 * 1024 * 1024;

/// One thing that happened in a reply.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Event {
    /// More of the answer. Append it.
    Text(String),
    /// The turn finished and is saved. The last event.
    Done(Usage),
}

/// What one reply used, over all of its model requests.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Usage {
    /// Tokens the model read, cached ones included.
    pub input_tokens: u64,
    /// Tokens the model wrote.
    pub output_tokens: u64,
}

/// The answer to one message. Dropping it before the end stops the turn.
pub struct Reply {
    feed: Arc<Feed>,
    turn: u64,
    handle: Handle,
}

impl Reply {
    pub(crate) fn new(feed: Arc<Feed>, turn: u64, handle: Handle) -> Self {
        Self { feed, turn, handle }
    }

    /// The next event; `None` after the last one. The last one is
    /// [`Event::Done`] or an error.
    pub async fn next(&mut self) -> Option<Result<Event>> {
        poll_fn(|cx| self.feed.poll(Some(cx))).await
    }

    /// The next event, if there is one yet. For a frame loop: it never waits.
    pub fn try_next(&mut self) -> Poll<Option<Result<Event>>> {
        self.feed.poll(None)
    }
}

impl Drop for Reply {
    fn drop(&mut self) {
        if !self.feed.lock().ended {
            self.handle.send(Cmd::Cancel { turn: self.turn });
        }
    }
}

/// Between the SDK's thread, which fills it, and the reply that empties it.
#[derive(Default)]
pub(crate) struct Feed(Mutex<Unread>);

#[derive(Default)]
struct Unread {
    events: VecDeque<Result<Event>>,
    text_bytes: usize,
    ended: bool,
    waker: Option<Waker>,
}

impl Feed {
    fn lock(&self) -> MutexGuard<'_, Unread> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Add text, joined to what is unread already. `false`: too much of it.
    #[must_use]
    pub(crate) fn text(&self, more: String) -> bool {
        let mut u = self.lock();
        if u.text_bytes + more.len() > UNREAD_MAX {
            return false;
        }
        u.text_bytes += more.len();
        match u.events.back_mut() {
            Some(Ok(Event::Text(t))) => t.push_str(&more),
            _ => u.events.push_back(Ok(Event::Text(more))),
        }
        wake(u);
        true
    }

    /// Add the last event.
    pub(crate) fn end(&self, last: Result<Usage>) {
        let mut u = self.lock();
        if !u.ended {
            u.ended = true;
            u.events.push_back(last.map(Event::Done));
            wake(u);
        }
    }

    fn poll(&self, cx: Option<&mut Context<'_>>) -> Poll<Option<Result<Event>>> {
        let mut u = self.lock();
        if let Some(event) = u.events.pop_front() {
            if let Ok(Event::Text(t)) = &event {
                u.text_bytes -= t.len();
            }
            return Poll::Ready(Some(event));
        }
        if u.ended {
            return Poll::Ready(None);
        }
        if let Some(cx) = cx {
            u.waker = Some(cx.waker().clone());
        }
        Poll::Pending
    }
}

/// Wake the reader outside the lock: it may poll at once.
fn wake(mut u: MutexGuard<'_, Unread>) {
    let waker = u.waker.take();
    drop(u);
    if let Some(waker) = waker {
        waker.wake();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error;

    #[test]
    fn unread_text_is_joined_and_limited() {
        let feed = Feed::default();
        assert!(feed.text("a".into()) && feed.text("b".into()));
        assert_eq!(feed.poll(None), Poll::Ready(Some(Ok(Event::Text("ab".into())))));
        assert!(feed.poll(None).is_pending());

        assert!(feed.text("x".repeat(UNREAD_MAX)));
        assert!(!feed.text("y".into()), "over the limit");
        assert!(matches!(feed.poll(None), Poll::Ready(Some(Ok(_)))));
        assert!(feed.text("y".into()), "reading makes room again");
    }

    #[test]
    fn only_the_first_end_counts() {
        let feed = Feed::default();
        feed.end(Err(Error::TooSlow));
        feed.end(Ok(Usage::default()));
        assert_eq!(feed.poll(None), Poll::Ready(Some(Err(Error::TooSlow))));
        assert_eq!(feed.poll(None), Poll::Ready(None));
    }
}
