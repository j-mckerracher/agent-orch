//! The watch of a worker's pull request (DPES-1108, migrations 0109 and 0110). The store writes one
//! watch pass in one transaction, queues at most one pull request message while it is undelivered,
//! and keeps the text of that message to its own byte limit.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use orchestrator_core::Project;
use orchestrator_core::assignment_profile::{AssignmentProfile, TaskAssignment};
use orchestrator_core::contract::{
    AutonomyPolicy, DeliveryPolicy, ExecutionTarget, TaskContract, TaskKind, VerificationPolicy,
};
use orchestrator_core::landing::PrState;
use orchestrator_core::question::MAX_PULL_REQUEST_TEXT_BYTES;
use orchestrator_core::task::{
    Attempt, AttemptState, Session, SessionState, TaskEvent, TaskState, WaitReason,
};
use orchestrator_core::worker_status::PullRequestReport;
use orchestrator_core::workstream::Workstream;
use orchestrator_store::audit_envelope::{
    ActorType, AgentRole, IdentitySource, ResolvedIdentity, TrustedContext, WriterFields,
    is_activity_row, project_activity,
};
use orchestrator_store::{
    CloudPlacement, CloudPrRepair, DeliveryCheck, DeliveryClaim, ProjectDefaultsRow,
    PullRequestClaim, PullRequestMessage, PullRequestSeen, ReplyKind, SettingsPatch, SqliteStore,
    Store, TaskRecord, WatchState, WorkerQuestion,
};
use sqlx::Connection;
use sqlx::migrate::Migrator;
use sqlx::sqlite::SqliteConnectOptions;

const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
const MOVED_HEAD: &str = "abcdef0123456789abcdef0123456789abcdef01";

fn assignment_for(contract: &TaskContract) -> TaskAssignment {
    TaskAssignment::provisional(AssignmentProfile::Standard, contract, HEAD)
        .expect("provisional standard assignment")
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

fn open(directory: &Path) -> SqliteStore {
    let store = SqliteStore::new(&directory.join("store.sqlite")).unwrap();
    store
        .register_project(&Project {
            id: "p".into(),
            root_path: "/repo".into(),
            settings: serde_json::json!({}),
        })
        .unwrap();
    store
}

/// A task with a Running attempt `{id}-a1` and a Running session `{id}-s1`.
fn run_task(store: &SqliteStore, id: &str) {
    let contract = TaskContract {
        cloud_overflow: None,
        id: id.into(),
        project_id: "p".into(),
        parent_id: None,
        objective: "Add the retry budget".into(),
        kind: TaskKind::Implement,
        agent: "claude".into(),
        dependencies: Vec::new(),
        verification: VerificationPolicy::None,
        delivery: DeliveryPolicy::PullRequest,
        autonomy: AutonomyPolicy::WorkspaceWrites,
        max_retries: 0,
        max_repairs: 0,
        model_selection: None,
        work_item: None,
        permission: Default::default(),
        execution_target: Some(orchestrator_core::contract::ExecutionTarget::Local),
        title: None,
    };
    store.create(&contract, &assignment_for(&contract)).unwrap();
    store.transition(id, TaskEvent::Admit).unwrap();
    let attempt = format!("{id}-a1");
    store
        .add_attempt(
            id,
            &Attempt {
                id: attempt.clone(),
                task_id: id.into(),
                attempt_number: 1,
                state: AttemptState::Pending,
                failure_reason: None,
                summary: None,
                changed_files: None,
            },
        )
        .unwrap();
    store.transition(id, TaskEvent::ExecutionStarted).unwrap();
    store
        .update_attempt_state(id, &attempt, AttemptState::Running)
        .unwrap();
    store
        .add_session(
            id,
            &Session {
                id: format!("{id}-s1"),
                attempt_id: attempt,
                adapter: "claude".into(),
                state: SessionState::Spawning,
            },
        )
        .unwrap();
    store
        .update_session_state(id, &format!("{id}-s1"), SessionState::Running)
        .unwrap();
}

fn observed(number: u64) -> PullRequestSeen {
    PullRequestSeen {
        task_id: "t1".into(),
        project_id: "p".into(),
        number,
        branch: "feat/x".into(),
        base_branch: "main".into(),
        state: PrState::Open,
        head_sha: HEAD.into(),
        mergeable: Some(true),
        checks: Vec::new(),
        title: "Add the retry budget".into(),
        merged_at: None,
        closed_at: None,
    }
}

const URL: &str = "https://github.com/acme/widgets/pull/7";

/// Records the pull request a worker reported for `id`, then parks the task for it. Adoption
/// needs the claim, so a test adopts only after this.
fn parked_for_pull_request(store: &SqliteStore, id: &str) -> PullRequestClaim {
    if store.get(id).is_err() {
        run_task(store, id);
    }
    let attempt = format!("{id}-a1");
    store
        .record_pull_request_claims(
            id,
            &attempt,
            &[PullRequestReport {
                url: URL.into(),
                head_branch: "feat/x".into(),
            }],
            1_000,
        )
        .unwrap();
    store
        .enter_waiting(
            id,
            &attempt,
            &format!("{id}-s1"),
            WaitReason::PullRequest,
            &[],
        )
        .unwrap();
    PullRequestClaim {
        task_id: id.into(),
        attempt_id: attempt,
        url: URL.into(),
        head_branch: "feat/x".into(),
        created_ms: 1_000,
    }
}

/// A task that waits for the pull request its worker opened, and has adopted it.
fn waiting_on_adopted_pull_request(store: &SqliteStore, id: &str) {
    let claim = parked_for_pull_request(store, id);
    store
        .adopt_pull_request_claim(&claim, &observed(7), 2_000)
        .unwrap();
}

fn message(key: &str, text: &str, items: &[&str]) -> PullRequestMessage {
    PullRequestMessage {
        key: key.into(),
        text: text.into(),
        items: items.iter().map(|item| (*item).to_owned()).collect(),
        ci_sha: None,
        conflict_sha: None,
        failing_checks: BTreeSet::new(),
    }
}

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

fn pr_messages(store: &SqliteStore, id: &str) -> Vec<String> {
    store
        .pending_replies(id)
        .unwrap()
        .into_iter()
        .filter(|reply| reply.kind == ReplyKind::PullRequestEvents)
        .map(|reply| reply.text)
        .collect()
}

fn try_sql(path: &Path, sql: &str) -> Result<(), sqlx::Error> {
    runtime().block_on(async {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .foreign_keys(true);
        let mut connection = sqlx::SqliteConnection::connect_with(&options).await?;
        // Test-only helper: every statement passed in is a literal written in this file.
        sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
            .execute(&mut connection)
            .await?;
        Ok::<(), sqlx::Error>(())
    })
}

#[test]
fn migration_0112_applies_to_a_0111_database_and_keeps_every_message() {
    use std::borrow::Cow;

    static MIGRATIONS: Migrator = sqlx::migrate!("./migrations");
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    runtime().block_on(async {
        let options = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true)
            .foreign_keys(true);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        let before_0112 = Migrator {
            migrations: Cow::Owned(
                MIGRATIONS
                    .iter()
                    .filter(|migration| migration.version < 112)
                    .cloned()
                    .collect(),
            ),
            ..Migrator::DEFAULT
        };
        before_0112.run(&mut connection).await.unwrap();
        sqlx::raw_sql(
            "INSERT INTO projects (id, root_path, settings) VALUES ('p', '/repo', '{}');
             INSERT INTO tasks (id, project_id, state, contract_json, version)
                VALUES ('t', 'p', '\"Waiting\"', '{}', 1);
             INSERT INTO task_messages (task_id, attempt_id, kind, text, message_key, author)
                VALUES ('t', NULL, 'message', 'Please add a test.', 'u1', 'user');",
        )
        .execute(&mut connection)
        .await
        .unwrap();
        MIGRATIONS.run(&mut connection).await.unwrap();

        let kept: (String, String, String) =
            sqlx::query_as("SELECT text, author, message_key FROM task_messages WHERE id = 1")
                .fetch_one(&mut connection)
                .await
                .unwrap();
        assert_eq!(
            kept,
            (
                "Please add a test.".to_owned(),
                "user".to_owned(),
                "u1".to_owned()
            )
        );
        let refused_long_user_text = sqlx::query(
            "INSERT INTO task_messages (task_id, attempt_id, kind, text, message_key, author) \
             VALUES ('t', NULL, 'message', ?, 'u2', 'user')",
        )
        .bind("x".repeat(4097))
        .execute(&mut connection)
        .await;
        assert!(refused_long_user_text.is_err());
    });
    assert!(try_sql(&path, "DELETE FROM task_messages").is_err());
    assert!(
        try_sql(
            &path,
            "UPDATE task_messages SET delivered_session_id = 't-s1' WHERE message_key = 'u1'"
        )
        .is_ok()
    );
    assert!(
        try_sql(
            &path,
            "UPDATE task_messages SET delivered_session_id = 't-s2' WHERE message_key = 'u1'"
        )
        .is_err()
    );
}

