use std::io::ErrorKind;
use std::path::PathBuf;

use orchestrator_core::approval::{
    Actor, ApprovalAction, ApprovalActionKind, ApproverAllowlist, ParameterDigest,
};
use serde_json::json;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ConnectOptions, Connection};
use tempfile::TempDir;

use crate::audit_chain::verify_chain;
use crate::sqlite_cloud_work::verify_work_chain;
use crate::sqlite_events::append_durable_event;
use crate::{AuditChainBreak, CloudWorkApproval, SqliteStore, StoreError};

fn fixture() -> (TempDir, SqliteStore, PathBuf) {
    let directory = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(&directory.path().join("store.sqlite")).unwrap();
    let archive_dir = directory.path().join("reset's audit");
    orchestrator_private_fs::create_private_dir(&archive_dir).unwrap();
    store
        .call(|pool| async move {
            let mut transaction = pool.begin().await?;
            sqlx::raw_sql(
                "INSERT INTO projects (id, root_path, settings) VALUES ('p1', '/work/p1', '{}');
                 INSERT INTO tasks (id, project_id, state, contract_json, version)
                 VALUES ('t1', 'p1', '\"Running\"', '{\"objective\":\"not an audit record\"}', 1);",
            )
            .execute(&mut *transaction)
            .await?;
            for kind in ["task.started", "task.archived"] {
                append_durable_event(&mut transaction, "t1", None, kind, &json!({})).await?;
            }
            transaction.commit().await?;
            Ok(())
        })
        .unwrap();
    (directory, store, archive_dir.join("audit.sqlite"))
}

#[test]
fn factory_reset_store_identity_checks_the_embedded_checksum_without_migrating() {
    let (directory, store, unrelated) = fixture();
    assert!(SqliteStore::is_factory_reset_store(&directory.path().join("store.sqlite")).unwrap());

    let path = unrelated.clone();
    store
        .call(move |_| async move {
            let mut foreign = SqliteConnectOptions::new()
                .filename(path)
                .create_if_missing(true)
                .connect()
                .await?;
            sqlx::raw_sql(
                "CREATE TABLE _sqlx_migrations (version INTEGER, success BOOLEAN, checksum BLOB);
                 INSERT INTO _sqlx_migrations VALUES (1, 1, x'01');",
            )
            .execute(&mut foreign)
            .await?;
            foreign.close().await?;
            Ok(())
        })
        .unwrap();
    let original = std::fs::read(&unrelated).unwrap();
    assert!(!SqliteStore::is_factory_reset_store(&unrelated).unwrap());
    assert_eq!(std::fs::read(&unrelated).unwrap(), original);
}

#[test]
fn fresh_store_allows_factory_reset() {
    let directory = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(&directory.path().join("store.sqlite")).unwrap();

    store.check_factory_reset().unwrap();
}

#[test]
fn factory_reset_waits_for_siem_projection_and_receiver_acknowledgement() {
    let (_directory, store, _archive) = fixture();
    store.siem_arm().unwrap();

    assert!(matches!(
        store.check_factory_reset(),
        Err(StoreError::SiemSpool(message)) if message.contains("project")
    ));
    store
        .call(|pool| async move {
            sqlx::raw_sql(
                "INSERT INTO siem_spool (seq, event_id, event_json, signing_key_id)
                 VALUES (0, 'spooled', x'7b7d', 'key-1');
                 UPDATE siem_export_state SET projected_through = 2, next_seq = 1;",
            )
            .execute(&pool)
            .await?;
            Ok(())
        })
        .unwrap();
    assert!(matches!(
        store.check_factory_reset(),
        Err(StoreError::SiemSpool(message)) if message.contains("acknowledge")
    ));
    store.siem_disarm().unwrap();
    assert!(matches!(
        store.check_factory_reset(),
        Err(StoreError::SiemSpool(message)) if message.contains("acknowledge")
    ));
    store.siem_ack_through(0).unwrap();
    assert!(matches!(
        store.check_factory_reset(),
        Err(StoreError::SiemSpool(message)) if message.contains("restart at sequence zero")
    ));
}

