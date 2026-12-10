//! Worker status, waits and replies (DPES-1108 phase 4, migration 0065).
//!
//! The store's public API does the writes. A raw second connection tries the writes the
//! database itself must refuse, as another process would.

use std::fs;
use std::path::Path;

use orchestrator_core::assignment_profile::{AssignmentProfile, TaskAssignment};
use orchestrator_core::contract::{
    AutonomyPolicy, DeliveryPolicy, TaskContract, TaskKind, VerificationPolicy,
};
use orchestrator_core::landing::PrState;
use orchestrator_core::permission::PermissionLevel;
use orchestrator_core::task::{
    Attempt, AttemptState, AuditEvent, Session, SessionState, TaskEvent, TaskState, WaitReason,
};
use orchestrator_core::worker_status::{PullRequestReport, StatusLine, StatusVerb};
use orchestrator_core::Project;
use orchestrator_store::{
    MessageAuthor, OutcomeCounts, PullRequestChange, PullRequestClaim, PullRequestError,
    PullRequestSeen, QuestionError, QuestionRaiser, ReplyKind, SqliteStore, Store, StoreError,
    TaskMessageImage, WaitError, WorkerQuestion, MAX_QUEUED_MESSAGES,
};
use sqlx::migrate::Migrator;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::Connection;

fn assignment_for(contract: &TaskContract) -> TaskAssignment {
    TaskAssignment::provisional(
        AssignmentProfile::Standard,
        contract,
        "1111111111111111111111111111111111111111",
    )
    .expect("provisional standard assignment")
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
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

fn scalars(path: &Path, statement: &'static str) -> Vec<String> {
    runtime().block_on(async {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .foreign_keys(true);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        sqlx::query_scalar::<_, String>(statement)
            .fetch_all(&mut connection)
            .await
            .unwrap()
    })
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

/// A task with a Running attempt `{id}-a1` and a Running session `{id}-s1`, as the executor
/// leaves a live run.
fn run_task(store: &SqliteStore, id: &str) {
    run_task_as(store, &local_contract(id), "codex");
}

fn local_contract(id: &str) -> TaskContract {
    TaskContract {
        cloud_overflow: None,
        id: id.into(),
        project_id: "p".into(),
        parent_id: None,
        objective: "Pick a database".into(),
        kind: TaskKind::Implement,
        agent: "codex".into(),
        dependencies: Vec::new(),
        verification: VerificationPolicy::None,
        delivery: DeliveryPolicy::LocalReview,
        autonomy: AutonomyPolicy::WorkspaceWrites,
        max_retries: 0,
        max_repairs: 0,
        model_selection: None,
        work_item: None,
        permission: Default::default(),
        execution_target: Some(orchestrator_core::contract::ExecutionTarget::Local),
        title: None,
    }
}

fn run_task_as(store: &SqliteStore, contract: &TaskContract, adapter: &str) {
    let id = contract.id.as_str();
    store.create(contract, &assignment_for(contract)).unwrap();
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
                adapter: adapter.into(),
                state: SessionState::Spawning,
            },
        )
        .unwrap();
    store
        .update_session_state(id, &format!("{id}-s1"), SessionState::Running)
        .unwrap();
}

fn line(verb: StatusVerb, key: Option<&str>, note: Option<&str>) -> StatusLine {
    StatusLine {
        verb,
        key: key.map(str::to_owned),
        note: note.map(str::to_owned),
    }
}

fn question(id: &str, text: &str, key: Option<&str>) -> WorkerQuestion {
    WorkerQuestion {
        id: id.into(),
        question: text.into(),
        key: key.map(str::to_owned),
    }
}

fn wait_for_decision(store: &SqliteStore, id: &str) {
    store
        .enter_waiting(
            id,
            &format!("{id}-a1"),
            &format!("{id}-s1"),
            WaitReason::Decision,
            &[question("q-1", "SQLite or Postgres?", Some("db"))],
        )
        .unwrap();
}

fn resumed_session(id: &str, number: u32) -> Session {
    Session {
        id: format!("{id}-s{number}"),
        attempt_id: format!("{id}-a1"),
        adapter: "codex".into(),
        state: SessionState::Spawning,
    }
}

#[test]
fn status_lines_are_stored_once_per_line_and_reads_continue_after_the_last() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    run_task(&store, "t1");
    let lines = [
        (1, line(StatusVerb::Working, None, Some("reading"))),
        (
            3,
            line(StatusVerb::Blocked, Some("net"), Some("no network")),
        ),
    ];
    store
        .record_status_events("t1", "t1-a1", "t1-s1", &lines)
        .unwrap();
    // A second read of the same file adds nothing.
    store
        .record_status_events("t1", "t1-a1", "t1-s1", &lines)
        .unwrap();
    let events = store.status_events("t1").unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[1].verb, StatusVerb::Blocked);
    assert_eq!(events[1].key.as_deref(), Some("net"));
    assert_eq!(events[1].note.as_deref(), Some("no network"));
    assert_eq!(store.last_status_line("t1", "t1-a1").unwrap(), 3);
    assert_eq!(store.last_status_line("t1", "t1-a2").unwrap(), 0);

    let path = directory.path().join("store.sqlite");
    assert!(try_sql(&path, "UPDATE task_status_events SET note = 'x'").is_err());
    assert!(try_sql(&path, "DELETE FROM task_status_events").is_err());
    // The database refuses a decision line with no question, and an unknown verb.
    assert!(try_sql(
        &path,
        "INSERT INTO task_status_events (task_id, attempt_id, session_id, line_no, verb) \
         VALUES ('t1', 't1-a1', 't1-s1', 9, 'needs-decision')"
    )
    .is_err());
    assert!(try_sql(
        &path,
        "INSERT INTO task_status_events (task_id, attempt_id, session_id, line_no, verb) \
         VALUES ('t1', 't1-a1', 't1-s1', 9, 'paused')"
    )
    .is_err());
}

#[test]
fn an_agent_session_id_is_written_once() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    run_task(&store, "t1");
    let id = "01a1b721-1f91-7393-ae1d-6aace8e4646a";
    store.record_agent_session_id("t1", "t1-s1", id).unwrap();
    store.record_agent_session_id("t1", "t1-s1", id).unwrap();
    assert!(store
        .record_agent_session_id("t1", "t1-s1", "another-id")
        .is_err());
    assert!(store
        .record_agent_session_id("t1", "t1-s1", "not an id")
        .is_err());
}

#[test]
fn a_wait_parks_session_attempt_and_task_together_and_raises_the_workers_questions() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    run_task(&store, "t1");
    store
        .enter_waiting(
            "t1",
            "t1-a1",
            "t1-s1",
            WaitReason::Decision,
            &[
                question("q-1", "SQLite or Postgres?", Some("db")),
                question("q-2", "Same database question again?", Some("db")),
                question("q-3", "Keep the old schema?", None),
            ],
        )
        .unwrap();
    let task = store.get("t1").unwrap();
    assert_eq!(task.state, TaskState::Waiting);
    assert_eq!(task.attempts[0].state, AttemptState::Waiting);
    assert_eq!(task.sessions[0].state, SessionState::Exited);
    assert_eq!(
        task.events.last(),
        Some(&orchestrator_core::task::AuditEvent::WorkerNeedsDecision)
    );
    // One question per key: the second db question found the first.
    let open = store.open_questions().unwrap();
    let ids: Vec<_> = open.iter().map(|q| q.id.as_str()).collect();
    assert_eq!(ids, ["q-1", "q-3"]);
    assert!(open.iter().all(|q| q.raised_by == QuestionRaiser::Worker));
    // Nothing to deliver yet: the questions are open.
    assert!(store.tasks_ready_to_resume().unwrap().is_empty());
    // A task that does not run cannot park.
    assert!(matches!(
        store.enter_waiting("t1", "t1-a1", "t1-s1", WaitReason::Blocker, &[]),
        Err(StoreError::IllegalTransition(_))
    ));
}

