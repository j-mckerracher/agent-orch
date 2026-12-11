//! The handoff receipt (DPES-880 S2, migration 0098): a claim writes `pending` once and a repeat of
//! the same binding returns that row; a changed binding is refused; every legal edge moves the
//! receipt and bumps its version; the store and the triggers refuse every other edge; a claim checks
//! the run and the attempt against the task; a page is bounded. A temporary SQLite file only; no
//! network.

use std::path::Path;

use orchestrator_core::approval::{
    Actor, ApprovalAction, ApprovalActionKind, ApproverAllowlist, ParameterDigest,
};
use orchestrator_core::assignment_profile::{AssignmentProfile, TaskAssignment};
use orchestrator_core::authorization::ActionKind;
use orchestrator_core::contract::{
    AutonomyPolicy, DeliveryPolicy, ExecutionTarget, ModelSelection, TaskContract, TaskKind,
    VerificationPolicy,
};
use orchestrator_core::permission::PermissionLevel;
use orchestrator_core::records::{Project, Workspace};
use orchestrator_core::task::TaskEvent;
use orchestrator_store::{
    HandoffBinding, HandoffClaim, HandoffError, HandoffPullRequest, HandoffReceipt, HandoffState,
    ProjectDefaultsRow, SqliteStore, Store, StoreError, HANDOFF_PAGE_SIZE,
};
use serde_json::json;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::Connection;

const PROJECT: &str = "project-cloud";
const RUN: &str = "run_0123456789abcdef0123456789abcdef";
const OTHER_RUN: &str = "run_fedcba9876543210fedcba9876543210";
const BASE: &str = "1111111111111111111111111111111111111111";
const CANDIDATE: &str = "2222222222222222222222222222222222222222";
const OTHER_CANDIDATE: &str = "3333333333333333333333333333333333333333";
const UPPER_BASE: &str = "ABCDEF0123456789ABCDEF0123456789ABCDEF01";
const BRANCH: &str = "feat/cloud-candidate-a";

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

fn cloud_contract(id: &str) -> TaskContract {
    TaskContract {
        cloud_overflow: None,
        id: id.to_owned(),
        project_id: PROJECT.to_owned(),
        parent_id: None,
        objective: "Add a unit test.".to_owned(),
        kind: TaskKind::Implement,
        agent: "pi".to_owned(),
        dependencies: Vec::new(),
        verification: VerificationPolicy::None,
        delivery: DeliveryPolicy::ReportOnly,
        autonomy: AutonomyPolicy::WorkspaceWrites,
        max_retries: 2,
        max_repairs: 0,
        model_selection: Some(ModelSelection {
            model: Some("gemini-3.8-flash".to_owned()),
            effort: Some("low".to_owned()),
        }),
        permission: PermissionLevel::Restricted,
        work_item: None,
        execution_target: Some(ExecutionTarget::Cloud),
        title: None,
    }
}

fn store_with_project(path: &Path) -> SqliteStore {
    let store = SqliteStore::new(path).unwrap();
    store
        .register_project(&Project {
            id: PROJECT.to_owned(),
            root_path: "/work/project".to_owned(),
            settings: json!({}),
        })
        .unwrap();
    store
}

fn admit(store: &SqliteStore, task: &str) {
    let contract = cloud_contract(task);
    let assignment =
        TaskAssignment::provisional_in_place(AssignmentProfile::Standard, &contract).unwrap();
    store.create(&contract, &assignment).unwrap();
    store.transition(&contract.id, TaskEvent::Admit).unwrap();
    store
        .ensure_cloud_request(task, &format!("uuid-{task}"))
        .unwrap();
}

/// A cloud task whose first run is `run`, started on attempt 1.
fn start_cloud_task(store: &SqliteStore, task: &str, run: &str) {
    admit(store, task);
    store.start_cloud_run(task, run).unwrap();
}

fn binding(task: &str, run: &str, attempt: u32) -> HandoffBinding {
    HandoffBinding {
        task_id: task.to_owned(),
        run_id: run.to_owned(),
        attempt,
        base_sha: BASE.to_owned(),
        candidate_sha: CANDIDATE.to_owned(),
        branch: BRANCH.to_owned(),
    }
}

fn claimed(claim: HandoffClaim) -> HandoffReceipt {
    match claim {
        HandoffClaim::Claimed(receipt) => receipt,
        other => panic!("expected a new receipt, got {other:?}"),
    }
}

/// Runs one statement on a second connection. Test-only: every statement is a literal written in
/// this file.
fn raw_exec(path: &Path, sql: &str) -> Result<(), String> {
    runtime().block_on(async {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .foreign_keys(true);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
            .execute(&mut connection)
            .await
            .map(|_| ())
            .map_err(|error| error.to_string())
    })
}

#[test]
fn a_claim_writes_pending_once_and_a_repeat_of_the_same_binding_returns_that_row() {
    let directory = tempfile::tempdir().unwrap();
    let store = store_with_project(&directory.path().join("store.sqlite"));
    start_cloud_task(&store, "cloud-1", RUN);
    let first = claimed(
        store
            .claim_handoff_receipt(&binding("cloud-1", RUN, 1))
            .unwrap(),
    );
    assert_eq!(first.state, HandoffState::Pending);
    assert_eq!(first.version, 1);
    assert_eq!(first.reason, None);
    assert_eq!(first.binding, binding("cloud-1", RUN, 1));
    let again = store
        .claim_handoff_receipt(&binding("cloud-1", RUN, 1))
        .unwrap();
    assert_eq!(again, HandoffClaim::Existing(first.clone()));
    assert_eq!(
        store.handoff_receipt("cloud-1", RUN, 1).unwrap(),
        Some(first)
    );
}