#[test]
fn factory_reset_leaves_verification_markers_for_normal_startup_recovery() {
    let (directory, store, _) = fixture();
    store
        .call(|pool| async move {
            sqlx::query("UPDATE tasks SET state = '\"Failed\"' WHERE id = 't1'")
                .execute(&pool)
                .await?;
            Ok(())
        })
        .unwrap();
    store.record_verification_marker("t1", "mcao-1-2-3").unwrap();
    drop(store);

    let store = SqliteStore::new(&directory.path().join("store.sqlite")).unwrap();
    assert!(matches!(
        store.check_factory_reset(),
        Err(StoreError::Io(error)) if error.kind() == ErrorKind::PermissionDenied
            && error.to_string().contains("normal startup")
    ));
    assert_eq!(
        store.take_verification_run_markers().unwrap(),
        ["mcao-1-2-3"]
    );
    store.check_factory_reset().unwrap();
}

#[test]
fn factory_reset_refuses_a_managed_request_without_a_run_even_after_local_cancellation() {
    let (_directory, store, _archive) = fixture();
    store
        .call(|pool| async move {
            sqlx::raw_sql(
                "UPDATE tasks SET state = '\"Cancelled\"' WHERE id = 't1';
                 INSERT INTO cloud_requests (task_id, request_uuid, outcome_unknown)
                 VALUES ('t1', 'uncertain-request', 1);",
            )
            .execute(&pool)
            .await?;
            Ok(())
        })
        .unwrap();

    assert!(matches!(
        store.check_factory_reset(),
        Err(StoreError::Io(error)) if error.kind() == ErrorKind::PermissionDenied
            && error.to_string().contains("uncertain-request")
    ));
    store.set_cloud_outcome_unknown("t1", false).unwrap();
    assert!(matches!(
        store.check_factory_reset(),
        Err(StoreError::Io(error)) if error.kind() == ErrorKind::PermissionDenied
            && error.to_string().contains("uncertain-request")
    ));
}

#[test]
fn factory_reset_accepts_a_failed_request_only_when_no_run_could_have_started() {
    let (_directory, store, _archive) = fixture();
    store
        .call(|pool| async move {
            sqlx::raw_sql(
                r#"UPDATE tasks SET state = '"Failed"' WHERE id = 't1';
                   INSERT INTO cloud_requests (task_id, request_uuid)
                   VALUES ('t1', 'failed-request');"#,
            )
            .execute(&pool)
            .await?;
            Ok(())
        })
        .unwrap();

    store.check_factory_reset().unwrap();

    store
        .call(|pool| async move {
            sqlx::query("UPDATE cloud_requests SET attempts = 1")
                .execute(&pool)
                .await?;
            Ok(())
        })
        .unwrap();
    store.check_factory_reset().unwrap();

    store.set_cloud_outcome_unknown("t1", true).unwrap();
    assert!(matches!(
        store.check_factory_reset(),
        Err(StoreError::Io(error)) if error.kind() == ErrorKind::PermissionDenied
            && error.to_string().contains("Acceptance of managed Cloud request failed-request")
    ));
}

#[test]
fn factory_reset_waits_for_managed_run_cancellation_or_import() {
    let (_directory, store, _archive) = fixture();
    store
        .call(|pool| async move {
            sqlx::query(
                "INSERT INTO cloud_requests (task_id, request_uuid, run_id)
                 VALUES ('t1', 'request', 'run_unsettled')",
            )
            .execute(&pool)
            .await?;
            Ok(())
        })
        .unwrap();

    assert!(matches!(
        store.check_factory_reset(),
        Err(StoreError::Io(error)) if error.kind() == ErrorKind::PermissionDenied
            && error.to_string().contains("run_unsettled")
    ));
    store
        .call(|pool| async move {
            sqlx::query("UPDATE cloud_requests SET cancel_requested = 1")
                .execute(&pool)
                .await?;
            Ok(())
        })
        .unwrap();
    assert!(matches!(
        store.check_factory_reset(),
        Err(StoreError::Io(error)) if error.to_string().contains("Cancellation of managed Cloud run")
    ));
    store
        .call(|pool| async move {
            sqlx::query("UPDATE tasks SET state = '\"Failed\"' WHERE id = 't1'")
                .execute(&pool)
                .await?;
            Ok(())
        })
        .unwrap();
    assert!(matches!(
        store.check_factory_reset(),
        Err(StoreError::Io(error)) if error.to_string().contains("run_unsettled")
    ));
    store
        .call(|pool| async move {
            sqlx::query("UPDATE tasks SET state = '\"Verifying\"' WHERE id = 't1'")
                .execute(&pool)
                .await?;
            Ok(())
        })
        .unwrap();
    store.check_factory_reset().unwrap();
}