#[test]
fn answers_queue_replies_and_a_resume_delivers_them_once_in_a_new_session() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    run_task(&store, "t1");
    store
        .record_agent_session_id("t1", "t1-s1", "abc-123")
        .unwrap();
    wait_for_decision(&store, "t1");

    store.answer_question("q-1", "  Postgres.\n").unwrap();
    assert_eq!(
        store.tasks_ready_to_resume().unwrap(),
        ["t1".to_owned()].into()
    );
    let replies = store.pending_replies("t1").unwrap();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].kind, ReplyKind::Answer);
    assert_eq!(replies[0].question.as_deref(), Some("SQLite or Postgres?"));
    assert_eq!(replies[0].text, "  Postgres.\n");

    let target = store.resume_target("t1").unwrap().unwrap();
    assert_eq!(target.attempt_id, "t1-a1");
    assert_eq!(target.sessions, 1);
    assert_eq!(target.agent_session_id.as_deref(), Some("abc-123"));

    // A user message accepted after the replies were read is not in that set. A resume with the
    // stale set is refused and writes nothing, so the task stays waiting.
    store
        .queue_task_message(
            "t1",
            "u-race",
            "Use the scratch database.",
            MessageAuthor::User,
        )
        .unwrap();
    assert_eq!(
        WaitError::of(
            &store
                .begin_resume(
                    "t1",
                    &resumed_session("t1", 2),
                    "abc-123",
                    &[replies[0].delivery_token()],
                )
                .unwrap_err()
        ),
        Some(WaitError::ReplyChanged)
    );
    let waiting = store.get("t1").unwrap();
    assert_eq!(waiting.state, TaskState::Waiting);
    assert_eq!(waiting.sessions.len(), 1);
    assert_eq!(store.pending_replies("t1").unwrap().len(), 2);

    // Planned again from the replies as they are now, the resume delivers both.
    let replies = store
        .pending_replies("t1")
        .unwrap()
        .iter()
        .map(|reply| reply.delivery_token())
        .collect::<Vec<_>>();
    store
        .begin_resume("t1", &resumed_session("t1", 2), "abc-123", &replies)
        .unwrap();
    let task = store.get("t1").unwrap();
    assert_eq!(task.state, TaskState::Running);
    assert_eq!(task.attempts.len(), 1, "a resume is the same attempt");
    assert_eq!(task.attempts[0].state, AttemptState::Running);
    assert_eq!(task.sessions.len(), 2);
    assert_eq!(task.sessions[1].state, SessionState::Spawning);
    assert!(store.pending_replies("t1").unwrap().is_empty());
    assert!(store.tasks_ready_to_resume().unwrap().is_empty());
    assert_eq!(store.resume_target("t1").unwrap(), None);
    // A second resume of a running task is refused, and delivery is never undone.
    assert_eq!(
        WaitError::of(
            &store
                .begin_resume("t1", &resumed_session("t1", 3), "abc-123", &[])
                .unwrap_err()
        ),
        Some(WaitError::NotWaiting)
    );
    let path = directory.path().join("store.sqlite");
    assert!(try_sql(
        &path,
        "UPDATE task_messages SET delivered_session_id = NULL"
    )
    .is_err());
    assert!(try_sql(&path, "DELETE FROM task_messages").is_err());
}

#[test]
fn a_resume_refuses_superseded_replies_and_delivers_the_replacement_once() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    run_task(&store, "t1");
    store
        .record_agent_session_id("t1", "t1-s1", "abc-123")
        .unwrap();
    wait_for_decision(&store, "t1");

    store.answer_question("q-1", "Postgres").unwrap();
    let original = store.pending_replies("t1").unwrap().remove(0);
    let (amended, history_only) = store
        .amend_question("q-1", "SQLite", |_, _| true)
        .unwrap();
    assert!(!history_only);
    assert!(amended.closing.unwrap().amended);
    let revised = store.pending_replies("t1").unwrap().remove(0);
    assert_eq!(revised.text, "SQLite");
    let session = resumed_session("t1", 2);
    let resume = |reply: &orchestrator_store::PendingReply| {
        store.begin_resume("t1", &session, "abc-123", &[reply.delivery_token()])
    };
    assert_eq!(
        WaitError::of(&resume(&original).unwrap_err()),
        Some(WaitError::ReplyChanged)
    );

    let (retracted, consumed) = store.retract_question("q-1", 10).unwrap();
    assert!(retracted.is_open());
    assert!(!consumed);
    assert!(store.pending_replies("t1").unwrap().is_empty());
    assert!(store.tasks_ready_to_resume().unwrap().is_empty());
    assert_eq!(
        WaitError::of(&resume(&revised).unwrap_err()),
        Some(WaitError::QuestionOpen)
    );

    store
        .answer_question("q-1", "Use the existing database")
        .unwrap();
    assert_eq!(
        WaitError::of(&resume(&revised).unwrap_err()),
        Some(WaitError::ReplyChanged)
    );
    let pending = store.pending_replies("t1").unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].text, "Use the existing database");
    assert!(pending[0].answer_changed);
    resume(&pending[0]).unwrap();
    assert!(store.pending_replies("t1").unwrap().is_empty());

    let error = store.retract_question("q-1", 15).unwrap_err();
    assert_eq!(QuestionError::of(&error), Some(QuestionError::TaskRunning));
    let (amended, history_only) = store
        .amend_question("q-1", "Use a fresh database", |_, _| true)
        .unwrap();
    assert!(!history_only);
    assert_eq!(amended.closing.unwrap().text, "Use a fresh database");
    store
        .amend_question("q-1", "Use a temporary database", |_, _| true)
        .unwrap();
    let correction = store.pending_replies("t1").unwrap();
    assert_eq!(correction.len(), 1);
    assert!(correction[0].answer_changed);
    assert_eq!(correction[0].text, "Use a temporary database");
}

#[test]
fn a_reconcile_is_a_reply_and_a_question_on_a_running_task_queues_none() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    run_task(&store, "t1");
    store
        .raise_question(
            "q-run",
            "t1",
            "Ship it?",
            &[],
            None,
            QuestionRaiser::Orchestrator,
        )
        .unwrap();
    store.answer_question("q-run", "Yes").unwrap();
    assert!(store.pending_replies("t1").unwrap().is_empty());

    wait_for_decision(&store, "t1");
    store
        .reconcile_question("q-1", "The user picked Postgres in chat.")
        .unwrap();
    let replies = store.pending_replies("t1").unwrap();
    assert_eq!(replies[0].kind, ReplyKind::Reconcile);
    assert_eq!(replies[0].text, "The user picked Postgres in chat.");
}

#[test]
fn amending_an_answer_without_a_prior_delivery_row_queues_the_current_words() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    run_task(&store, "t1");
    store
        .raise_question(
            "q-run",
            "t1",
            "Ship it?",
            &[],
            None,
            QuestionRaiser::Orchestrator,
        )
        .unwrap();
    store.answer_question("q-run", "Yes").unwrap();
    assert!(store.pending_replies("t1").unwrap().is_empty());
    let (_, history_only) = store
        .amend_question("q-run", "Wait for review", |_, _| true)
        .unwrap();
    assert!(!history_only);

    let replies = store.pending_replies("t1").unwrap();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].text, "Wait for review");
}

#[test]
fn an_amendment_only_updates_history_when_the_actual_worker_cannot_resume() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    let mut contract = local_contract("t1");
    contract.agent = "claude-code".into();
    contract.permission = PermissionLevel::Auto;
    run_task_as(&store, &contract, "codex");
    store
        .record_agent_session_id("t1", "t1-s1", "abc-123")
        .unwrap();
    store
        .raise_question(
            "q-run",
            "t1",
            "Ship it?",
            &[],
            None,
            QuestionRaiser::Orchestrator,
        )
        .unwrap();
    store.answer_question("q-run", "Yes").unwrap();

    let (amended, history_only) = store
        .amend_question("q-run", "Wait for review", |agent, permission| {
            agent != "codex" || permission != PermissionLevel::Auto
        })
        .unwrap();
    assert!(history_only);
    assert_eq!(amended.closing.unwrap().text, "Wait for review");
    assert!(store.pending_replies("t1").unwrap().is_empty());
}

