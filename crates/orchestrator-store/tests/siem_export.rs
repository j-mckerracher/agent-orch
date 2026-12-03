//! SIEM export against a loopback fake receiver: offline spooling, resend after a 503 or a refused
//! receipt, batch schema and signature checks, the rotation guard, and the disabled-by-default
//! contract.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use ed25519_dalek::{SigningKey, VerifyingKey};
use jsonschema::{Draft, Registry, Validator};
use orchestrator_core::assignment_profile::{AssignmentProfile, TaskAssignment};
use orchestrator_core::contract::{
    AutonomyPolicy, DeliveryPolicy, TaskContract, TaskKind, VerificationPolicy,
};
use orchestrator_core::records::Project;
use orchestrator_core::task::{Attempt, AttemptState, Session, SessionState, TaskEvent};
use orchestrator_diagnostics::Diagnostics;
use orchestrator_private_fs::create_private_file;
use orchestrator_store::audit_batch::{signing_payload, verify_signed_batch};
use orchestrator_store::siem_export::{
    self, ExportError, Exporter, SinkUnavailable, Step, CONFIG_FILE,
};
use orchestrator_store::{AuditChainBreak, SqliteStore, Store, StoreError};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::Connection;
use tempfile::TempDir;

const TASK: &str = "task-1";
const KEY_FILE: &str = "siem-signing.key";
const HOME_ID: &str = "6f1c2a4e-9b3d-4c5e-8f60-718293a4b5c6";
const USER_ID: &str =
    "hmac-sha256:0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0";
const SEED: [u8; 32] = [7; 32];
const RECEIPT_SCHEMA: &str = "motif.audit.signed-batch-receipt/v2";
const RETRY_AFTER: Step = Step::RetryAfter(Duration::from_secs(30));
const POISON_TASK: &str = "task-poison";

#[test]
fn events_recorded_while_offline_are_delivered_in_order_after_reconnect() {
    let site = Site::new();
    let store = site.open_store();
    seed_project_and_task(&store);
    add_session(&store, "session-1");
    let exporter = site.exporter(Arc::clone(&store));
    assert_eq!(exporter.run_once().expect("offline attempt"), RETRY_AFTER);
    add_session(&store, "session-2");
    assert_eq!(exporter.run_once().expect("offline attempt"), RETRY_AFTER);
    drop(exporter);
    drop(store);

    let store = site.open_store();
    let exporter = site.exporter(Arc::clone(&store));
    let receiver = FakeReceiver::listen(site.port, Vec::new());
    assert_eq!(
        exporter.run_once().expect("reconnected send"),
        Step::Acked(2)
    );
    assert_eq!(exporter.run_once().expect("drained spool"), Step::Idle);

    let batches = receiver.batches();
    assert_eq!(batches.len(), 1);
    assert_eq!(event_seqs(&batches[0]), vec![0, 1]);
}

#[test]
fn delivered_batch_validates_against_the_signed_batch_v2_schema_and_verifies_under_the_key() {
    let site = Site::new();
    let store = site.open_store();
    seed_project_and_task(&store);
    add_session(&store, "session-1");
    let receiver = FakeReceiver::listen(site.port, Vec::new());
    let exporter = site.exporter(store);
    assert_eq!(exporter.run_once().expect("send"), Step::Acked(1));

    let body = receiver.batches().remove(0);
    let mut batch = batch_value(&body);
    batch_validator()
        .validate(&batch)
        .expect("batch matches the vendored signed-batch v2 schema");
    batch["schema"] = json!("motif.audit.signed-batch/v1");
    assert!(batch_validator().validate(&batch).is_err());
    let verifying_key: VerifyingKey = SigningKey::from_bytes(&SEED).verifying_key();
    verify_signed_batch(&body, &verifying_key)
        .expect("signature verifies under the configured key");
    let tampered = String::from_utf8(body).expect("UTF-8 batch").replacen(
        "firstmate-test",
        "firstmate-other",
        1,
    );
    assert!(verify_signed_batch(tampered.as_bytes(), &verifying_key).is_err());
}

#[test]
fn unavailable_receiver_keeps_the_records_and_resends_the_same_events_in_order() {
    let site = Site::new();
    let store = site.open_store();
    seed_project_and_task(&store);
    add_session(&store, "session-1");
    add_session(&store, "session-2");
    let receiver = FakeReceiver::listen(site.port, vec![Reply::Unavailable]);
    let exporter = site.exporter(store);
    assert_eq!(exporter.run_once().expect("first attempt"), RETRY_AFTER);
    assert_eq!(exporter.run_once().expect("resend"), Step::Acked(2));

    let batches = receiver.batches();
    assert_eq!(batches.len(), 2);
    assert_eq!(event_ids(&batches[0]), event_ids(&batches[1]));
    assert_ne!(batch_id(&batches[0]), batch_id(&batches[1]));
}

#[test]
fn exporter_resends_the_stored_bytes_after_the_source_changes() {
    let site = Site::new();
    let store = site.open_store();
    seed_project_and_task(&store);
    add_session(&store, "session-1");
    let receiver = FakeReceiver::listen(site.port, vec![Reply::Unavailable]);
    let exporter = site.exporter(Arc::clone(&store));
    assert_eq!(
        exporter.run_once().expect("first send is refused"),
        RETRY_AFTER
    );
    set_stored_agent(&site.dir.path().join("store.sqlite"), TASK, "other-harness");
    let step = exporter.run_once().expect("resend the stored batch");
    let batches = receiver.batches();
    assert_eq!(batches.len(), 2);
    let resent = events(&batches[1]);
    assert!(!resent.is_empty());
    assert_eq!(resent, events(&batches[0]));
    assert_eq!(step, Step::Acked(resent.len()));
    assert!(resent
        .iter()
        .all(|event| event["data"]["agent"]["harness"] == "codex"));
}