#[test]
fn factory_reset_accepts_a_confirmed_remote_failure_for_the_same_managed_run() {
    let (_directory, store, _archive) = fixture();
    store
        .call(|pool| async move {
            sqlx::raw_sql(
                "UPDATE tasks SET state = '\"Failed\"' WHERE id = 't1';
                 INSERT INTO cloud_requests (task_id, request_uuid, run_id)
                 VALUES ('t1', 'request', 'run_1');
                 INSERT INTO attempts (id, task_id, attempt_number, state, failure_reason)
                 VALUES ('a1', 't1', 1, '\"Failed\"', 'cloud run run_10 ended failed: refused');",
            )
            .execute(&pool)
            .await?;
            Ok(())
        })
        .unwrap();
    assert!(matches!(
        store.check_factory_reset(),
        Err(StoreError::Io(error)) if error.to_string().contains("run_1")
    ));

    store
        .call(|pool| async move {
            sqlx::query(
                "UPDATE attempts SET failure_reason = 'cloud run run_1 ended failed: refused'",
            )
            .execute(&pool)
            .await?;
            Ok(())
        })
        .unwrap();
    store.check_factory_reset().unwrap();
}

#[test]
fn factory_reset_requires_exact_run_status_not_found_on_the_latest_failed_attempt() {
    let (_directory, store, _archive) = fixture();
    store
        .call(|pool| async move {
            sqlx::raw_sql(
                r#"UPDATE tasks SET state = '"Failed"' WHERE id = 't1';
                   INSERT INTO cloud_requests (task_id, request_uuid, run_id)
                   VALUES ('t1', 'request', 'run_1');
                   INSERT INTO attempts (id, task_id, attempt_number, state, failure_reason)
                   VALUES ('a1', 't1', 1, '"Failed"', 'cloud run run_1 status returned NotFound'),
                          ('a2', 't1', 2, '"Failed"', 'NotFound');"#,
            )
            .execute(&pool)
            .await?;
            Ok(())
        })
        .unwrap();

    assert!(matches!(
        store.check_factory_reset(),
        Err(StoreError::Io(error)) if error.to_string().contains("run_1")
    ));
    for (reason, settled) in [
        ("cloud run run_10 status returned NotFound", false),
        ("cloud run run_1 status returned NotFound while importing", false),
        ("cloud run run_1 status returned NotFound", true),
    ] {
        store
            .call(move |pool| async move {
                sqlx::query("UPDATE attempts SET failure_reason = ? WHERE id = 'a2'")
                    .bind(reason)
                    .execute(&pool)
                    .await?;
                Ok(())
            })
            .unwrap();
        let result = store.check_factory_reset();
        if settled {
            result.unwrap();
        } else {
            assert!(
                matches!(result, Err(StoreError::Io(error)) if error.to_string().contains("run_1")),
                "accepted ambiguous reason: {reason}"
            );
        }
    }
}