#[test]
fn a_message_is_taken_by_a_waiting_or_running_task_and_only_up_to_the_queue() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    run_task(&store, "t_run");
    // Cutover step 3: orchestrator/coordinator orders may steer a running task too.
    store
        .queue_task_message(
            "t_run",
            "k-run",
            "The network is back.",
            MessageAuthor::Orchestrator,
        )
        .unwrap();
    assert_eq!(store.pending_replies("t_run").unwrap().len(), 1);

    run_task(&store, "t1");
    store
        .enter_waiting("t1", "t1-a1", "t1-s1", WaitReason::Blocker, &[])
        .unwrap();
    assert_eq!(
        store.get("t1").unwrap().events.last(),
        Some(&orchestrator_core::task::AuditEvent::WorkerBlocked)
    );
    for number in 0..MAX_QUEUED_MESSAGES {
        let key = format!("k{number}");
        store
            .queue_task_message(
                "t1",
                &key,
                "The network is back.",
                MessageAuthor::Orchestrator,
            )
            .unwrap();
        // A rerun of the same approved action queues nothing.
        store
            .queue_task_message(
                "t1",
                &key,
                "The network is back.",
                MessageAuthor::Orchestrator,
            )
            .unwrap();
        assert!(store.task_message_queued(&key).unwrap());
    }
    let full = store
        .queue_task_message("t1", "k-full", "Again.", MessageAuthor::Orchestrator)
        .unwrap_err();
    assert_eq!(WaitError::of(&full), Some(WaitError::QueueFull));
    assert!(store
        .queue_task_message("t1", "k-blank", " ", MessageAuthor::Orchestrator)
        .is_err());
    assert!(!store.task_message_queued("k-full").unwrap());
    assert_eq!(
        store.tasks_ready_to_resume().unwrap(),
        ["t1".to_owned()].into()
    );
    let replies = store.pending_replies("t1").unwrap();
    assert!(replies
        .iter()
        .all(|reply| reply.kind == ReplyKind::Message && reply.question.is_none()));
}

#[test]
fn the_users_messages_are_their_own_and_queue_apart_from_the_orchestrators() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    run_task(&store, "t1");
    store
        .enter_waiting("t1", "t1-a1", "t1-s1", WaitReason::Blocker, &[])
        .unwrap();
    for number in 0..MAX_QUEUED_MESSAGES {
        store
            .queue_task_message(
                "t1",
                &format!("k{number}"),
                "The network is back.",
                MessageAuthor::Orchestrator,
            )
            .unwrap();
    }
    // A full orchestrator queue leaves the user room, and the user's queue fills on its own.
    for number in 0..MAX_QUEUED_MESSAGES {
        store
            .queue_task_message(
                "t1",
                &format!("u{number}"),
                "Use the other branch.",
                MessageAuthor::User,
            )
            .unwrap();
    }
    let full = store
        .queue_task_message("t1", "u-full", "Again.", MessageAuthor::User)
        .unwrap_err();
    assert_eq!(WaitError::of(&full), Some(WaitError::QueueFull));
    // A worker resumes only when its question closes, so the user's message is refused while
    // the question is open. The orchestrator's message keeps its path.
    run_task(&store, "t2");
    wait_for_decision(&store, "t2");
    let asked = store
        .queue_task_message(
            "t2",
            "u-asked",
            "Use the other branch.",
            MessageAuthor::User,
        )
        .unwrap_err();
    assert_eq!(WaitError::of(&asked), Some(WaitError::QuestionOpen));
    let orch_asked = store
        .queue_task_message(
            "t2",
            "k-asked",
            "Use the other branch.",
            MessageAuthor::Orchestrator,
        )
        .unwrap_err();
    assert_eq!(WaitError::of(&orch_asked), Some(WaitError::QuestionOpen));

    let replies = store.pending_replies("t1").unwrap();
    let kinds: Vec<ReplyKind> = replies.iter().map(|reply| reply.kind).collect();
    assert_eq!(
        kinds,
        [
            ReplyKind::Message,
            ReplyKind::Message,
            ReplyKind::UserMessage,
            ReplyKind::UserMessage,
        ]
    );
    assert_eq!(replies[2].text, "Use the other branch.");
}

#[test]
fn a_waiting_task_cancels_without_an_owner_and_is_not_archived_while_it_waits() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    run_task(&store, "t1");
    wait_for_decision(&store, "t1");
    assert!(store.archive_tasks(&["t1".to_owned()]).is_err());

    store.cancel_waiting_task("t1").unwrap();
    let task = store.get("t1").unwrap();
    assert_eq!(task.state, TaskState::Cancelled);
    assert_eq!(task.attempts[0].state, AttemptState::Cancelled);
    assert_eq!(store.retry_budget_attempts("t1").unwrap(), 1);
    // Only the user closes the worker's question, even on a cancelled task.
    assert_eq!(store.open_questions().unwrap().len(), 1);
    assert!(store.cancel_waiting_task("t1").is_err());
}

#[test]
fn a_waiting_task_that_cannot_resume_fails_with_its_reason() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    run_task(&store, "t1");
    store
        .enter_waiting("t1", "t1-a1", "t1-s1", WaitReason::Blocker, &[])
        .unwrap();
    store
        .fail_waiting_task("t1", "Codex cannot resume at this permission level.")
        .unwrap();
    let task = store.get("t1").unwrap();
    assert_eq!(task.state, TaskState::Failed);
    assert_eq!(task.attempts[0].state, AttemptState::Failed);
    assert_eq!(
        task.attempts[0].failure_reason.as_deref(),
        Some("Codex cannot resume at this permission level.")
    );
    assert_eq!(
        WaitError::of(&store.fail_waiting_task("t1", "again").unwrap_err()),
        Some(WaitError::NotWaiting)
    );
}

#[test]
fn no_candidate_is_recorded_while_a_workers_question_is_open() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    run_task(&store, "t1");
    store
        .raise_question("q-w", "t1", "Which one?", &[], None, QuestionRaiser::Worker)
        .unwrap();
    let refused = store
        .transition("t1", TaskEvent::CandidateReady)
        .unwrap_err();
    assert_eq!(
        QuestionError::of(&refused),
        Some(QuestionError::WorkerQuestionOpen)
    );
    assert_eq!(store.get("t1").unwrap().state, TaskState::Running);
    store.answer_question("q-w", "The first.").unwrap();
    store.transition("t1", TaskEvent::CandidateReady).unwrap();
}

#[test]
fn a_waiting_task_is_neither_running_work_nor_a_stall_and_its_note_reaches_the_wake_facts() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    run_task(&store, "t1");
    assert_eq!(store.running_attempts().unwrap().len(), 1);
    store
        .record_status_events(
            "t1",
            "t1-a1",
            "t1-s1",
            &[(
                2,
                line(StatusVerb::Blocked, None, Some("the test database is down")),
            )],
        )
        .unwrap();
    store
        .enter_waiting("t1", "t1-a1", "t1-s1", WaitReason::Blocker, &[])
        .unwrap();
    assert!(store.running_attempts().unwrap().is_empty());
    assert!(store.supervision_load().unwrap().is_empty());
    let facts = store.task_wake_facts("t1").unwrap().unwrap();
    assert_eq!(
        facts.wait_note.as_deref(),
        Some("the test database is down")
    );
}

