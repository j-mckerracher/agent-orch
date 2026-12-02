//! Relay behavior through the public `Server` API. No platform-specific socket
//! code, so these also compile and run on Windows; timeouts are in seconds.

use crate::{
    Capability, Client, CloseReason, IpcEvent, Relay, RelayError, RelayEvent, RpcError, RpcHandler,
    Server, ServerConfig,
};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tempfile::TempDir;

const WAIT: Duration = Duration::from_secs(10);

#[derive(Default)]
struct Journal {
    events: Mutex<Vec<IpcEvent>>,
}

impl Journal {
    fn push_range(&self, range: std::ops::RangeInclusive<i64>) {
        let mut events = self.events.lock().unwrap();
        for sequence in range {
            events.push(IpcEvent {
                sequence,
                task_id: "task-1".into(),
                session_id: None,
                kind: "task.transition".into(),
                payload: json!({"sequence": sequence}),
                created_at: "2026-11-09T00:00:00Z".into(),
            });
        }
    }
}

impl RpcHandler for Journal {
    fn capabilities(&self) -> Vec<Capability> {
        vec![Capability::Events]
    }

    fn dispatch(&self, _: &str, _: Value) -> Result<Value, RpcError> {
        Err(RpcError::InvalidParams)
    }

    fn events_after(&self, after: i64, limit: usize) -> Result<Vec<IpcEvent>, RpcError> {
        Ok(self
            .events
            .lock()
            .unwrap()
            .iter()
            .filter(|event| event.sequence > after)
            .take(limit)
            .cloned()
            .collect())
    }

    fn latest_event_sequence(&self) -> Result<i64, RpcError> {
        Ok(self
            .events
            .lock()
            .unwrap()
            .last()
            .map_or(0, |event| event.sequence))
    }

    fn journal_epoch(&self) -> Result<Option<String>, RpcError> {
        Ok(Some("epoch-a".into()))
    }

    fn keep_alive(&self) -> bool {
        true
    }
}

fn serve(dir: &Path, journal: &Arc<Journal>) -> JoinHandle<()> {
    serve_handler(dir, journal.clone())
}

fn serve_handler(dir: &Path, handler: Arc<dyn RpcHandler>) -> JoinHandle<()> {
    let dir = dir.to_path_buf();
    thread::spawn(move || {
        Server::serve_with_handler(
            ServerConfig::new(dir, "relay-test")
                .with_idle_timeout(Duration::from_secs(60))
                .with_stream_timeout(Duration::from_secs(1)),
            handler,
        )
        .unwrap();
    })
}

fn open(dir: &Path) -> (Relay, Value, Receiver<RelayEvent>) {
    open_requesting(dir, &[Capability::Events])
}