#[test]
fn standalone_submission_receipts_are_retained_without_claiming_current_status() {
    let (_directory, store, archive) = fixture();
    let admitted = "a".repeat(64);
    for fingerprint in [&admitted, &"b".repeat(64)] {
        store
            .record_cloud_work_approval(
                fingerprint,
                CloudWorkApproval {
                    approval_sha256: "d".repeat(64),
                    input_policy: "approved".to_owned(),
                    inputs: vec![],
                },
            )
            .unwrap();
    }
    store
        .record_cloud_work_receipt(
            &admitted,
            &json!({
                "reference": {"run_id": "run_standalone", "source_sha256": "f".repeat(64)},
                "status": "running"
            }),
        )
        .unwrap();

    store.check_factory_reset().unwrap();
    store.archive_for_factory_reset(&archive).unwrap();
    store
        .call(move |_| async move {
            let mut archived = SqliteConnectOptions::new()
                .filename(archive)
                .read_only(true)
                .connect()
                .await?;
            assert_eq!(verify_work_chain(&mut archived).await?, 3);
            let receipt: (String, String) = sqlx::query_as(
                "SELECT json_extract(payload, '$.run_id'), json_extract(payload, '$.status')
                 FROM cloud_work_audit WHERE kind = 'cloud_work.run_admitted'",
            )
            .fetch_one(&mut archived)
            .await?;
            assert_eq!(receipt, ("run_standalone".to_owned(), "running".to_owned()));
            Ok(())
        })
        .unwrap();
}

#[test]
fn archive_preserves_both_chains_and_siem_data_without_profile_tables() {
    let (_directory, store, archive) = fixture();
    store.rotate_audit_chain(1).unwrap();
    store
        .record_cloud_work_approval(
            &"d".repeat(64),
            CloudWorkApproval {
                approval_sha256: "a".repeat(64),
                input_policy: "approved".to_owned(),
                inputs: vec![],
            },
        )
        .unwrap();
    store
        .call(|pool| async move {
            sqlx::raw_sql(
                "INSERT INTO siem_spool (seq, event_id, event_json, signing_key_id)
                 VALUES (0, 'spooled', x'7b20207d', 'key-1');
                 INSERT INTO siem_quarantine
                   (journal_sequence, task_id, kind, event_id, reason, payload, quarantined_at)
                 SELECT sequence, task_id, kind, event_id, 'refused', payload, observed_at
                 FROM durable_events WHERE sequence = 2;
                 UPDATE siem_export_state SET armed = 1, projected_through = 2, next_seq = 1;
                 INSERT INTO conversation_audit (action, scope) VALUES ('clear', 'conversation:global');
                 INSERT INTO decision_log (id, scope_kind, actor, decision, created_at_ms)
                 VALUES ('d1', 'global', 'user', 'approved', 1);",
            )
            .execute(&pool)
            .await?;
            Ok(())
        })
        .unwrap();
    let live_head = store.verify_audit_chain().unwrap();
    store.archive_for_factory_reset(&archive).unwrap();
    assert!(orchestrator_private_fs::is_owner_only(&archive).unwrap());
    assert_eq!(store.verify_audit_chain().unwrap(), live_head);
    store
        .call(move |_| async move {
            let mut archived = SqliteConnectOptions::new()
                .filename(archive)
                .read_only(true)
                .connect()
                .await?;
            assert_eq!(verify_chain(&mut archived).await?, live_head);
            assert_eq!(verify_work_chain(&mut archived).await?, 1);
            let spooled: (Vec<u8>, String) =
                sqlx::query_as("SELECT event_json, signing_key_id FROM siem_spool WHERE seq = 0")
                    .fetch_one(&mut archived)
                    .await?;
            assert_eq!(spooled, (b"{  }".to_vec(), "key-1".to_owned()));
            let quarantined: String =
                sqlx::query_scalar("SELECT reason FROM siem_quarantine WHERE journal_sequence = 2")
                    .fetch_one(&mut archived)
                    .await?;
            assert_eq!(quarantined, "refused");
            let cursors: (i64, i64, i64) = sqlx::query_as(
                "SELECT armed, projected_through, next_seq FROM siem_export_state WHERE id = 1",
            )
            .fetch_one(&mut archived)
            .await?;
            assert_eq!(cursors, (1, 2, 1));
            let decision: String =
                sqlx::query_scalar("SELECT decision FROM decision_log WHERE id = 'd1'")
                    .fetch_one(&mut archived)
                    .await?;
            assert_eq!(decision, "approved");
            let action: String = sqlx::query_scalar("SELECT action FROM conversation_audit")
                .fetch_one(&mut archived)
                .await?;
            assert_eq!(action, "clear");
            let has_profile_data: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE name IN
                 ('_sqlx_migrations', 'tasks', 'projects', 'orchestrator_settings', 'conversations',
                  'conversation_entries', 'memory_entries', 'idempotency_records'))",
            )
            .fetch_one(&mut archived)
            .await?;
            assert!(!has_profile_data);
            Ok(())
        })
        .unwrap();
}

