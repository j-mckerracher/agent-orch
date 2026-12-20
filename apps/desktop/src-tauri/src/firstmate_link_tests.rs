//! Behaviour tests for the firstmate stdio link against a fake adapter.
//!
//! The fake is a small standalone Rust program compiled with `rustc` at test
//! time (as `crates/orchestrator-agents/tests/codex_adapter.rs` does), not a
//! re-exec of this test binary: libtest writes its own preamble to stdout
//! before any test body runs, so a re-executed test binary cannot speak clean
//! NDJSON as an adapter. No `sh` script is involved, so the tests run
//! identically on macOS, Linux and Windows.
//!
//! Covered: sequential round-trips, the 16 MiB fail-closed line bound, a
//! single EOF close, clean `close()`, the write watchdog, stderr redirection,
//! and handshake rejection.

use super::*;
use std::fs;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;
use tempfile::TempDir;

/// Bound on one awaited frame. Generous for a loaded CI host; a frame that
/// never comes still fails.
const WAIT: Duration = Duration::from_secs(30);

const FAKE_SRC: &str = r#"
use std::io::{BufRead, BufReader, Write};
use std::time::Duration;

fn welcome() -> String {
    // The handshake answer echoes the requested capabilities, minus any
    // listed in FM_DROP_CAPS.
    let drop: Vec<String> = std::env::var("FM_DROP_CAPS")
        .map(|value| value.split(',').map(str::to_string).collect())
        .unwrap_or_default();
    let mut granted = Vec::new();
    if let Some(line) = std::io::stdin().lock().lines().next().and_then(Result::ok) {
        if let Some(start) = line.find("\"capabilities\":[") {
            let rest = &line[start + "\"capabilities\":[".len()..];
            if let Some(end) = rest.find(']') {
                for cap in rest[..end].split(',') {
                    let name = cap.trim().trim_matches('"');
                    if !name.is_empty() && !drop.iter().any(|d| d == name) {
                        granted.push(format!("\"{name}\""));
                    }
                }
            }
        }
    }
    let version = std::env::var("FM_VERSION").unwrap_or_else(|_| "1".into());
    let mut caps = granted.join(",");
    if std::env::var("FM_EXTRA_CAP").is_ok() {
        caps.push_str(",\"unrequested_capability\"");
    }
    format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":0,\"result\":{{\"version\":{version},\"capabilities\":[{caps}]}}}}\n"
    )
}

fn main() {
    let mode = std::env::args().nth(1).unwrap_or_default();
    let out = std::io::stdout();
    let mut out = out.lock();
    match mode.as_str() {
        "echo" => {
            out.write_all(welcome().as_bytes()).unwrap();
            out.flush().unwrap();
            for line in BufReader::new(std::io::stdin().lock()).lines() {
                let Ok(line) = line else { break };
                writeln!(out, "{line}").unwrap();
                out.flush().unwrap();
            }
        }
        "stall-after-first" => {
            out.write_all(welcome().as_bytes()).unwrap();
            out.flush().unwrap();
            if let Some(Ok(line)) = std::io::stdin().lock().lines().next() {
                writeln!(out, "{line}").unwrap();
                out.flush().unwrap();
            }
            // Stop reading: the host's next writes fill the pipe and block.
            std::thread::sleep(Duration::from_secs(300));
        }
        "exit-before-handshake" => {
            // Dies without a word: `open` must fail at once, not on its timeout.
            std::process::exit(3);
        }
        "silent" => {
            // Never answers, never reads.
            std::thread::sleep(Duration::from_secs(300));
        }
        "flood-stderr" => {
            out.write_all(welcome().as_bytes()).unwrap();
            out.flush().unwrap();
            let mut err = std::io::stderr().lock();
            for _ in 0..2048 {
                err.write_all(&[b's'; 1024]).unwrap();
            }
            err.flush().unwrap();
            drop(err);
            for line in BufReader::new(std::io::stdin().lock()).lines() {
                let Ok(line) = line else { break };
                writeln!(out, "{line}").unwrap();
                out.flush().unwrap();
            }
        }
        "oversize" => {
            out.write_all(welcome().as_bytes()).unwrap();
            out.flush().unwrap();
            // One line one byte over the bound, then a complete line that must
            // never be delivered.
            let chunk = [b'o'; 64 * 1024];
            for _ in 0..(16 * 1024 / 64 + 1) {
                out.write_all(&chunk).unwrap();
            }
            out.write_all(b"\n").unwrap();
            writeln!(out, "{{\"after\":\"oversize\"}}").unwrap();
            out.flush().unwrap();
            std::thread::sleep(Duration::from_secs(300));
        }
        "exit-after-first" => {
            out.write_all(welcome().as_bytes()).unwrap();
            out.flush().unwrap();
            if let Some(Ok(line)) = std::io::stdin().lock().lines().next() {
                writeln!(out, "{line}").unwrap();
                out.flush().unwrap();
            }
            // Closing stdout is the remote EOF under test.
        }
        "bad-version" => {
            std::env::set_var("FM_VERSION", "2");
            out.write_all(welcome().as_bytes()).unwrap();
            out.flush().unwrap();
            std::thread::sleep(Duration::from_secs(300));
        }
        "extra-cap" => {
            std::env::set_var("FM_EXTRA_CAP", "1");
            out.write_all(welcome().as_bytes()).unwrap();
            out.flush().unwrap();
            std::thread::sleep(Duration::from_secs(300));
        }
        _ => std::process::exit(64),
    }
}
"#;