#[test]
fn receipt_that_does_not_accept_every_record_is_refused_and_the_records_are_resent() {
    let site = Site::new();
    let store = site.open_store();
    seed_project_and_task(&store);
    add_session(&store, "session-1");
    let receiver = FakeReceiver::listen(site.port, vec![Reply::Retryable]);
    let exporter = site.exporter(store);
    assert!(matches!(exporter.run_once(), Err(ExportError::Receipt(_))));
    assert_eq!(exporter.run_once().expect("resend"), Step::Acked(1));

    let batches = receiver.batches();
    assert_eq!(batches.len(), 2);
    assert_eq!(event_ids(&batches[0]), event_ids(&batches[1]));
}

#[test]
fn audit_rotation_is_refused_until_the_spool_has_projected_the_journal() {
    let site = Site::new();
    let store = site.open_store();
    seed_project_and_task(&store);
    add_session(&store, "session-1");
    let through = store.latest_event_sequence().expect("latest sequence");
    let exporter = site.exporter(Arc::clone(&store));
    assert!(matches!(
        store.rotate_audit_chain(through),
        Err(StoreError::SiemSpool(_))
    ));

    assert_eq!(exporter.run_once().expect("projection"), RETRY_AFTER);
    store
        .rotate_audit_chain(through)
        .expect("rotation allowed once the journal is projected");
}

#[test]
fn disarm_is_refused_while_journal_rows_are_unprojected_and_leaves_the_spool_armed() {
    let site = Site::new();
    let store = site.open_store();
    seed_project_and_task(&store);
    add_session(&store, "session-1");
    let through = store.latest_event_sequence().expect("latest sequence");
    let _exporter = site.exporter(Arc::clone(&store));

    assert!(matches!(
        store.siem_disarm(),
        Err(StoreError::SiemSpool(_))
    ));
    assert!(matches!(
        store.rotate_audit_chain(through),
        Err(StoreError::SiemSpool(_))
    ));
}

#[test]
fn disarm_after_the_journal_is_projected_lets_rotation_proceed() {
    let site = Site::new();
    let store = site.open_store();
    seed_project_and_task(&store);
    add_session(&store, "session-1");
    let through = store.latest_event_sequence().expect("latest sequence");
    let exporter = site.exporter(Arc::clone(&store));
    assert!(matches!(
        store.siem_disarm(),
        Err(StoreError::SiemSpool(_))
    ));

    assert_eq!(exporter.run_once().expect("projection"), RETRY_AFTER);
    store.siem_disarm().expect("disarm once projected");

    store
        .rotate_audit_chain(through)
        .expect("rotation allowed once disarmed");
}

#[test]
fn disarm_after_projection_needs_no_acceptance_and_a_repeat_changes_nothing() {
    let site = Site::new();
    let store = site.open_store();
    seed_project_and_task(&store);
    add_session(&store, "session-1");
    let exporter = site.exporter(Arc::clone(&store));
    assert_eq!(exporter.run_once().expect("projection"), RETRY_AFTER);

    let first = store.siem_disarm().expect("disarm a projected spool");
    assert_eq!((first.was_armed, first.unexported_rows), (true, 0));
    let repeat = store.siem_disarm().expect("repeat disarm");
    assert!(!repeat.was_armed);
}

#[test]
fn disarm_of_a_spool_that_never_armed_reports_it_and_never_refuses() {
    let site = Site::new();
    let store = site.open_store();
    seed_project_and_task(&store);
    add_session(&store, "session-1");

    let outcome = store.siem_disarm().expect("disarm an unarmed spool");
    assert!(!outcome.was_armed);
    assert!(outcome.unexported_rows > 0);
}

#[test]
fn a_disarmed_spool_arms_again_when_the_exporter_starts() {
    let site = Site::new();
    set_required(site.dir.path(), true);
    let store = site.open_store();
    seed_project_and_task(&store);
    add_session(&store, "session-1");
    let exporter = site.exporter(Arc::clone(&store));
    assert_eq!(exporter.run_once().expect("projection"), RETRY_AFTER);
    store.siem_disarm().expect("disarm");
    assert_eq!(
        siem_export::delivery_sink_ready(&store, site.dir.path()),
        Err(SinkUnavailable::NotArmed)
    );

    let _restarted = site.exporter(Arc::clone(&store));
    assert_eq!(
        siem_export::delivery_sink_ready(&store, site.dir.path()),
        Ok(())
    );
}

#[test]
fn receiver_hint_of_a_very_long_wait_is_capped_at_two_minutes() {
    let site = Site::new();
    let store = site.open_store();
    seed_project_and_task(&store);
    add_session(&store, "session-1");
    let _receiver = FakeReceiver::listen(site.port, vec![Reply::Overloaded]);
    let exporter = site.exporter(store);
    assert_eq!(
        exporter.run_once().expect("overloaded attempt"),
        Step::RetryAfter(Duration::from_secs(120))
    );
}

#[test]
fn redirect_from_the_receiver_is_refused_and_never_followed() {
    let site = Site::new();
    let store = site.open_store();
    seed_project_and_task(&store);
    add_session(&store, "session-1");
    let target = FakeReceiver::listen(reserve_port(), Vec::new());
    let _receiver = FakeReceiver::listen(site.port, vec![Reply::Redirect(target.port)]);
    let exporter = site.exporter(store);
    assert!(matches!(exporter.run_once(), Err(ExportError::Http(307))));
    assert!(target.batches().is_empty());
}

#[test]
fn refused_journal_row_delivers_the_rows_before_it_and_sends_nothing_after_it() {
    let site = Site::new();
    let store = site.open_store();
    seed_project_and_task(&store);
    for index in 0..10 {
        add_session(&store, &format!("session-{index}"));
    }
    let last_valid = store.latest_event_sequence().expect("latest sequence");
    seed_task_with_empty_agent(&store, &site.dir.path().join("store.sqlite"));
    add_session_to(&store, POISON_TASK, "poison-attempt", "session-poison");
    let refused = store.latest_event_sequence().expect("latest sequence");
    add_session(&store, "session-after-refused-row");
    let receiver = FakeReceiver::listen(site.port, Vec::new());
    let exporter = site.exporter(Arc::clone(&store));

    for _ in 0..2 {
        assert!(matches!(
            exporter.run_once(),
            Err(ExportError::Store(StoreError::SiemSpool(_)))
        ));
    }
    let batches = receiver.batches();
    assert_eq!(batches.len(), 1);
    assert_eq!(event_seqs(&batches[0]), (0..10).collect::<Vec<u64>>());
    store
        .rotate_audit_chain(last_valid)
        .expect("rows before the refused row stay projected");
    assert!(matches!(
        store.rotate_audit_chain(refused),
        Err(StoreError::SiemSpool(_))
    ));
}

