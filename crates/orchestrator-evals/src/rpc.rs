//! Raw-frame JSON-RPC calls to one daemon. Each call opens a fresh authenticated connection, because the daemon closes an
//! idle connection after about two seconds. Approver-only methods present the approver secret in the handshake, and the
//! daemon's welcome must confirm that it accepted the secret. Responses and errors never echo the secret.

use crate::model::{Error, Result};
use orchestrator_ipc::{ApproverSecret, Capability, IpcEvent, Relay, RelayEvent};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How long one call waits for its response.
const CALL_TIMEOUT: Duration = Duration::from_secs(60);
/// The request id. A connection carries one request, so the id only pairs the response.
const REQUEST_ID: u64 = 1;

/// The events a subscription has received, in sequence order.
#[derive(Debug, Default)]
pub struct Journal {
    pub events: Vec<IpcEvent>,
    /// Pushed frames that were not valid events. A non-zero count means the journal is incomplete.
    pub malformed: usize,
    /// The first pushed frame that was not a valid event, named by its RPC method.
    pub first_malformed: Option<String>,
}

impl Journal {
    /// The sequence number of the last event, or 0 when none has arrived.
    pub fn cursor(&self) -> i64 {
        self.events.last().map_or(0, |event| event.sequence)
    }
}

/// Calls `method` on the daemon at `data_dir` and returns its `result`. The approver secret, when given, is presented in
/// the handshake, and the call fails unless the daemon accepts it.
pub fn call(
    data_dir: &Path,
    method: &str,
    params: Value,
    approver: Option<&ApproverSecret>,
) -> Result<Value> {
    let (replies, received) = mpsc::channel::<Option<Value>>();
    let (relay, welcome) =
        Relay::open_with_approver(data_dir, &Capability::ALL, approver, move |event| {
            let _ = replies.send(match event {
                RelayEvent::Message(message) => Some(message),
                RelayEvent::Closed(_) => None,
            });
        })
        .map_err(|error| {
            Error::Message(format!(
                "cannot reach the daemon for {method}: {}",
                error.code()
            ))
        })?;
    let result = if approver.is_some() && welcome.get("approver") != Some(&Value::Bool(true)) {
        Err(Error::Message(format!(
            "the daemon did not accept the approver secret for {method}"
        )))
    } else {
        exchange(&relay, &received, method, params)
    };
    relay.close();
    result
}

fn exchange(
    relay: &Relay,
    received: &Receiver<Option<Value>>,
    method: &str,
    params: Value,
) -> Result<Value> {
    relay
        .send(json!({"jsonrpc": "2.0", "id": REQUEST_ID, "method": method, "params": params}))
        .map_err(|error| {
            Error::Message(format!(
                "{method}: the connection failed ({})",
                error.code()
            ))
        })?;
    loop {
        let message = match received.recv_timeout(CALL_TIMEOUT) {
            Ok(Some(message)) => message,
            Ok(None) => {
                return Err(Error::Message(format!(
                    "{method}: the connection closed before the reply"
                )))
            }
            Err(_) => {
                return Err(Error::Message(format!(
                    "{method}: no reply within {}s",
                    CALL_TIMEOUT.as_secs()
                )))
            }
        };
        if message.get("id") != Some(&json!(REQUEST_ID)) {
            continue;
        }
        return match message.get("error") {
            Some(error) => Err(Error::Message(format!("{method}: {error}"))),
            None => Ok(message.get("result").cloned().unwrap_or(Value::Null)),
        };
    }
}

/// The JSON-RPC code of the daemon's `Conflict` answer.
const CONFLICT_CODE: i64 = -32011;

/// Whether `error` is the daemon's `Conflict` answer to an RPC call.
pub fn is_conflict(error: &Error) -> bool {
    matches!(error, Error::Message(text) if text.contains(&format!("\"code\":{CONFLICT_CODE}")))
}

/// The daemon's health reply. It fails when no daemon answers on `data_dir`.
pub fn health(data_dir: &Path) -> Result<Value> {
    call(data_dir, "health", Value::Null, None)
}

/// Asks the daemon to stop. The reply comes before the daemon exits.
pub fn shutdown(data_dir: &Path) -> Result<()> {
    call(data_dir, "shutdown", Value::Null, None).map(|_| ())
}

/// Subscribes to the event journal after `after_sequence`. Events go into `journal` on the relay's worker thread until the
/// returned relay is dropped or the daemon closes the stream.
pub fn subscribe(
    data_dir: &Path,
    after_sequence: i64,
    journal: Arc<Mutex<Journal>>,
) -> Result<Relay> {
    let (replies, received) = mpsc::channel::<Option<Value>>();
    let (relay, _welcome) = Relay::open(data_dir, &Capability::ALL, move |event| match event {
        RelayEvent::Message(message) if message.get("method") == Some(&json!("events.event")) => {
            record(&journal, &message["params"]["event"]);
        }
        RelayEvent::Message(message) => {
            let _ = replies.send(Some(message));
        }
        RelayEvent::Closed(_) => {
            let _ = replies.send(None);
        }
    })
    .map_err(|error| {
        Error::Message(format!(
            "cannot reach the daemon for events: {}",
            error.code()
        ))
    })?;
    let request = json!({
        "jsonrpc": "2.0",
        "id": REQUEST_ID,
        "method": "events.subscribe",
        "params": {"after_sequence": after_sequence},
    });
    relay.send(request).map_err(|error| {
        Error::Message(format!(
            "events.subscribe: the connection failed ({})",
            error.code()
        ))
    })?;
    loop {
        match received.recv_timeout(CALL_TIMEOUT) {
            Ok(Some(message)) if message.get("id") == Some(&json!(REQUEST_ID)) => {
                if let Some(error) = message.get("error") {
                    return Err(Error::Message(format!("events.subscribe: {error}")));
                }
                return Ok(relay);
            }
            Ok(Some(_)) => {}
            Ok(None) => {
                return Err(Error::Message(
                    "the event stream closed before it subscribed".into(),
                ))
            }
            Err(_) => {
                return Err(Error::Message(format!(
                    "events.subscribe: no reply within {}s",
                    CALL_TIMEOUT.as_secs()
                )))
            }
        }
    }
}

/// Stores one pushed event. A replayed event, whose sequence the journal already holds, is dropped.
fn record(journal: &Mutex<Journal>, event: &Value) {
    let mut journal = journal
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    match serde_json::from_value::<IpcEvent>(event.clone()) {
        Ok(event) if event.sequence > journal.cursor() => journal.events.push(event),
        Ok(_) => {}
        Err(error) => {
            journal.malformed += 1;
            journal
                .first_malformed
                .get_or_insert_with(|| format!("events.event: {error}"));
        }
    }
}