fn fake_exe() -> PathBuf {
    static FAKE: std::sync::LazyLock<PathBuf> = std::sync::LazyLock::new(|| {
        let dir = TempDir::new().expect("tempdir").keep();
        let source = dir.join("fake.rs");
        fs::write(&source, FAKE_SRC).expect("write fake source");
        let exe = dir.join(if cfg!(windows) { "fake.exe" } else { "fake" });
        let output = std::process::Command::new("rustc")
            .args(["--edition", "2021", "-O"])
            .arg(&source)
            .arg("-o")
            .arg(&exe)
            .output()
            .expect("run rustc");
        assert!(
            output.status.success(),
            "rustc failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        exe
    });
    FAKE.clone()
}

fn config(mode: &str) -> LinkConfig {
    let mut config = LinkConfig::new(fake_exe());
    config.args = vec![mode.to_string()];
    config.handshake_timeout = Duration::from_secs(10);
    config
}

/// Events as `(message, close)` pairs: every message, then the close reason.
struct Collected {
    events: Receiver<RelayEvent>,
}

fn collector() -> (impl Fn(RelayEvent) + Send + Sync + 'static, Collected) {
    let (sender, receiver) = mpsc::channel();
    let sender = Mutex::new(sender);
    (
        move |event| {
            let _ = sender.lock().unwrap().send(event);
        },
        Collected { events: receiver },
    )
}

impl Collected {
    fn next(&self) -> RelayEvent {
        self.events
            .recv_timeout(WAIT)
            .expect("an event within the wait bound")
    }

    /// The next event must be the terminal close, and nothing may follow it.
    fn expect_close(&self, reason: CloseReason) {
        match self.next() {
            RelayEvent::Closed(actual) => assert_eq!(actual, reason),
            other => panic!("expected Closed({reason:?}), got {other:?}"),
        }
        std::thread::sleep(Duration::from_millis(100));
        assert!(
            self.events.try_recv().is_err(),
            "an event was delivered after Closed"
        );
    }

    fn count(&self) -> usize {
        self.events.try_iter().count()
    }
}

/// One request whose echo is checked back.
fn request(id: u64) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": "ping", "params": { "n": id } })
}

fn expect_message(collected: &Collected, sent: &Value) {
    match collected.next() {
        RelayEvent::Message(received) => assert_eq!(&received, sent),
        other => panic!("expected the echo of {sent}, got {other:?}"),
    }
}

#[test]
fn hundred_sequential_echo_requests() {
    let (emit, collected) = collector();
    let (link, welcome) = open(config("echo"), &[Capability::Events, Capability::Tasks], emit)
        .expect("open the echo adapter");
    assert_eq!(welcome["version"], 1);
    assert_eq!(welcome["capabilities"], json!(["events", "tasks"]));
    for id in 0..100 {
        let sent = request(id);
        link.send(sent.clone()).unwrap();
        expect_message(&collected, &sent);
    }
    link.close();
    collected.expect_close(CloseReason::Local);
}