#[test]
fn a_pull_request_message_is_queued_once_and_marks_what_it_reports_handled() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    waiting_on_adopted_pull_request(&store, "t1");

    let mut queued = message(
        "pr:t1:HEAD:one",
        "CI failed on the head.",
        &["comment:IC_1"],
    );
    queued.ci_sha = Some(HEAD.into());
    let absorbed = set(&["comment:IC_0"]);
    assert!(
        store
            .record_pull_request_pass("t1", HEAD, &absorbed, &BTreeSet::new(), Some(&queued))
            .unwrap()
    );

    assert_eq!(pr_messages(&store, "t1"), ["CI failed on the head."]);
    assert!(store.tasks_ready_to_resume().unwrap().contains("t1"));
    assert_eq!(
        store.handled_item_keys("t1").unwrap(),
        set(&["comment:IC_0", "comment:IC_1"])
    );
    let watch = store
        .pull_request_watch("t1")
        .unwrap()
        .expect("a watch row");
    assert_eq!(watch.attempt_id, "t1-a1");
    assert_eq!(watch.last_head_sha.as_deref(), Some(HEAD));
    assert_eq!(watch.ci_reported_sha.as_deref(), Some(HEAD));
    assert_eq!(watch.conflict_reported_sha, None);
    assert_eq!(watch.resumes_total, 1);
}

#[test]
fn a_second_pull_request_message_waits_for_the_first_to_be_delivered() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    waiting_on_adopted_pull_request(&store, "t1");
    assert!(
        store
            .record_pull_request_pass(
                "t1",
                HEAD,
                &BTreeSet::new(),
                &BTreeSet::new(),
                Some(&message("pr:t1:a", "First.", &["comment:A"]))
            )
            .unwrap()
    );

    let later = message("pr:t1:b", "Second.", &["comment:B"]);
    assert!(
        !store
            .record_pull_request_pass("t1", HEAD, &BTreeSet::new(), &BTreeSet::new(), Some(&later))
            .unwrap()
    );

    assert_eq!(pr_messages(&store, "t1"), ["First."]);
    assert_eq!(store.handled_item_keys("t1").unwrap(), set(&["comment:A"]));
}

#[test]
fn the_same_message_key_is_queued_once() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    waiting_on_adopted_pull_request(&store, "t1");
    let once = message("pr:t1:a", "Review.", &["comment:A"]);
    assert!(
        store
            .record_pull_request_pass("t1", HEAD, &BTreeSet::new(), &BTreeSet::new(), Some(&once))
            .unwrap()
    );
    assert!(
        !store
            .record_pull_request_pass("t1", HEAD, &BTreeSet::new(), &BTreeSet::new(), Some(&once))
            .unwrap()
    );
    assert_eq!(pr_messages(&store, "t1").len(), 1);
}

#[test]
fn a_pull_request_message_at_its_byte_limit_is_queued() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    waiting_on_adopted_pull_request(&store, "t1");
    let at_limit = "é".repeat(MAX_PULL_REQUEST_TEXT_BYTES / 2);
    assert!(
        store
            .record_pull_request_pass(
                "t1",
                HEAD,
                &BTreeSet::new(),
                &BTreeSet::new(),
                Some(&message("pr:t1:max", &at_limit, &["comment:A"])),
            )
            .unwrap()
    );
    assert_eq!(pr_messages(&store, "t1"), [at_limit]);
}

#[test]
fn a_pull_request_message_past_its_byte_limit_is_refused_and_writes_nothing() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    waiting_on_adopted_pull_request(&store, "t1");
    let too_long = message(
        "pr:t1:big",
        &"x".repeat(MAX_PULL_REQUEST_TEXT_BYTES + 1),
        &["comment:A"],
    );

    assert!(
        store
            .record_pull_request_pass(
                "t1",
                HEAD,
                &BTreeSet::new(),
                &BTreeSet::new(),
                Some(&too_long)
            )
            .is_err()
    );
    assert!(pr_messages(&store, "t1").is_empty());
    assert!(store.handled_item_keys("t1").unwrap().is_empty());
}

