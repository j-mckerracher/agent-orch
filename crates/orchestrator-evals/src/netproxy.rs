//! CONNECT-only HTTP proxy on loopback for the live eval tier.
//!
//! The live tier routes the agent's provider traffic through this proxy, so a run reaches only hosts on an explicit
//! allowlist. The proxy accepts CONNECT and nothing else. It never needs to read the paths, headers or bodies of a
//! plain HTTP request, and refusing those keeps request contents out of the log. Every CONNECT is logged, allowed or
//! denied, as one JSON line. Tunnel bytes are never logged.

use crate::model::{Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const READ_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const POLL_INTERVAL: Duration = Duration::from_millis(10);
const MAX_HEAD_BYTES: usize = 8 * 1024;
const PUMP_BUFFER_BYTES: usize = 16 * 1024;
const ESTABLISHED: &[u8] = b"HTTP/1.1 200 Connection established\r\n\r\n";
/// Logged for requests that have no usable host or port.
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

/// One logged CONNECT, allowed or denied.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectRecord {
    pub at_unix_ms: u64,
    pub host: String,
    pub port: u16,
    pub decision: Decision,
    /// One of: "allowlisted", "not on the allowlist", "only CONNECT is proxied", "malformed request", "upstream connect failed: <error text>"
    pub reason: String,
}

/// A running proxy. Dropping it stops it.
pub struct NetProxy {
    addr: SocketAddr,
    shared: Arc<Shared>,
    accept: Option<JoinHandle<()>>,
}

impl NetProxy {
    /// Binds 127.0.0.1 on an ephemeral port, truncates `log`, and starts serving on background threads.
    pub fn start(allow: Allowlist, log: &Path) -> Result<Self> {
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(log)?;
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;
        let shared = Arc::new(Shared {
            allow,
            log: Logger {
                file: Mutex::new(file),
            },
            stop: AtomicBool::new(false),
            next_id: AtomicU64::new(0),
            tunnels: Mutex::new(HashMap::new()),
        });
        let accept_shared = Arc::clone(&shared);
        let accept =
            thread::Builder::new().spawn(move || accept_loop(&listener, &accept_shared))?;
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

    /// Stops accepting, shuts down every open tunnel, and joins the accept thread. Records already written stay in the log.
    pub fn stop(mut self) {
        self.shutdown();
    }

    /// Safe to call twice. The second call finds nothing left to stop.
    fn shutdown(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        if let Ok(mut tunnels) = self.shared.tunnels.lock() {
            for (_, pair) in tunnels.drain() {
                for socket in &pair {
                    let _ = socket.shutdown(Shutdown::Both);
                }
            }
        }
        if let Some(accept) = self.accept.take() {
            let _ = accept.join();
        }
    }
}

impl Drop for NetProxy {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Reads a proxy log: one JSON `ConnectRecord` per line, in order. A missing file is an error.
pub fn read_log(path: &Path) -> Result<Vec<ConnectRecord>> {
    let text = std::fs::read_to_string(path)?;
    text.lines()
        .enumerate()
        .map(|(index, line)| {
            serde_json::from_str(line).map_err(|error| {
                Error::parse(format!("{} line {}", path.display(), index + 1), error)
            })
        })
        .collect()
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

struct Shared {
    allow: Allowlist,
    log: Logger,
    stop: AtomicBool,
    next_id: AtomicU64,
    /// Open tunnels. `stop` shuts each pair down, and the tunnel removes its entry when it ends.
    tunnels: Mutex<HashMap<u64, [Arc<TcpStream>; 2]>>,
}

struct Logger {
    file: Mutex<File>,
}

impl Logger {
    fn record(&self, host: &str, port: u16, decision: Decision, reason: &str) {
        let record = ConnectRecord {
            at_unix_ms: now_unix_ms(),
            host: host.to_owned(),
            port,
            decision,
            reason: reason.to_owned(),
        };
        let Ok(line) = serde_json::to_string(&record) else {
            return;
        };
        if let Ok(mut file) = self.file.lock() {
            // A failed write must not stop the proxy. The tunnel still works without its log line.
            let _ = writeln!(file, "{line}");
            let _ = file.flush();
        }
    }
}

fn accept_loop(listener: &TcpListener, shared: &Arc<Shared>) {
    while !shared.stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => {
                let shared = Arc::clone(shared);
                // If the spawn fails, the closure drops the stream and the client sees a close.
                let _ = thread::Builder::new().spawn(move || handle(stream, &shared));
            }
            Err(_) => thread::sleep(POLL_INTERVAL),
        }
    }
}

fn handle(mut client: TcpStream, shared: &Shared) {
    // Accepted sockets can inherit the listener's non-blocking mode on some platforms.
    if client.set_nonblocking(false).is_err()
        || client.set_read_timeout(Some(READ_TIMEOUT)).is_err()
    {
        return;
    }
    let Some(head) = read_head(&mut client) else {
        refuse(
            &mut client,
            &shared.log,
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
                &mut client,
                &shared.log,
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
            &mut client,
            &shared.log,
            host,
            port,
            "only CONNECT is proxied",
            "405 Method Not Allowed",
        );
        return;
    }
    let Some((host, port)) = connect_target(target) else {
        refuse(
            &mut client,
            &shared.log,
            NO_TARGET.0,
            NO_TARGET.1,
            "malformed request",
            "400 Bad Request",
        );
        return;
    };
    if !shared.allow.allows(host, port) {
        refuse(
            &mut client,
            &shared.log,
            host,
            port,
            "not on the allowlist",
            "403 Forbidden",
        );
        return;
    }
    let upstream = match connect_upstream(host, port) {
        Ok(stream) => stream,
        Err(err) => {
            shared.log.record(
                host,
                port,
                Decision::Allowed,
                &format!("upstream connect failed: {err}"),
            );
            reply(&mut client, "502 Bad Gateway");
            return;
        }
    };
    tunnel(client, upstream, shared, host, port);
}

/// Reads the request head through its blank line. It reads one byte at a time, so no tunnel bytes are consumed.
fn read_head(stream: &mut TcpStream) -> Option<String> {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() >= MAX_HEAD_BYTES {
            return None;
        }
        match stream.read(&mut byte) {
            Ok(1) => head.push(byte[0]),
            Err(err) if err.kind() == ErrorKind::Interrupted => {}
            _ => return None,
        }
    }
    String::from_utf8(head).ok()
}