#[test]
fn migration_0065_applies_to_a_0064_style_database_and_keeps_every_row() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let legacy_dir = directory.path().join("legacy-migrations");
    fs::create_dir(&legacy_dir).unwrap();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    for entry in fs::read_dir(&source).unwrap() {
        let entry = entry.unwrap().path();
        let name = entry.file_name().unwrap().to_str().unwrap().to_owned();
        let version: u32 = name.split('_').next().unwrap().parse().unwrap();
        if version < 65 {
            fs::copy(&entry, legacy_dir.join(name)).unwrap();
        }
    }
    runtime().block_on(async {
        let options = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true)
            .foreign_keys(true);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        Migrator::new(legacy_dir.as_path())
            .await
            .unwrap()
            .run(&mut connection)
            .await
            .unwrap();
        connection.close().await.unwrap();
    });
    for statement in [
        "INSERT INTO projects (id, root_path, settings) VALUES ('p1', '/work/p1', '{}')",
        "INSERT INTO tasks (id, project_id, parent_id, state, contract_json, version) \
         VALUES ('t1', 'p1', NULL, '\"Queued\"', '{}', 1)",
        "INSERT INTO conversations (id, target_kind) VALUES ('conversation:global', 'global')",
        "INSERT INTO conversation_turns (id, conversation_id, state, runtime_name, runtime_version) \
         VALUES ('turn-1', 'conversation:global', 'completed', 'test-runtime', '1.0.0')",
        "INSERT INTO action_proposals (id, scope, turn_id, idx, kind, params_json, digest, subject) \
         VALUES ('pr1', 'conversation:global', 'turn-1', 0, 'decision.ask', '{}', \
                 '0000000000000000000000000000000000000000000000000000000000000001', 's')",
        "INSERT INTO wake_records (id, scope, event_kind, subject, dedupe_key, notice, \
         needs_model, state) VALUES ('w1', 'conversation:global', 'candidate_ready', 't1', \
         'candidate:t1:1', 'Task t1 finished.', 1, 'pending')",
        "INSERT INTO decision_holds (id, subject_kind, subject_id, set_by, question, options_json) \
         VALUES ('q1', 'question', 't1', 'worker', 'Which?', '[]')",
    ] {
        try_sql(&path, statement).unwrap();
    }
    let dump = |path: &Path| -> Vec<Vec<String>> {
        [
            "SELECT json_array(rowid, id, kind, state, grant_tried) FROM action_proposals \
             ORDER BY rowid",
            "SELECT json_array(rowid, id, event_kind, state, notice) FROM wake_records \
             ORDER BY rowid",
            "SELECT json_array(rowid, id, subject_kind, state) FROM decision_holds ORDER BY rowid",
        ]
        .into_iter()
        .map(|statement| scalars(path, statement))
        .collect()
    };
    let before = dump(&path);
    let new_kind = "INSERT INTO action_proposals \
         (id, scope, turn_id, idx, kind, params_json, digest, subject) \
         VALUES ('pr2', 'conversation:global', 'turn-1', 1, 'task.message', '{}', \
                 '0000000000000000000000000000000000000000000000000000000000000002', 's')";
    let new_wake = "INSERT INTO wake_records (id, scope, event_kind, subject, dedupe_key, \
         notice, needs_model, state) VALUES ('w2', 'conversation:global', \
         'worker_needs_decision', 't1', 'wait:t1:2', 'Task t1 waits.', 1, 'pending')";
    assert!(try_sql(&path, new_kind).is_err());
    assert!(try_sql(&path, new_wake).is_err());

    let _store = SqliteStore::new(&path).unwrap();
    assert_eq!(dump(&path), before);
    try_sql(&path, new_kind).unwrap();
    try_sql(&path, new_wake).unwrap();
    // The old rules came back with the rebuilt tables.
    assert!(try_sql(&path, "DELETE FROM action_proposals WHERE id = 'pr1'").is_err());
    assert!(try_sql(&path, "UPDATE action_proposals SET kind = 'task.retry'").is_err());
    assert!(try_sql(&path, "DELETE FROM wake_records").is_err());
    assert!(try_sql(&path, "UPDATE wake_records SET event_kind = 'task_failed'").is_err());
    // The hold insert rule still reads proposals.
    assert!(try_sql(
        &path,
        "INSERT INTO decision_holds (id, subject_kind, subject_id, until_date, until_ms, set_by) \
         VALUES ('h2', 'proposal', 'missing', '2026-11-18', 1795046399999, 'user')"
    )
    .is_err());
    try_sql(
        &path,
        "INSERT INTO decision_holds (id, subject_kind, subject_id, until_date, until_ms, set_by) \
         VALUES ('h2', 'proposal', 'pr1', '2026-11-18', 1795046399999, 'user')",
    )
    .unwrap();
}

#[test]
fn migration_0073_applies_to_a_0072_database_and_keeps_every_row() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let legacy_dir = directory.path().join("legacy-migrations");
    fs::create_dir(&legacy_dir).unwrap();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    for entry in fs::read_dir(&source).unwrap() {
        let entry = entry.unwrap().path();
        let name = entry.file_name().unwrap().to_str().unwrap().to_owned();
        let version: u32 = name.split('_').next().unwrap().parse().unwrap();
        if version < 73 {
            fs::copy(&entry, legacy_dir.join(name)).unwrap();
        }
    }
    runtime().block_on(async {
        let options = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true)
            .foreign_keys(true);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        Migrator::new(legacy_dir.as_path())
            .await
            .unwrap()
            .run(&mut connection)
            .await
            .unwrap();
        connection.close().await.unwrap();
    });
    for statement in [
        "INSERT INTO projects (id, root_path, settings) VALUES ('p1', '/work/p1', '{}')",
        "INSERT INTO tasks (id, project_id, parent_id, state, contract_json, version) \
         VALUES ('t1', 'p1', NULL, '\"Waiting\"', '{}', 1)",
        "INSERT INTO attempts (task_id, id, attempt_number, state) \
         VALUES ('t1', 't1-a1', 1, '\"Waiting\"')",
        "INSERT INTO task_messages (task_id, attempt_id, kind, text, message_key) \
         VALUES ('t1', 't1-a1', 'message', 'The network is back.', 'k0')",
        "INSERT INTO decision_holds (id, subject_kind, subject_id, set_by, question, options_json) \
         VALUES ('q1', 'question', 't1', 'worker', 'Which?', '[]')",
        // The user's answer, delivered, and reconcile, which the migration must mark as the
        // user's. The answer's delivery is the row the old trigger would refuse to change.
        "INSERT INTO task_messages (task_id, attempt_id, kind, question_id) \
         VALUES ('t1', 't1-a1', 'answer', 'q1')",
        "UPDATE task_messages SET delivered_session_id = 't1-s1' WHERE kind = 'answer'",
        "INSERT INTO task_messages (task_id, attempt_id, kind, question_id) \
         VALUES ('t1', 't1-a1', 'reconcile', 'q1')",
    ] {
        try_sql(&path, statement).unwrap();
    }
    let dump = "SELECT json_array(id, task_id, kind, text, message_key) FROM task_messages \
         ORDER BY id";
    let before = scalars(&path, dump);
    let user = "INSERT INTO task_messages (task_id, attempt_id, kind, text, message_key, author) \
         VALUES ('t1', 't1-a1', 'message', 'Use the other branch.', 'u0', 'user')";
    let robot = "INSERT INTO task_messages (task_id, attempt_id, kind, text, message_key, author) \
         VALUES ('t1', 't1-a1', 'message', 'x', 'k1', 'robot')";

    let _store = SqliteStore::new(&path).unwrap();
    assert_eq!(scalars(&path, dump), before);
    assert_eq!(
        scalars(&path, "SELECT author FROM task_messages ORDER BY id"),
        vec!["orchestrator", "user", "user"]
    );
    let refused = try_sql(&path, robot).unwrap_err();
    assert!(
        refused.to_string().contains("CHECK constraint failed"),
        "{refused}"
    );
    try_sql(&path, user).unwrap();
    // The author is fixed with the row. Setting the delivery alone is what the resume does.
    assert!(try_sql(
        &path,
        "UPDATE task_messages SET delivered_session_id = 't1-s2', author = 'orchestrator' \
         WHERE message_key = 'u0'"
    )
    .is_err());
    try_sql(
        &path,
        "UPDATE task_messages SET delivered_session_id = 't1-s2' WHERE message_key = 'u0'",
    )
    .unwrap();
}