#[test]
fn stalled_export_quarantines_nothing_unless_the_operator_opts_in() {
    let site = Site::new();
    let store = site.open_store();
    seed_project_and_task(&store);
    seed_task_with_empty_agent(&store, &site.dir.path().join("store.sqlite"));
    add_session_to(&store, POISON_TASK, "poison-attempt", "session-poison");
    let _receiver = FakeReceiver::listen(site.port, Vec::new());
    let exporter = site.exporter(Arc::clone(&store));

    assert!(matches!(
        exporter.run_once(),
        Err(ExportError::Store(StoreError::SiemSpool(_)))
    ));
    assert!(store
        .siem_quarantined()
        .expect("read quarantine")
        .is_empty());
}

#[test]
fn quarantined_row_is_recorded_and_export_continues_past_it_on_an_unbroken_chain() {
    let site = Site::new();
    set_member(site.dir.path(), "quarantine_poison_rows", json!(true));
    let store = site.open_store();
    seed_project_and_task(&store);
    for index in 0..3 {
        add_session(&store, &format!("session-{index}"));
    }
    seed_task_with_empty_agent(&store, &site.dir.path().join("store.sqlite"));
    add_session_to(&store, POISON_TASK, "poison-attempt", "session-poison");
    let refused = store.latest_event_sequence().expect("latest sequence");
    add_session(&store, "session-after-refused-row");
    let receiver = FakeReceiver::listen(site.port, Vec::new());
    let exporter = site.exporter(Arc::clone(&store));

    assert!(matches!(exporter.run_once(), Ok(Step::Acked(_))));

    let batches = receiver.batches();
    assert_eq!(batches.len(), 1);
    let delivered = events(&batches[0]);
    let sessions: Vec<&str> = delivered
        .iter()
        .filter_map(|event| event["data"]["session_id"].as_str())
        .collect();
    assert!(sessions.contains(&"session-after-refused-row"));
    assert!(!sessions.contains(&"session-poison"));
    assert_eq!(
        event_seqs(&batches[0]),
        (0..delivered.len() as u64).collect::<Vec<u64>>()
    );
    let quarantined = store.siem_quarantined().expect("read quarantine");
    assert!(!quarantined.is_empty());
    assert!(quarantined.iter().all(|row| row.task_id == POISON_TASK));
    assert!(quarantined
        .iter()
        .any(|row| row.journal_sequence == refused));
    assert!(quarantined.iter().all(|row| !row.reason.is_empty()));
}

#[test]
fn audit_rotation_refuses_to_drop_a_quarantined_row_from_the_verified_chain() {
    let site = Site::new();
    set_member(site.dir.path(), "quarantine_poison_rows", json!(true));
    let store = site.open_store();
    seed_project_and_task(&store);
    seed_task_with_empty_agent(&store, &site.dir.path().join("store.sqlite"));
    add_session_to(&store, POISON_TASK, "poison-attempt", "session-poison");
    let refused = store.latest_event_sequence().expect("latest sequence");
    let _receiver = FakeReceiver::listen(site.port, Vec::new());
    let exporter = site.exporter(Arc::clone(&store));
    exporter.run_once().expect("export past the refused row");
    let before = store.siem_quarantined().expect("read quarantine");

    assert!(matches!(
        store.rotate_audit_chain(refused),
        Err(StoreError::SiemSpool(_))
    ));

    assert_eq!(store.siem_quarantined().expect("read quarantine"), before);
    assert!(before.iter().any(|row| row.journal_sequence == refused));
    store.verify_audit_chain().expect("chain still verifies");
}

#[test]
fn edit_to_an_exported_record_is_a_finding_in_the_next_cycle() {
    let site = Site::new();
    let store = site.open_store();
    seed_project_and_task(&store);
    add_session(&store, "session-1");
    let _receiver = FakeReceiver::listen(site.port, Vec::new());
    let exporter = site.exporter(Arc::clone(&store));
    assert!(matches!(exporter.run_once().expect("export"), Step::Acked(_)));
    assert_eq!(exporter.audit_chain_finding(), None);

    let edited = store.latest_event_sequence().expect("latest sequence");
    forge_payload(&site.dir.path().join("store.sqlite"), edited);

    assert_eq!(exporter.run_once().expect("next cycle"), Step::Idle);
    assert_eq!(
        exporter.audit_chain_finding(),
        Some(AuditChainBreak::Hash { sequence: edited })
    );
}

#[test]
fn deleted_record_is_a_finding_in_the_next_cycle() {
    let site = Site::new();
    let store = site.open_store();
    seed_project_and_task(&store);
    add_session(&store, "session-1");
    add_session(&store, "session-2");
    let _receiver = FakeReceiver::listen(site.port, Vec::new());
    let exporter = site.exporter(Arc::clone(&store));
    exporter.run_once().expect("export");
    assert_eq!(exporter.audit_chain_finding(), None);

    let head = store.latest_event_sequence().expect("latest sequence");
    let deleted = head - 1;
    delete_record(&site.dir.path().join("store.sqlite"), deleted);

    exporter.run_once().expect("next cycle");
    assert_eq!(
        exporter.audit_chain_finding(),
        Some(AuditChainBreak::Gap {
            expected: deleted,
            found: head,
        })
    );
}

#[test]
fn a_broken_chain_is_reported_while_export_carries_on() {
    let site = Site::new();
    let store = site.open_store();
    seed_project_and_task(&store);
    add_session(&store, "session-1");
    let receiver = FakeReceiver::listen(site.port, Vec::new());
    let exporter = site.exporter(Arc::clone(&store));
    exporter.run_once().expect("export");
    let edited = store.latest_event_sequence().expect("latest sequence");
    forge_payload(&site.dir.path().join("store.sqlite"), edited);
    add_session(&store, "session-2");

    assert_eq!(exporter.run_once().expect("next cycle"), Step::Acked(1));

    assert_eq!(
        exporter.audit_chain_finding(),
        Some(AuditChainBreak::Hash { sequence: edited })
    );
    assert_eq!(receiver.batches().len(), 2);
}