#[test]
fn a_changed_base_candidate_or_branch_under_the_same_key_is_refused_and_writes_nothing() {
    let directory = tempfile::tempdir().unwrap();
    let store = store_with_project(&directory.path().join("store.sqlite"));
    start_cloud_task(&store, "cloud-1", RUN);
    let stored = claimed(
        store
            .claim_handoff_receipt(&binding("cloud-1", RUN, 1))
            .unwrap(),
    );
    let changed = [
        HandoffBinding {
            base_sha: OTHER_CANDIDATE.to_owned(),
            ..binding("cloud-1", RUN, 1)
        },
        HandoffBinding {
            candidate_sha: OTHER_CANDIDATE.to_owned(),
            ..binding("cloud-1", RUN, 1)
        },
        HandoffBinding {
            branch: "feat/another-branch".to_owned(),
            ..binding("cloud-1", RUN, 1)
        },
    ];
    for other in changed {
        let error = store.claim_handoff_receipt(&other).unwrap_err();
        assert_eq!(HandoffError::of(&error), Some(HandoffError::BindingChanged));
    }
    assert_eq!(
        store.handoff_receipt("cloud-1", RUN, 1).unwrap(),
        Some(stored)
    );
}

#[test]
fn every_legal_edge_moves_the_receipt_and_bumps_its_version() {
    let directory = tempfile::tempdir().unwrap();
    let store = store_with_project(&directory.path().join("store.sqlite"));
    start_cloud_task(&store, "cloud-1", RUN);
    claimed(
        store
            .claim_handoff_receipt(&binding("cloud-1", RUN, 1))
            .unwrap(),
    );
    // Nothing is adopted yet, so no caller may push.
    assert!(!store
        .issue_handoff_pr("cloud-1", RUN, 1, None, None)
        .unwrap());
    let adopted = store
        .advance_handoff_receipt("cloud-1", RUN, 1, HandoffState::Adopted, None)
        .unwrap();
    assert_eq!((adopted.state, adopted.version), (HandoffState::Adopted, 2));
    // Exactly one caller moves adopted to pr_pending and may push and create.
    assert!(store
        .issue_handoff_pr("cloud-1", RUN, 1, None, None)
        .unwrap());
    assert!(!store
        .issue_handoff_pr("cloud-1", RUN, 1, None, None)
        .unwrap());
    let intent = store.handoff_receipt("cloud-1", RUN, 1).unwrap().unwrap();
    assert_eq!((intent.state, intent.version), (HandoffState::PrPending, 3));
    let opened = store
        .settle_handoff_pr_opened("cloud-1", RUN, 1, &pull_request(7))
        .unwrap();
    assert_eq!((opened.state, opened.version), (HandoffState::PrOpened, 4));
    assert_eq!(opened.binding, binding("cloud-1", RUN, 1));
}

#[test]
fn a_receipt_fails_with_a_reason_from_each_open_state_and_then_stays_failed() {
    let directory = tempfile::tempdir().unwrap();
    let store = store_with_project(&directory.path().join("store.sqlite"));
    // One task per open state the failure can come from.
    for (task, adopt, issue) in [
        ("cloud-pending", false, false),
        ("cloud-adopted", true, false),
        ("cloud-intent", true, true),
    ] {
        start_cloud_task(&store, task, RUN);
        claimed(store.claim_handoff_receipt(&binding(task, RUN, 1)).unwrap());
        if adopt {
            store
                .advance_handoff_receipt(task, RUN, 1, HandoffState::Adopted, None)
                .unwrap();
        }
        if issue {
            assert!(store.issue_handoff_pr(task, RUN, 1, None, None).unwrap());
        }
        let failed = store
            .advance_handoff_receipt(
                task,
                RUN,
                1,
                HandoffState::Failed,
                Some("pr_create_refused"),
            )
            .unwrap();
        assert_eq!(failed.state, HandoffState::Failed);
        assert_eq!(failed.reason.as_deref(), Some("pr_create_refused"));
        // A move to failed again returns the row: the first reason stays.
        let again = store
            .advance_handoff_receipt(task, RUN, 1, HandoffState::Failed, Some("other"))
            .unwrap();
        assert_eq!(again, failed);
        let error = store
            .advance_handoff_receipt(task, RUN, 1, HandoffState::PrOpened, None)
            .unwrap_err();
        assert_eq!(
            HandoffError::of(&error),
            Some(HandoffError::IllegalTransition),
            "{task}: failed is final"
        );
    }
}

#[test]
fn the_store_refuses_every_edge_the_state_machine_does_not_have() {
    let directory = tempfile::tempdir().unwrap();
    let store = store_with_project(&directory.path().join("store.sqlite"));
    start_cloud_task(&store, "cloud-1", RUN);
    claimed(
        store
            .claim_handoff_receipt(&binding("cloud-1", RUN, 1))
            .unwrap(),
    );
    for to in [HandoffState::PrPending, HandoffState::PrOpened] {
        let error = store
            .advance_handoff_receipt("cloud-1", RUN, 1, to, None)
            .unwrap_err();
        assert_eq!(
            HandoffError::of(&error),
            Some(HandoffError::IllegalTransition),
            "pending -> {to:?}"
        );
    }
    // A reason belongs to failed alone, and failed needs one of a valid shape.
    let error = store
        .advance_handoff_receipt("cloud-1", RUN, 1, HandoffState::Adopted, Some("late"))
        .unwrap_err();
    assert_eq!(HandoffError::of(&error), Some(HandoffError::BadReason));
    let error = store
        .advance_handoff_receipt("cloud-1", RUN, 1, HandoffState::Failed, None)
        .unwrap_err();
    assert_eq!(HandoffError::of(&error), Some(HandoffError::BadReason));
    let error = store
        .advance_handoff_receipt("cloud-1", RUN, 1, HandoffState::Failed, Some("Bad Code"))
        .unwrap_err();
    assert_eq!(HandoffError::of(&error), Some(HandoffError::BadReason));
    // Adopted cannot go back to pending, skip to pr_opened, or bypass issue_handoff_pr for pr_pending.
    store
        .advance_handoff_receipt("cloud-1", RUN, 1, HandoffState::Adopted, None)
        .unwrap();
    for to in [
        HandoffState::Pending,
        HandoffState::PrPending,
        HandoffState::PrOpened,
    ] {
        let error = store
            .advance_handoff_receipt("cloud-1", RUN, 1, to, None)
            .unwrap_err();
        assert_eq!(
            HandoffError::of(&error),
            Some(HandoffError::IllegalTransition),
            "adopted -> {to:?}"
        );
    }
    // A move to the state the receipt already has returns it unchanged.
    let same = store
        .advance_handoff_receipt("cloud-1", RUN, 1, HandoffState::Adopted, None)
        .unwrap();
    assert_eq!((same.state, same.version), (HandoffState::Adopted, 2));
}

