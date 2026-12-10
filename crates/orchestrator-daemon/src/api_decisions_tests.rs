//! User decisions (DPES-1108 phase 3): `decision.ask` and the `decisions.*` methods, driven
//! through an in-process `DaemonApi` over a real store. The project root does not exist
//! (`ALPHA`), so no agent can start. The user-only gate lives in the ipc crate and is pinned
//! there and in `tests/conversation_runtime.rs`.

use super::actions_task_tests::{register_project, submit_queued, ALPHA};
use super::actions_tests::{call, new_api, propose, resolve};
use super::holds::civil_from_days;
use super::*;
use orchestrator_core::question::{QuestionRouting, QuestionStance};

const MS_PER_DAY: i64 = 86_400_000;

fn ask_action(task_id: &str) -> String {
    json!({"kind": "decision.ask", "task_id": task_id, "question": "SQLite or Postgres?",
        "options": ["SQLite", "Postgres"], "key": "db"})
    .to_string()
}

fn date_in(days: i64) -> String {
    let today = i64::try_from(crate::executor::unix_now_ms()).unwrap() / MS_PER_DAY;
    let (year, month, day) = civil_from_days(today + days);
    format!("{year:04}-{month:02}-{day:02}")
}

/// A queued task with one question raised through an approved `decision.ask`.
fn asked(api: &DaemonApi) -> (String, String) {
    register_project(api, ALPHA);
    let task = submit_queued(api, "s-1", "Pick the database");
    let ids = propose(api, "t1", &ask_action(&task));
    let result = resolve(api, &ids[0], "approve", "k-1").unwrap();
    assert_eq!(result["proposal"]["state"], "executed", "{result}");
    let reference = result["proposal"]["result_ref"].as_str().unwrap();
    let question = reference.strip_prefix("question:").unwrap().to_owned();
    (task, question)
}

fn listed(api: &DaemonApi) -> Vec<Value> {
    call(api, "decisions.list", json!({})).unwrap()["questions"]
        .as_array()
        .unwrap()
        .clone()
}

/// The queue entry of `task_id`.
fn queued(api: &DaemonApi, task_id: &str) -> Value {
    let snapshot = call(api, "queue.snapshot", Value::Null).unwrap();
    snapshot["queued"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["task_id"] == task_id)
        .cloned()
        .unwrap_or_else(|| panic!("{task_id} is not queued: {snapshot}"))
}

#[test]
fn an_approved_ask_raises_one_question_that_holds_its_task() {
    let (_directory, api) = new_api();
    let (task, question) = asked(&api);

    let questions = listed(&api);
    assert_eq!(questions.len(), 1);
    let listed = &questions[0];
    assert_eq!(listed["id"], question.as_str());
    assert_eq!(listed["task_id"], task.as_str());
    assert_eq!(listed["task_title"], "Pick the database");
    assert_eq!(listed["question"], "SQLite or Postgres?");
    assert_eq!(listed["options"], json!(["SQLite", "Postgres"]));
    assert_eq!(listed["key"], "db");
    assert_eq!(listed["raised_by"], "orchestrator");
    assert_eq!(listed["state"], "open");
    assert_eq!(listed["deferred_until"], Value::Null);
    assert_eq!(listed["closing"], Value::Null);

    let entry = queued(&api, &task);
    assert_eq!(entry["waiting_reason"], "decision", "{entry}");
    assert_eq!(entry["waiting_detail"], "open_question", "{entry}");
    assert_eq!(entry["position"], Value::Null, "{entry}");

    // Asking again under the same key, from another turn, finds the open question.
    let ids = propose(&api, "t2", &ask_action(&task));
    let again = resolve(&api, &ids[0], "approve", "k-2").unwrap();
    assert_eq!(
        again["proposal"]["result_ref"],
        format!("question:{question}")
    );
    assert_eq!(listed_len(&api), 1);
}

fn listed_len(api: &DaemonApi) -> usize {
    listed(api).len()
}

#[test]
fn an_answer_is_stored_verbatim_closes_once_and_frees_the_task() {
    let (_directory, api) = new_api();
    let (task, question) = asked(&api);
    let words = "  Postgres in prod.\nSQLite in tests.  ";
    let request = json!({"question_id": question, "answer": words, "idempotency_key": "a-1"});

    let answered = call(&api, "decisions.answer", request.clone()).unwrap();
    assert_eq!(answered["question"]["state"], "answered", "{answered}");
    assert_eq!(answered["question"]["closing"]["kind"], "answer");
    assert_eq!(answered["question"]["closing"]["text"], words);
    assert!(listed(&api).is_empty());
    assert_ne!(queued(&api, &task)["waiting_reason"], "decision");

    // A replay returns the stored outcome; a new answer to a closed question is a conflict.
    assert_eq!(call(&api, "decisions.answer", request).unwrap(), answered);
    let late = json!({"question_id": question, "answer": "SQLite", "idempotency_key": "a-2"});
    assert_eq!(
        call(&api, "decisions.answer", late),
        Err(RpcError::Conflict)
    );
    let moot = json!({"question_id": question, "evidence": "x", "idempotency_key": "r-1"});
    assert_eq!(
        call(&api, "decisions.reconcile", moot),
        Err(RpcError::Conflict)
    );
}

#[test]
fn recent_shows_the_amendment_until_retract_holds_the_task_again() {
    let (_directory, api) = new_api();
    let (task, question) = asked(&api);
    call(
        &api,
        "decisions.answer",
        json!({"question_id": question, "answer": "SQLite", "idempotency_key": "answer"}),
    )
    .unwrap();
    let revised =
        json!({"question_id": question, "answer": " Postgres\n", "idempotency_key": "amend"});
    let amended = call(&api, "decisions.amend", revised.clone()).unwrap();
    assert_eq!(call(&api, "decisions.amend", revised).unwrap(), amended);
    let recent = call(&api, "decisions.recent", json!({})).unwrap();
    let row = &recent["questions"][0];
    assert_eq!(row["id"], question);
    assert_eq!(row["closing"]["kind"], "answer");
    assert_eq!(row["closing"]["text"], " Postgres\n");
    assert_eq!(row["closing"]["amended"], true);
    assert_eq!(row["amendable"], true);
    assert_eq!(row["retractable"], true);
    assert_eq!(
        api.store.pending_replies(&task).unwrap()[0].text,
        " Postgres\n"
    );

    let retract = json!({"question_id": question, "idempotency_key": "retract"});
    let reopened = call(&api, "decisions.retract", retract.clone()).unwrap();
    assert_eq!(reopened["question"]["state"], "open");
    assert_eq!(reopened["question"]["closing"], Value::Null);
    assert_eq!(call(&api, "decisions.retract", retract).unwrap(), reopened);
    assert_eq!(
        call(&api, "decisions.recent", json!({})).unwrap()["questions"],
        json!([])
    );
    assert_eq!(queued(&api, &task)["waiting_reason"], "decision");
    assert!(api.store.pending_replies(&task).unwrap().is_empty());
}