#[test]
fn a_pass_for_a_task_that_does_not_wait_for_its_pull_request_records_nothing() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    run_task(&store, "t1");
    let queued = message("pr:t1:a", "Review.", &["comment:A"]);

    assert!(
        !store
            .record_pull_request_pass(
                "t1",
                HEAD,
                &set(&["comment:W"]),
                &BTreeSet::new(),
                Some(&queued)
            )
            .unwrap()
    );

    assert!(pr_messages(&store, "t1").is_empty());
    assert!(store.handled_item_keys("t1").unwrap().is_empty());
    assert!(store.pull_request_watch("t1").unwrap().is_none());
}

#[test]
fn the_watch_set_lists_only_an_adopted_open_pull_request_of_a_waiting_task() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    run_task(&store, "running-task");
    assert!(store.pull_requests_awaiting_events(10).unwrap().is_empty());

    let claim = parked_for_pull_request(&store, "t1");
    assert!(
        store.pull_requests_awaiting_events(10).unwrap().is_empty(),
        "a waiting task with no adopted pull request is not watched"
    );
    store
        .adopt_pull_request_claim(&claim, &observed(7), 2_000)
        .unwrap();
    let watched = store.pull_requests_awaiting_events(10).unwrap();
    assert_eq!(watched.len(), 1);
    assert_eq!(watched[0].task_id, "t1");
    assert_eq!(watched[0].state, PrState::Open);
}

#[test]
fn session_windows_cover_an_exited_session_and_not_a_running_one() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    run_task(&store, "t1");
    assert!(store.worker_session_windows("t1").unwrap().is_empty());

    store
        .enter_waiting("t1", "t1-a1", "t1-s1", WaitReason::PullRequest, &[])
        .unwrap();
    let windows = store.worker_session_windows("t1").unwrap();
    assert_eq!(windows.len(), 1);
    let window = &windows[0];
    assert_eq!(window.starts_at.len(), 20, "{window:?}");
    assert_eq!(window.ends_at.len(), 20, "{window:?}");
    assert!(window.starts_at.ends_with('Z') && window.ends_at.ends_with('Z'));
    assert!(window.starts_at <= window.ends_at, "{window:?}");
}

#[test]
fn a_waiting_attempt_is_not_a_running_attempt_for_the_wall_clock_until_it_resumes() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    waiting_on_adopted_pull_request(&store, "t1");
    assert!(
        store.running_attempts().unwrap().is_empty(),
        "a waiting attempt accrues no wall time"
    );

    assert!(
        store
            .record_pull_request_pass(
                "t1",
                HEAD,
                &BTreeSet::new(),
                &BTreeSet::new(),
                Some(&message("pr:t1:a", "Review.", &["comment:A"]))
            )
            .unwrap()
    );
    let replies: Vec<_> = store
        .pending_replies("t1")
        .unwrap()
        .into_iter()
        .map(|reply| reply.delivery_token())
        .collect();
    store
        .begin_resume(
            "t1",
            &Session {
                id: "t1-s2".into(),
                attempt_id: "t1-a1".into(),
                adapter: "claude".into(),
                state: SessionState::Spawning,
            },
            "agent-session-1",
            &replies,
        )
        .unwrap();
    let running = store.running_attempts().unwrap();
    assert_eq!(running.len(), 1);
    assert_eq!(running[0].task_id, "t1");
    assert_eq!(
        store.get("t1").unwrap().state,
        TaskState::Running,
        "the resume runs the attempt again"
    );
}

/// The worker reads what is pending, runs in a new session, and ends its turn waiting on `reason`.
fn resume_and_wait_on(
    store: &SqliteStore,
    id: &str,
    session: &str,
    reason: WaitReason,
    questions: &[WorkerQuestion],
) {
    let replies: Vec<_> = store
        .pending_replies(id)
        .unwrap()
        .into_iter()
        .map(|reply| reply.delivery_token())
        .collect();
    store
        .begin_resume(
            id,
            &Session {
                id: session.into(),
                attempt_id: format!("{id}-a1"),
                adapter: "claude".into(),
                state: SessionState::Spawning,
            },
            "agent-session-1",
            &replies,
        )
        .unwrap();
    store
        .update_session_state(id, session, SessionState::Running)
        .unwrap();
    store
        .enter_waiting(id, &format!("{id}-a1"), session, reason, questions)
        .unwrap();
}

/// The worker reads what is pending, runs in a new session, and ends its turn waiting for its pull
/// request again.
fn resume_and_wait_again(store: &SqliteStore, id: &str, session: &str) {
    resume_and_wait_on(store, id, session, WaitReason::PullRequest, &[]);
}

fn queue_failing(store: &SqliteStore, key: &str, check: &str) {
    let mut queued = message(key, "CI failed on the head.", &[]);
    queued.failing_checks = set(&[check]);
    assert!(
        store
            .record_pull_request_pass(
                "t1",
                HEAD,
                &BTreeSet::new(),
                &BTreeSet::new(),
                Some(&queued)
            )
            .unwrap()
    );
}

#[test]
fn each_queued_failure_adds_one_to_the_streak_of_its_check() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    waiting_on_adopted_pull_request(&store, "t1");

    queue_failing(&store, "pr:t1:a", "ci / test");
    resume_and_wait_again(&store, "t1", "t1-s2");
    queue_failing(&store, "pr:t1:b", "ci / test");

    let watch = store
        .pull_request_watch("t1")
        .unwrap()
        .expect("a watch row");
    assert_eq!(
        watch.check_streaks,
        BTreeMap::from([("ci / test".to_owned(), 2)])
    );
    assert_eq!(watch.resumes_total, 2);
}

#[test]
fn a_check_that_passes_on_a_later_head_starts_its_streak_over() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    waiting_on_adopted_pull_request(&store, "t1");
    queue_failing(&store, "pr:t1:a", "ci / test");
    resume_and_wait_again(&store, "t1", "t1-s2");

    store
        .record_pull_request_pass("t1", HEAD, &BTreeSet::new(), &set(&["ci / test"]), None)
        .unwrap();
    assert!(
        store
            .pull_request_watch("t1")
            .unwrap()
            .expect("a watch row")
            .check_streaks
            .is_empty()
    );

    queue_failing(&store, "pr:t1:b", "ci / test");
    let watch = store
        .pull_request_watch("t1")
        .unwrap()
        .expect("a watch row");
    assert_eq!(
        watch.check_streaks,
        BTreeMap::from([("ci / test".to_owned(), 1)])
    );
}

