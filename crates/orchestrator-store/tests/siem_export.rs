//! SIEM export against a loopback fake receiver: offline spooling, resend after a 503 or a refused
//! receipt, batch schema and signature checks, the rotation guard, and the disabled-by-default
//! contract.

use std::collections::{BTreeSet, VecDeque};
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
use orchestrator_core::approval::{
    Actor, ApprovalAction, ApprovalActionKind, ApprovalError, ApproverAllowlist, ParameterDigest,
};
use orchestrator_core::assignment_profile::{AssignmentProfile, TaskAssignment};
use orchestrator_core::authorization::ActionKind;
use orchestrator_core::contract::{
    AutonomyPolicy, DeliveryPolicy, TaskContract, TaskKind, VerificationPolicy,
};
use orchestrator_core::records::Project;
use orchestrator_core::supervision::MonitoringMode;
use orchestrator_core::task::{Attempt, AttemptState, Session, SessionState, TaskEvent};
use orchestrator_core::workstream::Workstream;
use orchestrator_diagnostics::Diagnostics;
use orchestrator_private_fs::create_private_file;
use orchestrator_store::audit_batch::{signing_payload, verify_signed_batch};
use orchestrator_store::audit_identity::LOCAL_USER;
use orchestrator_store::siem_export::{
    self, ExportError, Exporter, SinkUnavailable, Step, CONFIG_FILE,
};
use orchestrator_store::task_timeline;
use orchestrator_store::{
    AssumedKeyRows, AuditChainBreak, NewWakeRecord, ReplacementTask, SqliteStore, Store,
    StoreError, TaskReplacement, WakeKind,
};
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
const ROTATED_SEED: [u8; 32] = [9; 32];
const ROTATED_KEY_FILE: &str = "siem-signing-rotated.key";
const RECEIPT_SCHEMA: &str = "motif.audit.signed-batch-receipt/v2";
const RETRY_AFTER: Step = Step::RetryAfter(Duration::from_secs(30));
const POISON_TASK: &str = "task-poison";
const KEY_ID: &str = "ed25519-test-1";
const ROTATED_KEY_ID: &str = "ed25519-test-2";
const ACTIVITY_KINDS: [&str; 14] = [
    "session.created",
    "session.state_changed",
    "session.relaunch_requested",
    "cancellation.owner_manually_released",
    "tool.call_started",
    "tool.call_finished",
    "approval.requested",
    "approval.approved",
    "approval.rejected",
    "approval.superseded",
    "approval.refused",
    "policy.changed",
    "task.stalled",
    "task.relaunch_requested",
];

const REPLACEMENT_TASK: &str = "task-2";
const WORKSTREAM: &str = "w1";
const LOCAL_PATH: &str = "/Users/synthetic-jane/private/payroll";
const USERNAME: &str = "synthetic-jane";
// Synthetic sensitive content. Not credential-shaped, so secret scanners ignore it.
const PROMPT: &str = "SYNTH-PROMPT-quarterly-payout-memo-4471";
const TITLE: &str = "SYNTH-TITLE-vendor-bank-details-9130";
const TOOL_NAME: &str = "SYNTH-TOOL-shell-exec-2208";
const TOOL_ARGS: &str = "SYNTH-ARGS-curl-with-header-ab12cd34";
const TOKEN: &str = "SYNTH-TOKEN-7f3a9c2e1b5d";
const PR_BODY: &str = "SYNTH-PRBODY-rollback-plan-3319";
const FILE_CONTENTS: &str = "SYNTH-FILE-account-number-55577";
const MODEL_OUTPUT: &str = "SYNTH-OUTPUT-customer-insolvent-7782";
const NOTICE: &str = "SYNTH-NOTICE-run-over-time-limit-6021";
const NOTE: &str = "SYNTH-NOTE-execution-policy-changed-5150";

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
fn mixed_profile_batch_is_acknowledged_and_verifies_under_the_configured_key() {
    let site = Site::new();
    let store = site.open_store();
    seed_project_and_task(&store);
    add_session(&store, "session-1");
    request_and_approve_delivery(&store);
    let receiver = FakeReceiver::listen(site.port, Vec::new());
    let exporter = site.exporter(store);
    let step = exporter.run_once().expect("send mixed-profile batch");
    let body = receiver.batches().remove(0);
    let batch_events = events(&body);
    assert!(
        matches!(step, Step::Acked(acked) if acked == batch_events.len()),
        "{step:?} does not acknowledge the {} events in the batch",
        batch_events.len()
    );
    let schemas: Vec<&str> = batch_events
        .iter()
        .map(|event| event["schema"].as_str().expect("event schema"))
        .collect();
    assert!(schemas.contains(&"mcao.siem.event/v1"), "{schemas:?}");
    assert!(schemas.contains(&"mcao.siem.event/v2"), "{schemas:?}");
    batch_validator()
        .validate(&batch_value(&body))
        .expect("mixed-profile batch matches the vendored signed-batch v2 schema");
    let verifying_key: VerifyingKey = SigningKey::from_bytes(&SEED).verifying_key();
    verify_signed_batch(&body, &verifying_key)
        .expect("mixed-profile batch verifies under the configured key");
    let seqs: Vec<u64> = (0..batch_events.len() as u64).collect();
    assert_eq!(event_seqs(&body), seqs);
    assert_eq!(exporter.run_once().expect("drained spool"), Step::Idle);
}