#[test]
fn edit_to_a_record_retained_across_rotation_is_a_finding_in_the_next_cycle() {
    let site = Site::new();
    let store = site.open_store();
    let (exporter, head, _receiver) = export_then_rotate(&site, &store);
    exporter.run_once().expect("cycle after rotation");
    assert_eq!(exporter.audit_chain_finding(), None);

    forge_payload(&site.dir.path().join("store.sqlite"), head);

    exporter.run_once().expect("next cycle");
    assert_eq!(
        exporter.audit_chain_finding(),
        Some(AuditChainBreak::Hash { sequence: head })
    );
    assert!(matches!(
        store.rotate_audit_chain(head),
        Err(StoreError::AuditChain(_))
    ));
}

#[test]
fn deleted_record_retained_across_rotation_is_a_finding_in_the_next_cycle() {
    let site = Site::new();
    let store = site.open_store();
    let (exporter, head, _receiver) = export_then_rotate(&site, &store);
    exporter.run_once().expect("cycle after rotation");
    assert_eq!(exporter.audit_chain_finding(), None);

    let deleted = head - 1;
    delete_record(&site.dir.path().join("store.sqlite"), deleted);

    exporter.run_once().expect("next cycle");
    assert_eq!(
        exporter.audit_chain_finding(),
        Some(AuditChainBreak::Gap {
            expected: deleted,
            found: head,
        })
    );
}

#[test]
fn rotation_alone_is_not_a_finding_and_export_continues_past_it() {
    let site = Site::new();
    let store = site.open_store();
    let (exporter, _head, receiver) = export_then_rotate(&site, &store);
    add_session(&store, "session-after-rotation");

    assert_eq!(exporter.run_once().expect("cycle"), Step::Acked(1));

    assert_eq!(exporter.audit_chain_finding(), None);
    assert_eq!(receiver.batches().len(), 2);
}

#[test]
fn verification_read_failure_stops_the_cycle_without_advancing_spool_or_sending() {
    for quarantine in [false, true] {
        let site = Site::new();
        if quarantine {
            set_member(site.dir.path(), "quarantine_poison_rows", json!(true));
        }
        let store = site.open_store();
        let database = site.dir.path().join("store.sqlite");
        seed_project_and_task(&store);
        add_session(&store, "session-1");
        let receiver = FakeReceiver::listen(site.port, Vec::new());
        let exporter = site.exporter(Arc::clone(&store));
        assert!(matches!(
            exporter.run_once().expect("export"),
            Step::Acked(_)
        ));

        // Establish a prior finding before the verification read failure.
        let edited = store.latest_event_sequence().expect("latest sequence");
        forge_payload(&database, edited);
        assert_eq!(exporter.run_once().expect("record finding"), Step::Idle);
        let prior_finding = Some(AuditChainBreak::Hash { sequence: edited });
        assert_eq!(exporter.audit_chain_finding(), prior_finding);

        // Queue a new batch, then break verification reads by renaming audit_chain_anchor.
        add_session(&store, "session-2");
        let cursors_before = read_spool_cursors(&database);
        let batches_before = receiver.batches().len();
        edit_journal(
            &database,
            "ALTER TABLE audit_chain_anchor RENAME TO audit_chain_anchor_away",
        );

        assert!(matches!(exporter.run_once(), Err(ExportError::Store(_))));
        assert_eq!(read_spool_cursors(&database), cursors_before);
        assert_eq!(receiver.batches().len(), batches_before);
        assert_eq!(exporter.audit_chain_finding(), prior_finding);

        // Restore the anchor table so cleanup and any further checks stay valid.
        edit_journal(
            &database,
            "ALTER TABLE audit_chain_anchor_away RENAME TO audit_chain_anchor",
        );
    }
}

#[test]
fn deleting_the_tail_record_yields_a_head_finding() {
    let site = Site::new();
    let store = site.open_store();
    let database = site.dir.path().join("store.sqlite");
    seed_project_and_task(&store);
    add_session(&store, "session-1");
    let _receiver = FakeReceiver::listen(site.port, Vec::new());
    let exporter = site.exporter(Arc::clone(&store));
    exporter.run_once().expect("export");
    assert_eq!(exporter.audit_chain_finding(), None);

    let head = store.latest_event_sequence().expect("latest sequence");
    delete_record(&database, head);

    assert_eq!(exporter.run_once().expect("next cycle"), Step::Idle);
    assert_eq!(
        exporter.audit_chain_finding(),
        Some(AuditChainBreak::Head {
            expected: head,
            found: head - 1,
        })
    );
}

#[test]
fn restoring_an_edited_payload_clears_the_chain_finding() {
    let site = Site::new();
    let store = site.open_store();
    let database = site.dir.path().join("store.sqlite");
    seed_project_and_task(&store);
    add_session(&store, "session-1");
    let _receiver = FakeReceiver::listen(site.port, Vec::new());
    let exporter = site.exporter(Arc::clone(&store));
    exporter.run_once().expect("export");

    let edited = store.latest_event_sequence().expect("latest sequence");
    let original = read_payload(&database, edited);
    forge_payload(&database, edited);
    exporter.run_once().expect("detect break");
    assert_eq!(
        exporter.audit_chain_finding(),
        Some(AuditChainBreak::Hash { sequence: edited })
    );

    restore_payload(&database, edited, &original);
    exporter.run_once().expect("detect recovery");
    assert_eq!(exporter.audit_chain_finding(), None);
}