#[test]
fn oversize_line_closes_with_protocol() {
    let (emit, collected) = collector();
    let (link, _) = open(config("oversize"), &[Capability::Events], emit).expect("open");
    collected.expect_close(CloseReason::Protocol);
    assert_eq!(collected.count(), 0, "no partial message is emitted");
    // The link is closed: further sends fail rather than block.
    assert!(link.send(request(1)).is_err());
}

#[test]
fn stdout_eof_emits_single_remote_close() {
    let (emit, collected) = collector();
    let (link, _) = open(config("exit-after-first"), &[Capability::Events], emit).expect("open");
    let sent = request(1);
    link.send(sent.clone()).unwrap();
    expect_message(&collected, &sent);
    collected.expect_close(CloseReason::Remote);
}

#[test]
fn close_drains_and_reaps_idle_child() {
    let (emit, collected) = collector();
    let (link, _) = open(config("echo"), &[Capability::Events], emit).expect("open");
    let started = Instant::now();
    link.close();
    let took = started.elapsed();
    assert!(took < Duration::from_secs(3), "close took {took:?}");
    collected.expect_close(CloseReason::Local);
    // The child is reaped: the waiter finished, so `close` joined it.
    assert!(link.threads.lock().unwrap().waiter.is_none());
    assert!(link.send(request(1)).is_err(), "no send after close");
}

impl Collected {
    /// After a failed open: no close event is delivered for a link the caller
    /// never received, and any message is impossible.
    fn expect_close_quietly(&self) {
        std::thread::sleep(Duration::from_millis(150));
        assert!(self.events.try_recv().is_err(), "a sealed link emits nothing");
    }
}

/// The adapter stops reading after one line; the host's writes then fill the
/// OS pipe and block, and the watchdog must kill and reap the child, reporting
/// an `Io` close (not `Protocol`).
#[test]
fn write_watchdog_kills_blocked_writer() {
    let (emit, collected) = collector();
    let mut config = config("stall-after-first");
    config.write_timeout = Duration::from_millis(200);
    let (link, _) = open(config, &[Capability::Events], emit).expect("open");
    let first = request(1);
    link.send(first.clone()).unwrap();
    expect_message(&collected, &first);
    // The child no longer reads: sending past the pipe buffer blocks the
    // writer with a recorded write start, and the watchdog kills the child.
    let blob = json!({ "jsonrpc": "2.0", "id": 2, "method": "ping", "blob": "x".repeat(256 * 1024) });
    for _ in 0..8 {
        let _ = link.send(blob.clone());
    }
    collected.expect_close(CloseReason::Io);
}

#[test]
fn stderr_flood_does_not_deadlock() {
    let dir = TempDir::new().unwrap();
    let mut config = config("flood-stderr");
    config.log_dir = Some(dir.path().to_path_buf());
    let (emit, collected) = collector();
    let (link, _) = open(config, &[Capability::Events], emit).expect("open");
    for id in 0..10 {
        let sent = request(id);
        link.send(sent.clone()).unwrap();
        expect_message(&collected, &sent);
    }
    let log = fs::read(dir.path().join(ADAPTER_LOG)).expect("the stderr log exists");
    assert!(log.len() >= 2 * 1024 * 1024, "log holds the flood: {}", log.len());
    link.close();
    collected.expect_close(CloseReason::Local);
}

#[test]
fn handshake_rejects_bad_version_and_extra_cap() {
    for mode in ["bad-version", "extra-cap"] {
        let (emit, collected) = collector();
        let error = open(config(mode), &[Capability::Events], emit).err().expect("open fails");
        match mode {
            "bad-version" => assert!(matches!(error, LinkError::UnsupportedVersion), "{error:?}"),
            _ => assert!(matches!(error, LinkError::Protocol(_)), "{error:?}"),
        }
        collected.expect_close_quietly();
    }
}

