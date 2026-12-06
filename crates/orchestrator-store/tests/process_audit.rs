//! Process-level journal rows (DPES-739). Each kind is emitted by its recorder, and each row holds
//! only the closed fields its kind allows.

use orchestrator_store::{DaemonHealth, HealthCause, SqliteStore, WatcherHealth, PROCESS_KINDS};
use serde_json::{json, Value};
use tempfile::TempDir;

fn open_store() -> (TempDir, SqliteStore) {
    let directory = tempfile::tempdir().expect("temporary SQLite directory");
    let store =
        SqliteStore::new(&directory.path().join("store.sqlite")).expect("open SQLite store");
    (directory, store)
}

#[test]
fn every_process_kind_is_emitted_by_its_recorder() {
    let (_directory, store) = open_store();
    store
        .record_daemon_health(DaemonHealth::Blocked, HealthCause::Changed)
        .expect("record daemon health");
    store
        .record_watcher_health(WatcherHealth::RateLimited, HealthCause::Heartbeat)
        .expect("record watcher health");
    store
        .record_tool_call_outcome("Read", true, 12)
        .expect("record tool call");

    let mut emitted: Vec<String> = store
        .process_audit_rows()
        .expect("process rows")
        .into_iter()
        .map(|row| row.kind)
        .collect();
    emitted.sort();
    let mut expected: Vec<String> = PROCESS_KINDS.iter().map(|kind| kind.to_string()).collect();
    expected.sort();
    assert_eq!(
        emitted, expected,
        "a process kind with no emitting test fails here"
    );
}

#[test]
fn process_rows_hold_only_their_closed_fields() {
    let (_directory, store) = open_store();
    store
        .record_daemon_health(DaemonHealth::Open, HealthCause::Changed)
        .expect("record daemon health");
    store
        .record_watcher_health(WatcherHealth::Polling, HealthCause::Changed)
        .expect("record watcher health");
    store
        .record_watcher_health(WatcherHealth::RateLimited, HealthCause::Heartbeat)
        .expect("record watcher health");
    store
        .record_tool_call_outcome("Bash", false, 7)
        .expect("record tool call");

    let payloads: Vec<Value> = store
        .process_audit_rows()
        .expect("process rows")
        .iter()
        .map(|row| serde_json::from_str::<Value>(&row.payload).expect("JSON payload"))
        .collect();
    assert_eq!(
        payloads,
        [
            json!({"state": "open", "reason": "changed"}),
            json!({"state": "polling", "reason": "changed"}),
            json!({"state": "rate_limited", "reason": "heartbeat"}),
            json!({"tool_name": "Bash", "success": false, "duration_ms": 7}),
        ]
    );
}

#[test]
fn a_credential_in_a_tool_name_is_masked_before_it_is_journaled() {
    let (_directory, store) = open_store();
    store
        .record_tool_call_outcome("ghp_0123456789abcdefghijABCDEFGHIJ", true, 3)
        .expect("record tool call");
    let row = store.process_audit_rows().expect("process rows").remove(0);
    let payload: Value = serde_json::from_str(&row.payload).expect("JSON payload");
    let name = payload["tool_name"]
        .as_str()
        .expect("the tool name is kept as text");
    assert!(!name.contains("ghp_0123456789"), "{name}");
}

#[test]
fn a_clean_watcher_stop_journals_a_stopped_row_after_the_polling_rows() {
    let (_directory, store) = open_store();
    store
        .record_watcher_health(WatcherHealth::Polling, HealthCause::Changed)
        .expect("record watcher health");
    store
        .record_watcher_health(WatcherHealth::Stopped, HealthCause::Changed)
        .expect("record watcher stop");
    let payloads: Vec<Value> = store
        .process_audit_rows()
        .expect("process rows")
        .iter()
        .map(|row| serde_json::from_str::<Value>(&row.payload).expect("JSON payload"))
        .collect();
    assert_eq!(
        payloads,
        [
            json!({"state": "polling", "reason": "changed"}),
            json!({"state": "stopped", "reason": "changed"}),
        ]
    );
}