#[test]
fn the_triggers_refuse_an_illegal_edge_a_binding_change_a_settled_change_and_a_delete() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let store = store_with_project(&path);
    start_cloud_task(&store, "cloud-1", RUN);
    claimed(
        store
            .claim_handoff_receipt(&binding("cloud-1", RUN, 1))
            .unwrap(),
    );
    // A second connection cannot insert directly into a non-pending state or with version != 1.
    start_cloud_task(&store, "cloud-direct", RUN);
    let direct_opened = raw_exec(
        &path,
        "INSERT INTO handoff_receipts \
         (task_id, run_id, attempt, base_sha, candidate_sha, branch, state, version) \
         VALUES ('cloud-direct', 'run_0123456789abcdef0123456789abcdef', 1, \
         '1111111111111111111111111111111111111111', \
         '2222222222222222222222222222222222222222', 'feat/cloud-candidate-a', 'pr_opened', 1)",
    )
    .unwrap_err();
    assert!(
        direct_opened.contains("start in pending"),
        "{direct_opened}"
    );
    let direct_version = raw_exec(
        &path,
        "INSERT INTO handoff_receipts \
         (task_id, run_id, attempt, base_sha, candidate_sha, branch, state, version) \
         VALUES ('cloud-direct', 'run_0123456789abcdef0123456789abcdef', 1, \
         '1111111111111111111111111111111111111111', \
         '2222222222222222222222222222222222222222', 'feat/cloud-candidate-a', 'pending', 2)",
    )
    .unwrap_err();
    assert!(
        direct_version.contains("start in pending"),
        "{direct_version}"
    );
    let replaced = raw_exec(
        &path,
        "INSERT OR REPLACE INTO handoff_receipts \
         (task_id, run_id, attempt, base_sha, candidate_sha, branch, state, version) \
         VALUES ('cloud-1', 'run_0123456789abcdef0123456789abcdef', 1, \
         '3333333333333333333333333333333333333333', \
         '4444444444444444444444444444444444444444', 'feat/replaced', 'pending', 1)",
    )
    .unwrap_err();
    assert!(replaced.contains("already taken"), "{replaced}");
    // State change without version bump, or version bump without state change, is refused.
    let no_bump = raw_exec(
        &path,
        "UPDATE handoff_receipts SET state = 'adopted' WHERE task_id = 'cloud-1'",
    )
    .unwrap_err();
    assert!(
        no_bump.contains("illegal handoff receipt transition"),
        "{no_bump}"
    );
    let fake_bump = raw_exec(
        &path,
        "UPDATE handoff_receipts SET version = version + 1 WHERE task_id = 'cloud-1'",
    )
    .unwrap_err();
    assert!(
        fake_bump.contains("illegal handoff receipt transition"),
        "{fake_bump}"
    );
    let skipped = raw_exec(
        &path,
        "UPDATE handoff_receipts SET state = 'pr_opened', version = version + 1 WHERE task_id = 'cloud-1'",
    )
    .unwrap_err();
    assert!(
        skipped.contains("illegal handoff receipt transition"),
        "{skipped}"
    );
    let rebound = raw_exec(
        &path,
        "UPDATE handoff_receipts SET candidate_sha = '3333333333333333333333333333333333333333' \
         WHERE task_id = 'cloud-1'",
    )
    .unwrap_err();
    assert!(rebound.contains("never changes its binding"), "{rebound}");
    let deleted = raw_exec(
        &path,
        "DELETE FROM handoff_receipts WHERE task_id = 'cloud-1'",
    )
    .unwrap_err();
    assert!(deleted.contains("never deleted"), "{deleted}");
    store
        .advance_handoff_receipt("cloud-1", RUN, 1, HandoffState::Failed, Some("refused"))
        .unwrap();
    let settled = raw_exec(
        &path,
        "UPDATE handoff_receipts SET reason = 'other' WHERE task_id = 'cloud-1'",
    )
    .unwrap_err();
    assert!(
        settled.contains("a settled handoff receipt never changes"),
        "{settled}"
    );
    let stored = store.handoff_receipt("cloud-1", RUN, 1).unwrap().unwrap();
    assert_eq!(
        (stored.state, stored.reason.as_deref()),
        (HandoffState::Failed, Some("refused"))
    );
}

#[test]
fn a_claim_needs_the_run_the_task_started_and_the_tasks_newest_attempt() {
    let directory = tempfile::tempdir().unwrap();
    let store = store_with_project(&directory.path().join("store.sqlite"));
    admit(&store, "cloud-1");
    // A launch that fails before its run is attempt 1. The retry then starts RUN as attempt 2.
    store
        .fail_cloud_task("cloud-1", "launch_refused", None)
        .unwrap();
    store.retry_cloud_task("cloud-1", "retry_allowed").unwrap();
    store.start_cloud_run("cloud-1", RUN).unwrap();
    let error = store
        .claim_handoff_receipt(&binding("cloud-1", OTHER_RUN, 2))
        .unwrap_err();
    assert!(
        matches!(
            error,
            StoreError::RecordNotFound {
                entity: "cloud_run",
                ..
            }
        ),
        "{error:?}"
    );
    // Attempt 1 exists, but the run started on attempt 2.
    let error = store
        .claim_handoff_receipt(&binding("cloud-1", RUN, 1))
        .unwrap_err();
    assert!(
        matches!(
            error,
            StoreError::RecordNotFound {
                entity: "cloud_attempt",
                ..
            }
        ),
        "{error:?}"
    );
    // An attempt the task never made.
    let error = store
        .claim_handoff_receipt(&binding("cloud-1", RUN, 9))
        .unwrap_err();
    assert!(
        matches!(
            error,
            StoreError::RecordNotFound {
                entity: "cloud_attempt",
                ..
            }
        ),
        "{error:?}"
    );
    assert_eq!(store.handoff_receipt("cloud-1", RUN, 1).unwrap(), None);
    let receipt = claimed(
        store
            .claim_handoff_receipt(&binding("cloud-1", RUN, 2))
            .unwrap(),
    );
    assert_eq!(receipt.binding.attempt, 2);
    // A retention sweep that clears cloud_requests does not break claiming a started run.
    admit(&store, "cloud-swept");
    store.start_cloud_run("cloud-swept", RUN).unwrap();
    raw_exec(
        &directory.path().join("store.sqlite"),
        "DELETE FROM cloud_requests WHERE task_id = 'cloud-swept'",
    )
    .unwrap();
    let swept_receipt = claimed(
        store
            .claim_handoff_receipt(&binding("cloud-swept", RUN, 1))
            .unwrap(),
    );
    assert_eq!(swept_receipt.binding.run_id, RUN);
}

