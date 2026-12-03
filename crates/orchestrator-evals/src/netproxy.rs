//! CONNECT-only HTTP proxy on loopback for the live eval tier.
//!
//! The live tier routes the agent's provider traffic through this proxy, so a run reaches only hosts on an explicit
//! allowlist. The proxy accepts CONNECT and nothing else. It never needs to read the paths, headers or bodies of a
//! plain HTTP request, and refusing those keeps request contents out of the journal. Every CONNECT is recorded, allowed
//! or denied. The journal lives in controller memory, because the agent can write the trial root. Tunnel bytes are never
//! recorded.

use crate::model::{Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io::{self, ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const READ_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const POLL_INTERVAL: Duration = Duration::from_millis(10);
const MAX_HEAD_BYTES: usize = 8 * 1024;
const PUMP_BUFFER_BYTES: usize = 16 * 1024;
const ESTABLISHED: &[u8] = b"HTTP/1.1 200 Connection established\r\n\r\n";
/// Recorded for requests that have no usable host or port.
const NO_TARGET: (&str, u16) = ("-", 0);

/// The `host:port` pairs a tunnel may reach. An empty allowlist denies every CONNECT.
#[derive(Debug, Clone)]
pub struct Allowlist {
    entries: Vec<(String, u16)>,
}

impl Allowlist {
    /// Parses `host:port` entries. Host is lowercased. Port must be 1..=65535. Wildcards, empty hosts and missing ports are errors.
    pub fn parse(entries: &[String]) -> Result<Self> {
        let mut parsed = Vec::with_capacity(entries.len());
        for entry in entries {
            let invalid = |why: &str| Error::Message(format!("allowlist entry {entry:?}: {why}"));
            let (host, port) =
                split_host_port(entry).ok_or_else(|| invalid("expected host:port"))?;
            let port = parse_port(port).ok_or_else(|| invalid("port must be 1..=65535"))?;
            let lower = host.to_ascii_lowercase();
            // A trailing dot names the same host, so the entry is stored without it.
            let host = lower.strip_suffix('.').unwrap_or(lower.as_str()).to_owned();
            if host.is_empty() {
                return Err(invalid("host is empty"));
            }
            if host.contains('*') {
                return Err(invalid("wildcards are not allowed"));
            }
            parsed.push((host, port));
        }
        Ok(Self { entries: parsed })
    }

    /// Case-insensitive host match, ignoring one trailing dot, plus exact port match.
    pub fn allows(&self, host: &str, port: u16) -> bool {
        let host = host.strip_suffix('.').unwrap_or(host);
        self.entries.iter().any(|(allowed, allowed_port)| {
            *allowed_port == port && allowed.eq_ignore_ascii_case(host)
        })
    }

    /// The entries as `host:port` strings, in the order given.
    pub fn entries(&self) -> Vec<String> {
        self.entries
            .iter()
            .map(|(host, port)| host_port(host, *port))
            .collect()
    }
}

/// The outcome of one CONNECT.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Allowed,
    Denied,
}

/// One recorded CONNECT, allowed or denied.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectRecord {
    pub at_unix_ms: u64,
    pub host: String,
    pub port: u16,
    pub decision: Decision,
    /// One of: "allowlisted", "not on the allowlist", "only CONNECT is proxied", "malformed request", "upstream connect failed: <error text>"
    pub reason: String,
}

/// A running proxy. Dropping it stops it. `stop` also returns the journal.
pub struct NetProxy {
    addr: SocketAddr,
    shared: Arc<Shared>,
    /// The accept thread returns the handler threads it spawned, so `shutdown` can join them.
    accept: Option<JoinHandle<Vec<JoinHandle<()>>>>,
}

impl NetProxy {
    /// Binds 127.0.0.1 on an ephemeral port and starts serving on background threads.
    pub fn start(allow: Allowlist) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;
        let shared = Arc::new(Shared::new(allow));
        let accept_shared = Arc::clone(&shared);
        let accept = thread::Builder::new().spawn(move || accept_loop(listener, &accept_shared))?;
        Ok(Self {
            addr,
            shared,
            accept: Some(accept),
        })
    }

    /// `http://127.0.0.1:<port>`, used for HTTP_PROXY, HTTPS_PROXY and ALL_PROXY.
    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// The bound address.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Every CONNECT recorded so far, in the order the handlers logged them. Errors when the journal may be incomplete.
    pub fn records(&self) -> Result<Vec<ConnectRecord>> {
        self.shared.journal()
    }

    /// Stops accepting, closes every open socket and joins every handler. Returns the complete journal: no record lands
    /// after this returns. Errors when a handler panicked or a lock failed, because the journal may then be missing records.
    pub fn stop(mut self) -> Result<Vec<ConnectRecord>> {
        self.shutdown()
    }

    /// Safe to call twice. The second call finds nothing left to join.
    fn shutdown(&mut self) -> Result<Vec<ConnectRecord>> {
        self.shared.close();
        if let Some(accept) = self.accept.take() {
            match accept.join() {
                Ok(handlers) => {
                    for handler in handlers {
                        if handler.join().is_err() {
                            self.shared.fail();
                        }
                    }
                }
                Err(_) => self.shared.fail(),
            }
        }
        self.shared.journal()
    }
}