#[test]
fn an_amendment_queues_once_after_delivery_but_a_running_worker_cannot_be_retracted_in_place() {
    use orchestrator_core::task::{Session, SessionState, WaitReason};
    use orchestrator_store::SettingsPatch;

    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    api.store
        .update_orchestrator_settings(&SettingsPatch {
            default_task_permission: Some(PermissionLevel::Restricted),
            ..SettingsPatch::default()
        })
        .unwrap();
    let task = super::actions_task_tests::running_task(&api, "revision-delivery");
    wait_for_decision(&api, &task, "q-revision", "Where should I ship?");
    call(
        &api,
        "decisions.answer",
        json!({"question_id": "q-revision", "answer": "Staging", "idempotency_key": "answer"}),
    )
    .unwrap();
    let first = &api.store.pending_replies(&task).unwrap()[0];
    let session = Session {
        id: "s-revision".into(),
        attempt_id: "attempt-1".into(),
        adapter: "codex".into(),
        state: SessionState::Spawning,
    };
    api.store
        .begin_resume(&task, &session, "agent-sess-1", &[first.delivery_token()])
        .unwrap();

    let amend = json!({"question_id": "q-revision", "answer": "Another preview", "idempotency_key": "amend"});
    let amended = call(&api, "decisions.amend", amend.clone()).unwrap();
    assert_eq!(call(&api, "decisions.amend", amend).unwrap(), amended);
    let replies = api.store.pending_replies(&task).unwrap();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].text, "Another preview");
    assert!(replies[0].answer_changed);

    assert_eq!(
        call(
            &api,
            "decisions.retract",
            json!({"question_id": "q-revision", "idempotency_key": "retract"}),
        ),
        Err(RpcError::Conflict)
    );
    assert!(listed(&api).is_empty());
    assert_eq!(api.store.get(&task).unwrap().state, TaskState::Running);

    api.store
        .update_session_state(&task, &session.id, SessionState::Running)
        .unwrap();
    api.store
        .interrupt_running_to_waiting(&task, &session.attempt_id, &session.id, WaitReason::Blocker)
        .unwrap();
    let reopened = call(
        &api,
        "decisions.retract",
        json!({"question_id": "q-revision", "idempotency_key": "retract-when-waiting"}),
    )
    .unwrap();
    assert_eq!(reopened["question"]["state"], "open");
    assert!(api.store.pending_replies(&task).unwrap().is_empty());

    call(
        &api,
        "decisions.answer",
        json!({"question_id": "q-revision", "answer": "Production", "idempotency_key": "new-answer"}),
    )
    .unwrap();
    let replies = api.store.pending_replies(&task).unwrap();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].text, "Production");
    assert!(replies[0].answer_changed);
}

#[test]
fn retract_refuses_finished_tasks_and_pull_request_decisions() {
    let (_directory, api) = new_api();
    let (task, question) = asked(&api);
    api.store
        .raise_question(
            "q-cap",
            &task,
            "Keep watching?",
            &[],
            Some(super::pr_watch::CAP_QUESTION_KEY),
            orchestrator_store::QuestionRaiser::Worker,
        )
        .unwrap();
    api.store.answer_question("q-cap", "Keep going").unwrap();
    api.store.answer_question(&question, "SQLite").unwrap();
    assert_eq!(
        call(
            &api,
            "decisions.retract",
            json!({"question_id": "q-cap", "idempotency_key": "retract-cap"}),
        ),
        Err(RpcError::Conflict)
    );
    call(
        &api,
        "tasks.cancel",
        json!({"task_id": task, "idempotency_key": "cancel"}),
    )
    .unwrap();
    assert_eq!(
        call(
            &api,
            "decisions.retract",
            json!({"question_id": question, "idempotency_key": "retract-finished"}),
        ),
        Err(RpcError::Conflict)
    );
    let amended = call(
        &api,
        "decisions.amend",
        json!({"question_id": question, "answer": "Postgres", "idempotency_key": "amend-finished"}),
    )
    .unwrap();
    assert_eq!(amended["delivery"], "history_only");
    assert_eq!(api.store.get(&task).unwrap().state, TaskState::Cancelled);
    assert!(listed(&api).is_empty());
}

#[test]
fn a_deferral_keeps_the_question_open_and_the_task_held() {
    let (_directory, api) = new_api();
    let (task, question) = asked(&api);
    let until = date_in(3);

    let deferred = call(
        &api,
        "decisions.defer",
        json!({"question_id": question, "until": until, "idempotency_key": "d-1"}),
    )
    .unwrap();
    assert_eq!(deferred["question"]["state"], "open", "{deferred}");
    assert_eq!(deferred["question"]["deferred_until"], until.as_str());
    assert_eq!(listed(&api)[0]["deferred_until"], until.as_str());
    assert_eq!(queued(&api, &task)["waiting_reason"], "decision");

    // The hold range applies: past days and days beyond 60 are refused.
    for (index, bad) in [date_in(-1), date_in(61), "soon".to_owned()]
        .iter()
        .enumerate()
    {
        let request = json!({"question_id": question, "until": bad, "idempotency_key": format!("d-x{index}")});
        assert_eq!(
            call(&api, "decisions.defer", request),
            Err(RpcError::InvalidParams),
            "{bad}"
        );
    }

    // A reconcile closes it with evidence, and the task is free.
    let evidence = "The user chose Postgres in the design review.";
    let closed = call(
        &api,
        "decisions.reconcile",
        json!({"question_id": question, "evidence": evidence, "idempotency_key": "r-1"}),
    )
    .unwrap();
    assert_eq!(closed["question"]["state"], "reconciled", "{closed}");
    assert_eq!(closed["question"]["closing"]["kind"], "reconcile");
    assert_eq!(closed["question"]["closing"]["text"], evidence);
    assert_eq!(closed["question"]["deferred_until"], Value::Null);
    assert_ne!(queued(&api, &task)["waiting_reason"], "decision");
}

#[test]
fn the_methods_refuse_unknown_questions_and_bad_text() {
    let (_directory, api) = new_api();
    let (_task, question) = asked(&api);

    let unknown = json!({"question_id": "nope", "answer": "x", "idempotency_key": "u-1"});
    assert_eq!(
        call(&api, "decisions.answer", unknown),
        Err(RpcError::NotFound)
    );
    let blank = json!({"question_id": question, "answer": " \n", "idempotency_key": "u-2"});
    assert_eq!(
        call(&api, "decisions.answer", blank),
        Err(RpcError::InvalidParams)
    );
    let extra = json!({"question_id": question, "answer": "x", "by": "agent",
        "idempotency_key": "u-3"});
    assert_eq!(
        call(&api, "decisions.answer", extra),
        Err(RpcError::InvalidParams)
    );
    assert_eq!(
        call(&api, "decisions.list", json!({"all": true})),
        Err(RpcError::InvalidParams)
    );
    assert_eq!(listed_len(&api), 1);
}

#[test]
fn an_ask_on_a_missing_task_fails_and_raises_nothing() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    let ids = propose(&api, "t1", &ask_action("task-missing"));
    let result = resolve(&api, &ids[0], "approve", "k-1").unwrap();
    assert_eq!(result["proposal"]["state"], "failed", "{result}");
    assert!(listed(&api).is_empty());
}