#[test]
fn a_refused_decision_reaches_the_receiver_as_an_exported_rejection_naming_its_actor() {
    const CANDIDATE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let site = Site::new();
    let store = site.open_store();
    seed_project_and_task(&store);
    let allowlist = ApproverAllowlist::new("user-1", ["reviewer-1"]).expect("approver allowlist");
    let agent = Actor::Agent("agent-1".into());
    let delivery = ApprovalAction::new(
        ApprovalActionKind::Delivery(ActionKind::LocalReviewMerge),
        ParameterDigest::from_sha256([7; 32]),
        CANDIDATE,
        TASK,
    )
    .expect("valid delivery action");
    let policy_change = ApprovalAction::new(
        ApprovalActionKind::PolicyChange,
        ParameterDigest::from_sha256([8; 32]),
        CANDIDATE,
        TASK,
    )
    .expect("valid policy change action");
    store
        .request_approval("approval-1", &delivery, &agent, &allowlist)
        .expect("agent requests delivery");
    assert!(matches!(
        store.approve_approval("approval-1", &agent, &allowlist),
        Err(ApprovalError::UnauthorizedActor { .. })
    ));
    assert!(matches!(
        store.reject_approval("approval-1", &Actor::User("mallory".into()), &allowlist),
        Err(ApprovalError::UnauthorizedActor { .. })
    ));
    assert!(matches!(
        store.request_approval("policy-1", &policy_change, &agent, &allowlist),
        Err(ApprovalError::UnauthorizedPolicyChange { .. })
    ));

    let receiver = FakeReceiver::listen(site.port, Vec::new());
    let exporter = site.exporter(Arc::clone(&store));
    loop {
        match exporter.run_once().expect("export the spool") {
            Step::Idle => break,
            Step::Acked(_) => {}
            other => panic!("export stopped before the spool drained: {other:?}"),
        }
    }
    let exported: Vec<Value> = receiver
        .batches()
        .iter()
        .flat_map(|body| events(body))
        .collect();
    let refusals: Vec<&Value> = exported
        .iter()
        .filter(|event| event["data"]["event"] == "approval.refused")
        .collect();
    assert_eq!(refusals.len(), 3, "{exported:#?}");
    for refusal in &refusals {
        assert_eq!(refusal["data"]["outcome"], "rejected");
        assert_eq!(refusal["data"]["scope"], "task");
        assert_eq!(refusal["data"]["task_id"], TASK);
    }
    let actors: Vec<Value> = refusals
        .iter()
        .map(|refusal| refusal["data"]["actor"].clone())
        .collect();
    assert_eq!(
        actors,
        vec![
            json!({ "type": "agent", "id": "agent-1" }),
            json!({ "type": "system", "id": "mcao-daemon" }),
            json!({ "type": "agent", "id": "agent-1" }),
        ]
    );
    let reasons: Vec<String> = task_timeline(&store, TASK)
        .expect("task timeline")
        .into_iter()
        .filter(|entry| entry.kind == "approval.refused")
        .map(|entry| {
            entry.detail["reason"]
                .as_str()
                .expect("refusal reason")
                .to_owned()
        })
        .collect();
    assert_eq!(
        reasons,
        [
            "agent_cannot_decide",
            "unauthorized_actor",
            "unauthorized_policy_change"
        ]
    );
    let received = String::from_utf8(receiver.batches().concat()).expect("UTF-8 batches");
    assert!(
        !received.contains("mallory"),
        "a raw approver name reached the receiver"
    );
}

/// Requests and approves one delivery on TASK, so the spool carries task-scoped approval events.
fn request_and_approve_delivery(store: &SqliteStore) {
    const CANDIDATE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let action = ApprovalAction::new(
        ApprovalActionKind::Delivery(ActionKind::LocalReviewMerge),
        ParameterDigest::from_sha256([7; 32]),
        CANDIDATE,
        TASK,
    )
    .expect("valid delivery action");
    let allowlist = ApproverAllowlist::new("user-1", ["reviewer-1"]).expect("approver allowlist");
    store
        .request_approval(
            "approval-1",
            &action,
            &Actor::Agent("agent-1".into()),
            &allowlist,
        )
        .expect("request approval");
    store
        .approve_approval("approval-1", &Actor::User("user-1".into()), &allowlist)
        .expect("approve");
}