#[test]
fn a_task_with_an_open_receipt_takes_no_second_one_and_the_database_refuses_one_too() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let store = store_with_project(&path);
    start_cloud_task(&store, "cloud-1", RUN);
    claimed(
        store
            .claim_handoff_receipt(&binding("cloud-1", RUN, 1))
            .unwrap(),
    );
    // Part B writes one attempt per run. A second attempt is written here by hand, as a later
    // writer would write it.
    raw_exec(
        &path,
        "INSERT INTO attempts (id, task_id, attempt_number, state, failure_reason) \
         VALUES ('cloud-1-cloud-a2', 'cloud-1', 2, 'running', NULL)",
    )
    .unwrap();
    let error = store
        .claim_handoff_receipt(&binding("cloud-1", RUN, 2))
        .unwrap_err();
    assert_eq!(HandoffError::of(&error), Some(HandoffError::TaskBusy));
    // The database refuses a second active receipt for the task even when the store is bypassed.
    let refused = raw_exec(
        &path,
        "INSERT INTO handoff_receipts \
         (task_id, run_id, attempt, base_sha, candidate_sha, branch, state) \
         VALUES ('cloud-1', 'run_0123456789abcdef0123456789abcdef', 2, \
         '1111111111111111111111111111111111111111', \
         '2222222222222222222222222222222222222222', 'feat/cloud-candidate-a', 'pending')",
    )
    .unwrap_err();
    assert!(refused.contains("already taken"), "{refused}");
    // Once pr_opened is reached, a second receipt for the same task is still refused at the DB layer.
    store
        .advance_handoff_receipt("cloud-1", RUN, 1, HandoffState::Adopted, None)
        .unwrap();
    assert!(store
        .issue_handoff_pr("cloud-1", RUN, 1, None, None)
        .unwrap());
    store
        .settle_handoff_pr_opened("cloud-1", RUN, 1, &pull_request(7))
        .unwrap();
    let after_open = raw_exec(
        &path,
        "INSERT INTO handoff_receipts \
         (task_id, run_id, attempt, base_sha, candidate_sha, branch, state) \
         VALUES ('cloud-1', 'run_0123456789abcdef0123456789abcdef', 2, \
         '1111111111111111111111111111111111111111', \
         '2222222222222222222222222222222222222222', 'feat/cloud-candidate-a', 'pending')",
    )
    .unwrap_err();
    assert!(after_open.contains("already taken"), "{after_open}");
}

#[test]
fn a_malformed_binding_is_refused_before_anything_is_written() {
    let directory = tempfile::tempdir().unwrap();
    let store = store_with_project(&directory.path().join("store.sqlite"));
    start_cloud_task(&store, "cloud-1", RUN);
    let cases = [
        (
            HandoffBinding {
                run_id: "run/0".to_owned(),
                ..binding("cloud-1", RUN, 1)
            },
            HandoffError::BadRunId,
        ),
        (binding("cloud-1", RUN, 0), HandoffError::BadAttempt),
        (
            HandoffBinding {
                base_sha: UPPER_BASE.to_owned(),
                ..binding("cloud-1", RUN, 1)
            },
            HandoffError::BadSha,
        ),
        (
            HandoffBinding {
                candidate_sha: "2222".to_owned(),
                ..binding("cloud-1", RUN, 1)
            },
            HandoffError::BadSha,
        ),
        (
            HandoffBinding {
                branch: "feat/line\nbreak".to_owned(),
                ..binding("cloud-1", RUN, 1)
            },
            HandoffError::BadBranch,
        ),
        (
            HandoffBinding {
                branch: "feat/nel\u{0085}char".to_owned(),
                ..binding("cloud-1", RUN, 1)
            },
            HandoffError::BadBranch,
        ),
        (
            HandoffBinding {
                branch: String::new(),
                ..binding("cloud-1", RUN, 1)
            },
            HandoffError::BadBranch,
        ),
    ];
    for (bad, expected) in cases {
        let error = store.claim_handoff_receipt(&bad).unwrap_err();
        assert_eq!(HandoffError::of(&error), Some(expected), "{bad:?}");
    }
    assert_eq!(store.handoff_receipt("cloud-1", RUN, 1).unwrap(), None);
    // Multi-byte UTF-8 branch names under 255 characters are accepted (matching pull_requests).
    let utf8_branch = format!("feat/{}/{}", "é".repeat(64), "é".repeat(64));
    let utf8_binding = HandoffBinding {
        branch: utf8_branch,
        ..binding("cloud-1", RUN, 1)
    };
    assert!(matches!(
        store.claim_handoff_receipt(&utf8_binding).unwrap(),
        HandoffClaim::Claimed(_)
    ));
}

