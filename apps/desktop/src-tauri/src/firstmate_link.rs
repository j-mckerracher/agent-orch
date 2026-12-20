//! The `firstmate` stdio link: one adapter child process spoken to as NDJSON.
//!
//! Framing is one compact JSON object per LF-terminated line. The reader is
//! fail-closed: a line over [`MAX_LINE_BYTES`], a trailing CR, or invalid JSON
//! ends the link with [`CloseReason::Protocol`] and never emits a partial
//! message.
//!
//! Three threads, because `ChildStdin` and `ChildStdout` have no timeout API:
//! a reader owns stdout, a writer owns stdin, and a waiter owns the child,
//! reaps it, and enforces the write watchdog. Exactly one
//! [`RelayEvent::Closed`] is ever delivered, and no message after it.
//!
//! No `ApproverSecret` is accepted or handled anywhere here: the adapter is
//! never given the host's daemon secret.

// W1-02 wires this link into the bridge; until then its tests are its only caller.
#![cfg_attr(not(test), allow(dead_code))]

use crate::launch;
use orchestrator_ipc::{Capability, CloseReason, RelayEvent};
use orchestrator_private_fs::create_private_dir;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Largest accepted NDJSON line, newline excluded. Matches the daemon
/// transport's 16 MiB body cap.
pub const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;
/// How long the adapter gets to answer the handshake.
pub const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a writer may stall on a full pipe before the child is killed.
pub const DEFAULT_WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long `close()` lets the adapter exit after stdin EOF before killing it.
pub const DEFAULT_CLOSE_TIMEOUT: Duration = Duration::from_secs(2);

/// Adapter stderr, appended in the configured log directory.
pub const ADAPTER_LOG: &str = "firstmate-adapter.log";
/// The bundled adapter executable's file name (without `.exe`).
const ADAPTER_PROGRAM: &str = "firstmate-adapter";
/// Debug-only override for [`adapter_program`]; never read in release builds.
const ADAPTER_BIN_ENV: &str = "AGENT_ORCH_FIRSTMATE_ADAPTER_BIN";
/// The handshake protocol version this host speaks.
const PROTOCOL_VERSION: u64 = 1;
/// Queued outbound frames before `send` blocks.
const QUEUE_DEPTH: usize = 256;
/// How often the waiter looks at the child and the write watchdog.
const POLL: Duration = Duration::from_millis(50);
/// Extra time `close()` allows on top of `close_timeout` for reaping.
const CLOSE_SLACK: Duration = Duration::from_millis(500);

/// Finds the `firstmate` adapter executable: the bundled sidecar next to the
/// app executable. Debug builds also honor `AGENT_ORCH_FIRSTMATE_ADAPTER_BIN`;
/// release builds never run a path taken from the environment.
pub fn adapter_program() -> Option<PathBuf> {
    if cfg!(debug_assertions) {
        if let Some(path) = std::env::var_os(ADAPTER_BIN_ENV).filter(|value| !value.is_empty()) {
            return Some(PathBuf::from(path));
        }
    }
    let name = if cfg!(windows) {
        format!("{ADAPTER_PROGRAM}.exe")
    } else {
        ADAPTER_PROGRAM.to_string()
    };
    let candidate = std::env::current_exe().ok()?.parent()?.join(name);
    candidate.is_file().then_some(candidate)
}

/// What one link needs to start. Deliberately holds no `ApproverSecret`: the
/// adapter never receives the host's daemon secret.
pub struct LinkConfig {
    /// The adapter executable.
    pub program: PathBuf,
    /// Arguments passed to it.
    pub args: Vec<String>,
    /// Where adapter stderr is logged; `None` discards it.
    pub log_dir: Option<PathBuf>,
    pub handshake_timeout: Duration,
    pub write_timeout: Duration,
    pub close_timeout: Duration,
}

impl LinkConfig {
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            log_dir: None,
            handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
            write_timeout: DEFAULT_WRITE_TIMEOUT,
            close_timeout: DEFAULT_CLOSE_TIMEOUT,
        }
    }
}