fn open_requesting(dir: &Path, requested: &[Capability]) -> (Relay, Value, Receiver<RelayEvent>) {
    let deadline = Instant::now() + WAIT;
    loop {
        let (sender, receiver) = mpsc::channel();
        match Relay::open(dir, requested, move |event| {
            let _ = sender.send(event);
        }) {
            Ok((relay, welcome)) => return (relay, welcome, receiver),
            Err(error) => {
                assert!(Instant::now() < deadline, "daemon not ready: {error}");
                thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

fn subscribe(relay: &Relay, after: Option<i64>, epoch: Option<&str>) {
    relay
        .send(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "events.subscribe",
            "params": {"after_sequence": after, "epoch": epoch},
        }))
        .unwrap();
}

fn next(receiver: &Receiver<RelayEvent>) -> RelayEvent {
    receiver
        .recv_timeout(WAIT)
        .expect("relay event within 10 s")
}

fn expect_subscribed(receiver: &Receiver<RelayEvent>) {
    match next(receiver) {
        RelayEvent::Message(message) => {
            assert_eq!(message["id"], 1);
            assert_eq!(message["result"]["epoch"], "epoch-a");
        }
        other => panic!("expected the subscribe response, got {other:?}"),
    }
}

fn expect_sequences(receiver: &Receiver<RelayEvent>, range: std::ops::RangeInclusive<i64>) {
    for expected in range {
        match next(receiver) {
            RelayEvent::Message(message) => {
                assert_eq!(message["method"], "events.event");
                assert_eq!(message["params"]["event"]["sequence"], expected);
            }
            other => panic!("expected event {expected}, got {other:?}"),
        }
    }
}

#[test]
fn closing_a_relay_is_not_a_daemon_shutdown_and_a_new_relay_resumes_the_stream() {
    let dir = TempDir::new().unwrap();
    let journal = Arc::new(Journal::default());
    journal.push_range(1..=3);
    let daemon = serve(dir.path(), &journal);

    let (relay, welcome, events) = open(dir.path());
    assert_eq!(welcome["version"], 1);
    assert_eq!(welcome["capabilities"], json!(["events"]));
    assert_eq!(welcome["journal_epoch"], "epoch-a");
    subscribe(&relay, None, None);
    expect_subscribed(&events);
    expect_sequences(&events, 1..=3);
    relay.close();
    assert_eq!(next(&events), RelayEvent::Closed(CloseReason::Local));

    // The daemon is still serving: a fresh client authenticates and the
    // journal moved on while nobody was connected.
    journal.push_range(4..=5);
    let (relay, _, events) = open(dir.path());
    subscribe(&relay, Some(3), Some("epoch-a"));
    expect_subscribed(&events);
    expect_sequences(&events, 4..=5);
    relay.close();

    let mut client = Client::connect_with_capabilities(dir.path(), &[Capability::Events]).unwrap();
    client.shutdown().unwrap();
    daemon.join().unwrap();
}

#[test]
fn a_daemon_that_stops_ends_the_relay_with_a_remote_close() {
    let dir = TempDir::new().unwrap();
    let journal = Arc::new(Journal::default());
    let daemon = serve(dir.path(), &journal);
    let (relay, _, events) = open(dir.path());
    subscribe(&relay, None, None);
    expect_subscribed(&events);

    let mut client = Client::connect_with_capabilities(dir.path(), &[Capability::Events]).unwrap();
    client.shutdown().unwrap();
    daemon.join().unwrap();
    assert_eq!(next(&events), RelayEvent::Closed(CloseReason::Remote));
    drop(relay);
}

#[test]
fn no_daemon_is_unavailable_not_an_authentication_failure() {
    let dir = TempDir::new().unwrap();
    let error = Relay::open(dir.path(), &[Capability::Events], |_| {})
        .err()
        .expect("no daemon");
    assert_eq!(error, RelayError::Unavailable);
    assert_eq!(error.code(), "daemon-unavailable");
    let missing = dir.path().join("absent");
    let error = Relay::open(&missing, &[Capability::Events], |_| {})
        .err()
        .expect("no data dir");
    assert_eq!(error, RelayError::Unavailable);
}

#[test]
fn the_welcome_reports_only_the_capabilities_the_daemon_grants() {
    let dir = TempDir::new().unwrap();
    let journal = Arc::new(Journal::default());
    let daemon = serve(dir.path(), &journal);
    let (relay, _, _events) = open(dir.path());

    // The daemon grants the intersection; the host relays it unchanged and
    // leaves the "missing capability" decision to the UI.
    let (second, welcome) =
        Relay::open(dir.path(), &[Capability::Events, Capability::Tasks], |_| {}).unwrap();
    assert_eq!(welcome["capabilities"], json!(["events"]));
    second.close();

    relay.close();
    let mut client = Client::connect_with_capabilities(dir.path(), &[Capability::Events]).unwrap();
    client.shutdown().unwrap();
    daemon.join().unwrap();
}

#[cfg(unix)]
#[test]
fn a_wrong_token_is_an_authentication_failure() {
    let dir = TempDir::new().unwrap();
    let journal = Arc::new(Journal::default());
    let daemon = serve(dir.path(), &journal);
    let (relay, _, _events) = open(dir.path());
    relay.close();

    let token_path = dir.path().join("daemon.token");
    let original = std::fs::read_to_string(&token_path).unwrap();
    std::fs::write(&token_path, "0".repeat(64)).unwrap();
    let error = Relay::open(dir.path(), &[Capability::Events], |_| {})
        .err()
        .expect("token mismatch");
    assert_eq!(error, RelayError::Authentication);

    // The daemon rejected that connection but kept serving.
    std::fs::write(&token_path, original).unwrap();
    let (relay, _, _events) = open(dir.path());
    relay.close();
    let mut client = Client::connect_with_capabilities(dir.path(), &[Capability::Events]).unwrap();
    client.shutdown().unwrap();
    daemon.join().unwrap();
}

const PIPELINED_REQUESTS: u64 = 12;
const REQUEST_PADDING: usize = 8 * 1024;
const REPLY_BYTES: usize = 128 * 1024;

/// Replies to every request with a payload larger than a pipe or socket buffer. The first
/// dispatch waits for `release`, so the daemon reads nothing until the test has queued every
/// request. The wait is bounded, so a request that never dispatches fails the test instead of
/// hanging it.
struct Bulk {
    release: Mutex<Receiver<()>>,
    held: AtomicBool,
}

impl RpcHandler for Bulk {
    fn capabilities(&self) -> Vec<Capability> {
        vec![Capability::Projects]
    }

    fn dispatch(&self, _: &str, params: Value) -> Result<Value, RpcError> {
        if !self.held.swap(true, Ordering::SeqCst) {
            let _ = self.release.lock().unwrap().recv_timeout(WAIT);
        }
        Ok(json!({"index": params["index"], "payload": "x".repeat(REPLY_BYTES)}))
    }

    fn events_after(&self, _: i64, _: usize) -> Result<Vec<IpcEvent>, RpcError> {
        Ok(Vec::new())
    }

    fn keep_alive(&self) -> bool {
        true
    }
}

#[test]
fn pipelined_requests_all_get_replies_when_replies_outgrow_the_socket_buffers() {
    let dir = TempDir::new().unwrap();
    let (release, held) = mpsc::channel();
    let handler = Arc::new(Bulk {
        release: Mutex::new(held),
        held: AtomicBool::new(false),
    });
    let daemon = serve_handler(dir.path(), handler);
    let (relay, _, events) = open_requesting(dir.path(), &[Capability::Projects]);

    for id in 1..=PIPELINED_REQUESTS {
        relay
            .send(json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "projects.list",
                "params": {"index": id, "pad": "p".repeat(REQUEST_PADDING)},
            }))
            .unwrap();
    }
    let _ = release.send(());

    for id in 1..=PIPELINED_REQUESTS {
        match next(&events) {
            RelayEvent::Message(message) => {
                assert_eq!(message["id"], json!(id));
                assert_eq!(message["result"]["index"], json!(id));
                assert_eq!(
                    message["result"]["payload"].as_str().map(str::len),
                    Some(REPLY_BYTES)
                );
            }
            other => panic!("expected the reply to request {id}, got {other:?}"),
        }
    }
    relay.close();
    assert_eq!(next(&events), RelayEvent::Closed(CloseReason::Local));

    let mut client =
        Client::connect_with_capabilities(dir.path(), &[Capability::Projects]).unwrap();
    client.shutdown().unwrap();
    daemon.join().unwrap();
}

#[test]
fn an_oversized_request_fails_only_its_caller_and_the_relay_keeps_serving() {
    let dir = TempDir::new().unwrap();
    let journal = Arc::new(Journal::default());
    journal.push_range(1..=2);
    let daemon = serve(dir.path(), &journal);
    let (relay, _, events) = open(dir.path());

    relay
        .send(json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "events.subscribe",
            "params": {"pad": "x".repeat(crate::protocol::MAX_REQUEST_BODY)},
        }))
        .unwrap();
    match next(&events) {
        RelayEvent::Message(message) => {
            assert_eq!(message["id"], 7);
            assert_eq!(message["error"]["code"], RpcError::InvalidParams.code());
        }
        other => panic!("expected the refusal of request 7, got {other:?}"),
    }
    subscribe(&relay, None, None);
    expect_subscribed(&events);
    expect_sequences(&events, 1..=2);
    relay.close();
    assert_eq!(next(&events), RelayEvent::Closed(CloseReason::Local));

    let mut client = Client::connect_with_capabilities(dir.path(), &[Capability::Events]).unwrap();
    client.shutdown().unwrap();
    daemon.join().unwrap();
}