#[test]
fn a_pass_that_queues_nothing_leaves_a_failing_streak_as_it_was() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    waiting_on_adopted_pull_request(&store, "t1");
    queue_failing(&store, "pr:t1:a", "ci / test");
    resume_and_wait_again(&store, "t1", "t1-s2");

    store
        .record_pull_request_pass("t1", HEAD, &BTreeSet::new(), &BTreeSet::new(), None)
        .unwrap();

    let watch = store
        .pull_request_watch("t1")
        .unwrap()
        .expect("a watch row");
    assert_eq!(
        watch.check_streaks,
        BTreeMap::from([("ci / test".to_owned(), 1)])
    );
}

#[test]
fn keeping_going_clears_the_resume_count_the_streaks_and_the_stop_reason() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    waiting_on_adopted_pull_request(&store, "t1");
    queue_failing(&store, "pr:t1:a", "ci / test");
    store
        .stop_pull_request_watch("t1", "per_check_cap", 3_000)
        .unwrap();
    let capped = store
        .pull_request_watch("t1")
        .unwrap()
        .expect("a watch row");
    assert_eq!(capped.watch_state, WatchState::Capped);
    assert_eq!(capped.stopped_reason.as_deref(), Some("per_check_cap"));

    store.reset_pull_request_caps("t1", 4_000).unwrap();

    let watch = store
        .pull_request_watch("t1")
        .unwrap()
        .expect("a watch row");
    assert_eq!(watch.resumes_total, 0);
    assert!(watch.check_streaks.is_empty());
    assert_eq!(watch.stopped_reason, None);
    assert_eq!(watch.watch_state, WatchState::Active);
    assert_eq!(watch.updated_ms, 4_000);
}

#[test]
fn refusing_a_claim_counts_one_resume_of_the_watch() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    let claim = parked_for_pull_request(&store, "t1");

    assert!(
        store
            .refuse_pull_request_claim(&claim.attempt_id, &claim.url, "base_mismatch")
            .unwrap()
    );

    let watch = store
        .pull_request_watch("t1")
        .unwrap()
        .expect("a watch row");
    assert_eq!(watch.resumes_total, 1);
    assert_eq!(watch.attempt_id, "t1-a1");
}

#[test]
fn watch_lifecycle_migration_backfills_active_capped_and_ended() {
    use std::borrow::Cow;

    static MIGRATIONS: Migrator = sqlx::migrate!("./migrations");
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    runtime().block_on(async {
        let options = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true)
            .foreign_keys(true);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        let before_0147 = Migrator {
            migrations: Cow::Owned(
                MIGRATIONS
                    .iter()
                    .filter(|migration| migration.version < 147)
                    .cloned()
                    .collect(),
            ),
            ..Migrator::DEFAULT
        };
        before_0147.run(&mut connection).await.unwrap();
        sqlx::raw_sql(
            "INSERT INTO projects (id, root_path, settings) VALUES ('p', '/repo', '{}');
             INSERT INTO tasks (id, project_id, state, contract_json, version) VALUES
                ('active', 'p', '\"Waiting\"', '{}', 1),
                ('capped', 'p', '\"Waiting\"', '{}', 1),
                ('ended', 'p', '\"Succeeded\"', '{}', 1);
             INSERT INTO attempts (id, task_id, attempt_number, state) VALUES
                ('active-a1', 'active', 1, '\"Waiting\"'),
                ('capped-a1', 'capped', 1, '\"Waiting\"'),
                ('ended-a1', 'ended', 1, '\"Succeeded\"');
             INSERT INTO pull_requests (task_id, project_id, number, branch, base_branch, state,
                head_sha, mergeable, required_total, required_passed, required_failed,
                required_unknown, checks_json, title, observed_ms, changed_ms) VALUES
                ('active', 'p', 1, 'feat/a', 'main', 'open', '0123456789abcdef0123456789abcdef01234567', 'yes', 0, 0, 0, 0, '[]', 'A', 1000, 1000),
                ('capped', 'p', 2, 'feat/b', 'main', 'open', '0123456789abcdef0123456789abcdef01234567', 'yes', 0, 0, 0, 0, '[]', 'B', 1000, 1000),
                ('ended', 'p', 3, 'feat/c', 'main', 'merged', '0123456789abcdef0123456789abcdef01234567', 'yes', 0, 0, 0, 0, '[]', 'C', 1000, 4000);
             INSERT INTO pull_request_watch (task_id, attempt_id, stopped_reason) VALUES
                ('active', 'active-a1', NULL),
                ('capped', 'capped-a1', 'per_check_cap'),
                ('ended', 'ended-a1', NULL);",
        )
        .execute(&mut connection)
        .await
        .unwrap();
        MIGRATIONS.run(&mut connection).await.unwrap();

        let watches: Vec<(String, String, i64)> = sqlx::query_as(
            "SELECT task_id, watch_state, updated_ms FROM pull_request_watch ORDER BY task_id",
        )
        .fetch_all(&mut connection)
        .await
        .unwrap();
        assert_eq!(
            watches,
            vec![
                ("active".to_owned(), "active".to_owned(), 0),
                ("capped".to_owned(), "capped".to_owned(), 0),
                ("ended".to_owned(), "ended".to_owned(), 4000),
            ]
        );
    });
}

#[test]
fn awaiting_events_includes_succeeded_non_adopted_open_prs() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    parked_for_pull_request(&store, "t1");
    assert!(store.merge_pull_request_wait("t1").unwrap());
    store.observe_pull_request(&observed(7), 2_000).unwrap();

    let watched = store.pull_requests_awaiting_events(10).unwrap();
    assert_eq!(watched.len(), 1);
    assert_eq!(watched[0].task_id, "t1");
    assert!(!watched[0].adopted);
    assert_eq!(store.get("t1").unwrap().state, TaskState::Succeeded);
}