/// A task whose single run reported `abc-123`, waited on a blocker (no question to answer), and
/// finished `Failed` when it could not resume.
fn finished_task(store: &SqliteStore, id: &str) {
    run_task(store, id);
    store
        .record_agent_session_id(id, &format!("{id}-s1"), "abc-123")
        .unwrap();
    store
        .record_status_events(
            id,
            &format!("{id}-a1"),
            &format!("{id}-s1"),
            &[(4, line(StatusVerb::Working, None, Some("reading")))],
        )
        .unwrap();
    store
        .enter_waiting(
            id,
            &format!("{id}-a1"),
            &format!("{id}-s1"),
            WaitReason::Blocker,
            &[],
        )
        .unwrap();
    store.fail_waiting_task(id, "gone").unwrap();
    assert_eq!(store.get(id).unwrap().state, TaskState::Failed);
}

#[test]
fn a_user_message_reopens_a_finished_task_under_an_attempt_that_continues_its_session() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    finished_task(&store, "t1");

    // Only the user reaches past a finished task; the orchestrator's message is refused.
    let refusal = store
        .queue_task_message("t1", "k0", "Try again.", MessageAuthor::Orchestrator)
        .unwrap_err();
    assert_eq!(WaitError::of(&refusal), Some(WaitError::NotWaiting));
    assert_eq!(store.get("t1").unwrap().state, TaskState::Failed);

    store
        .queue_task_message("t1", "k1", "Please add a test.", MessageAuthor::User)
        .unwrap();
    let task = store.get("t1").unwrap();
    assert_eq!(task.state, TaskState::Waiting);
    assert_eq!(task.attempts.len(), 2);
    assert_eq!(
        task.attempts[0].state,
        AttemptState::Failed,
        "never reopened"
    );
    assert_eq!(task.attempts[1].state, AttemptState::Waiting);
    assert_eq!(store.retry_budget_attempts("t1").unwrap(), 1);

    let target = store.resume_target("t1").unwrap().unwrap();
    assert_eq!(target.attempt_id, "t1-attempt-2");
    assert_eq!(target.agent_session_id.as_deref(), Some("abc-123"));
    assert_eq!(
        (target.attempt_number, target.status_attempt_number),
        (2, 1)
    );
    assert!(target.follow_up && !target.fresh_workspace);
    // The agent keeps writing the file it was told about, so reading goes on after its lines.
    assert_eq!(store.last_status_line("t1", "t1-attempt-2").unwrap(), 4);
    assert!(store.tasks_ready_to_resume().unwrap().contains("t1"));
    assert_eq!(
        store.pending_replies("t1").unwrap()[0].kind,
        ReplyKind::UserMessage
    );
}

#[test]
fn a_cancelled_prelaunch_attempt_does_not_spend_retry_budget() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    let contract = local_contract("t1");
    store.create(&contract, &assignment_for(&contract)).unwrap();
    store.transition("t1", TaskEvent::Admit).unwrap();
    let add_attempt = |number| {
        store
            .add_attempt(
                "t1",
                &Attempt {
                    id: format!("t1-a{number}"),
                    task_id: "t1".into(),
                    attempt_number: number,
                    state: AttemptState::Pending,
                    failure_reason: None,
                    summary: None,
                    changed_files: None,
                },
            )
            .unwrap();
    };
    add_attempt(1);
    store
        .update_attempt_state("t1", "t1-a1", AttemptState::Cancelled)
        .unwrap();
    assert_eq!(store.retry_budget_attempts("t1").unwrap(), 0);

    add_attempt(2);
    assert_eq!(store.retry_budget_attempts("t1").unwrap(), 1);
    assert_eq!(store.get("t1").unwrap().attempts.len(), 2);
}

#[test]
fn a_finished_task_that_never_reported_a_session_cannot_be_continued() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    run_task(&store, "t1");
    store
        .enter_waiting("t1", "t1-a1", "t1-s1", WaitReason::Blocker, &[])
        .unwrap();
    store.fail_waiting_task("t1", "gone").unwrap();
    let refusal = store
        .queue_task_message("t1", "k1", "Hello?", MessageAuthor::User)
        .unwrap_err();
    assert_eq!(WaitError::of(&refusal), Some(WaitError::NoSession));
    let task = store.get("t1").unwrap();
    assert_eq!((task.state, task.attempts.len()), (TaskState::Failed, 1));
}

#[test]
fn a_running_task_takes_messages_and_one_not_started_queues_it_for_the_launch() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    run_task(&store, "busy");
    // Cutover step 3: orchestrator/coordinator orders may also queue onto a running task.
    store
        .queue_task_message("busy", "k0", "Hi", MessageAuthor::Orchestrator)
        .unwrap();
    assert!(store.has_undelivered_task_messages("busy").unwrap());
    // Check User message on a fresh running task `busy_user` so the existing user-message assertions stay exact.
    run_task(&store, "busy_user");
    assert!(!store.has_undelivered_task_messages("busy_user").unwrap());
    store
        .queue_task_message("busy_user", "u0", "Change plan", MessageAuthor::User)
        .unwrap();
    assert!(store.has_undelivered_task_messages("busy_user").unwrap());
    let queued = store.pending_replies("busy_user").unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].kind, ReplyKind::UserMessage);
    assert_eq!(queued[0].text, "Change plan");

    store
        .record_agent_session_id("busy_user", "busy_user-s1", "agent-busy-1")
        .unwrap();
    store
        .interrupt_running_to_waiting(
            "busy_user",
            "busy_user-a1",
            "busy_user-s1",
            WaitReason::Blocker,
        )
        .unwrap();
    assert_eq!(store.get("busy_user").unwrap().state, TaskState::Waiting);
    let target = store.resume_target("busy_user").unwrap().unwrap();
    assert_eq!(target.attempt_id, "busy_user-a1");
    assert_eq!(target.agent_session_id.as_deref(), Some("agent-busy-1"));
    assert!(store.tasks_ready_to_resume().unwrap().contains("busy_user"));
    let contract = TaskContract {
        cloud_overflow: None,
        id: "early".into(),
        project_id: "p".into(),
        parent_id: None,
        objective: "Pick a database".into(),
        kind: TaskKind::Implement,
        agent: "codex".into(),
        dependencies: Vec::new(),
        verification: VerificationPolicy::None,
        delivery: DeliveryPolicy::LocalReview,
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
    // Created: the user's message waits for the launch; the orchestrator's is refused.
    assert_eq!(
        WaitError::of(
            &store
                .queue_task_message("early", "k1", "Hi", MessageAuthor::Orchestrator)
                .unwrap_err()
        ),
        Some(WaitError::NotWaiting)
    );
    store
        .queue_task_message("early", "k2", "Use Postgres.", MessageAuthor::User)
        .unwrap();
    let replies = store.pending_replies("early").unwrap();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].text, "Use Postgres.");
    assert_eq!(store.get("early").unwrap().state, TaskState::Created);
    store
        .raise_question(
            "q-early",
            "early",
            "Which database?",
            &[],
            None,
            QuestionRaiser::Orchestrator,
        )
        .unwrap();
    store.answer_question("q-early", "SQLite").unwrap();
    store.transition("early", TaskEvent::Admit).unwrap();
    let session = resumed_session("early", 1);
    store
        .add_attempt(
            "early",
            &Attempt {
                id: session.attempt_id.clone(),
                task_id: "early".into(),
                attempt_number: 1,
                state: AttemptState::Pending,
                failure_reason: None,
                summary: None,
                changed_files: None,
            },
        )
        .unwrap();
    let pending = || store.pending_replies("early").unwrap();
    let tokens = |replies: &[orchestrator_store::PendingReply]| -> Vec<_> {
        replies.iter().map(|reply| reply.delivery_token()).collect()
    };
    let stale = tokens(&pending());
    assert_eq!(stale.len(), 2);
    store
        .amend_question("q-early", "Postgres", |_, _| false)
        .unwrap();
    let error = store.begin_launch("early", &session, &stale).unwrap_err();
    assert_eq!(WaitError::of(&error), Some(WaitError::ReplyChanged));

    let revised = tokens(&pending());
    store.retract_question("q-early", 1).unwrap();
    let error = store.begin_launch("early", &session, &revised).unwrap_err();
    assert_eq!(WaitError::of(&error), Some(WaitError::QuestionOpen));
    assert_eq!(store.get("early").unwrap().state, TaskState::Queued);
    assert!(store.get("early").unwrap().sessions.is_empty());

    store
        .answer_question("q-early", "Existing database")
        .unwrap();
    let replies = pending();
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[1].text, "Existing database");
    store
        .begin_launch("early", &session, &tokens(&replies))
        .unwrap();
    assert!(pending().is_empty());
    assert_eq!(store.get("early").unwrap().state, TaskState::Running);
}