impl Drop for NetProxy {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

/// The distinct denied `host:port` strings, in first-seen order.
pub fn denied_hosts(records: &[ConnectRecord]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for record in records
        .iter()
        .filter(|record| record.decision == Decision::Denied)
    {
        let entry = host_port(&record.host, record.port);
        if seen.insert(entry.clone()) {
            out.push(entry);
        }
    }
    out
}

/// What the handlers share. The state holds the journal and every socket that a handler still uses.
struct Shared {
    allow: Allowlist,
    next_key: AtomicU64,
    /// Set when a lock was poisoned, a handler panicked, or a thread could not start. The journal may then be incomplete.
    failed: AtomicBool,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// Set by `close`. A socket tracked after it is refused.
    closed: bool,
    /// Keyed so `untrack` can remove a socket when its handler ends. `close` shuts each one down.
    sockets: HashMap<u64, Arc<TcpStream>>,
    journal: Vec<ConnectRecord>,
}

impl Shared {
    fn new(allow: Allowlist) -> Self {
        Self {
            allow,
            next_key: AtomicU64::new(0),
            failed: AtomicBool::new(false),
            state: Mutex::new(State::default()),
        }
    }

    /// The state, even when a panicking holder poisoned the lock. The poisoning is recorded, so the journal reads as an error.
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| {
            self.fail();
            poisoned.into_inner()
        })
    }

    fn fail(&self) {
        self.failed.store(true, Ordering::SeqCst);
    }

    fn next_key(&self) -> u64 {
        self.next_key.fetch_add(1, Ordering::Relaxed)
    }

    /// Tracks a socket so `close` can end it. False once closing has begun, and the caller drops the socket.
    fn track(&self, key: u64, socket: &Arc<TcpStream>) -> bool {
        let mut state = self.state();
        if state.closed {
            return false;
        }
        state.sockets.insert(key, Arc::clone(socket));
        true
    }

    fn untrack(&self, key: u64) {
        self.state().sockets.remove(&key);
    }

    fn is_closed(&self) -> bool {
        self.state().closed
    }

    /// Refuses new sockets and shuts down the tracked ones, so every blocking read and write returns.
    fn close(&self) {
        let mut state = self.state();
        state.closed = true;
        for socket in state.sockets.values() {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }

    fn record(&self, host: &str, port: u16, decision: Decision, reason: &str) {
        let record = ConnectRecord {
            at_unix_ms: now_unix_ms(),
            host: host.to_owned(),
            port,
            decision,
            reason: reason.to_owned(),
        };
        self.state().journal.push(record);
    }

    fn journal(&self) -> Result<Vec<ConnectRecord>> {
        let journal = self.state().journal.clone();
        if self.failed.load(Ordering::SeqCst) {
            return Err(Error::Message(
                "the proxy journal is incomplete: a handler, lock or thread failed".into(),
            ));
        }
        Ok(journal)
    }
}

/// Accepts until the proxy closes. Each connection gets a handler thread. The handlers are returned, so `shutdown` joins them
/// after the listener is gone, and no handler starts after that join.
fn accept_loop(listener: TcpListener, shared: &Arc<Shared>) -> Vec<JoinHandle<()>> {
    let mut handlers: Vec<JoinHandle<()>> = Vec::new();
    while !shared.is_closed() {
        match listener.accept() {
            Ok((stream, _)) => {
                handlers.retain(|handler| !handler.is_finished());
                let handler_shared = Arc::clone(shared);
                let key = shared.next_key();
                match thread::Builder::new().spawn(move || handle(stream, key, &handler_shared)) {
                    Ok(handler) => handlers.push(handler),
                    // The closure dropped the stream, so the client sees a close, and this CONNECT has no record.
                    Err(_) => shared.fail(),
                }
            }
            Err(_) => thread::sleep(POLL_INTERVAL),
        }
    }
    handlers
}

/// Serves one connection. Its client socket is tracked for its whole life, so `close` can end any blocking read or write.
fn handle(client: TcpStream, key: u64, shared: &Shared) {
    // Accepted sockets can inherit the listener's non-blocking mode on some platforms.
    if client.set_nonblocking(false).is_err()
        || client.set_read_timeout(Some(READ_TIMEOUT)).is_err()
    {
        shared.fail();
        return;
    }
    let client = Arc::new(client);
    if !shared.track(key, &client) {
        return;
    }
    serve(&client, shared);
    shared.untrack(key);
}