/// Synthetic sensitive content is planted into each field a user or agent sets on the audit path:
/// the prompt and title, the tool name and arguments, a token, a PR body, file contents, model
/// output, a local path with a username, the wake notice and the replacement note. None may reach
/// the receiver, in any attempt. The batch is resent after a retryable and a rejected receipt,
/// each time through a restarted store and exporter, so every resend replays the spool.
#[test]
fn synthetic_sensitive_content_never_reaches_the_receiver_on_any_attempt() {
    const CANDIDATE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let site = Site::new();
    let store = site.open_store();
    seed_task_on_project(&store, LOCAL_PATH, &sensitive_contract(TASK));
    add_session(&store, "session-1");
    store
        .record_tool_call_started(TASK, "session-1", "tool-1", TOOL_NAME, TOOL_ARGS)
        .expect("start tool call");
    store
        .record_tool_call_finished(TASK, "session-1", "tool-1", true, Some(12))
        .expect("finish tool call");

    let allowlist = ApproverAllowlist::new(LOCAL_USER, ["reviewer-1"]).expect("approver allowlist");
    let agent = Actor::Agent("agent-1".into());
    let local_user = Actor::User(LOCAL_USER.into());
    let delivery = ApprovalAction::new(
        ApprovalActionKind::Delivery(ActionKind::LocalReviewMerge),
        ParameterDigest::from_sha256([7; 32]),
        CANDIDATE,
        TASK,
    )
    .expect("valid delivery action");
    let report = ApprovalAction::new(
        ApprovalActionKind::Delivery(ActionKind::ReportPublish),
        ParameterDigest::from_sha256([9; 32]),
        CANDIDATE,
        TASK,
    )
    .expect("valid report action");
    let parameters = json!({
        "body": PR_BODY,
        "destination": LOCAL_PATH,
        "target_ref": TOKEN,
        "file_contents": FILE_CONTENTS,
        "model_output": MODEL_OUTPUT,
    });
    store
        .request_approval_with_parameters("approval-1", &delivery, &agent, &allowlist, &parameters)
        .expect("request delivery approval");
    store
        .approve_approval("approval-1", &local_user, &allowlist)
        .expect("approve delivery");
    // Requesting another action supersedes the approved one.
    store
        .request_approval("approval-2", &report, &agent, &allowlist)
        .expect("request report approval");
    let refused = store.approve_approval("approval-2", &agent, &allowlist);
    assert!(refused.is_err(), "an agent decided an approval");
    store
        .reject_approval("approval-2", &local_user, &allowlist)
        .expect("reject report approval");
    store
        .create_workstream(
            &Workstream::new(WORKSTREAM, "Initiative", "").expect("valid workstream"),
            "user",
        )
        .expect("create workstream");
    let replacement = sensitive_contract(REPLACEMENT_TASK);
    store
        .replace_tasks(TaskReplacement {
            workstream_id: WORKSTREAM.into(),
            objective_id: None,
            cancel: Vec::new(),
            replacements: vec![ReplacementTask {
                assignment: assignment_for(&replacement),
                contract: replacement,
                source_task_id: TASK.into(),
                note: NOTE.into(),
                routed_request: None,
            }],
            orchestrator_proposed: false,
            journal_policy_change: true,
            cloud_queue_limit: 100,
        })
        .expect("replace task policy");
    store
        .record_wake_events(&[stall_wake_record(TASK, NOTICE)], MonitoringMode::On, 1)
        .expect("record stall wake");
    assert_eq!(
        store.get(TASK).expect("stored task").contract.objective,
        PROMPT,
        "the planted prompt is not in the store"
    );

    // The first attempt gets a retryable receipt, the second a rejected one, the third is
    // accepted. Each attempt restarts the store and exporter, so every resend replays the spool.
    let receiver = FakeReceiver::listen(site.port, vec![Reply::Retryable, Reply::Rejected]);
    let exporter = site.exporter(Arc::clone(&store));
    assert!(
        !matches!(exporter.run_once(), Ok(Step::Acked(_))),
        "a retryable receipt was acknowledged"
    );
    drop(exporter);
    drop(store);
    let store = site.open_store();
    let exporter = site.exporter(Arc::clone(&store));
    assert!(
        !matches!(exporter.run_once(), Ok(Step::Acked(_))),
        "a rejected receipt was acknowledged"
    );
    drop(exporter);
    drop(store);
    let store = site.open_store();
    let exporter = site.exporter(store);
    let Step::Acked(acknowledged) = exporter.run_once().expect("replay after restart") else {
        panic!("the replayed records were not acknowledged");
    };
    assert_eq!(exporter.run_once().expect("drained spool"), Step::Idle);

    let bodies = receiver.batches();
    let accepted = receiver.accepted_batches();
    assert_eq!(bodies.len(), 3, "one send per attempt");
    assert_eq!(accepted.len(), 1, "only the last attempt was accepted");
    let replayed = event_ids(&accepted[0]);
    assert_eq!(acknowledged, replayed.len());
    for body in &bodies {
        assert_eq!(
            event_ids(body),
            replayed,
            "a resend changed the stored records"
        );
        let text = String::from_utf8_lossy(body);
        for secret in [
            PROMPT,
            TITLE,
            TOOL_NAME,
            TOOL_ARGS,
            TOKEN,
            PR_BODY,
            FILE_CONTENTS,
            MODEL_OUTPUT,
            NOTICE,
            NOTE,
            LOCAL_PATH,
            USERNAME,
            LOCAL_USER,
        ] {
            assert!(!text.contains(secret), "{secret} reached the receiver");
        }
    }

    let exported = events(&accepted[0]);
    let kinds: BTreeSet<&str> = exported
        .iter()
        .map(|event| event["data"]["event"].as_str().expect("event kind"))
        .collect();
    for kind in [
        "session.created",
        "tool.call_started",
        "tool.call_finished",
        "approval.requested",
        "approval.approved",
        "approval.refused",
        "approval.rejected",
        "policy.changed",
        "task.stalled",
    ] {
        assert!(kinds.contains(kind), "{kind} was not exported");
    }
    for event in &exported {
        let kind = event["data"]["event"].as_str().expect("event kind");
        let task_scoped =
            kind.starts_with("approval.") || matches!(kind, "policy.changed" | "task.stalled");
        let profile = if task_scoped {
            "mcao.siem.event/v2"
        } else {
            "mcao.siem.event/v1"
        };
        assert_eq!(event["schema"], profile, "{kind} is on the wrong profile");
    }
    let approved = exported
        .iter()
        .find(|event| event["data"]["event"] == "approval.approved")
        .expect("approval.approved");
    assert_eq!(approved["data"]["actor"]["type"], "user");
    assert_eq!(approved["data"]["actor"]["id"], USER_ID);

    // Journal and envelope agree event for event: each activity row of these tasks reaches the
    // receiver exactly once, and no other row does (DPES-739).
    let database = site.dir.path().join("store.sqlite");
    let journaled: BTreeSet<String> = journal_rows(&database, TASK, REPLACEMENT_TASK)
        .into_iter()
        .filter(|(kind, _)| ACTIVITY_KINDS.contains(&kind.as_str()))
        .map(|(_, event_id)| event_id)
        .collect();
    let delivered = event_ids(&accepted[0]);
    assert_eq!(
        delivered.len(),
        journaled.len(),
        "an activity row was dropped or sent twice"
    );
    assert_eq!(
        delivered.into_iter().collect::<BTreeSet<String>>(),
        journaled
    );
}