#[test]
fn migration_0075_applies_to_a_0074_database_and_keeps_every_message() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let legacy_dir = directory.path().join("legacy-migrations");
    fs::create_dir(&legacy_dir).unwrap();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    for entry in fs::read_dir(&source).unwrap() {
        let entry = entry.unwrap().path();
        let name = entry.file_name().unwrap().to_str().unwrap().to_owned();
        let version: u32 = name.split('_').next().unwrap().parse().unwrap();
        if version < 75 {
            fs::copy(&entry, legacy_dir.join(name)).unwrap();
        }
    }
    runtime().block_on(async {
        let options = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true)
            .foreign_keys(true);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        Migrator::new(legacy_dir.as_path())
            .await
            .unwrap()
            .run(&mut connection)
            .await
            .unwrap();
        connection.close().await.unwrap();
    });
    for statement in [
        "INSERT INTO projects (id, root_path, settings) VALUES ('p1', '/work/p1', '{}')",
        "INSERT INTO tasks (id, project_id, parent_id, state, contract_json, version) \
         VALUES ('t1', 'p1', NULL, '\"Waiting\"', '{}', 1)",
        "INSERT INTO attempts (task_id, id, attempt_number, state) \
         VALUES ('t1', 't1-a1', 1, '\"Waiting\"')",
        "INSERT INTO task_messages (task_id, attempt_id, kind, text, message_key, author) \
         VALUES ('t1', 't1-a1', 'message', 'Use the other branch.', 'u0', 'user')",
        "UPDATE task_messages SET delivered_session_id = 't1-s1' WHERE message_key = 'u0'",
        "INSERT INTO task_messages (task_id, attempt_id, kind, text, message_key) \
         VALUES ('t1', 't1-a1', 'message', 'The network is back.', 'k0')",
    ] {
        try_sql(&path, statement).unwrap();
    }
    let dump = "SELECT json_array(id, task_id, attempt_id, kind, text, message_key, \
         delivered_session_id, author) FROM task_messages ORDER BY id";
    let before = scalars(&path, dump);

    let _store = SqliteStore::new(&path).unwrap();
    assert_eq!(scalars(&path, dump), before);
    // Only the user's own message may exist before an attempt does.
    let early = |author: &str, key: &str| {
        format!(
            "INSERT INTO task_messages (task_id, attempt_id, kind, text, message_key, author) \
             VALUES ('t1', NULL, 'message', 'Hi', '{key}', '{author}')"
        )
    };
    assert!(try_sql(&path, &early("orchestrator", "e0")).is_err());
    try_sql(&path, &early("user", "e1")).unwrap();
    // The rebuilt table keeps its guards: delivered once, never deleted.
    assert!(try_sql(
        &path,
        "UPDATE task_messages SET delivered_session_id = 't1-s9' WHERE message_key = 'u0'"
    )
    .is_err());
    assert!(try_sql(&path, "DELETE FROM task_messages").is_err());
}

#[test]
fn a_pull_request_wait_parks_the_task_without_a_question_or_a_running_attempt() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    run_task(&store, "t1");
    store
        .enter_waiting("t1", "t1-a1", "t1-s1", WaitReason::PullRequest, &[])
        .unwrap();
    let task = store.get("t1").unwrap();
    assert_eq!(task.state, TaskState::Waiting);
    assert_eq!(task.attempts[0].state, AttemptState::Waiting);
    assert_eq!(
        task.events.last(),
        Some(&AuditEvent::WorkerAwaitingPullRequest)
    );
    assert!(store.open_questions().unwrap().is_empty());
    assert!(store.tasks_ready_to_resume().unwrap().is_empty());
    assert!(store
        .running_attempts()
        .unwrap()
        .iter()
        .all(|attempt| attempt.attempt_id != "t1-a1"));
}

#[test]
fn a_reported_pull_request_marks_its_attempt_and_repeats_add_nothing() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    run_task(&store, "t1");
    let report = PullRequestReport {
        url: "https://github.com/acme/widgets/pull/7".into(),
        head_branch: "feat/DPES-1108_pr-wait".into(),
    };
    assert!(!store.attempt_reported_pull_request("t1-a1").unwrap());
    store
        .record_pull_request_claims("t1", "t1-a1", &[report.clone(), report.clone()], 1_000)
        .unwrap();
    store
        .record_pull_request_claims("t1", "t1-a1", &[report], 2_000)
        .unwrap();
    assert!(store.attempt_reported_pull_request("t1-a1").unwrap());
    assert!(!store.attempt_reported_pull_request("t1-a2").unwrap());
}

const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";

fn reported(number: u64, branch: &str) -> PullRequestReport {
    PullRequestReport {
        url: format!("https://github.com/acme/widgets/pull/{number}"),
        head_branch: branch.into(),
    }
}

fn observed(number: u64, branch: &str, state: PrState) -> PullRequestSeen {
    PullRequestSeen {
        task_id: "t1".into(),
        project_id: "p".into(),
        number,
        branch: branch.into(),
        base_branch: "main".into(),
        state,
        head_sha: HEAD.into(),
        mergeable: Some(true),
        checks: Vec::new(),
        title: "Add tests".into(),
        merged_at: None,
        closed_at: None,
    }
}

#[test]
fn a_claim_is_adopted_once_and_its_row_takes_the_reported_branch() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    run_task(&store, "t1");
    store
        .record_pull_request_claims("t1", "t1-a1", &[reported(7, "feat/DPES-1108_x")], 1_000)
        .unwrap();
    store
        .enter_waiting("t1", "t1-a1", "t1-s1", WaitReason::PullRequest, &[])
        .unwrap();
    let claims = store.claims_to_check(10).unwrap();
    assert_eq!(claims.len(), 1);
    let seen = observed(7, "feat/DPES-1108_x", PrState::Open);
    assert_eq!(
        store
            .adopt_pull_request_claim(&claims[0], &seen, 2_000)
            .unwrap(),
        Some(PullRequestChange::Created)
    );
    let row = store.pull_request("t1").unwrap().unwrap();
    assert!(row.adopted);
    assert_eq!(row.branch, "feat/DPES-1108_x");
    assert!(store.claims_to_check(10).unwrap().is_empty());
    assert_eq!(
        store
            .adopt_pull_request_claim(&claims[0], &seen, 3_000)
            .unwrap(),
        None,
        "an adopted claim moves once"
    );
}

#[test]
fn a_claim_is_not_adopted_while_its_task_waits_for_a_question() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    run_task(&store, "t1");
    store
        .record_pull_request_claims("t1", "t1-a1", &[reported(7, "feat/x")], 1_000)
        .unwrap();
    wait_for_decision(&store, "t1");
    assert!(store.claims_to_check(10).unwrap().is_empty());
    let stale = PullRequestClaim {
        task_id: "t1".into(),
        attempt_id: "t1-a1".into(),
        url: "https://github.com/acme/widgets/pull/7".into(),
        head_branch: "feat/x".into(),
        created_ms: 1_000,
    };
    assert_eq!(
        store
            .adopt_pull_request_claim(&stale, &observed(7, "feat/x", PrState::Open), 2_000)
            .unwrap(),
        None
    );
    assert!(store.pull_request("t1").unwrap().is_none());
}