fn serve(client: &Arc<TcpStream>, shared: &Shared) {
    let Some(head) = read_head(client) else {
        refuse(
            client,
            shared,
            NO_TARGET.0,
            NO_TARGET.1,
            "malformed request",
            "400 Bad Request",
        );
        return;
    };
    let mut parts = head.lines().next().unwrap_or("").split_whitespace();
    let (method, target) = match (parts.next(), parts.next(), parts.next()) {
        (Some(method), Some(target), Some(_)) => (method, target),
        _ => {
            refuse(
                client,
                shared,
                NO_TARGET.0,
                NO_TARGET.1,
                "malformed request",
                "400 Bad Request",
            );
            return;
        }
    };
    if method != "CONNECT" {
        let (host, port) = absolute_target(target);
        refuse(
            client,
            shared,
            host,
            port,
            "only CONNECT is proxied",
            "405 Method Not Allowed",
        );
        return;
    }
    let Some((host, port)) = connect_target(target) else {
        refuse(
            client,
            shared,
            NO_TARGET.0,
            NO_TARGET.1,
            "malformed request",
            "400 Bad Request",
        );
        return;
    };
    if !shared.allow.allows(host, port) {
        refuse(
            client,
            shared,
            host,
            port,
            "not on the allowlist",
            "403 Forbidden",
        );
        return;
    }
    let upstream = match connect_upstream(host, port) {
        Ok(stream) => Arc::new(stream),
        Err(err) => {
            shared.record(
                host,
                port,
                Decision::Allowed,
                &format!("upstream connect failed: {err}"),
            );
            reply(client, "502 Bad Gateway");
            return;
        }
    };
    let key = shared.next_key();
    if !shared.track(key, &upstream) {
        return;
    }
    tunnel(client, &upstream, shared, host, port);
    shared.untrack(key);
}

/// Reads the request head through its blank line. It reads one byte at a time, so no tunnel bytes are consumed.
fn read_head(stream: &TcpStream) -> Option<String> {
    let mut reader = stream;
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() >= MAX_HEAD_BYTES {
            return None;
        }
        match reader.read(&mut byte) {
            Ok(1) => head.push(byte[0]),
            Err(err) if err.kind() == ErrorKind::Interrupted => {}
            _ => return None,
        }
    }
    String::from_utf8(head).ok()
}

/// Copies bytes both ways until either side closes. The allow record is written before the client hears the tunnel is up.
fn tunnel(
    client: &Arc<TcpStream>,
    upstream: &Arc<TcpStream>,
    shared: &Shared,
    host: &str,
    port: u16,
) {
    // The pumps block for as long as the tunnel lives, so the head timeout must go.
    if client.set_read_timeout(None).is_err() {
        shared.fail();
        return;
    }
    shared.record(host, port, Decision::Allowed, "allowlisted");
    let mut writer: &TcpStream = client;
    if writer.write_all(ESTABLISHED).is_err() {
        return;
    }
    let (down_from, down_to) = (Arc::clone(upstream), Arc::clone(client));
    let Ok(down) = thread::Builder::new().spawn(move || pump(&down_from, &down_to)) else {
        shared.fail();
        return;
    };
    pump(client, upstream);
    let _ = down.join();
}

/// Copies bytes from `from` to `to` until EOF or error.
fn pump(mut from: &TcpStream, mut to: &TcpStream) {
    let mut buf = [0u8; PUMP_BUFFER_BYTES];
    loop {
        match from.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if to.write_all(&buf[..n]).is_err() {
                    break;
                }
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    // Half-close so the peer sees EOF. The other direction keeps running.
    let _ = to.shutdown(Shutdown::Write);
}

// shortcut: the name lookup has no timeout, so stop waits as long as a slow resolver does, upgrade to a timed lookup if stop stalls.
fn connect_upstream(host: &str, port: u16) -> io::Result<TcpStream> {
    let mut last = io::Error::new(ErrorKind::AddrNotAvailable, "no addresses resolved");
    for addr in (host, port).to_socket_addrs()? {
        match TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) {
            Ok(stream) => return Ok(stream),
            Err(err) => last = err,
        }
    }
    Err(last)
}

fn refuse(client: &TcpStream, shared: &Shared, host: &str, port: u16, reason: &str, status: &str) {
    shared.record(host, port, Decision::Denied, reason);
    reply(client, status);
}

fn reply(client: &TcpStream, status: &str) {
    // A client that already hung up gets no reply. The journal still holds the decision.
    let mut writer = client;
    let _ = writer.write_all(
        format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes(),
    );
}