#[test]
fn cutover_03_deliver_orders_pause_on_conflicts_and_resolve_in_both_scopes() {
    use orchestrator_core::orchestrator_action::{parse_block, BlockScope};
    use orchestrator_core::permission::PermissionLevel;
    use orchestrator_core::task::{Attempt, AttemptState, TaskEvent};
    use orchestrator_core::workstream::Workstream;
    use orchestrator_store::{ConversationTarget, TurnBlock, TurnPermission};

    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    let task = super::actions_task_tests::submit_queued_at(
        &api,
        "s-cutover-03",
        "Build feature",
        Some("restricted"),
    );
    api.store
        .create_workstream(&Workstream::new("ws-03", "WS 03", "").unwrap(), "user")
        .unwrap();
    api.store.link_task("ws-03", &task, None).unwrap();
    api.store
        .add_attempt(
            &task,
            &Attempt {
                id: "a-03".into(),
                task_id: task.clone(),
                attempt_number: 1,
                state: AttemptState::Pending,
                failure_reason: None,
                summary: None,
                changed_files: None,
            },
        )
        .unwrap();
    api.store
        .update_attempt_state(&task, "a-03", AttemptState::Running)
        .unwrap();
    api.store
        .transition(&task, TaskEvent::ExecutionStarted)
        .unwrap();

    // User sends an order to the running task via tasks.message.
    call(
        &api,
        "tasks.message",
        json!({
            "task_id": task,
            "text": "Keep backward compatibility.",
            "idempotency_key": "u-order-1"
        }),
    )
    .unwrap();
    assert!(api.store.has_undelivered_task_messages(&task).unwrap());

    // Coordinator attempts to send a conflicting order via task.message; instead of silently
    // racing or overwriting, it raises an open order-conflict decision question.
    let ws_target = ConversationTarget::Workstream("ws-03".into());
    api.store
        .begin_conversation_turn(&ws_target, "ws-turn-1", "hi", "test-runtime", "1.0.0")
        .unwrap();
    api.store
        .record_conversation_turn_permission(
            "ws-turn-1",
            TurnPermission {
                level: PermissionLevel::Restricted,
                profile: "test-profile".into(),
            },
        )
        .unwrap();
    let held = format!(
        "```mcao-actions\n{{\"mcao_actions\": 1, \"actions\": [{{\"kind\": \"task.message\", \"task_id\": \"{task}\", \"text\": \"Drop legacy API.\"}}]}}\n```"
    );
    let block = parse_block(&held, BlockScope::Workstream("ws-03")).unwrap();
    let ids = api
        .store
        .complete_conversation_turn("ws-turn-1", TurnBlock::Accepted(block))
        .unwrap()
        .unwrap();
    let resolved = resolve(&api, &ids[0], "approve", "ws-msg-approve").unwrap();
    let q_ref = resolved["proposal"]["result_ref"].as_str().unwrap();
    assert!(
        q_ref.starts_with("question:"),
        "expected conflict question, got {q_ref}"
    );
    let qid = q_ref.strip_prefix("question:").unwrap();

    // While the conflict question is open, further messages are refused (Conflict).
    let blocked = call(
        &api,
        "tasks.message",
        json!({
            "task_id": task,
            "text": "Another order while paused.",
            "idempotency_key": "u-order-2"
        }),
    );
    assert!(matches!(blocked, Err(RpcError::Conflict)), "{blocked:?}");

    // User resolves the conflict once via decisions.answer.
    let answered = call(
        &api,
        "decisions.answer",
        json!({
            "question_id": qid,
            "answer": "Keep backward compatibility and ignore drop.",
            "idempotency_key": "ans-conflict-1"
        }),
    )
    .unwrap();
    assert_eq!(answered["question"]["state"], "answered");
    // Resolving records a parent-channel fact for the owning workstream coordinator.
    let reports = api
        .store
        .coordinator_reports_for_target(
            &orchestrator_store::CoordinatorTarget::Workstream("ws-03".into()),
            10,
        )
        .unwrap();
    assert!(
        reports.iter().any(|r| r.verb == "question_answered"),
        "expected question_answered fact for workstream: {reports:?}"
    );
}