#[test]
fn a_dead_adapter_fails_open_without_waiting_out_the_timeout() {
    let (emit, collected) = collector();
    let mut config = config("exit-before-handshake");
    // Long enough that only the early failure can return this fast.
    config.handshake_timeout = Duration::from_secs(10);
    let started = Instant::now();
    let error = open(config, &[Capability::Events], emit).err().expect("open fails");
    assert!(matches!(error, LinkError::Protocol(_)), "{error:?}");
    assert!(started.elapsed() < Duration::from_secs(5), "took {:?}", started.elapsed());
    collected.expect_close_quietly();
}

#[test]
fn handshake_times_out_on_a_silent_adapter() {
    let (emit, collected) = collector();
    let mut config = config("silent");
    config.handshake_timeout = Duration::from_millis(300);
    let started = Instant::now();
    let error = open(config, &[Capability::Events], emit).err().expect("open fails");
    assert!(matches!(error, LinkError::HandshakeTimeout), "{error:?}");
    assert!(started.elapsed() < Duration::from_secs(3));
    collected.expect_close_quietly();
}

#[test]
fn a_crlf_line_is_a_protocol_error() {
    // The strict-LF rule, read through a pipe: a CR before the LF fails
    // closed instead of being trimmed.
    let (reader, mut writer) = std::io::pipe().expect("pipe");
    writer.write_all(b"{\"ok\":1}\r\n{\"ok\":2}\n").unwrap();
    drop(writer);
    let mut reader = BufReader::new(reader);
    assert!(matches!(
        read_bounded_ndjson_line(&mut reader, MAX_LINE_BYTES),
        Err(ReadLineError::InvalidJson)
    ));
}

#[test]
fn a_line_one_byte_over_the_bound_is_oversize() {
    let (reader, mut writer) = std::io::pipe().expect("pipe");
    let mut line = vec![b' '; 8];
    line.push(b'\n');
    writer.write_all(&line).unwrap();
    drop(writer);
    let mut reader = BufReader::new(reader);
    assert!(matches!(
        read_bounded_ndjson_line(&mut reader, 7),
        Err(ReadLineError::Oversize)
    ));
}

#[test]
fn data_dir_log_is_owner_only() {
    let dir = TempDir::new().unwrap();
    let log = dir.path().join(ADAPTER_LOG);
    launch::open_private_log(&log).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&log).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    let _ = fs::remove_file(&log);
}

#[test]
fn adapter_program_honors_the_override_only_in_debug_builds() {
    let saved = std::env::var_os(ADAPTER_BIN_ENV);
    let override_path = "/nonexistent/firstmate-adapter";
    std::env::set_var(ADAPTER_BIN_ENV, "");
    let empty = adapter_program();
    std::env::set_var(ADAPTER_BIN_ENV, override_path);
    let overridden = adapter_program();
    let expected = if cfg!(debug_assertions) {
        // The override is debug-only: a release build never takes it.
        Some(PathBuf::from(override_path))
    } else {
        empty
    };
    assert_eq!(overridden, expected);
    match saved {
        Some(value) => std::env::set_var(ADAPTER_BIN_ENV, value),
        None => std::env::remove_var(ADAPTER_BIN_ENV),
    }
}

#[test]
fn a_trailing_cr_without_its_lf_is_not_a_message() {
    let (reader, mut writer) = std::io::pipe().expect("pipe");
    writer.write_all(b"{\"ok\":1}").unwrap();
    drop(writer);
    let mut reader = BufReader::new(reader);
    assert!(matches!(
        read_bounded_ndjson_line(&mut reader, MAX_LINE_BYTES),
        Err(ReadLineError::InvalidJson)
    ));
}

#[test]
fn a_message_over_the_bound_is_refused_before_queueing() {
    let (emit, _collected) = collector();
    let (link, _) = open(config("echo"), &[Capability::Events], emit).expect("open");
    let huge = json!({ "jsonrpc": "2.0", "id": 1, "blob": "x".repeat(MAX_LINE_BYTES) });
    assert!(matches!(link.send(huge), Err(LinkError::TooLarge)));
    link.close();
}
