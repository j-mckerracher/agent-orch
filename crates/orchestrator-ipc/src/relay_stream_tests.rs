//! The relay loop against a scripted stream. There are no sockets, so the timing is the script's
//! and these tests behave the same on every platform.

use super::{run, Command};
use crate::protocol;
use crate::transport::IpcStream;
use crate::{CloseReason, RelayEvent};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_millis(25);
const SHORT: Duration = Duration::from_millis(200);
const WAIT: Duration = Duration::from_secs(10);

enum Step {
    Bytes(Vec<u8>),
    Pause(Duration),
}

struct Script {
    reads: VecDeque<Step>,
    /// Bytes one write call takes. Zero means the peer takes nothing.
    accepts: usize,
    write_cost: Duration,
    written: Arc<Mutex<Vec<u8>>>,
}

impl Script {
    fn new(accepts: usize) -> Self {
        Self {
            reads: VecDeque::new(),
            accepts,
            write_cost: Duration::ZERO,
            written: Arc::default(),
        }
    }

    fn reading(mut self, steps: Vec<Step>) -> Self {
        self.reads = steps.into();
        self
    }

    fn writing_each(mut self, cost: Duration) -> Self {
        self.write_cost = cost;
        self
    }
}

impl Read for Script {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        match self.reads.pop_front() {
            Some(Step::Bytes(bytes)) => {
                buffer[..bytes.len()].copy_from_slice(&bytes);
                Ok(bytes.len())
            }
            Some(Step::Pause(wait)) => {
                thread::sleep(wait);
                Err(io::ErrorKind::TimedOut.into())
            }
            None => {
                thread::sleep(POLL);
                Err(io::ErrorKind::TimedOut.into())
            }
        }
    }
}

impl Write for Script {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if self.accepts == 0 {
            thread::sleep(POLL);
            return Err(io::ErrorKind::TimedOut.into());
        }
        thread::sleep(self.write_cost);
        let taken = buffer.len().min(self.accepts);
        self.written
            .lock()
            .unwrap()
            .extend_from_slice(&buffer[..taken]);
        Ok(taken)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl IpcStream for Script {
    fn set_timeouts(&mut self, _: Duration) -> io::Result<()> {
        Ok(())
    }
}

struct Relay {
    commands: Sender<Command>,
    events: Receiver<RelayEvent>,
    written: Arc<Mutex<Vec<u8>>>,
}

fn start(script: Script, write_timeout: Duration) -> Relay {
    let written = script.written.clone();
    let (commands, queue) = mpsc::channel();
    let (sender, events) = mpsc::channel();
    thread::spawn(move || {
        run(
            Box::new(script),
            queue,
            write_timeout,
            protocol::MAX_BODY,
            move |event| {
                let _ = sender.send(event);
            },
        )
    });
    Relay {
        commands,
        events,
        written,
    }
}

impl Relay {
    fn send(&self, message: Value) {
        self.commands.send(Command::Send(message)).unwrap();
    }

    fn close(&self) {
        self.commands.send(Command::Close).unwrap();
    }

    fn next(&self) -> RelayEvent {
        self.events
            .recv_timeout(WAIT)
            .expect("the relay announced nothing")
    }

    fn written(&self) -> Vec<u8> {
        self.written.lock().unwrap().clone()
    }