/// The host and port of an absolute `http://` target. The authority ends at the first `/`, `?` or `#`, so no path, query or
/// fragment reaches the journal.
fn absolute_target(target: &str) -> (&str, u16) {
    let authority = target
        .strip_prefix("http://")
        .and_then(|rest| rest.split(['/', '?', '#']).next())
        .unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return NO_TARGET;
    }
    match split_host_port(authority) {
        Some((host, port)) => match parse_port(port) {
            Some(port) if !host.is_empty() => (host, port),
            _ => NO_TARGET,
        },
        None => {
            let host = authority.trim_start_matches('[').trim_end_matches(']');
            if host.is_empty() {
                NO_TARGET
            } else {
                (host, 80)
            }
        }
    }
}

/// The host and port of a CONNECT target, which is `host:port` and nothing more. A target with a path, query, fragment or
/// userinfo is malformed.
fn connect_target(target: &str) -> Option<(&str, u16)> {
    if target.contains(['/', '?', '#', '@']) {
        return None;
    }
    let (host, port) = split_host_port(target)?;
    let port = parse_port(port)?;
    (!host.is_empty()).then_some((host, port))
}

/// Splits `host:port` or `[v6]:port`. The brackets are stripped from the host.
fn split_host_port(target: &str) -> Option<(&str, &str)> {
    if let Some(rest) = target.strip_prefix('[') {
        let (host, after) = rest.split_once(']')?;
        return Some((host, after.strip_prefix(':')?));
    }
    target.rsplit_once(':')
}

fn parse_port(text: &str) -> Option<u16> {
    text.parse::<u16>().ok().filter(|port| *port != 0)
}

fn host_port(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_rejects_wildcards_empty_hosts_and_missing_ports() {
        assert!(Allowlist::parse(&["*:443".to_owned()]).is_err());
        assert!(Allowlist::parse(&["*.example.com:443".to_owned()]).is_err());
        assert!(Allowlist::parse(&[":443".to_owned()]).is_err());
        assert!(Allowlist::parse(&["example.com".to_owned()]).is_err());
    }

    #[test]
    fn allows_ignores_host_case_and_one_trailing_dot() {
        let allow = Allowlist::parse(&["Example.COM:443".to_owned()]).expect("parse");
        assert!(allow.allows("example.com", 443));
        assert!(allow.allows("EXAMPLE.com.", 443));
        assert!(!allow.allows("example.com", 80));
        assert!(!allow.allows("example.com..", 443));
    }

    #[test]
    fn an_http_target_is_recorded_by_host_and_port_only() {
        assert_eq!(
            absolute_target("http://example.com?token=secret"),
            ("example.com", 80)
        );
        assert_eq!(
            absolute_target("http://example.com#token"),
            ("example.com", 80)
        );
        assert_eq!(
            absolute_target("http://example.com:8080/a?token=secret"),
            ("example.com", 8080)
        );
        assert_eq!(connect_target("example.com?token=secret:443"), None);
    }

    #[test]
    fn a_query_only_http_target_is_recorded_without_its_query() {
        let proxy = NetProxy::start(Allowlist::parse(&[]).expect("parse")).expect("start");
        let mut client = TcpStream::connect(proxy.addr()).expect("connect");
        client
            .write_all(b"GET http://example.com?token=secret HTTP/1.1\r\nHost: example.com\r\n\r\n")
            .expect("write");
        // The proxy closes after replying, so reading to EOF returns the whole reply.
        let mut reply = Vec::new();
        client.read_to_end(&mut reply).expect("read");
        assert!(reply.starts_with(b"HTTP/1.1 405"));

        let records = proxy.stop().expect("stop");
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].host, "example.com");
        assert_eq!(records[0].port, 80);
        assert_eq!(records[0].reason, "only CONNECT is proxied");
    }

    #[test]
    fn connect_outside_allowlist_is_denied_and_recorded() {
        let proxy = NetProxy::start(Allowlist::parse(&[]).expect("parse")).expect("start");

        let mut client = TcpStream::connect(proxy.addr()).expect("connect");
        client
            .write_all(b"CONNECT example.invalid:443 HTTP/1.1\r\nHost: example.invalid:443\r\n\r\n")
            .expect("write");
        // The proxy closes after replying, so reading to EOF returns the whole reply.
        let mut reply = Vec::new();
        client.read_to_end(&mut reply).expect("read");
        assert!(reply.starts_with(b"HTTP/1.1 403"));

        let records = proxy.stop().expect("stop");
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].decision, Decision::Denied);
        assert_eq!(records[0].reason, "not on the allowlist");
        assert_eq!(records[0].host, "example.invalid");
        assert_eq!(records[0].port, 443);
    }
}