fn delivered_cloud_first_task(store: &SqliteStore) -> TaskRecord {
    let original = TaskContract {
        id: "t1".into(),
        project_id: "p".into(),
        parent_id: None,
        objective: "Add the retry budget".into(),
        kind: TaskKind::Implement,
        agent: "pi".into(),
        dependencies: Vec::new(),
        verification: VerificationPolicy::None,
        delivery: DeliveryPolicy::PullRequest,
        autonomy: AutonomyPolicy::WorkspaceWrites,
        max_retries: 0,
        max_repairs: 0,
        model_selection: None,
        work_item: None,
        permission: Default::default(),
        execution_target: Some(ExecutionTarget::Local),
        title: None,
        cloud_overflow: None,
    };
    let mut defaults = ProjectDefaultsRow::local("p");
    defaults.mode = "direct-pr".into();
    defaults.cloud_execution = true;
    store.set_project_defaults(&defaults).unwrap();
    store
        .update_orchestrator_settings(&SettingsPatch {
            cloud_first: Some(true),
            ..Default::default()
        })
        .unwrap();
    store
        .create_from_orchestrator(&original, &assignment_for(&original))
        .unwrap();
    store.transition("t1", TaskEvent::Admit).unwrap();
    assert!(
        store
            .place_on_cloud("t1", &CloudPlacement::cloud_first(HEAD.into()))
            .unwrap()
    );
    assert!(store.record_delivery_repository("t1", "acme/widgets").unwrap());
    assert!(store.record_delivery_repository("t1", "Acme/Widgets").unwrap());
    assert!(!store.record_delivery_repository("t1", "elsewhere/widgets").unwrap());
    assert_eq!(
        store.delivery_repository("t1").unwrap().as_deref(),
        Some("acme/widgets")
    );
    store.ensure_cloud_request("t1", "run-request").unwrap();
    store.start_cloud_run("t1", "cloud-run").unwrap();
    store
        .record_delivery_claim(
            "t1",
            &DeliveryClaim {
                opened_pr: None,
                branch: "feat/x".into(),
                pushed_sha: HEAD.into(),
            },
        )
        .unwrap();
    store
        .settle_delivery_check("t1", DeliveryCheck::Verified, 0)
        .unwrap();
    store.record_cloud_candidate("t1", "cloud-run", HEAD).unwrap();
    store.transition("t1", TaskEvent::VerificationNotRun).unwrap();
    store.observe_pull_request(&observed(7), 2_000).unwrap();
    store.bind_pull_request_repo("t1", "acme", "widgets").unwrap();
    store
        .create_workstream(&Workstream::new("ws", "Release", "").unwrap(), "user")
        .unwrap();
    store.link_task("ws", "t1", None).unwrap();
    store.get("t1").unwrap()
}