#[test]
fn replaying_an_already_delivered_message_key_does_not_raise_a_conflict_question() {
    use orchestrator_core::task::{
        Attempt, AttemptState, Session, SessionState, TaskEvent, WaitReason,
    };
    use orchestrator_store::{MessageAuthor, ProposalState};

    let directory = tempfile::tempdir().unwrap();
    let (task, proposal_id) = {
        let api = DaemonApi::new(directory.path()).unwrap();
        register_project(&api, ALPHA);
        let task = super::actions_task_tests::submit_queued_at(
            &api,
            "s-replay-msg",
            "Build feature",
            Some("restricted"),
        );
        api.store
            .add_attempt(
                &task,
                &Attempt {
                    id: "a-replay".into(),
                    task_id: task.clone(),
                    attempt_number: 1,
                    state: AttemptState::Pending,
                    failure_reason: None,
                    summary: None,
                    changed_files: None,
                },
            )
            .unwrap();
        api.store
            .update_attempt_state(&task, "a-replay", AttemptState::Running)
            .unwrap();
        api.store
            .update_attempt_state(&task, "a-replay", AttemptState::Waiting)
            .unwrap();
        api.store
            .transition(&task, TaskEvent::ExecutionStarted)
            .unwrap();
        api.store
            .transition(
                &task,
                TaskEvent::WorkerWaiting {
                    reason: WaitReason::Blocker,
                },
            )
            .unwrap();

        // Propose and approve a task.message, simulating crash after queuing + delivery
        // before the proposal itself was marked Executed.
        let ids = propose(
            &api,
            "replay-turn-1",
            &format!(r#"{{"kind":"task.message","task_id":"{task}","text":"First order."}}"#),
        );
        let proposal_id = ids[0].clone();
        api.store
            .approve_action_proposal(&proposal_id, "user")
            .unwrap();
        let exec_key = idempotency::stable_id("action", &proposal_id);
        api.store
            .queue_task_message(
                &task,
                &exec_key,
                "First order.",
                MessageAuthor::Orchestrator,
            )
            .unwrap();
        let reply_id = api.store.pending_replies(&task).unwrap()[0].delivery_token();
        let session = Session {
            id: "s-replay-1".into(),
            attempt_id: "a-replay".into(),
            adapter: "codex".into(),
            state: SessionState::Spawning,
        };
        api.store
            .begin_resume(&task, &session, "agent-sess-1", &[reply_id])
            .unwrap();

        // Now a user order is queued on the running task before restart replays the approved action.
        call(
            &api,
            "tasks.message",
            json!({
                "task_id": task,
                "text": "User follow-up.",
                "idempotency_key": "u-replay-1"
            }),
        )
        .unwrap();
        (task, proposal_id)
    };

    // Restart replays the approved proposal: because its message_key was already delivered,
    // it must finish as Executed without raising a spurious conflict question.
    let api = DaemonApi::new(directory.path()).unwrap();
    let settled = super::actions_tests::proposal(&api, &proposal_id);
    assert_eq!(settled.state, ProposalState::Executed, "{settled:?}");
    assert_eq!(
        settled.result_ref.as_deref(),
        Some(format!("message:{task}").as_str())
    );
    assert!(
        listed(&api).is_empty(),
        "replay must not raise a conflict question"
    );
}

#[test]
fn cutover_09_close_auxiliary_firstmate_delivery_and_decision_gaps() {
    use orchestrator_core::task::{Attempt, AttemptState, TaskEvent};

    let (_directory, api) = new_api();
    let (task, question) = asked(&api);

    // 1. Deferring a decision hides it until the date while keeping the task held.
    let until = date_in(5);
    let deferred = call(
        &api,
        "decisions.defer",
        json!({
            "question_id": question,
            "until": until,
            "idempotency_key": "cut09-defer"
        }),
    )
    .unwrap();
    assert_eq!(deferred["question"]["state"], "open");
    assert_eq!(deferred["question"]["deferred_until"], until);
    assert_eq!(queued(&api, &task)["waiting_reason"], "decision");

    // 2. Reconciling closes the question as moot with explicit evidence and releases the hold.
    let reconciled = call(
        &api,
        "decisions.reconcile",
        json!({
            "question_id": question,
            "evidence": "Superseded by PR #42 merge.",
            "idempotency_key": "cut09-reconcile"
        }),
    )
    .unwrap();
    assert_eq!(reconciled["question"]["state"], "reconciled");
    assert_eq!(
        reconciled["question"]["closing"]["text"],
        "Superseded by PR #42 merge."
    );
    assert!(listed(&api).is_empty());

    // 3. A finished task with an unlanded candidate cannot be archived until discarded or landed.
    api.store
        .add_attempt(
            &task,
            &Attempt {
                id: "a-09".into(),
                task_id: task.clone(),
                attempt_number: 1,
                state: AttemptState::Pending,
                failure_reason: None,
                summary: None,
                changed_files: Some(3),
            },
        )
        .unwrap();
    api.store
        .update_attempt_state(&task, "a-09", AttemptState::Running)
        .unwrap();
    api.store
        .transition(&task, TaskEvent::ExecutionStarted)
        .unwrap();
    api.store
        .record_attempt_summary(&task, "a-09", Some("implemented"), Some(3))
        .unwrap();
    api.store
        .update_attempt_state(&task, "a-09", AttemptState::CandidateReady)
        .unwrap();
    api.store
        .transition(&task, TaskEvent::CandidateReady)
        .unwrap();
    api.store
        .transition(&task, TaskEvent::VerificationOutcome { passed: true })
        .unwrap();

    let archive_blocked = call(
        &api,
        "tasks.archive",
        json!({"task_ids": [task], "idempotency_key": "cut09-arch-1"}),
    );
    assert!(
        matches!(archive_blocked, Err(RpcError::Conflict)),
        "unlanded candidate must block archive: {archive_blocked:?}"
    );

    // Explicit user discard allows archiving without silent data loss.
    call(
        &api,
        "tasks.discard",
        json!({
            "task_id": task,
            "idempotency_key": "cut09-discard"
        }),
    )
    .unwrap();
    let archived = call(
        &api,
        "tasks.archive",
        json!({"task_ids": [task], "idempotency_key": "cut09-arch-2"}),
    )
    .unwrap();
    assert_eq!(archived["archived"], json!([task]));

    // 4. Managed checkout fast-forward refreshes only a clean enrolled managed clone, never a
    // dirty/diverged or personal checkout (`managed_checkout = false`).
    {
        use orchestrator_git::fleet_forge::{fast_forward_managed_checkout, ManagedRefreshOutcome};
        use std::process::Command;

        let tmp = tempfile::tempdir().unwrap();
        let bare = tmp.path().join("origin.git");
        let seed = tmp.path().join("seed");
        let managed = tmp.path().join("managed");
        let personal = tmp.path().join("personal");
        let git = |dir: &std::path::Path, args: &[&str]| {
            let st = Command::new("git")
                .arg("-C")
                .arg(dir)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@e")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@e")
                .args(args)
                .status()
                .unwrap();
            assert!(st.success(), "git {args:?} failed");
        };
        assert!(Command::new("git")
            .args(["init", "--bare", "-b", "main"])
            .arg(&bare)
            .status()
            .unwrap()
            .success());
        assert!(Command::new("git")
            .args(["clone", bare.to_str().unwrap(), seed.to_str().unwrap()])
            .status()
            .unwrap()
            .success());
        std::fs::write(seed.join("f.txt"), "v1\n").unwrap();
        git(&seed, &["add", "f.txt"]);
        git(&seed, &["commit", "-m", "v1"]);
        git(&seed, &["push", "origin", "main"]);
        assert!(Command::new("git")
            .args(["clone", bare.to_str().unwrap(), managed.to_str().unwrap()])
            .status()
            .unwrap()
            .success());
        assert!(Command::new("git")
            .args(["clone", bare.to_str().unwrap(), personal.to_str().unwrap()])
            .status()
            .unwrap()
            .success());

        std::fs::write(seed.join("f.txt"), "v2\n").unwrap();
        git(&seed, &["commit", "-am", "v2"]);
        git(&seed, &["push", "origin", "main"]);

        assert_eq!(
            fast_forward_managed_checkout(&personal, false, "main"),
            ManagedRefreshOutcome::SkippedNotManaged
        );
        assert_eq!(
            std::fs::read_to_string(personal.join("f.txt")).unwrap(),
            "v1\n"
        );

        assert!(matches!(
            fast_forward_managed_checkout(&managed, true, "main"),
            ManagedRefreshOutcome::FastForwarded { .. }
        ));
        assert_eq!(
            std::fs::read_to_string(managed.join("f.txt")).unwrap(),
            "v2\n"
        );

        std::fs::write(managed.join("dirty.txt"), "wip\n").unwrap();
        assert_eq!(
            fast_forward_managed_checkout(&managed, true, "main"),
            ManagedRefreshOutcome::Blocked {
                reason: "dirty_checkout"
            }
        );
    }

    // 5. GitLab (non-default host + subgroup), Forgejo exact-host login, and Gerrit revision
    // observations: exact head matches pass; malformed/stale/Gerrit-submit refuse.
    {
        use orchestrator_git::fleet_forge::{
            gitlab_mr_view_argv, parse_forgejo_observation, parse_gerrit_observation,
            parse_gitlab_mr_observation, validate_forge_merge_request, ForgeChangeState,
        };

        let argv = gitlab_mr_view_argv("gitlab.corp.internal", "org/sub/repo", 17);
        assert_eq!(
            argv,
            vec![
                "glab",
                "mr",
                "view",
                "17",
                "-R",
                "https://gitlab.corp.internal/org/sub/repo",
                "-F",
                "json"
            ]
        );
        let gl_ok = parse_gitlab_mr_observation(
            "gitlab.corp.internal",
            "org/sub/repo",
            17,
            r#"{"iid":17,"sha":"abc123","state":"opened","head_pipeline":{"sha":"abc123","status":"success"}}"#,
        )
        .unwrap();
        assert!(gl_ok.checks_green);
        assert!(validate_forge_merge_request(&gl_ok, "abc123").is_ok());
        assert_eq!(
            validate_forge_merge_request(&gl_ok, "stale000"),
            Err("stale_head")
        );
        let gl_stale_pipe = parse_gitlab_mr_observation(
            "gitlab.corp.internal",
            "org/sub/repo",
            17,
            r#"{"iid":17,"sha":"abc123","state":"opened","head_pipeline":{"sha":"old999","status":"success"}}"#,
        )
        .unwrap();
        assert!(!gl_stale_pipe.checks_green);

        let fj = parse_forgejo_observation(
            "code.example.org",
            "team/app",
            9,
            r#"[{"url":"https://code.example.org"}]"#,
            r#"{"index":9,"state":"open","merged":false,"head":{"sha":"def456"},"checks_status":"success"}"#,
        )
        .unwrap();
        assert!(validate_forge_merge_request(&fj, "def456").is_ok());
        assert!(parse_forgejo_observation(
            "other.example.org",
            "team/app",
            9,
            r#"[{"url":"https://code.example.org"}]"#,
            r#"{"index":9,"state":"open","merged":false,"head":{"sha":"def456"},"checks_status":"success"}"#,
        )
        .is_err());

        let gerrit = parse_gerrit_observation(
            "gerrit.corp.internal",
            "platform/core",
            42,
            ")]}'\n{\"_number\":42,\"status\":\"NEW\",\"current_revision\":\"rev999\",\"labels\":{\"Verified\":{\"approved\":{}}}}",
        )
        .unwrap();
        assert_eq!(gerrit.state, ForgeChangeState::Open);
        assert!(gerrit.checks_green);
        assert_eq!(
            validate_forge_merge_request(&gerrit, "rev999"),
            Err("gerrit_submit_refused")
        );
    }

    // 6. Scout report decision inventory: fails archive with `[]` or partial IDs, succeeds with
    // exact durable IDs, and a third later question invalidates the attestation.
    {
        use orchestrator_core::contract::{
            AutonomyPolicy, DeliveryPolicy, ExecutionTarget, TaskContract, TaskKind,
            VerificationPolicy,
        };
        use orchestrator_core::permission::PermissionLevel;
        use orchestrator_store::QuestionRaiser;

        let scout = "scout-inv-09";
        let scout_contract = TaskContract {
            cloud_overflow: None,
            id: scout.into(),
            project_id: ALPHA.into(),
            parent_id: None,
            title: None,
            objective: "Scout architecture".into(),
            kind: TaskKind::Investigate,
            agent: "codex".into(),
            dependencies: Vec::new(),
            verification: VerificationPolicy::None,
            delivery: DeliveryPolicy::ReportOnly,
            autonomy: AutonomyPolicy::ReadOnly,
            max_retries: 0,
            max_repairs: 0,
            model_selection: None,
            permission: PermissionLevel::Restricted,
            work_item: None,
            execution_target: Some(ExecutionTarget::Local),
        };
        api.store
            .create(
                &scout_contract,
                &crate::base_resolver::test_assignment(&scout_contract),
            )
            .unwrap();
        api.store.transition(scout, TaskEvent::Admit).unwrap();
        api.store
            .transition(scout, TaskEvent::ExecutionStarted)
            .unwrap();
        api.store
            .transition(scout, TaskEvent::CandidateReady)
            .unwrap();
        api.store
            .transition(scout, TaskEvent::VerificationOutcome { passed: true })
            .unwrap();
        api.store
            .capture_task_report(
                scout,
                "a-s1",
                "Scout findings.",
                false,
                "2026-11-29T19:00:00Z",
            )
            .unwrap();
        let q1 = api
            .store
            .raise_question(
                "q-s1",
                scout,
                "Pick DB?",
                &[],
                Some("db"),
                QuestionRaiser::Worker,
            )
            .unwrap()
            .id;
        let q2 = api
            .store
            .raise_question(
                "q-s2",
                scout,
                "Pick cache?",
                &[],
                Some("cache"),
                QuestionRaiser::Worker,
            )
            .unwrap()
            .id;
        assert!(matches!(
            call(
                &api,
                "tasks.archive",
                json!({"task_ids": [scout], "idempotency_key": "inv-arch-0"})
            ),
            Err(RpcError::Conflict)
        ));
        assert!(matches!(
            call(
                &api,
                "reports.inventory",
                json!({"task_id": scout, "decision_ids": [], "idempotency_key": "inv-empty"})
            ),
            Err(RpcError::InvalidParams)
        ));
        assert!(matches!(
            call(
                &api,
                "reports.inventory",
                json!({"task_id": scout, "decision_ids": [q1], "idempotency_key": "inv-partial"})
            ),
            Err(RpcError::InvalidParams)
        ));

        let attested = call(
            &api,
            "reports.inventory",
            json!({"task_id": scout, "decision_ids": [q1, q2], "idempotency_key": "inv-full"}),
        )
        .unwrap();
        assert_eq!(
            attested["inventory"]["decision_ids"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert!(!api.store.report_needs_current_inventory(scout).unwrap());

        api.store
            .raise_question(
                "q-s3",
                scout,
                "Pick queue?",
                &[],
                Some("queue"),
                QuestionRaiser::Worker,
            )
            .unwrap();
        assert!(matches!(
            call(
                &api,
                "tasks.archive",
                json!({"task_ids": [scout], "idempotency_key": "inv-arch-stale"})
            ),
            Err(RpcError::Conflict)
        ));
    }
}

#[test]
fn conversation_scoped_decision_ask_lists_and_delivers_answer_to_conversation() {
    let (_directory, api) = super::conversations::tests::decisions_test_api();
    let action = json!({
        "kind": "decision.ask",
        "question": "Send the DPES-1038 follow-up task?",
        "options": [
            {"label": "Send follow-up", "description": "Queue the task on main"},
            {"label": "Hold off", "description": "Wait for the current PR to merge"}
        ],
        "recommended": 0,
        "key": "followup"
    })
    .to_string();
    let ids = propose(&api, "t-conv", &action);
    let resolved = resolve(&api, &ids[0], "approve", "k-conv-1").unwrap();
    assert_eq!(resolved["proposal"]["state"], "executed", "{resolved}");
    let qid = resolved["proposal"]["result_ref"]
        .as_str()
        .unwrap()
        .strip_prefix("question:")
        .unwrap()
        .to_owned();

    let questions = listed(&api);
    assert_eq!(questions.len(), 1);
    let q = &questions[0];
    assert_eq!(q["id"], qid.as_str());
    assert_eq!(q["task_id"], Value::Null);
    assert_eq!(q["scope"], "conversation:global");
    assert_eq!(q["turn_id"], "t-conv");
    assert_eq!(q["recommended"], 0);
    assert_eq!(
        q["options"],
        json!([
            {"label": "Send follow-up", "description": "Queue the task on main"},
            {"label": "Hold off", "description": "Wait for the current PR to merge"}
        ])
    );

    let answered = call(
        &api,
        "decisions.answer",
        json!({
            "question_id": qid,
            "answer": "Send follow-up",
            "idempotency_key": "k-conv-answer-1"
        }),
    )
    .unwrap();
    assert_eq!(answered["question"]["state"], "answered");
    assert!(listed(&api).is_empty());

    // Answering a conversation-scoped question posts the user's decision into that conversation.
    let page = api
        .store
        .conversation_page(&orchestrator_store::ConversationTarget::Global, 0, 50)
        .unwrap();
    assert!(
        page.entries.iter().any(|entry| {
            entry.kind == "user_message"
                && entry
                    .body
                    .contains("Decision for \"Send the DPES-1038 follow-up task?\": Send follow-up")
        }),
        "expected decision message in conversation transcript, got: {:?}",
        page.entries
    );

    for (method, request) in [
        (
            "decisions.amend",
            json!({"question_id": qid, "answer": "Hold off", "idempotency_key": "revise"}),
        ),
        (
            "decisions.retract",
            json!({"question_id": qid, "idempotency_key": "retract"}),
        ),
        (
            "decisions.answer",
            json!({"question_id": qid, "answer": "Try again next week", "idempotency_key": "answer-again"}),
        ),
    ] {
        let result = call(&api, method, request.clone()).unwrap();
        assert_eq!(call(&api, method, request).unwrap(), result);
    }
    let page = api
        .store
        .conversation_page(&orchestrator_store::ConversationTarget::Global, 0, 50)
        .unwrap();
    let messages: Vec<_> = page
        .entries
        .iter()
        .filter(|entry| entry.kind == "user_message" && entry.turn_id != "t-conv")
        .collect();
    assert_eq!(messages.len(), 4, "{messages:?}");
    assert!(messages[1].body.contains("Amended decision"));
    assert!(messages[1].body.contains("Hold off"));
    assert!(messages[2]
        .body
        .contains("The person retracted their decision"));
    assert!(messages[3].body.contains("Try again next week"));
    let turns: std::collections::BTreeSet<_> =
        messages.iter().map(|entry| &entry.turn_id).collect();
    assert_eq!(turns.len(), 4);
}

#[test]
fn a_busy_conversation_gets_only_the_latest_revision_after_restart() {
    use orchestrator_store::{ConversationTarget, QuestionRaiser};

    let (directory, api) = super::conversations::tests::decisions_test_api();
    let target = ConversationTarget::Global;
    api.store
        .begin_conversation_turn(&target, "busy", "Already running", "test-runtime", "1.0.0")
        .unwrap();
    api.store
        .raise_question_detailed(
            "question",
            None,
            Some("conversation:global"),
            Some("busy"),
            "Which database?",
            &[],
            None,
            None,
            QuestionRaiser::Orchestrator,
            QuestionRouting::User,
            QuestionStance::AlwaysAskUser,
        )
        .unwrap();
    call(
        &api,
        "decisions.answer",
        json!({"question_id": "question", "answer": "Original", "idempotency_key": "answer"}),
    )
    .unwrap();
    call(
        &api,
        "decisions.amend",
        json!({"question_id": "question", "answer": "Corrected", "idempotency_key": "amend"}),
    )
    .unwrap();
    drop(api);

    let mut recovered = DaemonApi::new(directory.path()).unwrap();
    super::conversations::tests::install_decision_test_runtime(&mut recovered);
    recovered.conversations.deliver_question_revisions();
    recovered.conversations.deliver_question_revisions();
    let page = recovered.store.conversation_page(&target, 0, 50).unwrap();
    let messages: Vec<_> = page
        .entries
        .iter()
        .filter(|entry| entry.kind == "user_message" && entry.turn_id != "busy")
        .map(|entry| entry.body.as_str())
        .collect();
    assert_eq!(
        messages,
        [r#"Amended decision for "Which database?": Corrected"#]
    );
}

#[test]
fn an_unwritable_conversation_answer_can_only_be_amended_in_history() {
    assert_conversation_answer_is_history_only(false);
    assert_conversation_answer_is_history_only(true);
}

fn assert_conversation_answer_is_history_only(archive: bool) {
    use orchestrator_core::workstream::{Workstream, WorkstreamState};
    use orchestrator_store::{ConversationTarget, TurnOutcome};

    let (_directory, api) = super::conversations::tests::decisions_test_api();
    if archive {
        api.store
            .create_workstream(&Workstream::new("archive-me", "Retired", "").unwrap(), "user")
            .unwrap();
    }
    let target = ConversationTarget::Workstream("archive-me".into());
    api.store
        .begin_conversation_turn(
            &target,
            "ask",
            "Discuss storage",
            "test-runtime",
            "1.0.0",
        )
        .unwrap();
    api.store
        .finish_conversation_turn("ask", &TurnOutcome::Completed)
        .unwrap();
    api.store
        .raise_question_detailed(
            "question",
            None,
            Some("conversation:workstream:archive-me"),
            Some("ask"),
            "Which database?",
            &[],
            None,
            None,
            orchestrator_store::QuestionRaiser::Orchestrator,
            QuestionRouting::User,
            QuestionStance::AlwaysAskUser,
        )
        .unwrap();
    call(
        &api,
        "decisions.answer",
        json!({"question_id": "question", "answer": "Original", "idempotency_key": "answer"}),
    )
    .unwrap();
    if archive {
        let workstream = api.store.get_workstream("archive-me").unwrap();
        api.store
            .update_workstream(
                &workstream.id,
                workstream.revision,
                None,
                None,
                Some(WorkstreamState::Archived),
                "user",
            )
            .unwrap();
    }
    let recent = call(&api, "decisions.recent", json!({})).unwrap();
    assert_eq!(recent["questions"][0]["amendable"], true);
    assert_eq!(recent["questions"][0]["retractable"], false);
    let amended = call(
        &api,
        "decisions.amend",
        json!({"question_id": "question", "answer": "Corrected", "idempotency_key": "amend"}),
    )
    .unwrap();
    assert_eq!(amended["delivery"], "history_only");
    assert_eq!(amended["question"]["closing"]["text"], "Corrected");
    assert!(matches!(
        call(
            &api,
            "decisions.retract",
            json!({"question_id": "question", "idempotency_key": "retract"})
        ),
        Err(RpcError::ConflictDetail(_))
    ));
    assert!(listed(&api).is_empty());
    let page = api.store.conversation_page(&target, 0, 50).unwrap();
    assert!(!page
        .entries
        .iter()
        .any(|entry| entry.body.contains("Corrected")));
}

#[test]
fn worker_questions_route_to_dispatching_then_global_then_user_and_respect_stance() {
    use super::actions_task_tests::running_task;
    use orchestrator_core::question::{QuestionRouting, QuestionStance};
    use orchestrator_core::task::{Session, SessionState, WaitReason};
    use orchestrator_store::{SettingsPatch, WorkerQuestion};

    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    let ws_created = call(
        &api,
        "workstreams.create",
        json!({
            "title": "Routing WS",
            "summary": "Testing routing",
            "idempotency_key": "ws-route-1"
        }),
    )
    .unwrap();
    let ws_id = ws_created["id"].as_str().unwrap().to_owned();

    let park_worker = |key: &str, link_ws: Option<&str>, qid: &str, text: &str| -> String {
        let task_id = running_task(&api, key);
        if let Some(ws) = link_ws {
            api.store.link_task(ws, &task_id, None).unwrap();
        }
        api.store
            .add_session(
                &task_id,
                &Session {
                    id: "session-1".into(),
                    attempt_id: "attempt-1".into(),
                    adapter: "codex".into(),
                    state: SessionState::Spawning,
                },
            )
            .unwrap();
        api.store
            .update_session_state(&task_id, "session-1", SessionState::Running)
            .unwrap();
        api.store
            .enter_waiting(
                &task_id,
                "attempt-1",
                "session-1",
                WaitReason::Decision,
                &[WorkerQuestion {
                    id: qid.to_owned(),
                    question: text.to_owned(),
                    key: Some(format!("k-{qid}")),
                }],
            )
            .unwrap();
        task_id
    };

    // The default stance sends every question to the user, as before routing existed.
    assert_eq!(
        api.store.orchestrator_settings().unwrap().question_stance,
        QuestionStance::AlwaysAskUser
    );
    api.store
        .update_orchestrator_settings(&SettingsPatch {
            question_stance: Some(QuestionStance::DecideWhenConfident),
            ..Default::default()
        })
        .unwrap();

    // 1. decide_when_confident: a workstream-owned task routes to its dispatching orchestrator.
    let _t_ws = park_worker(
        "s-ws",
        Some(&ws_id),
        "q-ws-1",
        "Should I use option A or B?",
    );
    let q = api.store.decision_question("q-ws-1").unwrap().unwrap();
    assert_eq!(q.routing, QuestionRouting::DispatchingOrchestrator);
    // Not shown on the user Reviews page yet.
    assert!(listed(&api).is_empty());

    // Wrong orchestrator (Global) cannot answer or escalate a dispatching_orchestrator question.
    assert!(api
        .orchestrator_answer_question(
            "q-ws-1",
            "Use A",
            "context",
            "conversation:global",
            "wrong-1"
        )
        .is_err());

    // Dispatching workstream orchestrator escalates -> moves to global_orchestrator and wakes global.
    let ws_scope = format!("conversation:workstream:{ws_id}");
    let esc1 = api
        .orchestrator_escalate_question("q-ws-1", "Need global priority", &ws_scope, "esc-1")
        .unwrap();
    assert_eq!(esc1, "escalated:q-ws-1:global_orchestrator");
    assert_eq!(
        api.store
            .decision_question("q-ws-1")
            .unwrap()
            .unwrap()
            .routing,
        QuestionRouting::GlobalOrchestrator
    );
    assert!(listed(&api).is_empty());

    // Changing the setting does not change a question that is already open: q-ws-1 was raised under
    // decide_when_confident, so Global may still pass it to the user after the switch to always_decide.
    api.store
        .update_orchestrator_settings(&SettingsPatch {
            question_stance: Some(QuestionStance::AlwaysDecide),
            ..Default::default()
        })
        .unwrap();
    let esc2 = api
        .orchestrator_escalate_question(
            "q-ws-1",
            "Product call for user",
            "conversation:global",
            "esc-2",
        )
        .unwrap();
    assert_eq!(esc2, "escalated:q-ws-1:user");
    assert_eq!(listed_len(&api), 1);
    // The move and its decision-log row were written together, and the row is found again by key.
    assert!(api
        .routed_decision_result("q-ws-1", "escalated_question", "esc-2")
        .unwrap()
        .is_some());

    // A question raised under always_decide cannot be passed to the user by Global, and the refusal
    // is a plain Forbidden, not the proposal table's `action_denied`.
    let _t_fixed = park_worker("s-fixed", None, "q-fixed-1", "Which region?");
    assert_eq!(
        api.store
            .decision_question("q-fixed-1")
            .unwrap()
            .unwrap()
            .stance,
        QuestionStance::AlwaysDecide
    );
    assert!(matches!(
        api.orchestrator_escalate_question(
            "q-fixed-1",
            "Try to pass to user",
            "conversation:global",
            "esc-blocked"
        ),
        Err(super::actions::ActionError::Rpc(RpcError::Forbidden))
    ));
    assert!(listed(&api)
        .iter()
        .all(|question| question["id"] != "q-fixed-1"));
    api.store
        .update_orchestrator_settings(&SettingsPatch {
            question_stance: Some(QuestionStance::DecideWhenConfident),
            ..Default::default()
        })
        .unwrap();

    // 2. Orchestrator answering a question routed to it closes it, logs the decision, and queues worker reply.
    let t_ans = park_worker("s-ans", None, "q-global-1", "Which port?");
    assert_eq!(
        api.store
            .decision_question("q-global-1")
            .unwrap()
            .unwrap()
            .routing,
        QuestionRouting::GlobalOrchestrator
    );
    let answered = api
        .orchestrator_answer_question(
            "q-global-1",
            "Use port 8080.",
            "Matches existing service config",
            "conversation:global",
            "ans-1",
        )
        .unwrap();
    assert_eq!(answered, "answered:q-global-1");
    assert!(!api
        .store
        .decision_question("q-global-1")
        .unwrap()
        .unwrap()
        .is_open());
    assert!(api.store.tasks_ready_to_resume().unwrap().contains(&t_ans));
    // The worker is told an orchestrator answered, never that the user did.
    let replies = api.store.pending_replies(&t_ans).unwrap();
    assert_eq!(replies.len(), 1);
    assert_eq!(
        replies[0].kind,
        orchestrator_store::ReplyKind::OrchestratorAnswer
    );
    // A rerun of the same action finds the answer already made and does it again nowhere.
    assert_eq!(
        api.routed_decision_result("q-global-1", "answered_question", "ans-1")
            .unwrap(),
        Some("answered:q-global-1".to_owned())
    );
    let decisions = api.store.recent_decisions("global", None, 10).unwrap();
    assert!(decisions.iter().any(|d| d.decision == "answered_question"));

    // 3. Under always_ask_user, worker questions route directly to User (Reviews page).
    api.store
        .update_orchestrator_settings(&SettingsPatch {
            question_stance: Some(QuestionStance::AlwaysAskUser),
            ..Default::default()
        })
        .unwrap();
    let _t_user = park_worker("s-user", Some(&ws_id), "q-user-1", "Approve budget?");
    assert_eq!(
        api.store
            .decision_question("q-user-1")
            .unwrap()
            .unwrap()
            .routing,
        QuestionRouting::User
    );
    assert_eq!(listed_len(&api), 2);
}

#[test]
fn a_question_whose_dispatching_orchestrator_is_gone_is_held_by_global_and_listed_in_its_snapshot()
{
    use super::actions_task_tests::running_task;
    use orchestrator_core::question::{QuestionRouting, QuestionStance};
    use orchestrator_core::task::{Session, SessionState, WaitReason};
    use orchestrator_store::{SettingsPatch, WorkerQuestion};

    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    api.store
        .update_orchestrator_settings(&SettingsPatch {
            question_stance: Some(QuestionStance::DecideWhenConfident),
            ..Default::default()
        })
        .unwrap();
    let ws = call(
        &api,
        "workstreams.create",
        json!({"title": "WS", "summary": "s", "idempotency_key": "ws-orphan"}),
    )
    .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let task_id = running_task(&api, "s-orphan");
    api.store.link_task(&ws, &task_id, None).unwrap();
    api.store
        .add_session(
            &task_id,
            &Session {
                id: "session-1".into(),
                attempt_id: "attempt-1".into(),
                adapter: "codex".into(),
                state: SessionState::Spawning,
            },
        )
        .unwrap();
    api.store
        .update_session_state(&task_id, "session-1", SessionState::Running)
        .unwrap();
    api.store
        .enter_waiting(
            &task_id,
            "attempt-1",
            "session-1",
            WaitReason::Decision,
            &[WorkerQuestion {
                id: "q-orphan".to_owned(),
                question: "Which branch?".to_owned(),
                key: None,
            }],
        )
        .unwrap();
    let stored = api.store.decision_question("q-orphan").unwrap().unwrap();
    assert_eq!(stored.routing, QuestionRouting::DispatchingOrchestrator);

    // Unlinking the task leaves the stored routing alone but the question without a coordinator.
    api.store.unlink_task(&ws, &task_id).unwrap();
    assert_eq!(
        api.effective_routing(&stored).unwrap(),
        QuestionRouting::GlobalOrchestrator
    );
    let load = crate::api::load::LoadHandle::default().read(std::time::Instant::now());
    let snapshot = super::conversation_snapshot::build_snapshot(
        &api.store,
        &orchestrator_store::ConversationTarget::Global,
        false,
        &load,
    );
    assert!(
        snapshot.contains("[id q-orphan]"),
        "the id sits in the marker the redactor keeps: {snapshot}"
    );
    assert_eq!(
        super::wake_events::redact_snapshot(
            "- question [id worker-0123456789abcdef0123456789abcdef] on task t"
        ),
        "- question [id worker-0123456789abcdef0123456789abcdef] on task t"
    );
    // Global answers it, so the worker is not left waiting on nobody.
    api.orchestrator_answer_question(
        "q-orphan",
        "Use main.",
        "Only one branch.",
        "conversation:global",
        "ans-orphan",
    )
    .unwrap();
    assert!(!api
        .store
        .decision_question("q-orphan")
        .unwrap()
        .unwrap()
        .is_open());
}

#[test]
fn a_worker_question_goes_to_the_user_when_monitoring_is_off() {
    use super::actions_task_tests::running_task;
    use orchestrator_core::question::{QuestionRouting, QuestionStance};
    use orchestrator_core::supervision::MonitoringMode;
    use orchestrator_core::task::{Session, SessionState, WaitReason};
    use orchestrator_store::{SettingsPatch, WorkerQuestion};

    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    api.store
        .update_orchestrator_settings(&SettingsPatch {
            question_stance: Some(QuestionStance::AlwaysDecide),
            ..Default::default()
        })
        .unwrap();
    api.store
        .set_monitoring_mode(MonitoringMode::Off, 1)
        .unwrap();
    let task_id = running_task(&api, "s-off");
    api.store
        .add_session(
            &task_id,
            &Session {
                id: "session-1".into(),
                attempt_id: "attempt-1".into(),
                adapter: "codex".into(),
                state: SessionState::Spawning,
            },
        )
        .unwrap();
    api.store
        .update_session_state(&task_id, "session-1", SessionState::Running)
        .unwrap();
    api.store
        .enter_waiting(
            &task_id,
            "attempt-1",
            "session-1",
            WaitReason::Decision,
            &[WorkerQuestion {
                id: "q-off".to_owned(),
                question: "Which flag?".to_owned(),
                key: None,
            }],
        )
        .unwrap();
    // No orchestrator turn can run with monitoring off, so nothing would answer: the user sees it.
    assert_eq!(
        api.store
            .decision_question("q-off")
            .unwrap()
            .unwrap()
            .routing,
        QuestionRouting::User
    );
    assert_eq!(listed_len(&api), 1);
}

/// Switching the setting to always_decide hands every open orchestrator question back to the
/// orchestrator that raised it, leaving none in the user's review (DPES-1108 Section G).
#[test]
fn switching_to_always_decide_hands_open_orchestrator_questions_back() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    let ids = propose(
        &api,
        "t-ord",
        r#"{"kind": "decision.ask", "question": "Which cache layer should it use?"}, {"kind": "decision.ask", "question": "Merge the finished branch into main?"}"#,
    );
    for id in &ids {
        resolve(&api, id, "approve", &format!("approve-{id}")).unwrap();
    }
    assert_eq!(
        api.store
            .open_questions_for_routing(QuestionRouting::User)
            .unwrap()
            .len(),
        2
    );
    call(
        &api,
        "settings.set",
        json!({"idempotency_key": "stance-always-decide", "question_stance": "always_decide"}),
    )
    .unwrap();
    let review = api
        .store
        .open_questions_for_routing(QuestionRouting::User)
        .unwrap();
    assert!(review.is_empty(), "{review:?}");
    let handed_back = api
        .store
        .open_questions_for_routing(QuestionRouting::GlobalOrchestrator)
        .unwrap();
    assert_eq!(handed_back.len(), 2, "{handed_back:?}");
    assert!(handed_back
        .iter()
        .all(|q| q.stance == QuestionStance::AlwaysDecide));
}

/// The daemon's startup runs the same hand-back, so an open question left in the review by an earlier
/// run goes back to its orchestrator when the daemon starts under always_decide (DPES-1108 Section G).
#[test]
fn startup_hands_open_orchestrator_questions_back_under_always_decide() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    let ids = propose(
        &api,
        "t-ord",
        r#"{"kind": "decision.ask", "question": "Which cache layer should it use?"}"#,
    );
    resolve(&api, &ids[0], "approve", "approve-ord").unwrap();
    api.store
        .update_orchestrator_settings(&SettingsPatch {
            question_stance: Some(QuestionStance::AlwaysDecide),
            ..Default::default()
        })
        .unwrap();
    api.reroute_orchestrator_questions();
    assert!(api
        .store
        .open_questions_for_routing(QuestionRouting::User)
        .unwrap()
        .is_empty());
    assert_eq!(
        api.store
            .open_questions_for_routing(QuestionRouting::GlobalOrchestrator)
            .unwrap()
            .len(),
        1
    );
}

/// A legacy user-routed conversation-scoped question already marked `always_decide` is still
/// rerouted back to its orchestrator on startup/save, and that orchestrator can answer it with
/// `decision.answer` even though it has no `task_id`.
#[test]
fn legacy_always_decide_conversation_question_reroutes_and_can_be_answered() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    api.store
        .begin_conversation_turn(
            &orchestrator_store::ConversationTarget::Global,
            "t-legacy-conv",
            "hi",
            "test-runtime",
            "1.0.0",
        )
        .unwrap();
    api.store
        .complete_conversation_turn("t-legacy-conv", orchestrator_store::TurnBlock::None)
        .unwrap();
    let q = api
        .store
        .raise_question_detailed(
            "q-legacy-always-decide",
            None,
            Some("conversation:global"),
            None,
            "Merge the finished branch into main?",
            &[],
            None,
            None,
            orchestrator_store::QuestionRaiser::Orchestrator,
            QuestionRouting::User,
            QuestionStance::AlwaysDecide,
        )
        .unwrap();
    let moved = api
        .store
        .reroute_open_orchestrator_questions_for_always_decide(&[])
        .unwrap();
    assert_eq!(moved, 1);
    assert!(api
        .store
        .open_questions_for_routing(QuestionRouting::User)
        .unwrap()
        .is_empty());
    let answer_ids = propose(
        &api,
        "t-answer",
        &format!(
            r#"{{"kind": "decision.answer", "question_id": "{}", "answer": "Merge it.", "reason": "All checks are green."}}"#,
            q.id
        ),
    );
    let resolved = resolve(&api, &answer_ids[0], "approve", "approve-answer").unwrap();
    assert_eq!(resolved["proposal"]["state"], "executed", "{resolved}");
    assert!(api
        .store
        .open_questions_for_routing(QuestionRouting::GlobalOrchestrator)
        .unwrap()
        .is_empty());
}

