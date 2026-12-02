//! Raw-frame relay for hosts that forward JSON-RPC messages for another
//! process, such as the desktop shell forwarding for its webview.
//!
//! The relay reads the token, connects, performs the authenticated handshake,
//! and then moves whole JSON frames in both directions without interpreting
//! them. The token never leaves this module. Closing or dropping a relay only
//! closes the client stream: it never sends `shutdown`, so a client going away
//! is not a daemon stop.
//!
//! One worker thread owns the stream. It alternates between writing whatever
//! queued bytes the socket takes and polling for incoming bytes, each with a
//! short timeout. Neither side waits on the other for longer than one poll, so
//! a daemon that is writing is never stuck behind a relay that is only writing.
//! Incoming bytes are reassembled across polls, so a timeout in the middle of a
//! frame cannot corrupt framing.

use crate::approver::ApproverSecret;
use crate::client::read_token;
use crate::protocol::{
    self, Handshake, RpcId, RpcRequest, RpcResponse, HEADER_LEN, MAX_RESPONSE_BODY, VERSION,
};
use crate::transport::{connect_fail_fast as connect_local, IpcStream, TransportError};
use crate::{Capability, RpcError};
use serde_json::{json, Value};
use std::fs;
use std::io;
use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Seconds-scale: a first pipe or socket use on a loaded Windows host (virus
/// scan, cold start) can take longer than two seconds. A wedged daemon delays
/// a close by at most `WRITE_TIMEOUT`.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const POLL_TIMEOUT: Duration = Duration::from_millis(25);

/// Why a relay could not open, or could not carry a message.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum RelayError {
    /// No daemon is serving this data directory (no token, or nothing listening).
    #[error("daemon is not running")]
    Unavailable,
    #[error("daemon authentication failed")]
    Authentication,
    #[error("no common protocol version")]
    UnsupportedVersion,
    #[error("requested capability is unavailable")]
    UnsupportedCapability,
    #[error("daemon sent an invalid or unexpected frame")]
    Protocol,
    #[error("local transport failed")]
    Io,
    /// The relay is already closed.
    #[error("relay is closed")]
    Closed,
}

impl RelayError {
    /// Stable machine-readable code for hosts that relay the error.
    pub fn code(self) -> &'static str {
        match self {
            Self::Unavailable => "daemon-unavailable",
            Self::Authentication => "auth",
            Self::UnsupportedVersion => "version",
            Self::UnsupportedCapability => "capability-unavailable",
            Self::Protocol => "protocol",
            Self::Io => "io",
            Self::Closed => "closed",
        }
    }
}

/// Why an open relay ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CloseReason {
    /// The daemon closed the stream.
    Remote,
    /// The daemon sent an oversized, wrong-version or malformed frame.
    Protocol,
    /// The transport failed.
    Io,
    /// This side closed the relay.
    Local,
}