#[test]
fn session_less_relaunch_exports_with_journal_event_id_task_scope_and_requester() {
    let site = Site::new();
    let store = site.open_store();
    seed_project_and_task(&store);
    store
        .transition(TASK, TaskEvent::ExecutionFailed)
        .expect("fail session-less attempt");
    store
        .transition(TASK, TaskEvent::RetryRequested)
        .expect("retry session-less attempt");

    let receiver = FakeReceiver::listen(site.port, vec![Reply::Accept]);
    let exporter = site.exporter(store);
    assert_eq!(exporter.run_once().expect("export relaunch"), Step::Acked(1));

    let accepted = receiver.batches();
    assert_eq!(accepted.len(), 1);
    let exported = events(&accepted[0]);
    assert_eq!(exported.len(), 1);
    let relaunch = &exported[0];
    let database = site.dir.path().join("store.sqlite");
    let journal_id = journal_rows(&database, TASK, TASK)
        .into_iter()
        .find(|(kind, _)| kind == "task.relaunch_requested")
        .map(|(_, id)| id)
        .expect("task.relaunch_requested journal row");
    assert_eq!(relaunch["lineage"]["event_id"], journal_id);
    assert_eq!(relaunch["data"]["event"], "task.relaunch_requested");
    assert_eq!(relaunch["data"]["scope"], "task");
    assert_eq!(relaunch["data"]["user"]["id"], USER_ID);
    assert_eq!(relaunch["data"]["actor"]["type"], "system");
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
fn a_rotated_key_id_never_signs_rows_spooled_under_the_old_one() {
    let site = Site::new();
    let store = site.open_store();
    seed_project_and_task(&store);
    add_session(&store, "session-1");
    let receiver = FakeReceiver::listen(site.port, vec![Reply::Unavailable]);
    let exporter = site.exporter(Arc::clone(&store));
    assert_eq!(
        exporter.run_once().expect("spooled under the old key ID"),
        RETRY_AFTER
    );
    drop(exporter);

    rotate_signing_key(site.dir.path());
    let rotated = site.exporter(Arc::clone(&store));
    assert!(matches!(
        rotated.run_once(),
        Err(ExportError::SigningKeyMismatch { seq: 0 })
    ));
    assert!(matches!(
        rotated.run_once(),
        Err(ExportError::SigningKeyMismatch { seq: 0 })
    ));
    assert_eq!(
        receiver.batches().len(),
        1,
        "no batch was signed under the new key ID"
    );

    restore_signing_key(site.dir.path());
    let restored = site.exporter(store);
    assert_eq!(
        restored.run_once().expect("drained under the old key ID"),
        Step::Acked(1)
    );
    let batches = receiver.batches();
    assert_eq!(batches.len(), 2);
    assert_eq!(batch_value(&batches[1])["signing_key_id"], KEY_ID);
    verify_signed_batch(&batches[1], &SigningKey::from_bytes(&SEED).verifying_key())
        .expect("the drained batch verifies under the old key");
}

#[test]
fn rows_written_after_a_rotation_are_signed_under_the_new_key_id() {
    let site = Site::new();
    let store = site.open_store();
    seed_project_and_task(&store);
    add_session(&store, "session-1");
    let receiver = FakeReceiver::listen(site.port, Vec::new());
    let exporter = site.exporter(Arc::clone(&store));
    assert_eq!(exporter.run_once().expect("drained"), Step::Acked(1));
    drop(exporter);

    rotate_signing_key(site.dir.path());
    add_session(&store, "session-2");
    let rotated = site.exporter(store);
    assert_eq!(
        rotated.run_once().expect("sent under the new key ID"),
        Step::Acked(1)
    );

    let batches = receiver.batches();
    assert_eq!(batches.len(), 2);
    assert_eq!(batch_value(&batches[0])["signing_key_id"], KEY_ID);
    assert_eq!(batch_value(&batches[1])["signing_key_id"], ROTATED_KEY_ID);
    assert_eq!(event_seqs(&batches[1]), vec![1]);
    let old_key = SigningKey::from_bytes(&SEED).verifying_key();
    let new_key = SigningKey::from_bytes(&ROTATED_SEED).verifying_key();
    verify_signed_batch(&batches[0], &old_key).expect("the first batch verifies under the old key");
    verify_signed_batch(&batches[1], &new_key)
        .expect("the rotated batch is signed with the new private key");
    assert!(
        verify_signed_batch(&batches[1], &old_key).is_err(),
        "the rotated batch is not signed with the old private key"
    );
}

#[test]
fn activity_between_restarts_is_never_spooled_behind_rows_written_under_another_key_id() {
    let site = Site::new();
    let store = site.open_store();
    seed_project_and_task(&store);
    add_session(&store, "session-1");
    let receiver = FakeReceiver::listen(site.port, vec![Reply::Unavailable]);
    let exporter = site.exporter(Arc::clone(&store));
    assert_eq!(exporter.run_once().expect("old row spooled"), RETRY_AFTER);
    drop(exporter);

    rotate_signing_key(site.dir.path());
    add_session(&store, "session-2");
    let rotated = site.exporter(Arc::clone(&store));
    for _ in 0..2 {
        assert!(matches!(
            rotated.run_once(),
            Err(ExportError::SigningKeyMismatch { seq: 0 })
        ));
    }
    drop(rotated);

    restore_signing_key(site.dir.path());
    add_session(&store, "session-3");
    let restored = site.exporter(Arc::clone(&store));
    let Step::Acked(drained) = restored.run_once().expect("every old-key row drained") else {
        panic!("the restored exporter drains the spool");
    };
    assert!(
        drained > 1,
        "the activity recorded while the key was rotated joins the old run"
    );
    assert_eq!(restored.run_once().expect("nothing left"), Step::Idle);
    drop(restored);

    rotate_signing_key(site.dir.path());
    add_session(&store, "session-4");
    let rotated_again = site.exporter(store);
    assert!(matches!(
        rotated_again.run_once().expect("new row drained"),
        Step::Acked(_)
    ));

    let batches = receiver.batches();
    assert_eq!(batches.len(), 3);
    let key_ids: Vec<Value> = batches
        .iter()
        .map(|batch| batch_value(batch)["signing_key_id"].clone())
        .collect();
    assert_eq!(key_ids, vec![KEY_ID, KEY_ID, ROTATED_KEY_ID]);
    assert_eq!(
        event_seqs(&batches[1]),
        (0..drained as u64).collect::<Vec<_>>()
    );
    assert_eq!(event_seqs(&batches[2])[0], drained as u64);
    verify_signed_batch(&batches[1], &SigningKey::from_bytes(&SEED).verifying_key())
        .expect("the old-key run verifies under the old key");
    verify_signed_batch(
        &batches[2],
        &SigningKey::from_bytes(&ROTATED_SEED).verifying_key(),
    )
    .expect("the new-key run verifies under the new key");
}

#[test]
fn rows_spooled_before_key_ids_were_recorded_are_adopted_by_the_key_the_exporter_starts_with() {
    let site = Site::new();
    let store = site.open_store();
    seed_project_and_task(&store);
    add_session(&store, "session-1");
    let receiver = FakeReceiver::listen(site.port, vec![Reply::Unavailable]);
    let exporter = site.exporter(Arc::clone(&store));
    assert_eq!(exporter.assumed_key_rows(), None);
    assert_eq!(exporter.run_once().expect("row spooled"), RETRY_AFTER);
    drop(exporter);
    clear_spool_key_ids(&site.dir.path().join("store.sqlite"));

    rotate_signing_key(site.dir.path());
    let adopting = site.exporter(store);
    assert_eq!(
        adopting.assumed_key_rows(),
        Some(&AssumedKeyRows {
            count: 1,
            first_seq: 0,
            last_seq: 0,
            signing_key_id: ROTATED_KEY_ID.to_owned(),
        }),
        "the adopted rows, their range and the assumed key stay visible"
    );
    assert_eq!(
        adopting.run_once().expect("adopted row sent"),
        Step::Acked(1)
    );
    let batches = receiver.batches();
    assert_eq!(batches.len(), 2);
    assert_eq!(batch_value(&batches[1])["signing_key_id"], ROTATED_KEY_ID);
}

#[test]
fn the_export_worker_stops_when_the_spool_holds_rows_written_under_another_key_id() {
    let site = Site::new();
    let store = site.open_store();
    seed_project_and_task(&store);
    add_session(&store, "session-1");
    let receiver = FakeReceiver::listen(site.port, vec![Reply::Unavailable]);
    let exporter = site.exporter(Arc::clone(&store));
    assert_eq!(exporter.run_once().expect("row spooled"), RETRY_AFTER);
    drop(exporter);

    rotate_signing_key(site.dir.path());
    let started = siem_export::start(store, site.dir.path(), Diagnostics::stderr())
        .expect("the exporter starts, then stops signing");
    let worker = started.worker.expect("export is enabled");
    let (stopped, finished) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let _ = stopped.send(worker.join());
    });
    finished
        .recv_timeout(Duration::from_secs(60))
        .expect("the worker stops instead of retrying")
        .expect("the worker does not panic");
    assert_eq!(receiver.batches().len(), 1);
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
fn a_signing_key_id_the_batch_header_refuses_stops_the_start_before_any_row_is_stamped() {
    let too_long = "k".repeat(257);
    for invalid in ["", "-leading-dash", "has a space", too_long.as_str()] {
        let site = Site::new();
        let store = site.open_store();
        seed_project_and_task(&store);
        add_session(&store, "session-1");
        let through = store.latest_event_sequence().expect("latest sequence");
        set_member(site.dir.path(), "signing_key_id", json!(invalid));
        let config = siem_export::load_config(site.dir.path())
            .expect("config readable")
            .expect("export enabled");

        assert!(
            matches!(
                Exporter::new(Arc::clone(&store), config),
                Err(ExportError::Batch(_))
            ),
            "{invalid:?} must be refused"
        );
        store
            .rotate_audit_chain(through)
            .expect("rotation stays open after a refused start");
    }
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

const OUTAGE: Duration = Duration::from_secs(60 * 60);
const RETRY_SECONDS: u64 = 30;

/// Simulated time. `Exporter::run_once` never sleeps: it returns the delay it wants, so the test
/// advances this clock by that delay and an hour of outage costs no wall-clock time.
struct FakeClock {
    elapsed: Duration,
}

impl FakeClock {
    fn start() -> Self {
        Self {
            elapsed: Duration::ZERO,
        }
    }

    fn advance(&mut self, delay: Duration) {
        self.elapsed += delay;
    }

    fn has_passed(&self, span: Duration) -> bool {
        self.elapsed >= span
    }
}

/// What the store durably remembers about delivery: the last acknowledged spool `seq`, and how
/// many spooled records still wait for an acknowledgement.
#[derive(Debug, PartialEq, Eq)]
struct Checkpoint {
    acked_seq: i64,
    unacked_rows: i64,
}

#[test]
fn a_one_hour_outage_and_a_restart_replay_every_source_event_to_the_receiver_exactly_once() {
    let site = Site::new();
    let database = site.dir.path().join("store.sqlite");
    let outage_attempts = usize::try_from(OUTAGE.as_secs() / RETRY_SECONDS).expect("attempts");
    let mut replies = vec![Reply::Accept];
    replies.extend(std::iter::repeat_n(Reply::Unavailable, outage_attempts));
    let receiver = FakeReceiver::listen(site.port, replies);
    let store = site.open_store();
    seed_project_and_task(&store);
    let mut source = Vec::new();
    let exporter = site.exporter(Arc::clone(&store));

    record_session(&store, &database, &mut source, "session-before-outage-1");
    record_session(&store, &database, &mut source, "session-before-outage-2");
    assert_eq!(
        exporter.run_once().expect("send before the outage"),
        Step::Acked(2)
    );
    let acknowledged = Checkpoint {
        acked_seq: 1,
        unacked_rows: 0,
    };
    assert_eq!(checkpoint(&database), acknowledged);

    let mut clock = FakeClock::start();
    let mut attempts = 0;
    while !clock.has_passed(OUTAGE) {
        if attempts % 10 == 0 {
            record_session(
                &store,
                &database,
                &mut source,
                &format!("session-offline-{attempts}"),
            );
        }
        match exporter.run_once().expect("attempt during the outage") {
            Step::RetryAfter(delay) => clock.advance(delay),
            other => panic!("the receiver is down, yet the step was {other:?}"),
        }
        attempts += 1;
    }
    assert_eq!(attempts, outage_attempts);
    assert_eq!(
        checkpoint(&database),
        Checkpoint {
            acked_seq: 1,
            unacked_rows: 12
        },
        "an hour of refusals acknowledges nothing and drops nothing"
    );

    drop(exporter);
    drop(store);
    let store = site.open_store();
    assert_eq!(
        checkpoint(&database),
        Checkpoint {
            acked_seq: 1,
            unacked_rows: 12
        },
        "the checkpoint and the unacknowledged records survive the restart"
    );
    record_session(&store, &database, &mut source, "session-after-restart");
    let exporter = site.exporter(Arc::clone(&store));
    assert_eq!(
        exporter.run_once().expect("replay after the restart"),
        Step::Acked(13)
    );
    assert_eq!(exporter.run_once().expect("drained spool"), Step::Idle);
    assert_eq!(
        checkpoint(&database),
        Checkpoint {
            acked_seq: 14,
            unacked_rows: 0
        }
    );

    let accepted = receiver.accepted_batches();
    assert_eq!(accepted.len(), 2, "one batch before the outage, one replay");
    let destination: Vec<String> = accepted.iter().flat_map(|batch| event_ids(batch)).collect();
    assert_eq!(
        destination.iter().collect::<BTreeSet<_>>(),
        source.iter().collect::<BTreeSet<_>>(),
        "the destination holds exactly the source event IDs"
    );
    assert_eq!(destination.len(), source.len(), "no event arrives twice");
    assert_eq!(destination, source, "events arrive in journal order");
    let seqs: Vec<u64> = accepted
        .iter()
        .flat_map(|batch| event_seqs(batch))
        .collect();
    assert_eq!(seqs, (0..15).collect::<Vec<u64>>());
}

#[test]
fn the_acknowledged_checkpoint_survives_a_restart_and_acknowledged_events_are_not_sent_again() {
    let site = Site::new();
    let database = site.dir.path().join("store.sqlite");
    let receiver = FakeReceiver::listen(site.port, Vec::new());
    let store = site.open_store();
    seed_project_and_task(&store);
    let mut source = Vec::new();
    let exporter = site.exporter(Arc::clone(&store));
    for index in 0..3 {
        record_session(&store, &database, &mut source, &format!("session-{index}"));
    }
    assert_eq!(exporter.run_once().expect("first send"), Step::Acked(3));
    let acknowledged = Checkpoint {
        acked_seq: 2,
        unacked_rows: 0,
    };
    assert_eq!(checkpoint(&database), acknowledged);

    drop(exporter);
    drop(store);
    let store = site.open_store();
    assert_eq!(
        checkpoint(&database),
        acknowledged,
        "the acknowledgement is on disk before the exporter runs again"
    );
    let exporter = site.exporter(Arc::clone(&store));
    assert_eq!(exporter.run_once().expect("nothing new"), Step::Idle);
    assert_eq!(
        receiver.batches().len(),
        1,
        "acknowledged events stay acknowledged"
    );

    record_session(&store, &database, &mut source, "session-after-restart");
    assert_eq!(
        exporter.run_once().expect("send the new event"),
        Step::Acked(1)
    );
    let batches = receiver.accepted_batches();
    assert_eq!(batches.len(), 2);
    assert_eq!(event_ids(&batches[1]), vec![source[3].clone()]);
    assert_eq!(event_seqs(&batches[1]), vec![3]);
    assert_eq!(
        checkpoint(&database),
        Checkpoint {
            acked_seq: 3,
            unacked_rows: 0
        }
    );
    let destination: Vec<String> = batches.iter().flat_map(|batch| event_ids(batch)).collect();
    assert_eq!(destination, source, "acknowledged events are not lost");
}

const FIVE_MINUTE_BUDGET: Duration = Duration::from_secs(5 * 60);
const LATENCY_HORIZON: Duration = Duration::from_secs(30 * 60);

/// Delivery latencies of one simulated run, in append order. A percentile covers the delivered
/// events only, so read it next to `undelivered`.
struct LatencyRun {
    latencies: Vec<Duration>,
    undelivered: usize,
}

impl LatencyRun {
    /// Nearest-rank percentile of the delivered events.
    fn percentile(&self, percent: usize) -> Duration {
        let mut sorted = self.latencies.clone();
        sorted.sort();
        sorted[(sorted.len() * percent).div_ceil(100) - 1]
    }

    fn max(&self) -> Duration {
        *self.latencies.iter().max().expect("a delivered event")
    }

    fn within_budget(&self, budget: Duration) -> usize {
        self.latencies
            .iter()
            .filter(|latency| **latency <= budget)
            .count()
    }
}

/// Appends `events` audit events, `interval_ms` apart, and runs the exporter on the daemon's
/// cadence: a cycle that sent a batch repeats at once, an idle cycle waits `IDLE_POLL`, and a
/// refused send waits the receiver's delay. The receiver answers `replies` in order, then
/// accepts. The clock stands still during a cycle, so send time is not modelled.
fn run_on_simulated_clock(
    site: &Site,
    events: usize,
    interval_ms: u64,
    replies: Vec<Reply>,
) -> LatencyRun {
    let _receiver = FakeReceiver::listen(site.port, replies);
    let store = site.open_store();
    seed_project_and_task(&store);
    let exporter = site.exporter(Arc::clone(&store));
    let appended_at: Vec<Duration> = (0..events as u64)
        .map(|index| Duration::from_millis(index * interval_ms))
        .collect();
    let mut clock = FakeClock::start();
    let mut appended = 0;
    let mut latencies = Vec::with_capacity(events);
    while latencies.len() < events && !clock.has_passed(LATENCY_HORIZON) {
        if appended < events && appended_at[appended] <= clock.elapsed {
            add_session(&store, &format!("session-{appended}"));
            appended += 1;
            continue;
        }
        let cycle_at = clock.elapsed;
        match exporter.run_once().expect("export cycle") {
            Step::Acked(sent) => {
                let first = latencies.len();
                latencies.extend(
                    appended_at[first..first + sent]
                        .iter()
                        .map(|at| cycle_at - *at),
                );
            }
            Step::Idle => clock.advance(siem_export::IDLE_POLL),
            Step::RetryAfter(delay) => clock.advance(delay),
        }
    }
    LatencyRun {
        undelivered: events - latencies.len(),
        latencies,
    }
}

#[test]
fn delivery_latency_on_a_healthy_receiver_is_the_idle_poll_wait() {
    let run = run_on_simulated_clock(&Site::new(), 600, 300, Vec::new());
    assert_eq!(run.undelivered, 0);
    assert_eq!(run.percentile(50), Duration::from_millis(2_400));
    assert_eq!(run.percentile(95), Duration::from_millis(4_700));
    assert_eq!(run.max(), Duration::from_millis(4_900));
}

#[test]
fn a_120_second_back_off_holds_every_event_that_arrives_during_it() {
    let run = run_on_simulated_clock(&Site::new(), 600, 200, vec![Reply::Overloaded]);
    assert_eq!(run.undelivered, 0);
    assert_eq!(run.percentile(95), Duration::from_millis(114_000));
    assert_eq!(run.max(), Duration::from_millis(120_000));
    assert_eq!(run.within_budget(FIVE_MINUTE_BUDGET), 600);
}

#[test]
fn three_back_offs_push_half_of_a_steady_stream_past_the_five_minute_budget() {
    let run = run_on_simulated_clock(&Site::new(), 600, 200, vec![Reply::Overloaded; 3]);
    assert_eq!(run.undelivered, 0);
    assert_eq!(run.percentile(95), Duration::from_millis(354_000));
    assert_eq!(run.max(), Duration::from_millis(360_000));
    assert_eq!(run.within_budget(FIVE_MINUTE_BUDGET), 300);
}

/// Journals one session event and remembers the writer-minted event ID the journal gave it, which
/// is the source ID the receiver's copy must carry.
fn record_session(
    store: &SqliteStore,
    database: &Path,
    source: &mut Vec<String>,
    session_id: &str,
) {
    add_session(store, session_id);
    let mut ids = journal_event_ids(database, session_id);
    assert_eq!(ids.len(), 1, "one journal row per session event");
    source.append(&mut ids);
}

fn journal_event_ids(database: &Path, session_id: &str) -> Vec<String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    runtime.block_on(async {
        let options = SqliteConnectOptions::new().filename(database);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .expect("second connection");
        sqlx::query_scalar::<_, String>(
            "SELECT event_id FROM durable_events WHERE session_id = ? ORDER BY sequence",
        )
        .bind(session_id)
        .fetch_all(&mut connection)
        .await
        .expect("read the journal event IDs")
    })
}