/// A running task linked to `workstream`, whose worker is not waiting yet.
fn running_worker_in(api: &DaemonApi, key: &str, workstream: &str) -> String {
    let task_id = super::actions_task_tests::running_task(api, key);
    api.store.link_task(workstream, &task_id, None).unwrap();
    task_id
}

/// The worker of `task_id` waits on one question of its own.
fn wait_for_decision(api: &DaemonApi, task_id: &str, question_id: &str, text: &str) {
    use orchestrator_core::task::{Session, SessionState, WaitReason};
    use orchestrator_store::WorkerQuestion;
    api.store
        .add_session(
            task_id,
            &Session {
                id: "session-1".into(),
                attempt_id: "attempt-1".into(),
                adapter: "codex".into(),
                state: SessionState::Spawning,
            },
        )
        .unwrap();
    api.store
        .update_session_state(task_id, "session-1", SessionState::Running)
        .unwrap();
    api.store
        .enter_waiting(
            task_id,
            "attempt-1",
            "session-1",
            WaitReason::Decision,
            &[WorkerQuestion {
                id: question_id.to_owned(),
                question: text.to_owned(),
                key: Some(format!("k-{question_id}")),
            }],
        )
        .unwrap();
}

/// A top-level workstream `ws-top` with one sub-workstream `kid`, and questions raised under `stance`.
fn top_with_child(api: &DaemonApi, stance: QuestionStance) {
    use orchestrator_core::workstream::Workstream;
    use orchestrator_store::SettingsPatch;
    register_project(api, ALPHA);
    api.store
        .create_workstream(&Workstream::new("ws-top", "Top", "").unwrap(), "user")
        .unwrap();
    api.store
        .create_workstream(
            &Workstream::new("kid", "Sub", "")
                .unwrap()
                .with_parent("ws-top")
                .unwrap(),
            "user",
        )
        .unwrap();
    api.store
        .update_orchestrator_settings(&SettingsPatch {
            question_stance: Some(stance),
            ..Default::default()
        })
        .unwrap();
}