#[cfg(unix)]
#[test]
fn key_file_readable_by_others_refuses_start_without_arming_the_spool() {
    use std::os::unix::fs::PermissionsExt;

    let site = Site::new();
    std::fs::set_permissions(
        site.dir.path().join(KEY_FILE),
        std::fs::Permissions::from_mode(0o644),
    )
    .expect("loosen key permissions");
    let store = site.open_store();
    seed_project_and_task(&store);
    add_session(&store, "session-1");
    let through = store.latest_event_sequence().expect("latest sequence");
    let config = siem_export::load_config(site.dir.path())
        .expect("config readable")
        .expect("export enabled");

    assert!(matches!(
        Exporter::new(Arc::clone(&store), config),
        Err(ExportError::KeyFile(_))
    ));
    store
        .rotate_audit_chain(through)
        .expect("rotation stays open after a refused start");
}

#[test]
fn disabled_export_reads_no_key_and_starts_no_worker() {
    let dir = tempfile::tempdir().expect("temporary data directory");
    write_config(dir.path(), 9, &dir.path().join(KEY_FILE), false);
    assert!(siem_export::load_config(dir.path())
        .expect("config readable")
        .is_none());
    let store = Arc::new(SqliteStore::new(&dir.path().join("store.sqlite")).expect("open store"));
    let started = siem_export::start(store, dir.path(), Diagnostics::stderr()).expect("start");
    assert!(started.worker.is_none());
}

#[test]
fn export_disabled_by_a_file_holding_only_the_switch_starts_no_worker() {
    let dir = tempfile::tempdir().expect("temporary data directory");
    std::fs::write(dir.path().join(CONFIG_FILE), r#"{"enabled": false}"#)
        .expect("write siem-export.json");
    assert!(siem_export::load_config(dir.path())
        .expect("config readable")
        .is_none());
    let store = Arc::new(SqliteStore::new(&dir.path().join("store.sqlite")).expect("open store"));
    let started = siem_export::start(store, dir.path(), Diagnostics::stderr()).expect("start");
    assert!(started.worker.is_none());
}

#[test]
fn enabled_file_missing_its_endpoint_is_refused() {
    let dir = tempfile::tempdir().expect("temporary data directory");
    std::fs::write(dir.path().join(CONFIG_FILE), r#"{"enabled": true}"#)
        .expect("write siem-export.json");
    assert!(matches!(
        siem_export::load_config(dir.path()),
        Err(ExportError::Config(_))
    ));
}

#[test]
fn a_missing_config_holds_no_delivery() {
    let dir = tempfile::tempdir().expect("temporary data directory");
    let store = open_store_in(dir.path());
    assert_eq!(siem_export::delivery_sink_ready(&store, dir.path()), Ok(()));
}

#[test]
fn a_disabled_sink_holds_no_delivery_even_when_marked_required() {
    let site = Site::new();
    write_config(
        site.dir.path(),
        site.port,
        &site.dir.path().join(KEY_FILE),
        false,
    );
    set_required(site.dir.path(), true);
    assert_eq!(
        siem_export::delivery_sink_ready(&site.open_store(), site.dir.path()),
        Ok(())
    );
}

#[test]
fn a_sink_that_is_not_required_holds_no_delivery_before_the_spool_is_armed() {
    let site = Site::new();
    assert_eq!(
        siem_export::delivery_sink_ready(&site.open_store(), site.dir.path()),
        Ok(())
    );
}

#[test]
fn a_required_sink_holds_delivery_until_the_exporter_arms_the_spool() {
    let site = Site::new();
    set_required(site.dir.path(), true);
    let store = site.open_store();
    assert_eq!(
        siem_export::delivery_sink_ready(&store, site.dir.path()),
        Err(SinkUnavailable::NotArmed)
    );
    let _exporter = site.exporter(Arc::clone(&store));
    assert_eq!(
        siem_export::delivery_sink_ready(&store, site.dir.path()),
        Ok(())
    );
}

#[test]
fn a_required_sink_is_not_held_by_an_unreachable_receiver() {
    let site = Site::new();
    set_required(site.dir.path(), true);
    let store = site.open_store();
    let _exporter = site.exporter(Arc::clone(&store));
    // Nothing listens on the reserved port, so any reachability check would fail here.
    assert_eq!(
        siem_export::delivery_sink_ready(&store, site.dir.path()),
        Ok(())
    );
}

#[test]
fn a_required_sink_holds_delivery_when_the_store_refuses_the_spool_probe() {
    let site = Site::new();
    set_required(site.dir.path(), true);
    let store = site.open_store();
    let _exporter = site.exporter(Arc::clone(&store));
    refuse_spool_inserts(&site.dir.path().join("store.sqlite"));
    assert_eq!(
        siem_export::delivery_sink_commit_ready(&store, site.dir.path()),
        Err(SinkUnavailable::NotWritable)
    );
}

#[test]
fn the_read_only_check_passes_while_the_commit_check_refuses_the_store() {
    let site = Site::new();
    set_required(site.dir.path(), true);
    let store = site.open_store();
    let _exporter = site.exporter(Arc::clone(&store));
    refuse_spool_inserts(&site.dir.path().join("store.sqlite"));
    assert_eq!(
        siem_export::delivery_sink_ready(&store, site.dir.path()),
        Ok(())
    );
    assert_eq!(
        siem_export::delivery_sink_commit_ready(&store, site.dir.path()),
        Err(SinkUnavailable::NotWritable)
    );
}

#[test]
fn an_unparseable_config_holds_delivery_as_unknown_before_the_spool_is_armed() {
    let site = Site::new();
    std::fs::write(site.dir.path().join(CONFIG_FILE), "{ not json")
        .expect("write siem-export.json");
    assert_eq!(
        siem_export::delivery_sink_ready(&site.open_store(), site.dir.path()),
        Err(SinkUnavailable::ConfigUnknown)
    );
}

#[test]
fn a_config_that_cannot_be_read_holds_delivery_as_unknown() {
    let site = Site::new();
    let path = site.dir.path().join(CONFIG_FILE);
    std::fs::remove_file(&path).expect("remove siem-export.json");
    std::fs::create_dir(&path).expect("make the config path unreadable");
    assert_eq!(
        siem_export::delivery_sink_ready(&site.open_store(), site.dir.path()),
        Err(SinkUnavailable::ConfigUnknown)
    );
}

#[test]
fn an_invalid_required_value_holds_delivery_as_unknown_while_export_is_on() {
    let site = Site::new();
    set_member(site.dir.path(), "required", Value::Null);
    assert_eq!(
        siem_export::delivery_sink_ready(&site.open_store(), site.dir.path()),
        Err(SinkUnavailable::ConfigUnknown)
    );
}

#[test]
fn a_disabled_file_with_an_invalid_required_value_starts_and_holds_nothing() {
    let dir = tempfile::tempdir().expect("temporary data directory");
    std::fs::write(
        dir.path().join(CONFIG_FILE),
        r#"{"enabled": false, "required": "maybe"}"#,
    )
    .expect("write siem-export.json");
    assert!(siem_export::load_config(dir.path())
        .expect("disabled file starts the daemon")
        .is_none());
    assert_eq!(
        siem_export::delivery_sink_ready(&open_store_in(dir.path()), dir.path()),
        Ok(())
    );
}

#[test]
fn a_repeated_enabled_key_holds_delivery_as_unknown() {
    let dir = tempfile::tempdir().expect("temporary data directory");
    std::fs::write(
        dir.path().join(CONFIG_FILE),
        r#"{"enabled": true, "enabled": false, "required": true}"#,
    )
    .expect("write siem-export.json");
    assert_eq!(
        siem_export::delivery_sink_ready(&open_store_in(dir.path()), dir.path()),
        Err(SinkUnavailable::ConfigUnknown)
    );
}

#[test]
fn a_repeated_required_key_holds_delivery_as_unknown_while_export_is_on() {
    let dir = tempfile::tempdir().expect("temporary data directory");
    std::fs::write(
        dir.path().join(CONFIG_FILE),
        r#"{"enabled": true, "required": true, "required": false}"#,
    )
    .expect("write siem-export.json");
    assert_eq!(
        siem_export::delivery_sink_ready(&open_store_in(dir.path()), dir.path()),
        Err(SinkUnavailable::ConfigUnknown)
    );
}

#[test]
fn a_repeated_required_key_is_ignored_while_export_is_off() {
    let dir = tempfile::tempdir().expect("temporary data directory");
    std::fs::write(
        dir.path().join(CONFIG_FILE),
        r#"{"enabled": false, "required": true, "required": false}"#,
    )
    .expect("write siem-export.json");
    assert_eq!(
        siem_export::delivery_sink_ready(&open_store_in(dir.path()), dir.path()),
        Ok(())
    );
}

#[test]
fn required_is_read_from_the_config_file() {
    let site = Site::new();
    set_required(site.dir.path(), true);
    let config = siem_export::load_config(site.dir.path())
        .expect("config readable")
        .expect("export enabled");
    assert!(config.required);
}

fn open_store_in(dir: &Path) -> Arc<SqliteStore> {
    Arc::new(SqliteStore::new(&dir.join("store.sqlite")).expect("open store"))
}

fn set_required(data_dir: &Path, required: bool) {
    set_member(data_dir, "required", json!(required));
}

fn set_member(data_dir: &Path, key: &str, value: Value) {
    let path = data_dir.join(CONFIG_FILE);
    let mut config: Value =
        serde_json::from_slice(&std::fs::read(&path).expect("read siem-export.json"))
            .expect("siem-export.json is JSON");
    config[key] = value;
    std::fs::write(&path, config.to_string()).expect("write siem-export.json");
}

fn refuse_spool_inserts(database: &Path) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    runtime.block_on(async {
        let options = SqliteConnectOptions::new().filename(database);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .expect("second connection");
        sqlx::query(
            "CREATE TRIGGER refuse_spool_inserts BEFORE INSERT ON siem_spool \
             BEGIN SELECT RAISE(ABORT, 'read only'); END",
        )
        .execute(&mut connection)
        .await
        .expect("create the insert refusal");
    });
}

struct Site {
    dir: TempDir,
    port: u16,
}

impl Site {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("temporary data directory");
        let key_path = dir.path().join(KEY_FILE);
        create_private_file(&key_path).expect("create private key file");
        std::fs::write(&key_path, STANDARD.encode(SEED)).expect("write signing seed");
        let port = reserve_port();
        write_config(dir.path(), port, &key_path, true);
        Self { dir, port }
    }

    fn open_store(&self) -> Arc<SqliteStore> {
        Arc::new(SqliteStore::new(&self.dir.path().join("store.sqlite")).expect("open store"))
    }

    fn exporter(&self, store: Arc<SqliteStore>) -> Exporter {
        let config = siem_export::load_config(self.dir.path())
            .expect("config readable")
            .expect("export enabled");
        Exporter::new(store, config).expect("exporter starts")
    }
}