fn tunnel(client: TcpStream, upstream: TcpStream, shared: &Shared, host: &str, port: u16) {
    // The pumps block for as long as the tunnel lives, so the head timeout must go.
    if client.set_read_timeout(None).is_err() {
        return;
    }
    let client = Arc::new(client);
    let upstream = Arc::new(upstream);
    let id = shared.next_id.fetch_add(1, Ordering::Relaxed);
    {
        let Ok(mut tunnels) = shared.tunnels.lock() else {
            return;
        };
        // Checked under the lock. Either stop finds this tunnel, or this check sees the stop flag.
        if shared.stop.load(Ordering::SeqCst) {
            return;
        }
        tunnels.insert(id, [Arc::clone(&client), Arc::clone(&upstream)]);
    }
    shared
        .log
        .record(host, port, Decision::Allowed, "allowlisted");
    let mut writer: &TcpStream = &client;
    if writer.write_all(ESTABLISHED).is_ok() {
        let (down_from, down_to) = (Arc::clone(&upstream), Arc::clone(&client));
        if let Ok(down) = thread::Builder::new().spawn(move || pump(&down_from, &down_to)) {
            pump(&client, &upstream);
            let _ = down.join();
        }
    }
    if let Ok(mut tunnels) = shared.tunnels.lock() {
        tunnels.remove(&id);
    }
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

fn refuse(client: &mut TcpStream, log: &Logger, host: &str, port: u16, reason: &str, status: &str) {
    log.record(host, port, Decision::Denied, reason);
    reply(client, status);
}

fn reply(client: &mut TcpStream, status: &str) {
    // A client that already hung up gets no reply. The log still holds the decision.
    let _ = client.write_all(
        format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes(),
    );
}

/// The host and port of an absolute `http://` target. The path and query are never kept.
fn absolute_target(target: &str) -> (&str, u16) {
    let authority = target
        .strip_prefix("http://")
        .and_then(|rest| rest.split('/').next())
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

fn connect_target(target: &str) -> Option<(&str, u16)> {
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
    fn connect_outside_allowlist_is_denied_and_logged() {
        let dir = tempfile::tempdir().expect("tempdir");
        let log = dir.path().join("proxy.log");
        let proxy = NetProxy::start(Allowlist::parse(&[]).expect("parse"), &log).expect("start");

        let mut client = TcpStream::connect(proxy.addr()).expect("connect");
        client
            .write_all(b"CONNECT example.invalid:443 HTTP/1.1\r\nHost: example.invalid:443\r\n\r\n")
            .expect("write");
        // The proxy closes after replying, so reading to EOF returns the whole reply.
        let mut reply = Vec::new();
        client.read_to_end(&mut reply).expect("read");
        assert!(reply.starts_with(b"HTTP/1.1 403"));

        let records = read_log(&log).expect("read log");
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].decision, Decision::Denied);
        assert_eq!(records[0].reason, "not on the allowlist");
        assert_eq!(records[0].host, "example.invalid");
        assert_eq!(records[0].port, 443);
        proxy.stop();
    }
}