/// Why a link could not open, or could not carry a message.
#[derive(Debug)]
pub enum LinkError {
    /// Spawning the adapter or using its pipes failed.
    Io(io::Error),
    /// The adapter sent a frame this side could not accept.
    Protocol(String),
    /// The adapter answered the handshake with another protocol version.
    UnsupportedVersion,
    /// The adapter refused the handshake; carries its `error` value.
    HandshakeRejected(Value),
    /// The adapter did not answer the handshake in time.
    HandshakeTimeout,
    /// The link is closed.
    Closed,
    /// A message is larger than [`MAX_LINE_BYTES`].
    TooLarge,
}

impl std::fmt::Display for LinkError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "firstmate link I/O failed: {error}"),
            Self::Protocol(why) => write!(formatter, "firstmate link protocol error: {why}"),
            Self::UnsupportedVersion => {
                formatter.write_str("the firstmate adapter speaks no common protocol version")
            }
            Self::HandshakeRejected(error) => {
                write!(formatter, "the firstmate adapter refused the handshake: {error}")
            }
            Self::HandshakeTimeout => {
                formatter.write_str("the firstmate adapter did not answer the handshake in time")
            }
            Self::Closed => formatter.write_str("the firstmate link is closed"),
            Self::TooLarge => formatter.write_str("the message is too large for the link"),
        }
    }
}

impl std::error::Error for LinkError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

/// A running stdio link to one adapter child.
pub struct FirstmateLink {
    sender: Mutex<Option<SyncSender<Vec<u8>>>>,
    kill: Sender<KillCommand>,
    close_timeout: Duration,
    done: Mutex<Option<Receiver<()>>>,
    threads: Mutex<Threads>,
    events: Arc<Events>,
}

#[derive(Default)]
struct Threads {
    reader: Option<JoinHandle<()>>,
    writer: Option<JoinHandle<()>>,
    waiter: Option<JoinHandle<()>>,
}

impl FirstmateLink {
    /// Queues one JSON-RPC message. Delivery failures surface as `Closed`
    /// events, not here.
    pub fn send(&self, message: Value) -> Result<(), LinkError> {
        let bytes = serde_json::to_vec(&message)
            .map_err(|error| LinkError::Protocol(format!("message is not JSON: {error}")))?;
        if bytes.len() > MAX_LINE_BYTES {
            return Err(LinkError::TooLarge);
        }
        // A link whose terminal close was reported takes no more messages,
        // even before `close()` shuts the queue.
        if self.events.is_closed() {
            return Err(LinkError::Closed);
        }
        // Cloned out of the lock: a send blocked on a full queue must not keep
        // `close()` from taking the sender and shutting the queue down.
        let sender = lock(&self.sender).clone();
        let Some(sender) = sender else {
            return Err(LinkError::Closed);
        };
        let mut frame = bytes;
        frame.push(b'\n');
        sender.send(frame).map_err(|_| LinkError::Closed)
    }

    /// Stops the link: queued writes drain, stdin gets EOF, and the adapter is
    /// killed if it outlives `close_timeout`. Emits `Closed(Local)` once the
    /// send queue is closed.
    pub fn close(&self) {
        let deadline = Instant::now() + self.close_timeout + CLOSE_SLACK;
        self.events.closing.store(true, Ordering::Release);
        drop(lock(&self.sender).take());
        self.events.emit(RelayEvent::Closed(CloseReason::Local));
        let _ = self
            .kill
            .send(KillCommand::GracefulClose(Instant::now() + self.close_timeout));
        if let Some(done) = lock(&self.done).take() {
            let left = deadline.saturating_duration_since(Instant::now());
            let _ = done.recv_timeout(left);
        }
        self.join_threads(deadline);
    }

    /// Kills and reaps without delivering a close event, used when `open`
    /// fails: its caller gets the error, not a link that ended.
    fn abort(&self) {
        let deadline = Instant::now() + self.close_timeout + CLOSE_SLACK;
        self.events.seal();
        drop(lock(&self.sender).take());
        let _ = self.kill.send(KillCommand::Kill);
        if let Some(done) = lock(&self.done).take() {
            let left = deadline.saturating_duration_since(Instant::now());
            let _ = done.recv_timeout(left);
        }
        self.join_threads(deadline);
    }

