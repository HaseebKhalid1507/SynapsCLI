//! Put a Synaps agent into any app.
//!
//! The SDK is a client of the Synaps daemon: the daemon runs the agent, holds
//! the login and saves the conversation; the app sends text and reads events.
//!
//! Not released yet, and the API still changes. See the README for what works.
//! Unix only for now: on Windows the crate is empty.
#![warn(missing_docs)]

#[cfg(unix)]
mod conn;
#[cfg(unix)]
mod error;
#[cfg(unix)]
mod reply;
#[cfg(unix)]
mod session;
#[cfg(unix)]
mod synaps;
#[doc(hidden)]
pub mod wire;

#[cfg(unix)]
pub use crate::{
    error::{Error, Result},
    reply::{Event, Reply, Usage},
    session::{Session, SessionBuilder},
    synaps::{Op, Synaps},
};