/// Every journal row of the two tasks as `(kind, event_id)`, oldest first.
fn journal_rows(database: &Path, first: &str, second: &str) -> Vec<(String, String)> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    runtime.block_on(async {
        let options = SqliteConnectOptions::new().filename(database);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .expect("second connection");
        sqlx::query_as::<_, (String, String)>(
            "SELECT kind, event_id FROM durable_events \
             WHERE task_id = ? OR task_id = ? ORDER BY sequence",
        )
        .bind(first)
        .bind(second)
        .fetch_all(&mut connection)
        .await
        .expect("read the journal rows")
    })
}

fn checkpoint(database: &Path) -> Checkpoint {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    runtime.block_on(async {
        let options = SqliteConnectOptions::new().filename(database);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .expect("second connection");
        let acked_seq =
            sqlx::query_scalar::<_, i64>("SELECT acked_seq FROM siem_export_state WHERE id = 1")
                .fetch_one(&mut connection)
                .await
                .expect("read the acknowledged cursor");
        let unacked_rows = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM siem_spool")
            .fetch_one(&mut connection)
            .await
            .expect("count the spooled records");
        Checkpoint {
            acked_seq,
            unacked_rows,
        }
    })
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

/// What an operator does to rotate the key: writes a second owner-only key file and points
/// `key_path` at it together with the new `signing_key_id`.
fn rotate_signing_key(data_dir: &Path) {
    let key_path = data_dir.join(ROTATED_KEY_FILE);
    create_private_file(&key_path).expect("create private rotated key file");
    std::fs::write(&key_path, STANDARD.encode(ROTATED_SEED)).expect("write rotated signing seed");
    set_member(data_dir, "signing_key_id", json!(ROTATED_KEY_ID));
    set_member(
        data_dir,
        "key_path",
        json!(key_path.to_str().expect("UTF-8 key path")),
    );
}

/// Puts back the key file and `signing_key_id` the site started with.
fn restore_signing_key(data_dir: &Path) {
    set_member(data_dir, "signing_key_id", json!(KEY_ID));
    set_member(
        data_dir,
        "key_path",
        json!(data_dir.join(KEY_FILE).to_str().expect("UTF-8 key path")),
    );
}

fn clear_spool_key_ids(database: &Path) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    runtime.block_on(async {
        let options = SqliteConnectOptions::new().filename(database);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .expect("second connection");
        sqlx::query("UPDATE siem_spool SET signing_key_id = NULL")
            .execute(&mut connection)
            .await
            .expect("clear the spool key IDs");
    });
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
        "signing_key_id": KEY_ID,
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
        cloud_overflow: None,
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
    seed_task_on_project(store, "/repo", &task_contract());
}