#[test]
fn cloud_pr_repair_claim_survives_restart_without_a_local_babysitter() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    let original = delivered_cloud_first_task(&store);
    let first = message("pr:t1:ci", "CI failed on the head.", &[]);
    let next = message("pr:t1:review", "A reviewer requested changes.", &[]);
    assert!(
        store
            .record_pull_request_pass("t1", HEAD, &set(&[]), &set(&[]), Some(&first))
            .unwrap()
    );
    store
        .update_orchestrator_settings(&SettingsPatch {
            cloud_first: Some(false),
            ..Default::default()
        })
        .unwrap();
    assert!(!store.tasks_ready_to_babysit().unwrap().contains("t1"));
    assert!(store.cloud_pr_repair_messages(0, 10).unwrap().is_empty());
    store
        .update_orchestrator_settings(&SettingsPatch {
            cloud_first: Some(true),
            ..Default::default()
        })
        .unwrap();
    let messages = store.cloud_pr_repair_messages(0, 10).unwrap();
    assert_eq!(messages.len(), 1);
    let pending = &messages[0];
    assert_eq!(pending.parent_id, "t1");
    assert_eq!(pending.text, "CI failed on the head.");
    assert_eq!(pending.head_sha, HEAD);
    let repair = CloudPrRepair {
        task_id: "repair-1".into(),
        parent_id: pending.parent_id.clone(),
        message_id: pending.message_id,
        repository: "acme/widgets".into(),
        number: 7,
        branch: "feat/x".into(),
        head_sha: HEAD.into(),
        base_branch: "main".into(),
        merge_from_sha: None,
    };
    let contract = TaskContract {
        id: repair.task_id.clone(),
        parent_id: Some(repair.parent_id.clone()),
        agent: "deepagents".into(),
        execution_target: Some(ExecutionTarget::Cloud),
        delivery: DeliveryPolicy::ReportOnly,
        ..original.contract
    };
    let assignment = assignment_for(&contract);
    let moved = PullRequestSeen {
        head_sha: MOVED_HEAD.into(),
        ..observed(7)
    };
    store.observe_pull_request(&moved, 3_000).unwrap();
    assert_eq!(store.cloud_pr_repair_messages(0, 10).unwrap(), messages);
    let retargeted = CloudPrRepair {
        head_sha: MOVED_HEAD.into(),
        ..repair.clone()
    };
    let retargeted_assignment =
        TaskAssignment::provisional(AssignmentProfile::Standard, &contract, MOVED_HEAD).unwrap();
    assert!(
        !store
            .queue_cloud_pr_repair(&retargeted, &contract, &retargeted_assignment, 2)
            .unwrap()
    );
    store.observe_pull_request(&observed(7), 4_000).unwrap();
    let hold_reason = "Cloud repair queue is full";
    store
        .set_cloud_pr_repair_admission_hold("t1", Some(hold_reason))
        .unwrap();
    let held_version = store.get("t1").unwrap().version;
    assert!(
        !store
            .queue_cloud_pr_repair(&repair, &contract, &assignment, 0)
            .unwrap()
    );
    let watch = store.pull_request_watch("t1").unwrap().unwrap();
    assert_eq!(watch.stopped_reason.as_deref(), Some(hold_reason));
    assert_eq!(store.get("t1").unwrap().version, held_version);
    let other = SqliteStore::new(&directory.path().join("store.sqlite")).unwrap();
    let (one, two) = std::thread::scope(|scope| {
        let one = scope.spawn(|| store.queue_cloud_pr_repair(&repair, &contract, &assignment, 2));
        let two = scope.spawn(|| other.queue_cloud_pr_repair(&repair, &contract, &assignment, 2));
        (one.join().unwrap().unwrap(), two.join().unwrap().unwrap())
    });
    assert_ne!(one, two);
    drop(other);
    drop(store);

    let store = SqliteStore::new(&directory.path().join("store.sqlite")).unwrap();
    let watch = store.pull_request_watch("t1").unwrap().unwrap();
    assert_eq!(watch.watch_state, WatchState::Active);
    assert_eq!(watch.stopped_reason, None);
    assert_eq!(store.get("t1").unwrap().version, held_version + 1);
    assert_eq!(store.open_cloud_pr_repairs("", 10).unwrap(), [repair.clone()]);
    assert_eq!(
        store.cloud_pr_repair("repair-1").unwrap(),
        Some(repair.clone())
    );
    assert_eq!(
        store
            .workstream_task_link("repair-1")
            .unwrap()
            .unwrap()
            .workstream_id,
        "ws"
    );
    assert_eq!(store.get("repair-1").unwrap().state, TaskState::Queued);
    assert!(store.cloud_pr_repair_authorized(&repair).unwrap());
    assert!(store.cloud_pr_repair_messages(0, 10).unwrap().is_empty());
    assert!(
        !store
            .record_pull_request_pass("t1", HEAD, &set(&[]), &set(&[]), Some(&next))
            .unwrap()
    );

    store
        .update_orchestrator_settings(&SettingsPatch {
            cloud_first: Some(false),
            ..Default::default()
        })
        .unwrap();
    assert!(!store.cloud_pr_repair_authorized(&repair).unwrap());
    assert_eq!(
        store.cloud_pr_repair_dispatch(&repair).unwrap(),
        orchestrator_store::CloudPrRepairDispatch::Paused,
    );
    assert!(!store.tasks_ready_to_babysit().unwrap().contains("t1"));
    assert!(store.pending_replies("t1").unwrap().is_empty());
    let session = Session {
        id: "local-babysit".into(),
        attempt_id: store.get("t1").unwrap().attempts[0].id.clone(),
        adapter: "pi".into(),
        state: SessionState::Spawning,
    };
    assert!(
        store
            .begin_babysit("t1", &session, &[repair.message_id])
            .is_err()
    );
    store
        .update_orchestrator_settings(&SettingsPatch {
            cloud_first: Some(true),
            ..Default::default()
        })
        .unwrap();
    store.update_orchestrator_settings(&SettingsPatch {
        autonomous_actions: Some(false),
        ..Default::default()
    }).unwrap();
    assert_eq!(
        store.cloud_pr_repair_dispatch(&repair).unwrap(),
        orchestrator_store::CloudPrRepairDispatch::Paused,
    );
    store.update_orchestrator_settings(&SettingsPatch {
        autonomous_actions: Some(true),
        ..Default::default()
    }).unwrap();
    assert_eq!(
        store.cloud_pr_repair_dispatch(&repair).unwrap(),
        orchestrator_store::CloudPrRepairDispatch::Ready,
    );
    store
        .ensure_cloud_request("repair-1", "repair-request")
        .unwrap();
    store.start_cloud_run("repair-1", "repair-run").unwrap();
    store
        .record_cloud_candidate("repair-1", "repair-run", MOVED_HEAD)
        .unwrap();
    store.observe_pull_request(&moved, 5_000).unwrap();
    assert_eq!(
        store.cloud_pr_repair_dispatch(&repair).unwrap(),
        orchestrator_store::CloudPrRepairDispatch::TargetChanged,
    );
    assert_eq!(store.open_cloud_pr_repairs("", 10).unwrap(), [repair.clone()]);
    assert!(store.settle_cloud_pr_repair("repair-1", "stale").unwrap());
    assert!(!store.settle_cloud_pr_repair("repair-1", "published").unwrap());
    let receipt = store
        .task_events_after("t1", 0, 100)
        .unwrap()
        .into_iter()
        .find(|event| event.kind == "delivery.cloud_pr_repair_stale")
        .unwrap();
    assert_eq!(receipt.payload["outcome"], "stale");
    assert_eq!(receipt.payload["candidate_commit"], MOVED_HEAD);
    assert!(store.open_cloud_pr_repairs("", 10).unwrap().is_empty());
    store.observe_pull_request(&observed(7), 6_000).unwrap();
    let duplicate = CloudPrRepair {
        task_id: "repair-duplicate".into(),
        ..repair.clone()
    };
    let duplicate_contract = TaskContract {
        id: duplicate.task_id.clone(),
        ..contract
    };
    let duplicate_assignment = assignment_for(&duplicate_contract);
    assert!(
        !store
            .queue_cloud_pr_repair(&duplicate, &duplicate_contract, &duplicate_assignment, 10)
            .unwrap()
    );
    store.observe_pull_request(&moved, 7_000).unwrap();
    assert!(
        store
            .record_pull_request_pass("t1", MOVED_HEAD, &set(&[]), &set(&[]), Some(&next))
            .unwrap()
    );
    let messages = store.cloud_pr_repair_messages(0, 10).unwrap();
    assert_eq!(messages.len(), 1);
    assert_ne!(messages[0].message_id, repair.message_id);
    assert_eq!(messages[0].text, "A reviewer requested changes.");
    assert_eq!(messages[0].head_sha, MOVED_HEAD);
}

