//! One connection to the daemon: the socket, whose it is, and the handshake.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::UnixStream;
use tokio::sync::mpsc;
use tokio::time::timeout;

use crate::error::{Error, Result};
use crate::wire::{self, ClientFrame, DaemonFrame};

const HELLO_TIMEOUT: Duration = Duration::from_secs(10);

/// Where the user's own daemon listens, found the way `synaps` finds it.
pub(crate) fn default_socket() -> Result<PathBuf> {
    let var = |k| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    let dir = var("SYNAPS_RUNTIME_DIR")
        .or_else(|| var("SYNAPS_BASE_DIR").map(|d| d.join("run")))
        .or_else(|| var("HOME").map(|d| d.join(".synaps-cli/run")))
        .ok_or_else(|| Error::gone("HOME isn't set, so the daemon's socket can't be found"))?;
    Ok(dir.join("daemon.sock"))
}

/// Reads frames. Cancel-safe: a half-read line stays in `line`.
pub(crate) struct Reader {
    io: BufReader<OwnedReadHalf>,
    line: Vec<u8>,
}

impl Reader {
    /// The next frame; `None` when the daemon closed the connection.
    pub(crate) async fn next(&mut self) -> Result<Option<DaemonFrame>> {
        loop {
            let chunk = self.io.fill_buf().await.map_err(|e| Error::gone(e.to_string()))?;
            if chunk.is_empty() {
                return Ok(None);
            }
            let end = chunk.iter().position(|b| *b == b'\n');
            let used = end.map_or(chunk.len(), |i| i + 1);
            if self.line.len() + used > wire::MAX_FRAME_BYTES {
                return Err(Error::gone("the daemon sent an oversized message"));
            }
            self.line.extend_from_slice(&chunk[..used]);
            self.io.consume(used);
            if end.is_some() {
                let line = std::mem::take(&mut self.line);
                return wire::decode(&line).map(Some).map_err(Error::gone);
            }
        }
    }
}

/// Queues frames for a task of their own, so that reading never waits for
/// writing. Dropping it closes our side of the connection.
pub(crate) struct Writer(mpsc::UnboundedSender<String>);

impl Writer {
    fn spawn(mut io: OwnedWriteHalf) -> Self {
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        tokio::spawn(async move {
            while let Some(line) = rx.recv().await {
                // A failed write shows up on the reading side as a close.
                if io.write_all(line.as_bytes()).await.is_err() {
                    return;
                }
            }
        });
        Self(tx)
    }

    /// `Err`: the frame can't be sent at all (too large).
    pub(crate) fn send(&self, frame: &ClientFrame) -> std::result::Result<(), String> {
        let line = wire::encode(frame)?;
        let _ = self.0.send(line);
        Ok(())
    }
}

/// Connect, check that the server is this user's, and say hello.
pub(crate) async fn connect(socket: &Path, cwd: &Path) -> Result<(Reader, Writer)> {
    let stream = UnixStream::connect(socket).await.map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused => {
            Error::NotRunning { socket: socket.to_path_buf() }
        }
        _ => Error::gone(format!("{}: {e}", socket.display())),
    })?;
    // Asked of the connection, not of the path: the path names whatever is
    // there now.
    let server = stream.peer_cred().map_err(|e| Error::gone(format!("whose daemon it is is unknown: {e}")))?.uid();
    // SAFETY: geteuid has no preconditions and cannot fail.
    let me = unsafe { libc::geteuid() };
    if server != me {
        return Err(Error::Incompatible(format!("it belongs to another user (uid {server}, not {me})")));
    }
    let (read, write) = stream.into_split();
    let mut reader = Reader { io: BufReader::new(read), line: Vec::new() };
    let writer = Writer::spawn(write);
    let hello = ClientFrame::Hello(wire::Hello {
        protocol_version: wire::PROTOCOL_VERSION,
        client: wire::ClientMeta {
            kind: "attach",
            instance: instance(),
            history: "digest",
            tail_items: 1,
            capabilities: wire::Capabilities { owner_reason_input: true, owner_gone: true },
            name: "sdk",
        },
        cwd: cwd.to_path_buf(),
        client_version: concat!("sdk-", env!("CARGO_PKG_VERSION")).into(),
        env: tool_env(),
    });
    writer.send(&hello).map_err(Error::gone)?;
    let first = timeout(HELLO_TIMEOUT, reader.next()).await.map_err(|_| Error::gone("the daemon didn't answer"))??;
    match first {
        Some(DaemonFrame::Welcome(w)) => {
            check(&w)?;
            Ok((reader, writer))
        }
        Some(DaemonFrame::Refused { message } | DaemonFrame::Error { message }) => Err(Error::Refused(message)),
        Some(_) => Err(Error::Incompatible("it doesn't greet like a Synaps daemon".into())),
        None => Err(Error::gone("the daemon closed the connection")),
    }
}

fn check(w: &wire::Welcome) -> Result<()> {
    if w.protocol_version != wire::PROTOCOL_VERSION {
        return Err(Error::Incompatible(format!(
            "it speaks protocol {}, this SDK {}",
            w.protocol_version,
            wire::PROTOCOL_VERSION
        )));
    }
    // An older daemon would ignore the request and hand out a session that
    // outlives the app.
    if !w.features.iter().any(|f| f == wire::FEATURE_OWNED_SESSIONS) {
        return Err(Error::Incompatible(format!("Synaps {} is too old; update it", w.daemon_version)));
    }
    Ok(())
}

/// The environment the session's tools get: enough to run programs, nothing
/// that could carry a secret or point Synaps at other data.
pub(crate) fn tool_env() -> Vec<(String, String)> {
    ["HOME", "LANG", "PATH", "TMPDIR", "USER"]
        .into_iter()
        .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_owned(), v)))
        .collect()
}

/// Different for every connection of this user.
fn instance() -> String {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    format!("sdk-{}-{}-{}", std::process::id(), now.as_nanos(), COUNT.fetch_add(1, Ordering::Relaxed))
}