#[test]
fn a_page_of_receipts_is_bounded_and_reads_in_rowid_order() {
    let directory = tempfile::tempdir().unwrap();
    let store = store_with_project(&directory.path().join("store.sqlite"));
    for number in 0..=HANDOFF_PAGE_SIZE {
        let task = format!("cloud-{number:03}");
        start_cloud_task(&store, &task, RUN);
        claimed(
            store
                .claim_handoff_receipt(&binding(&task, RUN, 1))
                .unwrap(),
        );
    }
    let first = store
        .handoff_receipt_page(HandoffState::Pending, 0)
        .unwrap();
    assert_eq!(first.len(), HANDOFF_PAGE_SIZE);
    assert!(first.windows(2).all(|pair| pair[0].0 < pair[1].0));
    let cursor = first.last().unwrap().0;
    let second = store
        .handoff_receipt_page(HandoffState::Pending, cursor)
        .unwrap();
    assert_eq!(second.len(), 1);
    assert!(second[0].0 > cursor);
    assert!(store
        .handoff_receipt_page(HandoffState::Pending, second[0].0)
        .unwrap()
        .is_empty());
    assert!(store
        .handoff_receipt_page(HandoffState::Failed, 0)
        .unwrap()
        .is_empty());
}

fn pull_request(number: u32) -> HandoffPullRequest {
    HandoffPullRequest {
        number,
        url: format!("https://github.com/acme/widgets/pull/{number}"),
        repository: "acme/widgets".to_owned(),
        base_branch: "main".to_owned(),
        pushed_sha: CANDIDATE.to_owned(),
    }
}

/// A cloud receipt in `pr_pending`, the one state that may open a pull request.
fn pr_pending_receipt(store: &SqliteStore, task: &str) {
    start_cloud_task(store, task, RUN);
    claimed(store.claim_handoff_receipt(&binding(task, RUN, 1)).unwrap());
    store
        .advance_handoff_receipt(task, RUN, 1, HandoffState::Adopted, None)
        .unwrap();
    assert!(store.issue_handoff_pr(task, RUN, 1, None, None).unwrap());
}

#[test]
fn settling_a_pr_pending_receipt_records_the_pull_request_and_then_stays_settled() {
    let directory = tempfile::tempdir().unwrap();
    let store = store_with_project(&directory.path().join("store.sqlite"));
    pr_pending_receipt(&store, "cloud-1");
    let opened = store
        .settle_handoff_pr_opened("cloud-1", RUN, 1, &pull_request(7))
        .unwrap();
    assert_eq!(opened.state, HandoffState::PrOpened);
    assert_eq!(opened.version, 4);
    assert_eq!(opened.pull_request, Some(pull_request(7)));
    assert_eq!(
        store
            .settle_handoff_pr_opened("cloud-1", RUN, 1, &pull_request(7))
            .unwrap(),
        opened
    );
    let other = store
        .settle_handoff_pr_opened("cloud-1", RUN, 1, &pull_request(8))
        .unwrap_err();
    assert_eq!(
        HandoffError::of(&other),
        Some(HandoffError::IllegalTransition)
    );
    let failed = store
        .advance_handoff_receipt("cloud-1", RUN, 1, HandoffState::Failed, Some("late"))
        .unwrap_err();
    assert_eq!(
        HandoffError::of(&failed),
        Some(HandoffError::IllegalTransition)
    );
}

#[test]
fn settling_refuses_another_commit_a_forged_url_and_a_receipt_before_pr_pending() {
    let directory = tempfile::tempdir().unwrap();
    let store = store_with_project(&directory.path().join("store.sqlite"));
    start_cloud_task(&store, "cloud-1", RUN);
    claimed(
        store
            .claim_handoff_receipt(&binding("cloud-1", RUN, 1))
            .unwrap(),
    );
    store
        .advance_handoff_receipt("cloud-1", RUN, 1, HandoffState::Adopted, None)
        .unwrap();
    let early = store
        .settle_handoff_pr_opened("cloud-1", RUN, 1, &pull_request(7))
        .unwrap_err();
    assert_eq!(
        HandoffError::of(&early),
        Some(HandoffError::IllegalTransition)
    );
    assert!(store
        .issue_handoff_pr("cloud-1", RUN, 1, None, None)
        .unwrap());
    let other_commit = HandoffPullRequest {
        pushed_sha: OTHER_CANDIDATE.to_owned(),
        ..pull_request(7)
    };
    let unrelated = store
        .settle_handoff_pr_opened("cloud-1", RUN, 1, &other_commit)
        .unwrap_err();
    assert_eq!(
        HandoffError::of(&unrelated),
        Some(HandoffError::BadPullRequest)
    );
    let forged = HandoffPullRequest {
        url: "https://github.com/acme/widgets/pull/8".to_owned(),
        ..pull_request(7)
    };
    let refused = store
        .settle_handoff_pr_opened("cloud-1", RUN, 1, &forged)
        .unwrap_err();
    assert_eq!(
        HandoffError::of(&refused),
        Some(HandoffError::BadPullRequest)
    );
    let receipt = store.handoff_receipt("cloud-1", RUN, 1).unwrap().unwrap();
    assert_eq!(receipt.state, HandoffState::PrPending);
    assert_eq!(receipt.pull_request, None);
}

#[test]
fn the_table_refuses_a_pr_opened_row_without_its_pull_request_facts() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let store = store_with_project(&path);
    pr_pending_receipt(&store, "cloud-1");
    let bare = raw_exec(
        &path,
        "UPDATE handoff_receipts SET state = 'pr_opened', version = version + 1 \
         WHERE task_id = 'cloud-1'",
    )
    .unwrap_err();
    assert!(bare.contains("CHECK constraint failed"), "{bare}");
    let receipt = store.handoff_receipt("cloud-1", RUN, 1).unwrap().unwrap();
    assert_eq!(receipt.state, HandoffState::PrPending);
}

/// The change of `task`'s receipt to `to`, as one raw UPDATE. It bumps the version and sets the
/// columns that state's CHECK constraint needs. Built from this file's constants only.
fn change_to(task: &str, to: HandoffState) -> String {
    let columns = match to {
        HandoffState::Failed => ", reason = 'refused'".to_owned(),
        HandoffState::PrOpened => format!(
            ", pr_number = 7, pr_url = 'https://github.com/acme/widgets/pull/7', \
             repository = 'acme/widgets', base_branch = 'main', pushed_sha = '{CANDIDATE}'"
        ),
        _ => String::new(),
    };
    format!(
        "UPDATE handoff_receipts SET state = '{}', version = version + 1{columns} \
         WHERE task_id = '{task}'",
        to.as_str()
    )
}