#[test]
fn cloud_pr_repair_publication_is_atomic_with_its_exportable_receipts() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    let original = delivered_cloud_first_task(&store);
    let feedback = message("pr:t1:audit", "Private reviewer feedback", &[]);
    assert!(
        store
            .record_pull_request_pass("t1", HEAD, &set(&[]), &set(&[]), Some(&feedback))
            .unwrap()
    );
    let pending = store.cloud_pr_repair_messages(0, 10).unwrap().remove(0);
    let repair = CloudPrRepair {
        task_id: "repair-audit".into(),
        parent_id: pending.parent_id,
        message_id: pending.message_id,
        repository: "acme/widgets".into(),
        number: 7,
        branch: "feat/x".into(),
        head_sha: HEAD.into(),
        base_branch: "main".into(),
        merge_from_sha: None,
    };
    let contract = TaskContract {
        id: repair.task_id.clone(),
        parent_id: Some(repair.parent_id.clone()),
        execution_target: Some(ExecutionTarget::Cloud),
        delivery: DeliveryPolicy::LocalReview,
        ..original.contract.clone()
    };
    assert!(
        store
            .queue_cloud_pr_repair(&repair, &contract, &assignment_for(&contract), 2)
            .unwrap()
    );
    store
        .ensure_cloud_request(&repair.task_id, "repair-request")
        .unwrap();
    store
        .start_cloud_run(&repair.task_id, "repair-run")
        .unwrap();
    store
        .record_cloud_candidate(&repair.task_id, "repair-run", MOVED_HEAD)
        .unwrap();
    store
        .transition(&repair.task_id, TaskEvent::VerificationNotRun)
        .unwrap();
    store
        .update_orchestrator_settings(&SettingsPatch {
            auto_create_pull_requests: Some(true),
            work_paused: Some(true),
            ..Default::default()
        })
        .unwrap();
    let after = store.verify_audit_chain().unwrap().head_sequence;
    assert!(
        !store
            .claim_cloud_pr_repair_publication(&repair, MOVED_HEAD)
            .unwrap()
    );
    assert!(
        store
            .task_events_after("t1", after, 100)
            .unwrap()
            .is_empty()
    );
    store
        .update_orchestrator_settings(&SettingsPatch {
            work_paused: Some(false),
            ..Default::default()
        })
        .unwrap();

    let change_journal_block = |sql: &'static str| {
        runtime().block_on(async {
            let options =
                SqliteConnectOptions::new().filename(directory.path().join("store.sqlite"));
            let mut connection = sqlx::SqliteConnection::connect_with(&options)
                .await
                .unwrap();
            sqlx::query(sql).execute(&mut connection).await.unwrap();
        });
    };
    let block = "CREATE TRIGGER refuse_repair_audit BEFORE INSERT ON durable_events \
                 BEGIN SELECT RAISE(ABORT, 'repair audit unavailable'); END";
    let unblock = "DROP TRIGGER refuse_repair_audit";
    change_journal_block(block);
    assert!(
        store
            .claim_cloud_pr_repair_publication(&repair, MOVED_HEAD)
            .is_err()
    );
    assert_eq!(
        store
            .cloud_pr_repair_publication_claim(&repair.task_id)
            .unwrap(),
        None
    );
    change_journal_block(unblock);
    assert!(
        store
            .claim_cloud_pr_repair_publication(&repair, MOVED_HEAD)
            .unwrap()
    );
    assert!(
        !store
            .claim_cloud_pr_repair_publication(&repair, MOVED_HEAD)
            .unwrap()
    );

    change_journal_block(block);
    assert!(
        store
            .settle_cloud_pr_repair(&repair.task_id, "published")
            .is_err()
    );
    assert_eq!(
        store
            .cloud_pr_repair_publication_claim(&repair.task_id)
            .unwrap()
            .as_deref(),
        Some(MOVED_HEAD)
    );
    change_journal_block(unblock);
    assert!(
        store
            .settle_cloud_pr_repair(&repair.task_id, "published")
            .unwrap()
    );
    assert!(
        !store
            .settle_cloud_pr_repair(&repair.task_id, "failed")
            .unwrap()
    );
    assert!(store.open_cloud_pr_repairs("", 10).unwrap().is_empty());

    let receipts = store.task_events_after("t1", after, 100).unwrap();
    assert_eq!(receipts.len(), 2);
    assert_eq!(
        store.verify_audit_chain().unwrap().head_sequence,
        receipts[1].sequence
    );
    let schema: serde_json::Value = serde_json::from_str(include_str!(
        "../../../docs/audit-envelope/fixtures/aec-v2.0.0/schemas/v2/event.schema.json"
    ))
    .unwrap();
    let validator = jsonschema::options()
        .with_draft(jsonschema::Draft::Draft202012)
        .should_validate_formats(true)
        .build(&schema)
        .unwrap();
    let context = TrustedContext {
        home_id: "6f1c2a4e-9b3d-4c5e-8f60-718293a4b5c6".into(),
        identity: Some(ResolvedIdentity {
            user_id: format!("hmac-sha256:{}", "a".repeat(64)),
            source: IdentitySource::LocalAccount,
        }),
        timezone: "UTC".into(),
        role: AgentRole::Ship,
    };
    let writer = WriterFields {
        event_id: "0190a6f0-7c1d-7e2a-9b3c-0a1b2c3d4e5f".into(),
        seq: 0,
        prev_hash: None,
        ts: "2026-01-03T04:05:06.789Z".into(),
        actor_type: ActorType::System,
        actor_id: "daemon".into(),
    };
    for (receipt, (kind, outcome, projected_outcome)) in receipts.iter().zip([
        (
            "delivery.cloud_pr_repair_claimed",
            "claimed",
            "not_applicable",
        ),
        ("delivery.cloud_pr_repair_published", "published", "success"),
    ]) {
        assert_eq!(receipt.kind, kind);
        assert_eq!(
            receipt.payload,
            serde_json::json!({
                "repair_task_id": "repair-audit",
                "repository": "acme/widgets",
                "pr_number": 7,
                "target_ref": "refs/heads/feat/x",
                "base_commit": HEAD,
                "candidate_commit": MOVED_HEAD,
                "outcome": outcome,
            })
        );
        assert!(is_activity_row(receipt));
        let exported = serde_json::to_value(
            project_activity(receipt, &original.contract, &context, &writer).unwrap(),
        )
        .unwrap();
        assert!(validator.is_valid(&exported), "{exported}");
        assert_eq!(exported["schema"], "mcao.siem.event/v2");
        assert_eq!(exported["data"]["scope"], "task");
        assert_eq!(exported["data"]["category"], "delivery");
        assert_eq!(exported["data"]["task_id"], "t1");
        assert_eq!(exported["data"]["event"], kind);
        assert_eq!(exported["data"]["outcome"], projected_outcome);
        assert_eq!(exported["data"]["repo"], "acme/widgets");
        assert_eq!(exported["data"]["pr"], URL);
        assert_eq!(exported["data"]["commit"], MOVED_HEAD);
    }
}

#[test]
fn awaiting_events_excludes_waiting_task_blocked_on_decision() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    waiting_on_adopted_pull_request(&store, "t1");
    assert_eq!(store.pull_requests_awaiting_events(10).unwrap().len(), 1);

    resume_and_wait_on(
        &store,
        "t1",
        "t1-s2",
        WaitReason::Decision,
        &[WorkerQuestion {
            id: "q-1".into(),
            question: "SQLite or Postgres?".into(),
            key: Some("db".into()),
        }],
    );

    assert!(store.pull_requests_awaiting_events(10).unwrap().is_empty());
}

