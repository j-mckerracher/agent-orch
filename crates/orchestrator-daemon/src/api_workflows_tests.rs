//! Unit tests for the Workflows API (DPES-940):
//! - Jira publish validation & Blocked pending clarification formatting
//! - Capture Lessons incremental checkpoints
//! - Lessons Audit start, pending, apply, and optimistic concurrency `skipped_changed`

use super::actions_tests::{call, new_api};
use super::workflows::{format_publish_description, JiraReadiness};
use super::*;
use crate::github_context::{validate_relative_path, validate_repo};
use crate::jira_cli::validate_project_key;
use orchestrator_core::memory::{MemoryKind, MemoryScope};
use orchestrator_ipc::{Capability, USER_ONLY_METHODS};
use orchestrator_store::MemoryWriter;

#[test]
fn workflows_capability_and_user_only_methods_are_advertised() {
    let (_dir, api) = new_api();
    assert!(api.capabilities().contains(&Capability::Workflows));
    for method in [
        "workflows.jira.projects",
        "workflows.jira.project_metadata",
        "workflows.jira.code_context",
        "workflows.jira.publish",
        "workflows.capture_lessons.run",
        "workflows.lessons_audit.start",
        "workflows.lessons_audit.pending",
        "workflows.lessons_audit.apply",
    ] {
        assert!(USER_ONLY_METHODS.contains(&method), "{method}");
    }
}

#[test]
fn jira_publish_validates_items_and_formats_blocked_pending_clarification() {
    let (_dir, api) = new_api();

    // Empty items refused.
    assert!(matches!(
        call(
            &api,
            "workflows.jira.publish",
            json!({
                "idempotency_key": "wf-jira-empty",
                "project_key": "DPES",
                "items": []
            })
        ),
        Err(RpcError::InvalidParamsDetail(_))
    ));

    // Blocked pending clarification without open questions is refused.
    assert!(matches!(
        call(
            &api,
            "workflows.jira.publish",
            json!({
                "idempotency_key": "wf-jira-blocked-no-q",
                "project_key": "DPES",
                "items": [{
                    "issue_type": "Task",
                    "summary": "Clarify retry limit",
                    "description": "Need to finalize retry policy.",
                    "readiness": "blocked_pending_clarification",
                    "open_questions": []
                }]
            })
        ),
        Err(RpcError::InvalidParamsDetail(_))
    ));

    let formatted = format_publish_description(
        "Need to finalize retry policy.",
        JiraReadiness::BlockedPendingClarification,
        &[
            "Should retries use exponential backoff?".to_owned(),
            "What is the maximum retry window?".to_owned(),
        ],
    );
    assert!(formatted.contains("**Readiness:** Blocked pending clarification"));
    assert!(formatted.contains("1. Should retries use exponential backoff?"));
    assert!(formatted.contains("2. What is the maximum retry window?"));

    // Implementation-ready with unanswered open questions is refused.
    assert!(matches!(
        call(
            &api,
            "workflows.jira.publish",
            json!({
                "idempotency_key": "wf-jira-ready-with-q",
                "project_key": "DPES",
                "items": [{
                    "issue_type": "Task",
                    "summary": "Ambiguous task",
                    "description": "Looks ready.",
                    "readiness": "implementation_ready",
                    "open_questions": ["Which endpoint should we call?"]
                }]
            })
        ),
        Err(RpcError::InvalidParamsDetail(_))
    ));

    // Existing empty `## Open Questions` heading or prose mention must not suppress numbered questions.
    let with_empty_heading = format_publish_description(
        "Need to finalize retry policy (Should retries use exponential backoff?).\n\n## Open Questions\n",
        JiraReadiness::BlockedPendingClarification,
        &["Should retries use exponential backoff?".to_owned()],
    );
    assert!(with_empty_heading.contains("1. Should retries use exponential backoff?"));

    // Implementation-ready leaves description untouched.
    let ready = format_publish_description(
        "Ready to build.",
        JiraReadiness::ImplementationReady,
        &[],
    );
    assert_eq!(ready, "Ready to build.");
}