/// A cloud receipt for `task` in `state`, reached through the store's own edges.
fn receipt_in(store: &SqliteStore, task: &str, state: HandoffState) {
    if matches!(state, HandoffState::PrPending | HandoffState::PrOpened) {
        pr_pending_receipt(store, task);
        if state == HandoffState::PrOpened {
            store
                .settle_handoff_pr_opened(task, RUN, 1, &pull_request(7))
                .unwrap();
        }
        return;
    }
    start_cloud_task(store, task, RUN);
    claimed(store.claim_handoff_receipt(&binding(task, RUN, 1)).unwrap());
    match state {
        HandoffState::Adopted => {
            store
                .advance_handoff_receipt(task, RUN, 1, HandoffState::Adopted, None)
                .unwrap();
        }
        HandoffState::Failed => {
            store
                .advance_handoff_receipt(task, RUN, 1, HandoffState::Failed, Some("refused"))
                .unwrap();
        }
        _ => {}
    }
}

/// Every state change, tried as one raw UPDATE on a second connection: the six edges of migrations
/// 0098 and 0099, the one migration 0100 adds, and no other. Each change starts from its own
/// receipt, so no change alters a receipt another one reads. The triggers decide here, not
/// `can_become`.
#[test]
fn the_triggers_accept_the_six_old_edges_and_pr_pending_to_adopted_and_no_other() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let store = store_with_project(&path);
    let states = [
        HandoffState::Pending,
        HandoffState::Adopted,
        HandoffState::PrPending,
        HandoffState::PrOpened,
        HandoffState::Failed,
    ];
    let accepted = [
        (HandoffState::Pending, HandoffState::Adopted),
        (HandoffState::Pending, HandoffState::Failed),
        (HandoffState::Adopted, HandoffState::PrPending),
        (HandoffState::Adopted, HandoffState::Failed),
        (HandoffState::PrPending, HandoffState::PrOpened),
        (HandoffState::PrPending, HandoffState::Failed),
        (HandoffState::PrPending, HandoffState::Adopted),
    ];
    for from in states {
        for to in states.into_iter().filter(|to| *to != from) {
            let task = format!("cloud-{}-{}", from.as_str(), to.as_str());
            receipt_in(&store, &task, from);
            let result = raw_exec(&path, &change_to(&task, to));
            assert_eq!(
                result.is_ok(),
                accepted.contains(&(from, to)),
                "{} -> {}: {result:?}",
                from.as_str(),
                to.as_str()
            );
        }
    }
}

#[test]
fn a_pr_pending_receipt_returns_to_adopted_and_one_caller_issues_it_again() {
    let directory = tempfile::tempdir().unwrap();
    let store = store_with_project(&directory.path().join("store.sqlite"));
    pr_pending_receipt(&store, "cloud-1");
    let back = store
        .advance_handoff_receipt("cloud-1", RUN, 1, HandoffState::Adopted, None)
        .unwrap();
    assert_eq!((back.state, back.version), (HandoffState::Adopted, 4));
    // The compare-and-set that moves adopted to pr_pending is the only way back in.
    assert!(store
        .issue_handoff_pr("cloud-1", RUN, 1, None, None)
        .unwrap());
    assert!(!store
        .issue_handoff_pr("cloud-1", RUN, 1, None, None)
        .unwrap());
    let issued = store.handoff_receipt("cloud-1", RUN, 1).unwrap().unwrap();
    assert_eq!((issued.state, issued.version), (HandoffState::PrPending, 5));
}

fn allowlist() -> ApproverAllowlist {
    ApproverAllowlist::new("user-1", std::iter::empty::<String>()).expect("approval allowlist")
}

fn pull_request_grant(digest: u8) -> ApprovalAction {
    ApprovalAction::new(
        ApprovalActionKind::Delivery(ActionKind::PullRequestCreate),
        ParameterDigest::from_sha256([digest; 32]),
        CANDIDATE,
        "cloud-1",
    )
    .expect("approval action")
}

#[test]
fn an_issue_moves_only_for_a_grant_approved_for_exactly_this_action() {
    let dir = tempfile::tempdir().unwrap();
    let store = store_with_project(&dir.path().join("store.sqlite"));
    start_cloud_task(&store, "cloud-1", RUN);
    claimed(
        store
            .claim_handoff_receipt(&binding("cloud-1", RUN, 1))
            .unwrap(),
    );
    store
        .advance_handoff_receipt("cloud-1", RUN, 1, HandoffState::Adopted, None)
        .unwrap();
    let granted = pull_request_grant(7);
    let other = pull_request_grant(8);
    let agent = Actor::Agent("agent-1".into());
    let user = Actor::User("user-1".into());
    store
        .request_approval("pending", &granted, &agent, &allowlist())
        .unwrap();
    store
        .request_approval("granted", &granted, &agent, &allowlist())
        .unwrap();
    store
        .approve_approval("granted", &user, &allowlist())
        .unwrap();
    // Unknown, not yet granted, and granted for another action: each refuses and writes nothing.
    assert!(!store
        .issue_handoff_pr("cloud-1", RUN, 1, Some(("missing", &granted)), None)
        .unwrap());
    assert!(!store
        .issue_handoff_pr("cloud-1", RUN, 1, Some(("pending", &granted)), None)
        .unwrap());
    assert!(!store
        .issue_handoff_pr("cloud-1", RUN, 1, Some(("granted", &other)), None)
        .unwrap());
    let receipt = store.handoff_receipt("cloud-1", RUN, 1).unwrap().unwrap();
    assert_eq!((receipt.state, receipt.version), (HandoffState::Adopted, 2));
    // The one grant approved for this action moves the receipt.
    assert!(store
        .issue_handoff_pr(
            "cloud-1",
            RUN,
            1,
            Some(("granted", &granted)),
            Some(("main", None)),
        )
        .unwrap());
    let receipt = store.handoff_receipt("cloud-1", RUN, 1).unwrap().unwrap();
    assert_eq!(
        (receipt.state, receipt.version),
        (HandoffState::PrPending, 3)
    );
}