#[test]
fn stop_watch_by_user_is_idempotent_and_preserves_task_state() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    waiting_on_adopted_pull_request(&store, "t1");

    assert!(
        store
            .stop_pull_request_watch_by_user("t1", "user_stopped", 3_000)
            .unwrap()
    );

    let watch = store
        .pull_request_watch("t1")
        .unwrap()
        .expect("a watch row");
    assert_eq!(watch.watch_state, WatchState::Stopped);
    assert_eq!(watch.stopped_reason.as_deref(), Some("user_stopped"));
    assert_eq!(watch.updated_ms, 3_000);
    assert_eq!(store.get("t1").unwrap().state, TaskState::Waiting);
    assert!(store.pull_requests_awaiting_events(10).unwrap().is_empty());

    assert!(
        !store
            .stop_pull_request_watch_by_user("t1", "user_stopped", 4_000)
            .unwrap()
    );
    let repeated = store
        .pull_request_watch("t1")
        .unwrap()
        .expect("a watch row");
    assert_eq!(repeated.updated_ms, 3_000);
}

#[test]
fn stop_watch_by_user_does_not_reopen_ended_watch() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    waiting_on_adopted_pull_request(&store, "t1");
    assert!(store.end_pull_request_watch("t1", "merged", 3_000).unwrap());

    assert!(
        !store
            .stop_pull_request_watch_by_user("t1", "user_stopped", 4_000)
            .unwrap()
    );
    assert!(!store.end_pull_request_watch("t1", "closed", 5_000).unwrap());
    let watch = store
        .pull_request_watch("t1")
        .unwrap()
        .expect("a watch row");
    assert_eq!(watch.watch_state, WatchState::Ended);
    assert_eq!(watch.stopped_reason.as_deref(), Some("merged"));
    assert_eq!(watch.updated_ms, 3_000);
}

#[test]
fn open_pull_requests_page_through_every_row_in_change_order() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    for (task, number, changed_ms) in [("t2", 8, 1_000), ("t3", 9, 1_000), ("t4", 10, 2_000)] {
        run_task(&store, task);
        let seen = PullRequestSeen {
            task_id: task.into(),
            number,
            ..observed(number)
        };
        store.observe_pull_request(&seen, changed_ms).unwrap();
    }

    let (mut after_changed_ms, mut after_task_id) = (0_i64, String::new());
    let mut paged = Vec::new();
    loop {
        let page = store
            .list_open_pull_requests_after(after_changed_ms, &after_task_id, 2)
            .unwrap();
        let Some(last) = page.last() else { break };
        after_changed_ms = last.changed_ms;
        after_task_id = last.task_id.clone();
        let full_page = page.len() == 2;
        paged.extend(page.into_iter().map(|row| row.task_id));
        if !full_page {
            break;
        }
    }
    assert_eq!(paged, ["t2", "t3", "t4"]);
}

#[test]
fn a_user_stopped_watch_does_not_hold_a_resume_but_a_capped_one_does() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    waiting_on_adopted_pull_request(&store, "t1");
    queue_failing(&store, "pr:t1:a", "ci / test");
    assert!(store.tasks_ready_to_resume().unwrap().contains("t1"));

    store
        .stop_pull_request_watch("t1", "per_check_cap", 3_000)
        .unwrap();
    assert!(!store.tasks_ready_to_resume().unwrap().contains("t1"));

    store.reset_pull_request_caps("t1", 4_000).unwrap();
    assert!(store.tasks_ready_to_resume().unwrap().contains("t1"));

    assert!(
        store
            .stop_pull_request_watch_by_user("t1", "user_stopped", 5_000)
            .unwrap()
    );
    assert!(!store.tasks_ready_to_resume().unwrap().contains("t1"));
}

/// Starts `session` on the pending replies of `id`, as a resume does, and leaves it running.
fn start_running_session(store: &SqliteStore, id: &str, session: &str) {
    let replies: Vec<_> = store
        .pending_replies(id)
        .unwrap()
        .into_iter()
        .map(|reply| reply.delivery_token())
        .collect();
    store
        .begin_resume(
            id,
            &Session {
                id: session.into(),
                attempt_id: format!("{id}-a1"),
                adapter: "claude".into(),
                state: SessionState::Spawning,
            },
            "agent-session-2",
            &replies,
        )
        .unwrap();
    store
        .update_session_state(id, session, SessionState::Running)
        .unwrap();
}

#[test]
fn a_babysit_session_parks_as_awaiting_its_pull_request_when_that_pull_request_merges() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    waiting_on_adopted_pull_request(&store, "t1");
    let queued = message("pr:t1:ci", "CI failed on the head.", &[]);
    assert!(store
        .record_pull_request_pass("t1", HEAD, &set(&[]), &set(&[]), Some(&queued))
        .unwrap());
    start_running_session(&store, "t1", "t1-s2");
    assert!(store.pull_request_babysit_running("t1").unwrap());
    assert!(!store.pull_request_babysit_ended("t1", "t1-s2").unwrap());

    assert!(store.end_pull_request_watch("t1", "merged", 3_000).unwrap());
    assert!(store.pull_request_babysit_ended("t1", "t1-s2").unwrap());
    store
        .interrupt_running_to_waiting("t1", "t1-a1", "t1-s2", WaitReason::PullRequest)
        .unwrap();

    assert!(!store.pull_request_babysit_running("t1").unwrap());
    assert_eq!(store.get("t1").unwrap().state, TaskState::Waiting);
    let merged = PullRequestSeen {
        state: PrState::Merged,
        merged_at: Some("2026-12-07T10:00:00Z".into()),
        ..observed(7)
    };
    store.observe_pull_request(&merged, 4_000).unwrap();
    let outcomes = store.pull_requests_awaiting_outcome(10).unwrap();
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].task_id, "t1");
    assert!(store.merge_pull_request_wait("t1").unwrap());
    assert_eq!(store.get("t1").unwrap().state, TaskState::Succeeded);
}

#[test]
fn an_interrupt_without_a_babysit_message_waits_for_help_when_its_pull_request_merges() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    waiting_on_adopted_pull_request(&store, "t1");
    start_running_session(&store, "t1", "t1-s2");
    assert!(!store.pull_request_babysit_running("t1").unwrap());
    assert!(store.end_pull_request_watch("t1", "merged", 3_000).unwrap());
    assert!(!store.pull_request_babysit_ended("t1", "t1-s2").unwrap());

    store
        .interrupt_running_to_waiting("t1", "t1-a1", "t1-s2", WaitReason::Blocker)
        .unwrap();

    assert_eq!(store.get("t1").unwrap().state, TaskState::Waiting);
    let merged = PullRequestSeen {
        state: PrState::Merged,
        merged_at: Some("2026-12-07T10:00:00Z".into()),
        ..observed(7)
    };
    store.observe_pull_request(&merged, 4_000).unwrap();
    assert!(store.pull_requests_awaiting_outcome(10).unwrap().is_empty());
}