    /// Joins the link's threads, waiting no later than `deadline` for each.
    fn join_threads(&self, deadline: Instant) {
        let mut threads = lock(&self.threads);
        for handle in [
            threads.reader.take(),
            threads.writer.take(),
            threads.waiter.take(),
        ]
        .into_iter()
        .flatten()
        {
            while !handle.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(2));
            }
            if handle.is_finished() {
                let _ = handle.join();
            }
        }
    }
}

impl Drop for FirstmateLink {
    fn drop(&mut self) {
        drop(
            self.sender
                .get_mut()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take(),
        );
        // The waiter kills and reaps a child nobody is going to close cleanly.
        let _ = self.kill.send(KillCommand::Kill);
    }
}

/// Starts the adapter and completes the version-1 capability handshake,
/// returning the link and the adapter's `result` welcome.
///
/// `on_event` runs on the link's threads and must not block for long or call
/// back into the link.
pub fn open(
    config: LinkConfig,
    requested: &[Capability],
    on_event: impl Fn(RelayEvent) + Send + Sync + 'static,
) -> Result<(FirstmateLink, Value), LinkError> {
    let events = Arc::new(Events {
        sink: Box::new(on_event),
        closed: AtomicBool::new(false),
        closing: AtomicBool::new(false),
        gate: Mutex::new(()),
    });

    let mut command = Command::new(&config.program);
    command
        .args(&config.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(stderr_target(config.log_dir.as_deref()));
    let mut child = command.spawn().map_err(LinkError::Io)?;
    let (stdin, stdout) = match (child.stdin.take(), child.stdout.take()) {
        (Some(stdin), Some(stdout)) => (stdin, stdout),
        _ => {
            kill_child(&mut child);
            return Err(LinkError::Io(io::Error::other(
                "the adapter child has no stdin/stdout pipe",
            )));
        }
    };

    let (queue_tx, queue_rx) = mpsc::sync_channel::<Vec<u8>>(QUEUE_DEPTH);
    let (kill_tx, kill_rx) = mpsc::channel::<KillCommand>();
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let (handshake_tx, handshake_rx) = mpsc::channel::<HandshakeReply>();
    let write_started = Arc::new(Mutex::new(None::<Instant>));
    let handshake = Arc::new(Mutex::new(Some(handshake_tx)));

    let reader = {
        let events = Arc::clone(&events);
        let kill = kill_tx.clone();
        let handshake = Arc::clone(&handshake);
        spawn("firstmate-link-reader", move || {
            read_loop(stdout, events, kill, handshake)
        })
    };
    let reader = match reader {
        Ok(handle) => handle,
        Err(error) => {
            kill_child(&mut child);
            return Err(LinkError::Io(error));
        }
    };
    let writer = {
        let events = Arc::clone(&events);
        let kill = kill_tx.clone();
        let write_started = Arc::clone(&write_started);
        spawn("firstmate-link-writer", move || {
            write_loop(stdin, queue_rx, write_started, events, kill)
        })
    };
    let writer = match writer {
        Ok(handle) => handle,
        Err(error) => {
            kill_child(&mut child);
            let _ = reader.join();
            return Err(LinkError::Io(error));
        }
    };
    let waiter = {
        let events = Arc::clone(&events);
        let write_started = Arc::clone(&write_started);
        let write_timeout = config.write_timeout;
        spawn("firstmate-link-waiter", move || {
            wait_loop(child, kill_rx, write_started, write_timeout, events, done_tx)
        })
    };
    let waiter = match waiter {
        Ok(handle) => handle,
        Err(error) => {
            drop(queue_tx);
            let _ = kill_tx.send(KillCommand::Kill);
            let _ = reader.join();
            let _ = writer.join();
            return Err(LinkError::Io(error));
        }
    };

    let link = FirstmateLink {
        sender: Mutex::new(Some(queue_tx)),
        kill: kill_tx,
        close_timeout: config.close_timeout,
        done: Mutex::new(Some(done_rx)),
        threads: Mutex::new(Threads {
            reader: Some(reader),
            writer: Some(writer),
            waiter: Some(waiter),
        }),
        events,
    };

    let capabilities: Vec<&str> = requested.iter().map(|capability| capability.as_str()).collect();
    let request = json!({
        "jsonrpc": "2.0",
        "id": 0,
        "method": "handshake",
        "params": { "versions": [PROTOCOL_VERSION], "capabilities": capabilities },
    });
    if let Err(error) = link.send(request) {
        link.abort();
        return Err(error);
    }
    let response = match handshake_rx.recv_timeout(config.handshake_timeout) {
        Ok(HandshakeReply::Answer(response)) => response,
        Ok(HandshakeReply::Ended(reason)) => {
            link.abort();
            return Err(link_error_for(reason));
        }
        Err(RecvTimeoutError::Timeout) => {
            link.abort();
            return Err(LinkError::HandshakeTimeout);
        }
        Err(RecvTimeoutError::Disconnected) => {
            link.abort();
            return Err(LinkError::Protocol(
                "the adapter closed before answering the handshake".into(),
            ));
        }
    };
    let welcome = match validate_welcome(&response, requested) {
        Ok(welcome) => welcome,
        Err(error) => {
            link.abort();
            return Err(error);
        }
    };
    // From here the reader's messages go to the caller. Frames already queued
    // behind the handshake answer are delivered under the same lock, so they
    // keep their order before anything the reader routes next; an end queued
    // behind it is reported rather than lost.
    let mut ended = None;
    {
        let mut route = lock(&handshake);
        *route = None;
        while let Ok(reply) = handshake_rx.try_recv() {
            match reply {
                HandshakeReply::Answer(value) => link.events.emit(RelayEvent::Message(value)),
                HandshakeReply::Ended(reason) => ended = Some(reason),
            }
        }
    }
    if let Some(reason) = ended {
        link.events.emit(RelayEvent::Closed(reason));
    }
    Ok((link, welcome))
}

/// One line of the reader's answer to `open`: the handshake reply, or why the
/// adapter's stream ended first.
enum HandshakeReply {
    Answer(Value),
    Ended(CloseReason),
}

/// The error `open` returns when the adapter ends before answering.
fn link_error_for(reason: CloseReason) -> LinkError {
    match reason {
        CloseReason::Io => LinkError::Io(io::Error::other(
            "the adapter's stdout failed before the handshake answer",
        )),
        CloseReason::Protocol => LinkError::Protocol(
            "the adapter sent an unreadable line before the handshake answer".into(),
        ),
        CloseReason::Remote | CloseReason::Local => LinkError::Protocol(
            "the adapter closed before answering the handshake".into(),
        ),
    }
}

/// The adapter's stderr: a private log file when a log directory is set, or
/// null. Never a pipe nobody drains, which would block the adapter.
fn stderr_target(log_dir: Option<&Path>) -> Stdio {
    let Some(dir) = log_dir else {
        return Stdio::null();
    };
    if create_private_dir(dir).is_err() {
        return Stdio::null();
    }
    match launch::open_private_log(&dir.join(ADAPTER_LOG)) {
        Ok(log) => Stdio::from(log),
        Err(_) => Stdio::null(),
    }
}

/// Checks the handshake answer: id 0, no error, version 1, and only
/// capabilities that were requested.
fn validate_welcome(message: &Value, requested: &[Capability]) -> Result<Value, LinkError> {
    if message.get("id") != Some(&json!(0)) {
        return Err(LinkError::Protocol(
            "the handshake answer carries an unexpected id".into(),
        ));
    }
    if let Some(error) = message.get("error") {
        return Err(LinkError::HandshakeRejected(error.clone()));
    }
    let welcome = message
        .get("result")
        .ok_or_else(|| LinkError::Protocol("the handshake answer has no result".into()))?;
    if welcome.get("version").and_then(Value::as_u64) != Some(PROTOCOL_VERSION) {
        return Err(LinkError::UnsupportedVersion);
    }
    let granted = welcome
        .get("capabilities")
        .and_then(Value::as_array)
        .ok_or_else(|| LinkError::Protocol("the welcome has no capabilities array".into()))?;
    let requested_names: HashSet<&str> = requested
        .iter()
        .map(|capability| capability.as_str())
        .collect();
    for capability in granted {
        let name = capability
            .as_str()
            .ok_or_else(|| LinkError::Protocol("a granted capability is not a string".into()))?;
        if !requested_names.contains(name) {
            return Err(LinkError::Protocol(format!(
                "the adapter granted an unrequested capability: {name}"
            )));
        }
    }
    Ok(welcome.clone())
}

/// The single terminal-event gate: exactly one `Closed`, and no `Message`
/// after it, however many threads race to report.
struct Events {
    sink: Box<dyn Fn(RelayEvent) + Send + Sync>,
    closed: AtomicBool,
    /// An explicit `close()` is under way, so an EOF that races it is local.
    closing: AtomicBool,
    gate: Mutex<()>,
}

impl Events {
    fn emit(&self, event: RelayEvent) {
        let _guard = lock(&self.gate);
        match event {
            RelayEvent::Closed(reason) => {
                if !self.closed.swap(true, Ordering::AcqRel) {
                    (self.sink)(RelayEvent::Closed(reason));
                }
            }
            RelayEvent::Message(message) => {
                if !self.closed.load(Ordering::Acquire) {
                    (self.sink)(RelayEvent::Message(message));
                }
            }
        }
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Marks the link closed without delivering an event: a failed `open` has
    /// already told its caller.
    fn seal(&self) {
        let _guard = lock(&self.gate);
        self.closed.store(true, Ordering::Release);
    }

    /// Why the reader's EOF ends the link: local when `close()` is the cause.
    fn eof_reason(&self) -> CloseReason {
        if self.closing.load(Ordering::Acquire) {
            CloseReason::Local
        } else {
            CloseReason::Remote
        }
    }
}

enum KillCommand {
    /// Kill and reap now.
    Kill,
    /// Let the child exit on its own until the deadline, then kill and reap.
    GracefulClose(Instant),
}

#[derive(Debug)]
enum ReadLineError {
    Oversize,
    InvalidJson,
    Io,
}

/// Reads one LF-terminated JSON line, failing closed instead of truncating.
fn read_bounded_ndjson_line<R: BufRead>(
    reader: &mut R,
    limit: usize,
) -> Result<Option<Value>, ReadLineError> {
    let mut line = Vec::new();
    loop {
        let available = match reader.fill_buf() {
            Ok(available) => available,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(ReadLineError::Io),
        };
        if available.is_empty() {
            if line.is_empty() {
                return Ok(None);
            }
            // Bytes without their newline are not a message.
            return Err(ReadLineError::InvalidJson);
        }
        if let Some(position) = available.iter().position(|&byte| byte == b'\n') {
            if line.len() + position > limit {
                return Err(ReadLineError::Oversize);
            }
            line.extend_from_slice(&available[..position]);
            reader.consume(position + 1);
            // Strict LF: a CR before the LF is another protocol, not whitespace.
            if line.last() == Some(&b'\r') {
                return Err(ReadLineError::InvalidJson);
            }
            return serde_json::from_slice(&line)
                .map(Some)
                .map_err(|_| ReadLineError::InvalidJson);
        }
        let length = available.len();
        if line.len() + length > limit {
            return Err(ReadLineError::Oversize);
        }
        line.extend_from_slice(available);
        reader.consume(length);
    }
}

fn read_loop(
    stdout: ChildStdout,
    events: Arc<Events>,
    kill: Sender<KillCommand>,
    handshake: Arc<Mutex<Option<Sender<HandshakeReply>>>>,
) {
    let mut reader = BufReader::new(stdout);
    loop {
        match read_bounded_ndjson_line(&mut reader, MAX_LINE_BYTES) {
            Ok(Some(value)) => {
                let unsent = {
                    let route = lock(&handshake);
                    match route.as_ref() {
                        // During the handshake every line goes to its waiter;
                        // once it is gone they are messages.
                        Some(sender) => match sender.send(HandshakeReply::Answer(value)) {
                            Ok(()) => None,
                            Err(error) => match error.0 {
                                HandshakeReply::Answer(value) => Some(value),
                                HandshakeReply::Ended(_) => unreachable!(),
                            },
                        },
                        None => Some(value),
                    }
                };
                if let Some(value) = unsent {
                    events.emit(RelayEvent::Message(value));
                }
            }
            Ok(None) => {
                ended(&events, &handshake, events.eof_reason());
                return;
            }
            Err(ReadLineError::Oversize) | Err(ReadLineError::InvalidJson) => {
                ended(&events, &handshake, CloseReason::Protocol);
                let _ = kill.send(KillCommand::Kill);
                return;
            }
            Err(ReadLineError::Io) => {
                ended(&events, &handshake, CloseReason::Io);
                let _ = kill.send(KillCommand::Kill);
                return;
            }
        }
    }
}

/// Reports the reader's end. While a handshake is pending, `open` owns the
/// outcome: it gets the reason (or reports it once the link exists), and the
/// caller's callback sees no close for a link it never received. Sent under
/// the same lock `open` drains under, so no end is ever lost.
fn ended(events: &Events, handshake: &Mutex<Option<Sender<HandshakeReply>>>, reason: CloseReason) {
    match lock(handshake).take() {
        Some(sender) => {
            let _ = sender.send(HandshakeReply::Ended(reason));
        }
        None => events.emit(RelayEvent::Closed(reason)),
    }
}

fn write_loop(
    mut stdin: ChildStdin,
    queue: Receiver<Vec<u8>>,
    write_started: Arc<Mutex<Option<Instant>>>,
    events: Arc<Events>,
    kill: Sender<KillCommand>,
) {
    while let Ok(frame) = queue.recv() {
        *lock(&write_started) = Some(Instant::now());
        let written = stdin.write_all(&frame).and_then(|()| stdin.flush());
        *lock(&write_started) = None;
        if written.is_err() {
            // Report before killing: the reader's EOF must not win the race
            // and report the close as remote.
            events.emit(RelayEvent::Closed(CloseReason::Io));
            let _ = kill.send(KillCommand::Kill);
            return;
        }
    }
    // The send queue was closed: EOF to the adapter, which should exit.
    drop(stdin);
}

fn wait_loop(
    mut child: Child,
    kill: Receiver<KillCommand>,
    write_started: Arc<Mutex<Option<Instant>>>,
    write_timeout: Duration,
    events: Arc<Events>,
    done: Sender<()>,
) {
    loop {
        match kill.recv_timeout(POLL) {
            Ok(KillCommand::Kill) => {
                kill_child(&mut child);
                break;
            }
            Ok(KillCommand::GracefulClose(deadline)) => {
                loop {
                    match child.try_wait() {
                        Ok(Some(_)) => break,
                        Ok(None) if Instant::now() < deadline => {
                            thread::sleep(Duration::from_millis(10));
                        }
                        _ => {
                            kill_child(&mut child);
                            break;
                        }
                    }
                }
                break;
            }
            Err(RecvTimeoutError::Timeout) => {
                let stalled = lock(&write_started)
                    .as_ref()
                    .is_some_and(|started| started.elapsed() >= write_timeout);
                if stalled {
                    // Report the close before killing: the reader's EOF must
                    // not win the race and report it as remote.
                    events.emit(RelayEvent::Closed(CloseReason::Io));
                    kill_child(&mut child);
                    break;
                }
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) => {}
                    Err(_) => break,
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                // Nobody can manage this child any more.
                kill_child(&mut child);
                break;
            }
        }
    }
    let _ = done.send(());
}

fn kill_child(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn spawn(name: &str, body: impl FnOnce() + Send + 'static) -> io::Result<JoinHandle<()>> {
    thread::Builder::new().name(name.to_string()).spawn(body)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
#[path = "firstmate_link_tests.rs"]
mod tests;