/// Registers project-1 at `root_path`, then creates and starts `contract` (TASK) in attempt-1.
fn seed_task_on_project(store: &SqliteStore, root_path: &str, contract: &TaskContract) {
    store
        .register_project(&Project {
            id: "project-1".into(),
            root_path: root_path.into(),
            settings: json!({}),
        })
        .expect("register project");
    store
        .create(contract, &assignment_for(contract))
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

/// The task contract with the synthetic prompt and title planted in it.
fn sensitive_contract(id: &str) -> TaskContract {
    TaskContract {
        id: id.into(),
        objective: PROMPT.into(),
        title: Some(TITLE.into()),
        ..task_contract()
    }
}

fn stall_wake_record(task: &str, notice: &str) -> NewWakeRecord {
    NewWakeRecord {
        scope: "global".into(),
        kind: WakeKind::TaskStalled,
        subject: task.into(),
        dedupe_key: format!("stall:{task}-attempt-1:wall_time"),
        notice: notice.into(),
        needs_model: false,
        stalled_task_id: Some(task.into()),
        task_id: None,
    }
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
    Rejected,
    Unavailable,
    Overloaded,
    Redirect(u16),
}

struct FakeReceiver {
    port: u16,
    bodies: Arc<Mutex<Vec<Vec<u8>>>>,
    accepted: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl FakeReceiver {
    fn listen(port: u16, replies: Vec<Reply>) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", port)).expect("bind fake receiver");
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let accepted = Arc::new(Mutex::new(Vec::new()));
        let shared = Arc::clone(&bodies);
        let shared_accepted = Arc::clone(&accepted);
        let mut replies = VecDeque::from(replies);
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let reply = replies.pop_front().unwrap_or(Reply::Accept);
                serve(stream, reply, &shared, &shared_accepted);
            }
        });
        Self {
            port,
            bodies,
            accepted,
        }
    }

    /// Every batch the receiver read, whatever it answered.
    fn batches(&self) -> Vec<Vec<u8>> {
        self.bodies.lock().expect("received bodies").clone()
    }

    /// Only the batches the receiver acknowledged with an `accepted` receipt: what a real
    /// destination would have ingested.
    fn accepted_batches(&self) -> Vec<Vec<u8>> {
        self.accepted.lock().expect("accepted bodies").clone()
    }
}