impl CloseReason {
    pub fn code(self) -> &'static str {
        match self {
            Self::Remote => "remote",
            Self::Protocol => "protocol",
            Self::Io => "io",
            Self::Local => "local",
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum RelayEvent {
    /// One JSON-RPC response or notification, unmodified.
    Message(Value),
    /// Always the last event of a relay.
    Closed(CloseReason),
}

enum Command {
    Send(Value),
    Close,
}

pub struct Relay {
    commands: Sender<Command>,
    worker: Option<JoinHandle<()>>,
}

impl Relay {
    /// Connects, authenticates and starts relaying. Returns the relay and the
    /// handshake `result` (version, capabilities, optional `journal_epoch`,
    /// and `approver`, which is false here). `on_event` runs on the relay's
    /// worker thread; it must not block for long.
    pub fn open(
        data_dir: impl AsRef<Path>,
        requested: &[Capability],
        on_event: impl FnMut(RelayEvent) + Send + 'static,
    ) -> Result<(Self, Value), RelayError> {
        Self::open_with_approver(data_dir, requested, None, on_event)
    }

    /// Like `open`, presenting the approver secret in the handshake. The
    /// returned welcome says `approver: true` only when the daemon accepted it;
    /// a wrong or stale secret still connects, as a non-approver. The secret
    /// stays in this module: only the welcome flag reaches the caller.
    pub fn open_with_approver(
        data_dir: impl AsRef<Path>,
        requested: &[Capability],
        approver: Option<&ApproverSecret>,
        on_event: impl FnMut(RelayEvent) + Send + 'static,
    ) -> Result<(Self, Value), RelayError> {
        let data_dir = data_dir.as_ref();
        if matches!(
            fs::symlink_metadata(data_dir.join("daemon.token")),
            Err(ref error) if error.kind() == io::ErrorKind::NotFound
        ) {
            return Err(RelayError::Unavailable);
        }
        let token = read_token(data_dir).map_err(|_| RelayError::Authentication)?;
        let mut stream = connect_local(data_dir).map_err(connect_error)?;
        stream
            .set_timeouts(HANDSHAKE_TIMEOUT)
            .map_err(|_| RelayError::Io)?;
        let request = RpcRequest {
            jsonrpc: "2.0".into(),
            id: RpcId::Number(0u64.into()),
            method: "handshake".into(),
            params: serde_json::to_value(Handshake {
                token: Some(token),
                versions: vec![VERSION],
                capabilities: requested
                    .iter()
                    .map(|capability| capability.as_str().to_owned())
                    .collect(),
                approver: approver.map(ApproverSecret::to_wire),
            })
            .map_err(|_| RelayError::Protocol)?,
        };
        protocol::write_request(&mut stream, &request).map_err(|_| RelayError::Io)?;
        let response = protocol::read::<RpcResponse>(&mut stream).map_err(|error| match error {
            protocol::FrameError::Io(_) | protocol::FrameError::Truncated { .. } => RelayError::Io,
            _ => RelayError::Protocol,
        })?;
        if response.jsonrpc != "2.0" || response.id != RpcId::Number(0u64.into()) {
            return Err(RelayError::Protocol);
        }
        if let Some(failure) = response.error {
            return Err(match failure.code {
                -32001 => RelayError::Authentication,
                -32002 | -32004 => RelayError::UnsupportedCapability,
                -32003 => RelayError::UnsupportedVersion,
                _ => RelayError::Protocol,
            });
        }
        let welcome = response.result.ok_or(RelayError::Protocol)?;
        let version_ok = welcome.get("version").and_then(Value::as_u64) == Some(u64::from(VERSION));
        let granted: Option<Vec<Capability>> = welcome
            .get("capabilities")
            .and_then(|value| serde_json::from_value(value.clone()).ok());
        match granted {
            Some(granted) if version_ok && granted.iter().all(|c| requested.contains(c)) => {}
            _ => return Err(RelayError::UnsupportedVersion),
        }

        let (commands, queue) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("orchestrator-ipc-relay".into())
            .spawn(move || run(stream, queue, WRITE_TIMEOUT, on_event))
            .map_err(|_| RelayError::Io)?;
        Ok((
            Self {
                commands,
                worker: Some(worker),
            },
            welcome,
        ))
    }

    /// Queues one JSON-RPC message. Delivery failures surface as `Closed`
    /// events, not here.
    pub fn send(&self, message: Value) -> Result<(), RelayError> {
        self.commands
            .send(Command::Send(message))
            .map_err(|_| RelayError::Closed)
    }

    /// Closes the stream and waits for the worker to end.
    pub fn close(mut self) {
        let _ = self.commands.send(Command::Close);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Close);
    }
}

fn connect_error(error: TransportError) -> RelayError {
    match error {
        TransportError::Io(
            io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused | io::ErrorKind::TimedOut,
        ) => RelayError::Unavailable,
        _ => RelayError::Io,
    }
}

/// Encoded frames the socket has not taken yet. A short write keeps its place, so the next
/// write resumes mid-frame and framing stays intact.
#[derive(Default)]
struct Outgoing {
    bytes: Vec<u8>,
    sent: usize,
}

impl Outgoing {
    fn push(&mut self, frame: Vec<u8>) {
        self.bytes.extend_from_slice(&frame);
    }

    /// Drops the sent prefix, so a backlog that never fully drains does not keep every byte ever
    /// sent. Moving the tail only once half the buffer is sent keeps the copying amortized.
    fn compact(&mut self) {
        if self.is_empty() {
            self.bytes.clear();
            self.sent = 0;
        } else if self.sent >= self.bytes.len() / 2 {
            self.bytes.drain(..self.sent);
            self.sent = 0;
        }
    }

    fn is_empty(&self) -> bool {
        self.sent == self.bytes.len()
    }