fn reserve_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("reserve loopback port")
        .local_addr()
        .expect("reserved address")
        .port()
}

fn write_config(data_dir: &Path, port: u16, key_path: &Path, enabled: bool) {
    let config = json!({
        "enabled": enabled,
        "endpoint": format!("http://127.0.0.1:{port}/v1/ingest/audit-batches"),
        "signing_principal_id": "firstmate-test",
        "signing_key_id": "ed25519-test-1",
        "key_path": key_path.to_str().expect("UTF-8 key path"),
        "home": {
            "home_id": HOME_ID,
            "timezone": "UTC",
            "user_id": USER_ID,
            "identity_source": "github_login",
            "role": "firstmate",
        },
    });
    std::fs::write(data_dir.join(CONFIG_FILE), config.to_string()).expect("write siem-export.json");
}

fn task_contract() -> TaskContract {
    TaskContract {
        id: TASK.into(),
        project_id: "project-1".into(),
        parent_id: None,
        objective: "export audit events".into(),
        kind: TaskKind::Implement,
        agent: "codex".into(),
        dependencies: Vec::new(),
        verification: VerificationPolicy::None,
        delivery: DeliveryPolicy::LocalReview,
        autonomy: AutonomyPolicy::WorkspaceWrites,
        max_retries: 0,
        max_repairs: 0,
        model_selection: None,
        permission: Default::default(),
        work_item: None,
        execution_target: Some(orchestrator_core::contract::ExecutionTarget::Local),
        title: None,
    }
}