#[test]
fn jira_and_github_input_validators_reject_unsafe_values() {
    assert!(validate_project_key("DPES").is_ok());
    assert!(validate_project_key("DPES_1").is_ok());
    assert!(validate_project_key("").is_err());
    assert!(validate_project_key("DPES; rm -rf").is_err());

    assert_eq!(
        validate_repo("mc-innersource/motif-mcao").unwrap(),
        ("mc-innersource", "motif-mcao")
    );
    assert!(validate_repo("no-slash").is_err());
    assert!(validate_repo("a/b/c").is_err());
    assert!(validate_repo("../evil").is_err());

    assert_eq!(validate_relative_path("src/main.rs").unwrap(), "src/main.rs");
    assert!(validate_relative_path("/etc/passwd").is_err());
    assert!(validate_relative_path("../secret").is_err());
    assert!(validate_relative_path("a/../b").is_err());
    assert!(validate_relative_path("src/main.rs?ref=bad").is_err());
}

#[test]
fn capture_lessons_skips_quiet_scopes_and_preserves_checkpoints() {
    let (_dir, api) = new_api();

    // Fresh store has no conversation or task activity, so Global is skipped and no turn starts.
    let first = call(
        &api,
        "workflows.capture_lessons.run",
        json!({ "idempotency_key": "wf-capture-1" }),
    )
    .unwrap();
    assert!(first["turn_id"].is_null());
    assert_eq!(first["swept_scopes"].as_array().unwrap().len(), 0);
    assert_eq!(first["skipped_scopes"].as_array().unwrap().len(), 1);
    assert_eq!(first["skipped_scopes"][0]["scope"], "global");

    // Skipped scopes do not write checkpoints.
    assert!(api.store.get_lesson_checkpoints().unwrap().is_empty());

    // Idempotent replay returns identical result.
    let replay = call(
        &api,
        "workflows.capture_lessons.run",
        json!({ "idempotency_key": "wf-capture-1" }),
    )
    .unwrap();
    assert_eq!(first, replay);
}