#[test]
fn a_closed_pull_request_is_replaced_by_an_adopted_one_and_a_merged_one_blocks_adoption() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    run_task(&store, "t1");
    store
        .record_pull_request_claims(
            "t1",
            "t1-a1",
            &[reported(7, "feat/x"), reported(8, "feat/y")],
            1_000,
        )
        .unwrap();
    store
        .enter_waiting("t1", "t1-a1", "t1-s1", WaitReason::PullRequest, &[])
        .unwrap();
    let claims = store.claims_to_check(10).unwrap();
    let first = claims
        .iter()
        .find(|claim| claim.url.ends_with("/7"))
        .unwrap();
    store
        .adopt_pull_request_claim(first, &observed(7, "feat/x", PrState::Open), 2_000)
        .unwrap();
    store
        .observe_pull_request(&observed(7, "feat/x", PrState::Closed), 3_000)
        .unwrap();

    let second = claims
        .iter()
        .find(|claim| claim.url.ends_with("/8"))
        .unwrap();
    assert_eq!(
        store
            .adopt_pull_request_claim(second, &observed(8, "feat/y", PrState::Open), 4_000)
            .unwrap(),
        Some(PullRequestChange::Created)
    );
    let row = store.pull_request("t1").unwrap().unwrap();
    assert_eq!((row.number, row.adopted), (8, true));

    store
        .observe_pull_request(&observed(8, "feat/y", PrState::Merged), 5_000)
        .unwrap();
    store
        .record_pull_request_claims("t1", "t1-a1", &[reported(9, "feat/z")], 6_000)
        .unwrap();
    let third = store.claims_to_check(10).unwrap();
    assert_eq!(third.len(), 1);
    assert_eq!(
        store
            .adopt_pull_request_claim(&third[0], &observed(9, "feat/z", PrState::Open), 7_000)
            .unwrap(),
        None,
        "a merged pull request is final"
    );
    assert_eq!(store.pull_request("t1").unwrap().unwrap().number, 8);
}

#[test]
fn a_closed_outcome_survives_the_adoption_of_its_replacement() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    run_task(&store, "t1");
    store
        .record_pull_request_claims(
            "t1",
            "t1-a1",
            &[reported(7, "feat/x"), reported(8, "feat/y")],
            1_000,
        )
        .unwrap();
    store
        .enter_waiting("t1", "t1-a1", "t1-s1", WaitReason::PullRequest, &[])
        .unwrap();
    let claims = store.claims_to_check(10).unwrap();
    let first = claims
        .iter()
        .find(|claim| claim.url.ends_with("/7"))
        .unwrap();
    store
        .adopt_pull_request_claim(first, &observed(7, "feat/x", PrState::Open), 2_000)
        .unwrap();
    let mut closed = observed(7, "feat/x", PrState::Closed);
    closed.closed_at = Some("2026-11-27T09:30:00Z".to_owned());
    store.observe_pull_request(&closed, 3_000).unwrap();
    let before = store.pull_request_outcomes(None).unwrap();
    assert_eq!(before.days.len(), 1);
    assert_eq!(before.days[0].counts.closed_unmerged, 1);

    let second = claims
        .iter()
        .find(|claim| claim.url.ends_with("/8"))
        .unwrap();
    store
        .adopt_pull_request_claim(second, &observed(8, "feat/y", PrState::Open), 4_000)
        .unwrap();
    assert_eq!(store.pull_request("t1").unwrap().unwrap().number, 8);
    assert_eq!(store.pull_request_outcomes(None).unwrap(), before);

    let mut merged = observed(8, "feat/y", PrState::Merged);
    merged.merged_at = Some("2026-11-28T10:00:00Z".to_owned());
    store.observe_pull_request(&merged, 5_000).unwrap();
    let after = store.pull_request_outcomes(Some("p")).unwrap();
    let counts: Vec<_> = after
        .days
        .iter()
        .map(|day| {
            (
                day.period.as_str(),
                day.counts.merged,
                day.counts.closed_unmerged,
            )
        })
        .collect();
    assert_eq!(counts, [("2026-11-27", 0, 1), ("2026-11-28", 1, 0)]);
}

/// A closed observation of pull request `number`, closed on `day` (`YYYY-MM-DD`).
fn closed_on(number: u64, branch: &str, day: &str) -> PullRequestSeen {
    let mut closed = observed(number, branch, PrState::Closed);
    closed.closed_at = Some(format!("{day}T09:30:00Z"));
    closed
}

/// Task t1 follows pull request 7, which is open, and its replacement 8 is refused.
fn follow_seven_and_refuse_eight(store: &SqliteStore) {
    run_task(store, "t1");
    store
        .record_pull_request_claims(
            "t1",
            "t1-a1",
            &[reported(7, "feat/x"), reported(8, "feat/y")],
            1_000,
        )
        .unwrap();
    store
        .enter_waiting("t1", "t1-a1", "t1-s1", WaitReason::PullRequest, &[])
        .unwrap();
    let claims = store.claims_to_check(10).unwrap();
    let first = claims
        .iter()
        .find(|claim| claim.url.ends_with("/7"))
        .unwrap();
    let replacement = claims
        .iter()
        .find(|claim| claim.url.ends_with("/8"))
        .unwrap();
    store
        .adopt_pull_request_claim(first, &observed(7, "feat/x", PrState::Open), 2_000)
        .unwrap();
    let refused = store
        .adopt_pull_request_claim(replacement, &observed(8, "feat/y", PrState::Open), 3_000)
        .unwrap_err();
    assert_eq!(
        PullRequestError::of(&refused),
        Some(PullRequestError::Retargeted)
    );
    assert_eq!(store.pull_request("t1").unwrap().unwrap().number, 7);
}

#[test]
fn a_refused_replacement_leaves_the_open_pull_request_counted_once_when_it_merges() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    follow_seven_and_refuse_eight(&store);
    let mut merged = observed(7, "feat/x", PrState::Merged);
    merged.merged_at = Some("2026-11-28T10:00:00Z".to_owned());
    store.observe_pull_request(&merged, 4_000).unwrap();

    let outcomes = store.pull_request_outcomes(None).unwrap();
    assert_eq!(outcomes.days.len(), 1);
    assert_eq!(outcomes.days[0].period, "2026-11-28");
    assert_eq!(
        outcomes.days[0].counts,
        OutcomeCounts {
            merged: 1,
            closed_unmerged: 0,
            reverted: 0
        }
    );
}

#[test]
fn a_refused_replacement_leaves_the_open_pull_request_counted_once_when_it_closes() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    follow_seven_and_refuse_eight(&store);
    store
        .observe_pull_request(&closed_on(7, "feat/x", "2026-11-27"), 4_000)
        .unwrap();

    let outcomes = store.pull_request_outcomes(None).unwrap();
    assert_eq!(outcomes.days.len(), 1);
    assert_eq!(outcomes.days[0].period, "2026-11-27");
    assert_eq!(
        outcomes.days[0].counts,
        OutcomeCounts {
            merged: 0,
            closed_unmerged: 1,
            reverted: 0
        }
    );
}

#[test]
fn a_task_adopted_three_times_counts_each_pull_request_once() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    run_task(&store, "t1");
    store
        .record_pull_request_claims(
            "t1",
            "t1-a1",
            &[
                reported(7, "feat/x"),
                reported(8, "feat/y"),
                reported(9, "feat/z"),
            ],
            1_000,
        )
        .unwrap();
    store
        .enter_waiting("t1", "t1-a1", "t1-s1", WaitReason::PullRequest, &[])
        .unwrap();
    let claims = store.claims_to_check(10).unwrap();
    let pulls = [
        (7, "feat/x", "2026-11-26"),
        (8, "feat/y", "2026-11-27"),
        (9, "feat/z", "2026-11-28"),
    ];
    for (number, branch, day) in pulls {
        let claim = claims
            .iter()
            .find(|claim| claim.url.ends_with(&format!("/{number}")))
            .unwrap();
        store
            .adopt_pull_request_claim(claim, &observed(number, branch, PrState::Open), 2_000)
            .unwrap();
        store
            .observe_pull_request(&closed_on(number, branch, day), 3_000)
            .unwrap();
    }

    let outcomes = store.pull_request_outcomes(None).unwrap();
    let closed: Vec<_> = outcomes
        .days
        .iter()
        .map(|day| (day.period.as_str(), day.counts.closed_unmerged))
        .collect();
    assert_eq!(
        closed,
        [("2026-11-26", 1), ("2026-11-27", 1), ("2026-11-28", 1)]
    );
}