#[test]
fn an_issue_refuses_a_discarded_task_and_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let store = store_with_project(&dir.path().join("store.sqlite"));
    start_cloud_task(&store, "cloud-1", RUN);
    store
        .record_cloud_candidate("cloud-1", RUN, CANDIDATE)
        .unwrap();
    store
        .transition("cloud-1", TaskEvent::VerificationOutcome { passed: true })
        .unwrap();
    claimed(
        store
            .claim_handoff_receipt(&binding("cloud-1", RUN, 1))
            .unwrap(),
    );
    store
        .advance_handoff_receipt("cloud-1", RUN, 1, HandoffState::Adopted, None)
        .unwrap();
    store.discard_task_candidate("cloud-1").unwrap();
    assert!(store.task_discarded("cloud-1").unwrap());
    assert!(!store
        .issue_handoff_pr("cloud-1", RUN, 1, None, None)
        .unwrap());
    let receipt = store.handoff_receipt("cloud-1", RUN, 1).unwrap().unwrap();
    assert_eq!((receipt.state, receipt.version), (HandoffState::Adopted, 2));
}

/// A cloud candidate adopted under an open receipt, in a project in direct-PR mode, with its task archived the way an
/// archive leaves it.
fn archived_adopted_receipt(path: &Path) -> SqliteStore {
    let store = store_with_project(path);
    store
        .set_project_defaults(&ProjectDefaultsRow {
            project_id: PROJECT.to_owned(),
            mode: "direct-pr".to_owned(),
            base_branch: None,
            branch_prefix: None,
            checks: Vec::new(),
            focused_checks: Vec::new(),
            merge_method: "squash".to_owned(),
            cloud_execution: true,
            agent: None,
            rules: None,
            updated_at: String::new(),
        })
        .unwrap();
    start_cloud_task(&store, "cloud-1", RUN);
    store
        .record_cloud_candidate("cloud-1", RUN, CANDIDATE)
        .unwrap();
    store
        .transition("cloud-1", TaskEvent::VerificationOutcome { passed: true })
        .unwrap();
    claimed(
        store
            .claim_handoff_receipt(&binding("cloud-1", RUN, 1))
            .unwrap(),
    );
    store
        .advance_handoff_receipt("cloud-1", RUN, 1, HandoffState::Adopted, None)
        .unwrap();
    raw_exec(
        path,
        "UPDATE tasks SET archived_at = CURRENT_TIMESTAMP WHERE id = 'cloud-1'",
    )
    .unwrap();
    assert!(store.task_archived("cloud-1").unwrap());
    store
}

#[test]
fn an_issue_that_publishes_refuses_an_archived_task_and_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let store = archived_adopted_receipt(&dir.path().join("store.sqlite"));
    // A create names its delivery, so it may publish: the archived task is refused.
    assert!(!store
        .issue_handoff_pr("cloud-1", RUN, 1, None, Some(("main", None)))
        .unwrap());
    let receipt = store.handoff_receipt("cloud-1", RUN, 1).unwrap().unwrap();
    assert_eq!((receipt.state, receipt.version), (HandoffState::Adopted, 2));
}

#[test]
fn an_archived_task_still_records_a_pull_request_that_already_exists() {
    let dir = tempfile::tempdir().unwrap();
    let store = archived_adopted_receipt(&dir.path().join("store.sqlite"));
    // A readback names no delivery and publishes nothing, so the pull request the host shows is recorded.
    assert!(store
        .issue_handoff_pr("cloud-1", RUN, 1, None, None)
        .unwrap());
    let receipt = store.handoff_receipt("cloud-1", RUN, 1).unwrap().unwrap();
    assert_eq!(receipt.state, HandoffState::PrPending);
}

#[test]
fn a_new_receipt_carries_a_uuid_v7_that_a_repeat_claim_returns_unchanged() {
    let directory = tempfile::tempdir().unwrap();
    let store = store_with_project(&directory.path().join("store.sqlite"));
    start_cloud_task(&store, "cloud-1", RUN);
    let first = claimed(
        store
            .claim_handoff_receipt(&binding("cloud-1", RUN, 1))
            .unwrap(),
    );
    let id = first
        .correlation_id
        .clone()
        .expect("a new receipt carries a correlation id");
    assert_eq!(
        uuid::Uuid::parse_str(&id).unwrap().get_version_num(),
        7,
        "{id}"
    );
    let again = store
        .claim_handoff_receipt(&binding("cloud-1", RUN, 1))
        .unwrap();
    assert_eq!(again, HandoffClaim::Existing(first));
}

#[test]
fn an_attempts_correlation_id_is_minted_once_copied_to_its_receipt_and_found_by_lookup() {
    let directory = tempfile::tempdir().unwrap();
    let store = store_with_project(&directory.path().join("store.sqlite"));
    start_cloud_task(&store, "cloud-1", RUN);
    let attempt = store.attempts_for_task("cloud-1").unwrap()[0].id.clone();

    let minted = store
        .ensure_attempt_correlation_id("cloud-1", &attempt)
        .unwrap();
    let again = store
        .ensure_attempt_correlation_id("cloud-1", &attempt)
        .unwrap();
    assert_eq!(again, minted);
    assert_eq!(
        uuid::Uuid::parse_str(&minted).unwrap().get_version_num(),
        7,
        "{minted}"
    );
    assert_eq!(
        store.task_for_correlation_id(&minted).unwrap(),
        Some("cloud-1".to_owned())
    );
    assert_eq!(store.task_for_correlation_id("not-an-id").unwrap(), None);

    let receipt = claimed(
        store
            .claim_handoff_receipt(&binding("cloud-1", RUN, 1))
            .unwrap(),
    );
    assert_eq!(receipt.correlation_id, Some(minted));
}

#[test]
fn each_delivery_has_its_own_correlation_id_and_settling_keeps_it() {
    let directory = tempfile::tempdir().unwrap();
    let store = store_with_project(&directory.path().join("store.sqlite"));
    pr_pending_receipt(&store, "cloud-1");
    start_cloud_task(&store, "cloud-2", RUN);
    let before = store
        .handoff_receipt("cloud-1", RUN, 1)
        .unwrap()
        .unwrap()
        .correlation_id;
    let other = claimed(
        store
            .claim_handoff_receipt(&binding("cloud-2", RUN, 1))
            .unwrap(),
    );
    let opened = store
        .settle_handoff_pr_opened("cloud-1", RUN, 1, &pull_request(7))
        .unwrap();
    assert!(before.is_some());
    assert_eq!(opened.correlation_id, before);
    assert_ne!(other.correlation_id, before);
}