fn assignment_for(contract: &TaskContract) -> TaskAssignment {
    TaskAssignment::provisional(
        AssignmentProfile::Standard,
        contract,
        "1111111111111111111111111111111111111111",
    )
    .expect("provisional standard assignment")
}

fn seed_project_and_task(store: &SqliteStore) {
    store
        .register_project(&Project {
            id: "project-1".into(),
            root_path: "/repo".into(),
            settings: json!({}),
        })
        .expect("register project");
    let contract = task_contract();
    store
        .create(&contract, &assignment_for(&contract))
        .expect("create task");
    store
        .transition(TASK, TaskEvent::Admit)
        .expect("admit task");
    store
        .add_attempt(
            TASK,
            &Attempt {
                id: "attempt-1".into(),
                task_id: TASK.into(),
                attempt_number: 1,
                state: AttemptState::Pending,
                failure_reason: None,
                summary: None,
                changed_files: None,
            },
        )
        .expect("add attempt");
    store
        .transition(TASK, TaskEvent::ExecutionStarted)
        .expect("start execution");
    store
        .update_attempt_state(TASK, "attempt-1", AttemptState::Running)
        .expect("run attempt");
}

fn add_session(store: &SqliteStore, session_id: &str) {
    add_session_to(store, TASK, "attempt-1", session_id);
}

fn seed_task_with_empty_agent(store: &SqliteStore, database: &Path) {
    let contract = TaskContract {
        id: POISON_TASK.into(),
        ..task_contract()
    };
    store
        .create(&contract, &assignment_for(&contract))
        .expect("create task");
    store
        .transition(POISON_TASK, TaskEvent::Admit)
        .expect("admit task");
    store
        .add_attempt(
            POISON_TASK,
            &Attempt {
                id: "poison-attempt".into(),
                task_id: POISON_TASK.into(),
                attempt_number: 1,
                state: AttemptState::Pending,
                failure_reason: None,
                summary: None,
                changed_files: None,
            },
        )
        .expect("add attempt");
    store
        .transition(POISON_TASK, TaskEvent::ExecutionStarted)
        .expect("start execution");
    set_stored_agent(database, POISON_TASK, "");
}

/// Exports three sessions, then rotates the audit chain so the last two records are retained. Returns
/// the exporter, the head sequence, and the receiver that must outlive the test.
fn export_then_rotate(site: &Site, store: &Arc<SqliteStore>) -> (Exporter, i64, FakeReceiver) {
    seed_project_and_task(store);
    for index in 0..3 {
        add_session(store, &format!("session-{index}"));
    }
    let receiver = FakeReceiver::listen(site.port, Vec::new());
    let exporter = site.exporter(Arc::clone(store));
    exporter.run_once().expect("export");
    let head = store.latest_event_sequence().expect("latest sequence");
    store
        .rotate_audit_chain(head - 2)
        .expect("rotate through the exported records");
    (exporter, head, receiver)
}

fn forge_payload(database: &Path, sequence: i64) {
    let statement = format!(
        "UPDATE durable_events SET payload = '{{\"forged\":true}}' WHERE sequence = {sequence}"
    );
    edit_journal(database, &statement);
}

fn delete_record(database: &Path, sequence: i64) {
    let statement = format!("DELETE FROM durable_events WHERE sequence = {sequence}");
    edit_journal(database, &statement);
}

fn read_payload(database: &Path, sequence: i64) -> String {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    runtime.block_on(async {
        let options = SqliteConnectOptions::new().filename(database);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .expect("second connection");
        sqlx::query_scalar("SELECT payload FROM durable_events WHERE sequence = ?")
            .bind(sequence)
            .fetch_one(&mut connection)
            .await
            .expect("read payload")
    })
}

fn restore_payload(database: &Path, sequence: i64, payload: &str) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    runtime.block_on(async {
        let options = SqliteConnectOptions::new().filename(database);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .expect("second connection");
        sqlx::query("UPDATE durable_events SET payload = ? WHERE sequence = ?")
            .bind(payload)
            .bind(sequence)
            .execute(&mut connection)
            .await
            .expect("restore payload");
    });
}

fn read_spool_cursors(database: &Path) -> (i64, i64, i64) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    runtime.block_on(async {
        let options = SqliteConnectOptions::new().filename(database);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .expect("second connection");
        sqlx::query_as(
            "SELECT projected_through, next_seq, acked_seq FROM siem_export_state WHERE id = 1",
        )
        .fetch_one(&mut connection)
        .await
        .expect("read spool cursors")
    })
}

/// Edits `durable_events` on a second connection, the way an out-of-process editor would. Every
/// statement passed in is built in this file from literals and a sequence number.
fn edit_journal(database: &Path, statement: &str) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    runtime.block_on(async {
        let options = SqliteConnectOptions::new().filename(database);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .expect("second connection");
        sqlx::query(sqlx::AssertSqlSafe(statement.to_owned()))
            .execute(&mut connection)
            .await
            .expect("edit the journal");
    });
}

fn set_stored_agent(database: &Path, task_id: &str, agent: &str) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    runtime.block_on(async {
        let options = SqliteConnectOptions::new().filename(database);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .expect("second connection");
        sqlx::query(
            "UPDATE tasks SET contract_json = json_set(contract_json, '$.agent', ?) WHERE id = ?",
        )
        .bind(agent)
        .bind(task_id)
        .execute(&mut connection)
        .await
        .expect("set the stored agent");
    });
}

fn add_session_to(store: &SqliteStore, task_id: &str, attempt_id: &str, session_id: &str) {
    store
        .add_session(
            task_id,
            &Session {
                id: session_id.into(),
                attempt_id: attempt_id.into(),
                adapter: "codex".into(),
                state: SessionState::Spawning,
            },
        )
        .expect("add session");
}

#[derive(Clone, Copy)]
enum Reply {
    Accept,
    Retryable,
    Unavailable,
    Overloaded,
    Redirect(u16),
}