#[test]
fn a_refused_claim_is_checked_again_only_when_its_worker_reports_it_again() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    run_task(&store, "t1");
    store
        .record_pull_request_claims("t1", "t1-a1", &[reported(7, "feat/x")], 1_000)
        .unwrap();
    store
        .enter_waiting("t1", "t1-a1", "t1-s1", WaitReason::PullRequest, &[])
        .unwrap();
    let url = reported(7, "feat/x").url;
    assert!(store
        .refuse_pull_request_claim("t1-a1", &url, "base_mismatch")
        .unwrap());
    assert!(!store
        .refuse_pull_request_claim("t1-a1", &url, "base_mismatch")
        .unwrap());
    assert!(store.claims_to_check(10).unwrap().is_empty());

    store
        .record_pull_request_claims("t1", "t1-a1", &[reported(7, "feat/x")], 2_000)
        .unwrap();
    let again = store.claims_to_check(10).unwrap();
    assert_eq!(again.len(), 1);
    assert_eq!(
        again[0].created_ms, 2_000,
        "a re-reported refused claim restarts its pending window"
    );
    assert_eq!(
        store
            .adopt_pull_request_claim(&again[0], &observed(7, "feat/x", PrState::Open), 3_000)
            .unwrap(),
        Some(PullRequestChange::Created)
    );
    store
        .record_pull_request_claims("t1", "t1-a1", &[reported(7, "feat/x")], 4_000)
        .unwrap();
    assert!(store.claims_to_check(10).unwrap().is_empty());
}

fn adopted_pull_request(store: &SqliteStore, id: &str, number: u64) {
    let claim = PullRequestClaim {
        task_id: id.into(),
        attempt_id: format!("{id}-a1"),
        url: format!("https://github.com/acme/widgets/pull/{number}"),
        head_branch: "feat/x".into(),
        created_ms: 1_000,
    };
    store
        .enter_waiting(
            id,
            &format!("{id}-a1"),
            &format!("{id}-s1"),
            WaitReason::PullRequest,
            &[],
        )
        .unwrap();
    store
        .adopt_pull_request_claim(&claim, &observed(number, "feat/x", PrState::Open), 2_000)
        .unwrap();
}

#[test]
fn a_merged_pull_request_ends_a_pull_request_wait_and_only_that() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    run_task(&store, "t1");
    store
        .record_pull_request_claims("t1", "t1-a1", &[reported(7, "feat/x")], 1_000)
        .unwrap();
    adopted_pull_request(&store, "t1", 7);
    assert!(store.pull_requests_awaiting_outcome(10).unwrap().is_empty());
    store
        .observe_pull_request(&observed(7, "feat/x", PrState::Merged), 3_000)
        .unwrap();
    assert_eq!(store.pull_requests_awaiting_outcome(10).unwrap().len(), 1);

    assert!(store.merge_pull_request_wait("t1").unwrap());
    let task = store.get("t1").unwrap();
    assert_eq!(task.state, TaskState::Succeeded);
    assert_eq!(task.attempts[0].state, AttemptState::Succeeded);
    assert_eq!(task.events.last(), Some(&AuditEvent::PullRequestMerged));
    assert!(store.pull_requests_awaiting_outcome(10).unwrap().is_empty());
    assert!(!store.merge_pull_request_wait("t1").unwrap());

    run_task(&store, "t2");
    wait_for_decision(&store, "t2");
    assert!(!store.merge_pull_request_wait("t2").unwrap());
    assert_eq!(store.get("t2").unwrap().state, TaskState::Waiting);
}

#[test]
fn a_closed_pull_request_fails_a_pull_request_wait_with_its_reason_and_only_that() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    run_task(&store, "t1");
    store
        .record_pull_request_claims("t1", "t1-a1", &[reported(7, "feat/x")], 1_000)
        .unwrap();
    adopted_pull_request(&store, "t1", 7);
    store
        .observe_pull_request(&observed(7, "feat/x", PrState::Closed), 3_000)
        .unwrap();

    let options = vec![
        orchestrator_core::question::QuestionOption::from("Keep".to_owned()),
        orchestrator_core::question::QuestionOption::from("Discard".to_owned()),
    ];
    assert!(store
        .close_pull_request_wait(
            "t1",
            "PR #7 was closed without merging",
            "q-t1-7",
            "PR #7 was closed without merging. Keep or discard?",
            &options,
        )
        .unwrap());
    let task = store.get("t1").unwrap();
    assert_eq!(task.state, TaskState::Failed);
    assert_eq!(
        task.attempts[0].failure_reason.as_deref(),
        Some("PR #7 was closed without merging")
    );
    assert_eq!(store.open_questions().unwrap().len(), 1);
    assert!(!store
        .close_pull_request_wait(
            "t1",
            "PR #7 was closed without merging",
            "q-t1-7",
            "PR #7 was closed without merging. Keep or discard?",
            &options,
        )
        .unwrap());

    run_task(&store, "t2");
    wait_for_decision(&store, "t2");
    assert!(!store
        .close_pull_request_wait(
            "t2",
            "PR #8 was closed without merging",
            "q-t2-8",
            "PR #8 was closed without merging. Keep or discard?",
            &options,
        )
        .unwrap());
    assert_eq!(store.get("t2").unwrap().state, TaskState::Waiting);
}

/// The pictures one message may carry into a task, base64 included: the OMP frame's budget for a turn.
const PICTURE_BUDGET: usize = 960 * 1024;

#[test]
fn a_user_message_keeps_its_pictures_until_a_resume_delivers_them() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    finished_task(&store, "t1");
    let picture = TaskMessageImage {
        mime_type: "image/png".to_owned(),
        data: vec![0x89, b'P', b'N', b'G'],
    };
    // A message may have no text when it carries a picture. A blank message without one is still refused.
    assert!(store
        .queue_message_with_images(
            "t1",
            "k0",
            "",
            MessageAuthor::User,
            false,
            Vec::new(),
            PICTURE_BUDGET,
        )
        .is_err());
    store
        .queue_message_with_images(
            "t1",
            "k1",
            "",
            MessageAuthor::User,
            false,
            vec![picture.clone()],
            PICTURE_BUDGET,
        )
        .unwrap();
    let replies = store.pending_replies("t1").unwrap();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].text, "");
    assert_eq!(
        store.undelivered_message_images("t1").unwrap(),
        vec![(replies[0].id, picture)]
    );

    let replies: Vec<_> = replies.iter().map(|reply| reply.delivery_token()).collect();
    // The reopened task waits on its second attempt, so a session of attempt one is refused.
    let target = store.resume_target("t1").unwrap().unwrap();
    let session = Session {
        id: "t1-s2".into(),
        attempt_id: target.attempt_id,
        adapter: "codex".into(),
        state: SessionState::Spawning,
    };
    store
        .begin_resume("t1", &session, "abc-123", &replies)
        .unwrap();
    assert!(store.undelivered_message_images("t1").unwrap().is_empty());
}

#[test]
fn pictures_waiting_for_a_task_must_fit_one_frame_together() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    finished_task(&store, "t1");
    // 600 KiB of data is about 800 KiB of base64: one such picture fits the budget and two do not.
    let picture = || TaskMessageImage {
        mime_type: "image/png".to_owned(),
        data: vec![0; 600 * 1024],
    };
    store
        .queue_message_with_images(
            "t1",
            "k1",
            "",
            MessageAuthor::User,
            false,
            vec![picture()],
            PICTURE_BUDGET,
        )
        .unwrap();
    let refused = store
        .queue_message_with_images(
            "t1",
            "k2",
            "",
            MessageAuthor::User,
            false,
            vec![picture()],
            PICTURE_BUDGET,
        )
        .unwrap_err();
    assert_eq!(WaitError::of(&refused), Some(WaitError::PicturesFull));
    assert_eq!(store.pending_replies("t1").unwrap().len(), 1);
}