/// Suspends workstream `id`: its tasks pause and it stops holding questions.
fn suspend_workstream(api: &DaemonApi, id: &str) {
    use orchestrator_core::workstream::WorkstreamState;
    let workstream = api.store.get_workstream(id).unwrap();
    api.store
        .update_workstream(
            id,
            workstream.revision,
            None,
            None,
            Some(WorkstreamState::Suspended),
            "user",
        )
        .unwrap();
}

fn routing_of(api: &DaemonApi, question_id: &str) -> QuestionRouting {
    api.store
        .decision_question(question_id)
        .unwrap()
        .unwrap()
        .routing
}

#[test]
fn a_worker_question_climbs_child_then_parent_then_global_then_the_person() {
    let (_directory, api) = new_api();
    top_with_child(&api, QuestionStance::DecideWhenConfident);
    let task = running_worker_in(&api, "s-kid", "kid");
    wait_for_decision(&api, &task, "q-kid", "Which store?");
    assert_eq!(
        routing_of(&api, "q-kid"),
        QuestionRouting::DispatchingOrchestrator
    );

    assert_eq!(
        api.orchestrator_escalate_question(
            "q-kid",
            "Needs the parent.",
            "conversation:workstream:kid",
            "esc-1"
        )
        .unwrap(),
        "escalated:q-kid:parent_workstream"
    );
    assert_eq!(routing_of(&api, "q-kid"), QuestionRouting::ParentWorkstream);
    assert_eq!(
        api.orchestrator_escalate_question(
            "q-kid",
            "Needs Global.",
            "conversation:workstream:ws-top",
            "esc-2"
        )
        .unwrap(),
        "escalated:q-kid:global_orchestrator"
    );
    assert_eq!(
        routing_of(&api, "q-kid"),
        QuestionRouting::GlobalOrchestrator
    );
    assert_eq!(
        api.orchestrator_escalate_question(
            "q-kid",
            "Needs the person.",
            "conversation:global",
            "esc-3"
        )
        .unwrap(),
        "escalated:q-kid:user"
    );
    assert!(api
        .store
        .open_questions()
        .unwrap()
        .iter()
        .any(|question| question.id == "q-kid"));
}