struct FakeReceiver {
    port: u16,
    bodies: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl FakeReceiver {
    fn listen(port: u16, replies: Vec<Reply>) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", port)).expect("bind fake receiver");
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let shared = Arc::clone(&bodies);
        let mut replies = VecDeque::from(replies);
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let reply = replies.pop_front().unwrap_or(Reply::Accept);
                serve(stream, reply, &shared);
            }
        });
        Self { port, bodies }
    }

    fn batches(&self) -> Vec<Vec<u8>> {
        self.bodies.lock().expect("received bodies").clone()
    }
}

fn serve(stream: TcpStream, reply: Reply, bodies: &Mutex<Vec<Vec<u8>>>) {
    let mut reader = BufReader::new(stream);
    let body = read_request_body(&mut reader);
    bodies.lock().expect("received bodies").push(body.clone());
    let (status, extra_headers, payload) = match reply {
        Reply::Accept => ("200 OK", String::new(), receipt(&body, "accepted")),
        Reply::Retryable => ("200 OK", String::new(), receipt(&body, "retryable")),
        Reply::Unavailable => (
            "503 Service Unavailable",
            "Retry-After: 30\r\n".to_owned(),
            Vec::new(),
        ),
        Reply::Overloaded => (
            "503 Service Unavailable",
            "Retry-After: 9999\r\n".to_owned(),
            Vec::new(),
        ),
        Reply::Redirect(port) => (
            "307 Temporary Redirect",
            format!("Location: http://127.0.0.1:{port}/v1/ingest/audit-batches\r\n"),
            Vec::new(),
        ),
    };
    let head = format!(
        "HTTP/1.1 {status}\r\n{extra_headers}Content-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n",
        payload.len()
    );
    let mut stream = reader.into_inner();
    stream
        .write_all(head.as_bytes())
        .expect("write response head");
    stream.write_all(&payload).expect("write response body");
}

fn read_request_body(reader: &mut BufReader<TcpStream>) -> Vec<u8> {
    let mut request_line = String::new();
    reader.read_line(&mut request_line).expect("request line");
    let mut content_length = None;
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).expect("header line");
        let header = header.trim_end();
        if header.is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                content_length = Some(
                    value
                        .trim()
                        .parse::<usize>()
                        .expect("numeric Content-Length"),
                );
            }
        }
    }
    let mut body = vec![0; content_length.expect("Content-Length header")];
    reader.read_exact(&mut body).expect("request body");
    body
}

/// Builds the receipt a conforming receiver returns, with `result` for every record. The checksum
/// covers the canonical members, written out by hand so the test does not depend on map ordering.
fn receipt(batch: &[u8], result: &str) -> Vec<u8> {
    let (payload, _signature) = signing_payload(batch).expect("unsigned batch payload");
    let results: Vec<String> = event_ids(batch)
        .iter()
        .map(|event_id| {
            format!(
                r#"{{"event_id":{},"result":{}}}"#,
                quoted(event_id),
                quoted(result)
            )
        })
        .collect();
    let members = format!(
        r#"{{"batch_id":{},"batch_sha256":{},"results":[{}],"schema":{}}}"#,
        quoted(&batch_id(batch)),
        quoted(&sha256_hex(&payload)),
        results.join(","),
        quoted(RECEIPT_SCHEMA),
    );
    let mut document: Value = serde_json::from_str(&members).expect("receipt members");
    document["receipt_sha256"] = json!(sha256_hex(members.as_bytes()));
    serde_json::to_vec(&document).expect("receipt JSON")
}

fn quoted(text: &str) -> String {
    serde_json::to_string(text).expect("JSON string")
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn batch_value(body: &[u8]) -> Value {
    serde_json::from_slice(body).expect("batch JSON")
}

fn batch_id(body: &[u8]) -> String {
    batch_value(body)["batch_id"]
        .as_str()
        .expect("batch_id")
        .to_owned()
}

fn events(body: &[u8]) -> Vec<Value> {
    batch_value(body)["events"]
        .as_array()
        .expect("events array")
        .clone()
}

fn event_ids(body: &[u8]) -> Vec<String> {
    events(body)
        .iter()
        .map(|event| {
            event["lineage"]["event_id"]
                .as_str()
                .expect("event_id")
                .to_owned()
        })
        .collect()
}

fn event_seqs(body: &[u8]) -> Vec<u64> {
    events(body)
        .iter()
        .map(|event| event["lineage"]["seq"].as_u64().expect("seq"))
        .collect()
}

fn aec_fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/audit-envelope/fixtures/aec-v1.0.0")
}

fn vendored_schema(relative: &str) -> Value {
    let bytes = std::fs::read(aec_fixtures().join(relative)).expect("vendored schema readable");
    serde_json::from_slice(&bytes).expect("vendored schema is JSON")
}

fn batch_validator() -> Validator {
    let registry = Registry::new()
        .add(
            "urn:motif:audit-event-contracts:siem-event:v1",
            vendored_schema("schemas/v1/event.schema.json"),
        )
        .expect("register siem event schema")
        .add(
            "urn:motif:audit-event-contracts:application-cloud-event:v1",
            vendored_schema("schemas/application-cloud/v1/event.schema.json"),
        )
        .expect("register application-cloud event schema")
        .prepare()
        .expect("prepare schema registry");
    jsonschema::options()
        .with_draft(Draft::Draft202012)
        .should_validate_formats(true)
        .with_registry(&registry)
        .build(&vendored_schema("schemas/batch/v2/batch.schema.json"))
        .expect("signed-batch v2 schema compiles")
}

#[test]
fn an_enabled_export_hands_back_the_identity_its_worker_carries() {
    let dir = tempfile::tempdir().expect("temporary data directory");
    let key_path = dir.path().join(KEY_FILE);
    create_private_file(&key_path).expect("create signing key");
    std::fs::write(&key_path, STANDARD.encode(SEED)).expect("write signing key");
    write_config(dir.path(), 9, &key_path, true);
    let store = Arc::new(SqliteStore::new(&dir.path().join("store.sqlite")).expect("open store"));
    let started = siem_export::start(store, dir.path(), Diagnostics::stderr()).expect("start");
    assert!(started.worker.is_some());
    assert_eq!(started.user_id.as_deref(), Some(USER_ID));
}