#[test]
fn lessons_audit_start_pending_apply_and_optimistic_concurrency() {
    let (_dir, api) = new_api();
    let now_ms = crate::executor::unix_now_ms();
    let stale_ms = now_ms.saturating_sub(200 * 86_400_000);

    // Seed two learnings: one fresh, one stale.
    api.store
        .set_memory_entry(
            MemoryKind::Learning,
            &MemoryScope::Global,
            "fresh-rule",
            "Always run cargo check with out-of-tree target dir.",
            MemoryWriter::Orchestrator,
            now_ms,
        )
        .unwrap();
    api.store
        .set_memory_entry(
            MemoryKind::Learning,
            &MemoryScope::Global,
            "stale-rule",
            "Legacy build flag --old-mode.",
            MemoryWriter::Orchestrator,
            stale_ms,
        )
        .unwrap();

    // Before start, pending is null.
    let none = call(&api, "workflows.lessons_audit.pending", json!({})).unwrap();
    assert!(none["batch"].is_null());

    // Start audit sweeps all learnings.
    let started = call(
        &api,
        "workflows.lessons_audit.start",
        json!({ "idempotency_key": "wf-audit-start-1" }),
    )
    .unwrap();
    let batch_id = started["id"].as_str().unwrap().to_owned();
    assert_eq!(started["state"], "pending");
    let items = started["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);

    // Both fresh and stale unchecked learnings are reported honestly as unverified.
    let fresh_item = items
        .iter()
        .find(|i| i["key"] == "fresh-rule")
        .expect("fresh item");
    assert_eq!(fresh_item["stale"], false);
    assert_eq!(fresh_item["finding"], "unverified");
    assert_eq!(fresh_item["has_evidence"], false);

    let stale_item = items
        .iter()
        .find(|i| i["key"] == "stale-rule")
        .expect("stale item");
    assert_eq!(stale_item["stale"], true);
    assert_eq!(stale_item["finding"], "unverified");
    assert_eq!(stale_item["has_evidence"], false);
    assert_eq!(stale_item["recommended_decision"], "keep");

    // Pending returns the same batch.
    let pending = call(&api, "workflows.lessons_audit.pending", json!({})).unwrap();
    assert_eq!(pending["batch"]["id"], batch_id);

    // Verify is rejected when the audit snapshot has no verification evidence.
    assert!(matches!(
        call(
            &api,
            "workflows.lessons_audit.apply",
            json!({
                "idempotency_key": "wf-audit-apply-verify-no-evidence",
                "batch_id": batch_id,
                "decisions": [{
                    "scope": "global",
                    "key": "fresh-rule",
                    "decision": "verify",
                    "expected_confirmed_at_ms": now_ms,
                    "expected_text": "Always run cargo check with out-of-tree target dir."
                }]
            })
        ),
        Err(RpcError::InvalidParamsDetail(_))
    ));

    // Out-of-batch decision is rejected before touching any entries.
    assert!(matches!(
        call(
            &api,
            "workflows.lessons_audit.apply",
            json!({
                "idempotency_key": "wf-audit-apply-unknown",
                "batch_id": batch_id,
                "decisions": [{
                    "scope": "global",
                    "key": "not-in-batch",
                    "decision": "archive",
                    "expected_confirmed_at_ms": now_ms,
                    "expected_text": "nope"
                }]
            })
        ),
        Err(RpcError::InvalidParamsDetail(_))
    ));

    // Mutate `fresh-rule` out-of-band before apply to trigger `skipped_changed`.
    api.store
        .set_memory_entry(
            MemoryKind::Learning,
            &MemoryScope::Global,
            "fresh-rule",
            "Updated out of band.",
            MemoryWriter::User,
            now_ms + 1000,
        )
        .unwrap();

    // Partial batch apply is rejected so remaining items are never silently dropped.
    assert!(matches!(
        call(
            &api,
            "workflows.lessons_audit.apply",
            json!({
                "idempotency_key": "wf-audit-apply-partial",
                "batch_id": batch_id,
                "decisions": [{
                    "scope": "global",
                    "key": "stale-rule",
                    "decision": "keep",
                    "expected_confirmed_at_ms": stale_ms,
                    "expected_text": "Legacy build flag --old-mode."
                }]
            })
        ),
        Err(RpcError::InvalidParamsDetail(_))
    ));

    // Caller cannot bypass `skipped_changed` by supplying the mutated live text.
    assert!(matches!(
        call(
            &api,
            "workflows.lessons_audit.apply",
            json!({
                "idempotency_key": "wf-audit-apply-bypass",
                "batch_id": batch_id,
                "decisions": [{
                    "scope": "global",
                    "key": "fresh-rule",
                    "decision": "archive",
                    "expected_confirmed_at_ms": now_ms + 1000,
                    "expected_text": "Updated out of band."
                }]
            })
        ),
        Err(RpcError::InvalidParamsDetail(_))
    ));

    let applied = call(
        &api,
        "workflows.lessons_audit.apply",
        json!({
            "idempotency_key": "wf-audit-apply-1",
            "batch_id": batch_id,
            "decisions": [
                {
                    "scope": "global",
                    "key": "fresh-rule",
                    "decision": "archive",
                    "expected_confirmed_at_ms": now_ms,
                    "expected_text": "Always run cargo check with out-of-tree target dir."
                },
                {
                    "scope": "global",
                    "key": "stale-rule",
                    "decision": "replace",
                    "replacement_text": "Use standard cargo check without --old-mode.",
                    "expected_confirmed_at_ms": stale_ms,
                    "expected_text": "Legacy build flag --old-mode."
                }
            ]
        }),
    )
    .unwrap();
    let results = applied["results"].as_array().unwrap();
    assert_eq!(results.len(), 2);
    assert_eq!(results[0]["key"], "fresh-rule");
    assert_eq!(results[0]["status"], "skipped_changed");
    assert_eq!(results[1]["key"], "stale-rule");
    assert_eq!(results[1]["status"], "replaced");

    // Pending batch is now cleared (applied).
    let after = call(&api, "workflows.lessons_audit.pending", json!({})).unwrap();
    assert!(after["batch"].is_null());

    // Live store kept out-of-band edit and applied replacement.
    let live = api
        .store
        .memory_entries(MemoryKind::Learning, &MemoryScope::Global)
        .unwrap();
    let fresh_live = live.iter().find(|e| e.key == "fresh-rule").unwrap();
    assert_eq!(fresh_live.text, "Updated out of band.");
    let stale_live = live.iter().find(|e| e.key == "stale-rule").unwrap();
    assert_eq!(stale_live.text, "Use standard cargo check without --old-mode.");

    // Atomic claim prevents two concurrent sweeps from starting on the same scope.
    assert!(api
        .store
        .claim_pending_lesson_sweep("global", 1_000, 9_000, "missing-turn")
        .unwrap());
    assert!(!api
        .store
        .claim_pending_lesson_sweep("global", 1_000, 9_500, "second-turn")
        .unwrap());
    // Reconciling a pending sweep whose turn never completed leaves `last_swept_at_ms` unchanged.
    let reconciled = api.store.reconcile_lesson_checkpoints().unwrap();
    assert_eq!(reconciled.len(), 1);
    assert_eq!(reconciled[0].last_swept_at_ms, 1_000);
    assert!(reconciled[0].pending_turn_id.is_none());
}