fn serve(
    stream: TcpStream,
    reply: Reply,
    bodies: &Mutex<Vec<Vec<u8>>>,
    accepted: &Mutex<Vec<Vec<u8>>>,
) {
    let mut reader = BufReader::new(stream);
    let body = read_request_body(&mut reader);
    bodies.lock().expect("received bodies").push(body.clone());
    if matches!(reply, Reply::Accept) {
        accepted.lock().expect("accepted bodies").push(body.clone());
    }
    let (status, extra_headers, payload) = match reply {
        Reply::Accept => ("200 OK", String::new(), receipt(&body, "accepted")),
        Reply::Retryable => ("200 OK", String::new(), receipt(&body, "retryable")),
        Reply::Rejected => ("200 OK", String::new(), receipt(&body, "rejected")),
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
    let results: Vec<String> = wire_event_ids(batch)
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

/// The `event_id` each member carries on the wire. A receipt names each member by this value.
fn wire_event_ids(body: &[u8]) -> Vec<String> {
    events(body)
        .iter()
        .map(|event| event["event_id"].as_str().expect("event_id").to_owned())
        .collect()
}

fn event_seqs(body: &[u8]) -> Vec<u64> {
    events(body)
        .iter()
        .map(|event| event["lineage"]["seq"].as_u64().expect("seq"))
        .collect()
}

fn aec_fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/audit-envelope/fixtures/aec-v2.0.0")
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
            "urn:motif:audit-event-contracts:siem-event:v2",
            vendored_schema("schemas/v2/event.schema.json"),
        )
        .expect("register siem event v2 schema")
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