#[test]
fn archive_links_approval_decisions_to_exact_bindings_without_operational_state() {
    let (_directory, store, archive) = fixture();
    let action = ApprovalAction::new(
        ApprovalActionKind::CandidateCheck,
        ParameterDigest::from_sha256([42; 32]),
        "a".repeat(40),
        "t1",
    )
    .unwrap();
    let actor = Actor::User("operator".to_owned());
    let allowlist = ApproverAllowlist::new("operator", ["reviewer"]).unwrap();
    store
        .request_approval_with_parameters(
            "approval-1",
            &action,
            &actor,
            &allowlist,
            &json!({"description": "operational parameter text"}),
        )
        .unwrap();
    store
        .reject_approval("approval-1", &actor, &allowlist)
        .unwrap();

    store.archive_for_factory_reset(&archive).unwrap();
    store
        .call(move |_| async move {
            let mut archived = SqliteConnectOptions::new()
                .filename(archive)
                .read_only(true)
                .connect()
                .await?;
            let binding: String = sqlx::query_scalar(
                "SELECT binding.action FROM approval_events AS event
                 JOIN approval_bindings AS binding ON binding.approval_id = event.approval_id
                                                   AND binding.task_id = event.task_id
                 WHERE event.approval_id = 'approval-1' AND event.kind = 'rejected'",
            )
            .fetch_one(&mut archived)
            .await?;
            assert_eq!(serde_json::from_str::<ApprovalAction>(&binding).unwrap(), action);
            let has_live_state: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM sqlite_schema
                                WHERE name IN ('approvals', 'approval_parameters'))
                     OR EXISTS (SELECT 1 FROM pragma_table_info('approval_bindings')
                                WHERE name IN ('status', 'granted_by'))",
            )
            .fetch_one(&mut archived)
            .await?;
            assert!(!has_live_state);
            Ok(())
        })
        .unwrap();
}