#[test]
fn the_database_refuses_a_correlation_id_that_is_not_a_uuid_v7_or_that_changes() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let store = store_with_project(&path);
    start_cloud_task(&store, "cloud-1", RUN);
    claimed(
        store
            .claim_handoff_receipt(&binding("cloud-1", RUN, 1))
            .unwrap(),
    );

    let changed = raw_exec(
        &path,
        "UPDATE handoff_receipts SET correlation_id = '0195c0de-0000-7000-8000-000000000000' \
         WHERE task_id = 'cloud-1'",
    )
    .unwrap_err();
    assert!(
        changed.contains("never changes its correlation id"),
        "{changed}"
    );

    start_cloud_task(&store, "cloud-2", RUN);
    // Each value breaks one rule of the canonical form, so the CHECK refuses it and no row is written.
    for malformed in [
        "0195c0de-0000-4000-8000-000000000000",
        "0195c0de-0000-7000-0000-000000000000",
        "0195c0de-0000-7000-8000-00000000000g",
        "0195C0DE-0000-7000-8000-000000000000",
        "0195c0de0-000-7000-8000-000000000000",
        "0195c0de-0000-7000-8000-00000000000",
    ] {
        let refused = raw_exec(
            &path,
            &format!(
                "INSERT INTO handoff_receipts \
                 (task_id, run_id, attempt, base_sha, candidate_sha, branch, state, correlation_id) \
                 VALUES ('cloud-2', '{RUN}', 1, '{BASE}', '{CANDIDATE}', '{BRANCH}', 'pending', \
                 '{malformed}')"
            ),
        )
        .unwrap_err();
        assert!(
            refused.contains("CHECK constraint failed"),
            "{malformed}: {refused}"
        );
    }
}

#[test]
fn a_hold_keeps_an_open_receipt_in_its_state_and_clears_when_the_receipt_moves_on() {
    let directory = tempfile::tempdir().unwrap();
    let store = store_with_project(&directory.path().join("store.sqlite"));
    start_cloud_task(&store, "cloud-1", RUN);
    claimed(
        store
            .claim_handoff_receipt(&binding("cloud-1", RUN, 1))
            .unwrap(),
    );

    let held = store
        .set_handoff_hold("cloud-1", RUN, 1, Some("admission_deferred"))
        .unwrap();
    assert_eq!((held.state, held.version), (HandoffState::Pending, 1));
    assert_eq!(held.hold_reason.as_deref(), Some("admission_deferred"));
    let stored = store.handoff_receipt("cloud-1", RUN, 1).unwrap().unwrap();
    assert_eq!(stored.hold_reason.as_deref(), Some("admission_deferred"));

    let adopted = store
        .advance_handoff_receipt("cloud-1", RUN, 1, HandoffState::Adopted, None)
        .unwrap();
    assert_eq!((adopted.state, adopted.version), (HandoffState::Adopted, 2));
    assert_eq!(adopted.hold_reason, None);
}

#[test]
fn a_hold_is_refused_on_a_settled_receipt_and_on_text_that_is_not_a_code() {
    let directory = tempfile::tempdir().unwrap();
    let store = store_with_project(&directory.path().join("store.sqlite"));
    start_cloud_task(&store, "cloud-1", RUN);
    claimed(
        store
            .claim_handoff_receipt(&binding("cloud-1", RUN, 1))
            .unwrap(),
    );
    store
        .advance_handoff_receipt("cloud-1", RUN, 1, HandoffState::Failed, Some("withdrawn"))
        .unwrap();

    let settled = store.set_handoff_hold("cloud-1", RUN, 1, Some("admission_deferred"));
    assert_eq!(
        settled.err().as_ref().and_then(HandoffError::of),
        Some(HandoffError::BadHold)
    );
    assert_eq!(
        store
            .set_handoff_hold("cloud-1", RUN, 1, None)
            .unwrap()
            .hold_reason,
        None
    );

    start_cloud_task(&store, "cloud-2", OTHER_RUN);
    claimed(
        store
            .claim_handoff_receipt(&binding("cloud-2", OTHER_RUN, 1))
            .unwrap(),
    );
    let text = store.set_handoff_hold(
        "cloud-2",
        OTHER_RUN,
        1,
        Some("https://example.test/pull/1?token=abc"),
    );
    assert_eq!(
        text.err().as_ref().and_then(HandoffError::of),
        Some(HandoffError::BadHold)
    );
    let open = store
        .handoff_receipt("cloud-2", OTHER_RUN, 1)
        .unwrap()
        .unwrap();
    assert_eq!(open.hold_reason, None);
}

#[test]
fn the_newest_workspace_record_for_a_path_names_the_slot_holder() {
    let directory = tempfile::tempdir().unwrap();
    let store = store_with_project(&directory.path().join("store.sqlite"));
    admit(&store, "cloud-1");
    admit(&store, "cloud-2");
    let record = |task: &str| Workspace {
        id: format!("{task}-workspace-1"),
        task_id: task.to_owned(),
        path: "/slots/1".to_owned(),
        branch: format!("feat/{task}"),
        base_commit: BASE.to_owned(),
    };
    store.add_workspace(&record("cloud-1")).unwrap();
    assert_eq!(
        store
            .newest_workspace_for_path("/slots/1")
            .unwrap()
            .map(|workspace| workspace.task_id),
        Some("cloud-1".to_owned())
    );
    store.add_workspace(&record("cloud-2")).unwrap();
    assert_eq!(
        store
            .newest_workspace_for_path("/slots/1")
            .unwrap()
            .map(|workspace| workspace.task_id),
        Some("cloud-2".to_owned())
    );
    assert!(store
        .newest_workspace_for_path("/slots/2")
        .unwrap()
        .is_none());
}