    /// Writes what the socket takes within its timeout. Returns 0 when it takes nothing.
    fn write_some(&mut self, stream: &mut Box<dyn IpcStream>) -> io::Result<usize> {
        match io::Write::write(stream, &self.bytes[self.sent..]) {
            Ok(written) => {
                self.sent += written;
                self.compact();
                Ok(written)
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::TimedOut
                        | io::ErrorKind::WouldBlock
                        | io::ErrorKind::Interrupted
                ) =>
            {
                Ok(0)
            }
            Err(error) => Err(error),
        }
    }
}

fn run(
    mut stream: Box<dyn IpcStream>,
    queue: Receiver<Command>,
    write_timeout: Duration,
    mut on_event: impl FnMut(RelayEvent),
) {
    let mut frames = Reassembler::default();
    let mut outgoing = Outgoing::default();
    // Set once and never again: on macOS setsockopt fails with EINVAL after the daemon has
    // closed the stream, and that failure would read as a local I/O error, not a remote close.
    let reason = 'serve: {
        if stream.set_timeouts(POLL_TIMEOUT).is_err() {
            break 'serve CloseReason::Io;
        }
        // Last time bytes moved in either direction while output was waiting. Output that
        // waits for `WRITE_TIMEOUT` with no movement means the daemon is wedged.
        let mut progress = Instant::now();
        let mut closing = false;
        loop {
            while !closing {
                match queue.try_recv() {
                    Ok(Command::Send(message)) => match protocol::encode_request(&message) {
                        Ok(frame) => {
                            if outgoing.is_empty() {
                                progress = Instant::now();
                            }
                            outgoing.push(frame);
                        }
                        // Nothing was written, so only this request's caller fails and the
                        // connection keeps serving every other call.
                        Err(_) => {
                            if let Some(reply) = oversized_request_reply(&message) {
                                on_event(RelayEvent::Message(reply));
                            }
                        }
                    },
                    Ok(Command::Close) | Err(TryRecvError::Disconnected) => closing = true,
                    Err(TryRecvError::Empty) => break,
                }
            }
            // A reply that is already buffered is handed over before any socket wait. A blocked
            // write would otherwise cost one poll interval per reply, and a daemon that is
            // writing while it waits on us can time out.
            match frames.take_frame() {
                Ok(Some(message)) => {
                    progress = Instant::now();
                    on_event(RelayEvent::Message(message));
                    continue;
                }
                Ok(None) => {}
                Err(reason) => break 'serve reason,
            }
            // Writing continues while the socket takes bytes, for at most one poll interval, so a
            // large request does not wait for a read poll between slices.
            let burst = Instant::now();
            while !outgoing.is_empty() {
                match outgoing.write_some(&mut stream) {
                    Ok(0) => break,
                    Ok(_) => progress = Instant::now(),
                    Err(_) => break 'serve CloseReason::Io,
                }
                if burst.elapsed() >= POLL_TIMEOUT {
                    break;
                }
            }
            // Close waits for queued output to reach the socket, so a send made before it is
            // still delivered.
            if closing && outgoing.is_empty() {
                break 'serve CloseReason::Local;
            }
            match frames.poll(&mut stream) {
                Poll::Frame(message) => {
                    progress = Instant::now();
                    on_event(RelayEvent::Message(message));
                }
                Poll::Idle { received } => {
                    if received {
                        progress = Instant::now();
                    }
                }
                Poll::Closed(reason) => break 'serve reason,
            }
            if !outgoing.is_empty() && progress.elapsed() >= write_timeout {
                break 'serve CloseReason::Io;
            }
        }
    };
    drop(stream);
    // The command queue closes before the close is announced: a `send` made in response to
    // `Closed` is refused, not queued behind a worker that has stopped reading.
    drop(queue);
    on_event(RelayEvent::Closed(reason));
}

/// The error reply for a request the relay refused to send. A notification has no id, so no
/// caller waits on it and it gets no reply.
fn oversized_request_reply(message: &Value) -> Option<Value> {
    let id = message.get("id")?;
    Some(json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": RpcError::InvalidParams.code(),
            "message": "request exceeds size limit",
        },
    }))
}

enum Poll {
    Frame(Value),
    /// No complete frame yet. `received` is true when bytes arrived before the poll timed out.
    Idle {
        received: bool,
    },
    Closed(CloseReason),
}

#[derive(Default)]
struct Reassembler {
    buffer: Vec<u8>,
}

impl Reassembler {
    fn poll(&mut self, stream: &mut Box<dyn IpcStream>) -> Poll {
        let mut received = false;
        loop {
            match self.take_frame() {
                Ok(Some(message)) => return Poll::Frame(message),
                Ok(None) => {}
                Err(reason) => return Poll::Closed(reason),
            }
            let mut chunk = [0u8; 8192];
            match io::Read::read(stream, &mut chunk) {
                Ok(0) => return Poll::Closed(CloseReason::Remote),
                Ok(read) => {
                    received = true;
                    self.buffer.extend_from_slice(&chunk[..read]);
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                    ) =>
                {
                    return Poll::Idle { received };
                }
                Err(_) => return Poll::Closed(CloseReason::Io),
            }
        }
    }

    fn take_frame(&mut self) -> Result<Option<Value>, CloseReason> {
        if self.buffer.len() < HEADER_LEN {
            return Ok(None);
        }
        let version = u16::from_be_bytes([self.buffer[0], self.buffer[1]]);
        let length = u32::from_be_bytes([
            self.buffer[2],
            self.buffer[3],
            self.buffer[4],
            self.buffer[5],
        ]) as usize;
        if version != VERSION || length > MAX_RESPONSE_BODY {
            return Err(CloseReason::Protocol);
        }
        let end = HEADER_LEN + length;
        if self.buffer.len() < end {
            return Ok(None);
        }
        let message = serde_json::from_slice(&self.buffer[HEADER_LEN..end])
            .map_err(|_| CloseReason::Protocol)?;
        self.buffer.drain(..end);
        Ok(Some(message))
    }
}

#[cfg(test)]
#[path = "relay_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "relay_stream_tests.rs"]
mod stream_tests;