#[test]
fn archive_keeps_delivery_and_decision_evidence_without_staged_learning_text() {
    let (_directory, store, archive) = fixture();
    store
        .call(|pool| async move {
            sqlx::raw_sql(
                r#"INSERT INTO attempts (id, task_id, attempt_number, state)
                   VALUES ('a1', 't1', 1, '"Succeeded"');
                   INSERT INTO handoff_receipts
                       (task_id, run_id, attempt, base_sha, candidate_sha, branch, state)
                   VALUES ('t1', 'run_1', 1, printf('%040d', 1), printf('%040d', 2), 'handoff', 'pending');
                   UPDATE handoff_receipts SET state = 'adopted', version = 2;
                   UPDATE handoff_receipts SET state = 'pr_pending', version = 3;
                   UPDATE handoff_receipts
                   SET state = 'pr_opened', version = 4, pr_number = 42,
                       pr_url = 'https://github.com/owner/repo/pull/42', repository = 'owner/repo',
                       base_branch = 'main', pushed_sha = candidate_sha;

                   INSERT INTO decision_holds
                       (id, subject_kind, subject_id, set_by, question, options_json)
                   VALUES ('answered', 'question', 't1', 'orchestrator',
                           'Run verification?', '["verify", "skip"]'),
                          ('unanswered', 'question', 't1', 'orchestrator',
                           'Unanswered question', '[]');
                   INSERT INTO decision_answers (hold_id, kind, text, recorded_by)
                   VALUES ('answered', 'answer', 'verify', 'user');

                   INSERT INTO workflow_lesson_audit_batches
                       (id, state, created_at_ms, applied_at_ms, items_json, results_json)
                   VALUES ('applied', 'applied', 10, 12, '[{"text":"applied lesson"}]',
                           '[{"decision": "archive"}]'),
                          ('dismissed', 'dismissed', 13, NULL, '[{"text":"dismissed lesson"}]', NULL),
                          ('pending', 'pending', 14, NULL, '[{"text":"pending lesson"}]', NULL);"#,
            )
            .execute(&pool)
            .await?;
            Ok(())
        })
        .unwrap();

    store.archive_for_factory_reset(&archive).unwrap();
    store
        .call(move |_| async move {
            let mut archived = SqliteConnectOptions::new()
                .filename(archive)
                .read_only(true)
                .connect()
                .await?;
            let delivery: (i64, String, String, String) = sqlx::query_as(
                "SELECT pr_number, repository, pushed_sha, pr_url
                 FROM handoff_receipts WHERE task_id = 't1' AND run_id = 'run_1' AND attempt = 1",
            )
            .fetch_one(&mut archived)
            .await?;
            assert_eq!(
                delivery,
                (
                    42,
                    "owner/repo".to_owned(),
                    format!("{:040}", 2),
                    "https://github.com/owner/repo/pull/42".to_owned(),
                )
            );
            let decision: (String, String, String, String) = sqlx::query_as(
                "SELECT hold.subject_id, hold.question, hold.options_json, answer.text
                 FROM decision_holds AS hold JOIN decision_answers AS answer ON answer.hold_id = hold.id
                 WHERE hold.id = 'answered'",
            )
            .fetch_one(&mut archived)
            .await?;
            assert_eq!(
                decision,
                (
                    "t1".to_owned(),
                    "Run verification?".to_owned(),
                    r#"["verify", "skip"]"#.to_owned(),
                    "verify".to_owned(),
                )
            );
            let holds: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM decision_holds")
                .fetch_one(&mut archived)
                .await?;
            assert_eq!(holds, 1);

            let batches: Vec<(String, i64, Option<i64>, Option<String>)> = sqlx::query_as(
                "SELECT state, created_at_ms, applied_at_ms, results_json
                 FROM workflow_lesson_audit_batches ORDER BY created_at_ms",
            )
            .fetch_all(&mut archived)
            .await?;
            assert_eq!(
                batches,
                [
                    (
                        "applied".to_owned(),
                        10,
                        Some(12),
                        Some(r#"[{"decision": "archive"}]"#.to_owned()),
                    ),
                    ("dismissed".to_owned(), 13, None, None),
                    ("pending".to_owned(), 14, None, None),
                ]
            );
            let has_staged_items: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pragma_table_info('workflow_lesson_audit_batches')
                 WHERE name = 'items_json')",
            )
            .fetch_one(&mut archived)
            .await?;
            assert!(!has_staged_items);
            Ok(())
        })
        .unwrap();
}

#[test]
fn archive_refuses_armed_unprojected_data_and_does_not_replace_an_existing_file() {
    let (_directory, store, archive) = fixture();
    store.siem_arm().unwrap();
    assert!(matches!(
        store.archive_for_factory_reset(&archive),
        Err(StoreError::SiemSpool(_))
    ));
    assert!(!archive.exists());
    store
        .call(|pool| async move {
            sqlx::query("UPDATE siem_export_state SET projected_through = 2")
                .execute(&pool)
                .await?;
            Ok(())
        })
        .unwrap();
    std::fs::write(&archive, b"existing archive").unwrap();
    assert!(matches!(
        store.archive_for_factory_reset(&archive),
        Err(StoreError::Io(error)) if error.kind() == ErrorKind::AlreadyExists
    ));
    assert_eq!(std::fs::read(archive).unwrap(), b"existing archive");
}

#[test]
fn archive_does_not_publish_a_journal_missing_its_pinned_tail() {
    let (_directory, store, archive) = fixture();
    store
        .call(|pool| async move {
            sqlx::query("DELETE FROM durable_events WHERE sequence = 2")
                .execute(&pool)
                .await?;
            Ok(())
        })
        .unwrap();
    assert!(matches!(
        store.archive_for_factory_reset(&archive),
        Err(StoreError::AuditChain(AuditChainBreak::Head {
            expected: 2,
            found: 1
        }))
    ));
    assert!(!archive.exists());
}