    fn wait_until_written(&self, length: usize, within: Duration) {
        let deadline = Instant::now() + within;
        while self.written().len() < length {
            assert!(
                Instant::now() < deadline,
                "only {} of {length} bytes were written within {within:?}",
                self.written().len()
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
}

fn frame(message: &Value) -> Vec<u8> {
    protocol::encode(message).unwrap()
}

#[test]
fn a_peer_that_neither_reads_nor_writes_closes_the_relay_after_the_write_timeout() {
    let relay = start(Script::new(0), SHORT);
    let started = Instant::now();
    relay.send(json!({"id": 1}));

    assert_eq!(relay.next(), RelayEvent::Closed(CloseReason::Io));
    assert!(started.elapsed() >= SHORT);
}

#[test]
fn bytes_arriving_while_output_waits_reset_the_write_deadline() {
    let reply = frame(&json!({"id": 1}));
    let trickle = reply
        .iter()
        .flat_map(|byte| {
            [
                Step::Bytes(vec![*byte]),
                Step::Pause(Duration::from_millis(40)),
            ]
        })
        .collect();
    let relay = start(Script::new(0).reading(trickle), SHORT);
    relay.send(json!({"id": 2}));

    assert_eq!(relay.next(), RelayEvent::Message(json!({"id": 1})));
    assert_eq!(relay.next(), RelayEvent::Closed(CloseReason::Io));
}

#[test]
fn each_short_write_resets_the_write_deadline() {
    let message = json!({"id": 3});
    let expected = frame(&message);
    let relay = start(
        Script::new(1).writing_each(Duration::from_millis(40)),
        SHORT,
    );
    relay.send(message);

    relay.wait_until_written(expected.len(), WAIT);
    relay.close();

    assert_eq!(relay.written(), expected);
    assert_eq!(relay.next(), RelayEvent::Closed(CloseReason::Local));
}

#[test]
fn a_send_made_before_close_is_written_before_the_relay_closes() {
    let message = json!({"id": 4, "pad": "x".repeat(20_000)});
    let relay = start(Script::new(4096), SHORT);
    relay.send(message.clone());
    relay.close();

    assert_eq!(relay.next(), RelayEvent::Closed(CloseReason::Local));
    assert_eq!(relay.written(), frame(&message));
}

#[test]
fn replies_already_buffered_are_delivered_without_waiting_on_a_blocked_write() {
    let replies: Vec<u8> = (0..160).flat_map(|id| frame(&json!({"id": id}))).collect();
    let relay = start(
        Script::new(0).reading(vec![Step::Bytes(replies)]),
        Duration::from_secs(1),
    );
    relay.send(json!({"id": "request"}));

    let deadline = Instant::now() + Duration::from_secs(2);
    for id in 0..160 {
        let left = deadline.saturating_duration_since(Instant::now());
        match relay.events.recv_timeout(left) {
            Ok(RelayEvent::Message(message)) => assert_eq!(message, json!({"id": id})),
            other => panic!("reply {id} did not arrive within 2 s: {other:?}"),
        }
    }
    assert_eq!(relay.next(), RelayEvent::Closed(CloseReason::Io));
}

#[test]
fn a_large_request_is_not_held_up_by_a_read_wait_after_every_write() {
    let message = json!({"id": 6, "pad": "x".repeat(128 * 1024)});
    let expected = frame(&message);
    let relay = start(Script::new(1024), Duration::from_secs(5));
    relay.send(message);

    relay.wait_until_written(expected.len(), Duration::from_millis(1500));
    relay.close();

    assert_eq!(relay.written(), expected);
    assert_eq!(relay.next(), RelayEvent::Closed(CloseReason::Local));
}

#[test]
fn a_reply_over_the_old_1_mib_cap_is_delivered_and_the_next_reply_follows() {
    let large = json!({"id": 7, "result": "x".repeat(2 * 1024 * 1024)});
    let replies = [frame(&large), frame(&json!({"id": 8}))].concat();
    let steps = replies
        .chunks(4096)
        .map(|chunk| Step::Bytes(chunk.to_vec()))
        .collect();
    let relay = start(Script::new(4096).reading(steps), SHORT);

    assert_eq!(relay.next(), RelayEvent::Message(large));
    assert_eq!(relay.next(), RelayEvent::Message(json!({"id": 8})));
    relay.close();
    assert_eq!(relay.next(), RelayEvent::Closed(CloseReason::Local));
}

#[test]
fn a_legacy_fallback_relay_still_receives_replies_over_one_mib() {
    // Models a 0.1.84 daemon: outgoing requests fell back to 1 MiB, while the daemon already
    // sends replies up to 16 MiB without advertising `max_body`.
    let large = json!({"id": 9, "result": "x".repeat(2 * 1024 * 1024)});
    let replies = [frame(&large), frame(&json!({"id": 10}))].concat();
    let steps = replies
        .chunks(4096)
        .map(|chunk| Step::Bytes(chunk.to_vec()))
        .collect();
    let script = Script::new(4096).reading(steps);
    let written = script.written.clone();
    let (commands, queue) = mpsc::channel();
    let (sender, events) = mpsc::channel();
    thread::spawn(move || {
        run(
            Box::new(script),
            queue,
            SHORT,
            protocol::LEGACY_MAX_BODY,
            move |event| {
                let _ = sender.send(event);
            },
        )
    });
    let relay = Relay {
        commands,
        events,
        written,
    };

    assert_eq!(relay.next(), RelayEvent::Message(large));
    assert_eq!(relay.next(), RelayEvent::Message(json!({"id": 10})));
    relay.close();
    assert_eq!(relay.next(), RelayEvent::Closed(CloseReason::Local));
}