#[test]
fn a_question_on_a_suspended_child_is_held_by_its_parent_from_the_start() {
    let (_directory, api) = new_api();
    top_with_child(&api, QuestionStance::DecideWhenConfident);
    let task = running_worker_in(&api, "s-kid", "kid");
    suspend_workstream(&api, "kid");
    wait_for_decision(&api, &task, "q-kid", "Which store?");
    assert_eq!(routing_of(&api, "q-kid"), QuestionRouting::ParentWorkstream);
    let question = api.store.decision_question("q-kid").unwrap().unwrap();
    assert_eq!(
        api.effective_routing(&question).unwrap(),
        QuestionRouting::ParentWorkstream
    );
    assert_eq!(
        api.orchestrator_answer_question(
            "q-kid",
            "Use SQLite.",
            "The parent decides.",
            "conversation:workstream:ws-top",
            "ans-1"
        )
        .unwrap(),
        "answered:q-kid"
    );
}

#[test]
fn when_every_orchestrator_level_is_down_the_question_is_the_persons_even_under_always_decide() {
    use orchestrator_core::supervision::MonitoringMode;
    let (_directory, api) = new_api();
    top_with_child(&api, QuestionStance::AlwaysDecide);
    let task = running_worker_in(&api, "s-kid", "kid");
    wait_for_decision(&api, &task, "q-down", "Which store?");
    assert_eq!(
        routing_of(&api, "q-down"),
        QuestionRouting::DispatchingOrchestrator
    );
    suspend_workstream(&api, "kid");
    suspend_workstream(&api, "ws-top");
    api.store
        .set_monitoring_mode(MonitoringMode::Off, crate::executor::unix_now_ms())
        .unwrap();
    let question = api.store.decision_question("q-down").unwrap().unwrap();
    assert_eq!(
        api.effective_routing(&question).unwrap(),
        QuestionRouting::User
    );
}
