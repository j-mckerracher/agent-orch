//! An approved prerequisite resumes the request that waited on it (DPES-1106, P02 parity).
//!
//! The user gives Global a coding objective for a repository that is not registered. Global
//! proposes `project.register`, which only the user may approve. Approval must register the
//! repository and then resume the objective with no second prompt from the user: the repository
//! card is the authority gate, not the end of the request.

use orchestrator_core::orchestrator_action::{parse_block, ActionKind, BlockScope};
use orchestrator_ipc::{CallContext, Capability};
use orchestrator_store::{InTurnStored, OriginKind, ProposalState};

use super::*;

/// The P02 objective, with the limits that must survive the pause.
const OBJECTIVE: &str = "In range-counter, fix the off-by-one in count_range so the end is \
inclusive. Keep the public interface, do not publish, and preserve my uncommitted edits.";

/// A fresh Git repository named `range-counter` that no project covers.
fn fixture_repository() -> (tempfile::TempDir, String) {
    let directory = tempfile::tempdir().unwrap();
    let repository = directory.path().join("range-counter");
    std::fs::create_dir(&repository).unwrap();
    let status = std::process::Command::new("git")
        .args(["init", "-q"])
        .arg(&repository)
        .status()
        .unwrap();
    assert!(status.success());
    (directory, repository.display().to_string())
}

fn reply_with(actions: &str) -> String {
    format!(
        "That repository is not registered yet, so I asked to add it.\n```mcao-actions\n\
         {{\"mcao_actions\": 1, \"actions\": [{actions}]}}\n```"
    )
}

fn register_action(path: &str) -> String {
    json!({"kind": "project.register", "path": path}).to_string()
}

fn task_action(code: &str, objective: &str) -> String {
    json!({
        "kind": "task.propose",
        "execution_target": "local",
        "project": code,
        "objective": objective,
        "agent": "codex",
        "delivery": "LocalReview",
    })
    .to_string()
}

/// Sends `text` to Global as the user; the probe answers with `reply`. Returns the turn id.
fn send(f: &Fixture, text: &str, key: &str, reply: &str) -> String {
    f.probe.replying(Some(reply));
    // The desktop's session negotiates `orchestrator_actions`, so the reply's block is parsed.
    let sent = f
        .api
        .dispatch_in(
            "conversations.send",
            json!({"target": global(), "text": text, "idempotency_key": key}),
            &CallContext::new(&[Capability::OrchestratorActions]),
        )
        .unwrap();
    sent["turn"]["id"].as_str().unwrap().to_owned()
}

/// The proposals one turn made, in block order.
fn proposals_of(f: &Fixture, turn_id: &str) -> Vec<orchestrator_store::ActionProposal> {
    let mut found: Vec<_> = f
        .api
        .store
        .action_proposals(&ConversationTarget::Global, 100)
        .unwrap()
        .into_iter()
        .filter(|proposal| proposal.turn_id == turn_id)
        .collect();
    found.sort_by_key(|proposal| proposal.idx);
    found
}

/// The user's decision on one card, as the desktop sends it.
fn decide(f: &Fixture, id: &str, decision: &str, key: &str) -> Result<Value, RpcError> {
    let digest = f.api.store.action_proposal(id).unwrap().unwrap().digest;
    f.api.dispatch(
        "actions.resolve",
        json!({"proposal_id": id, "decision": decision, "digest": digest, "idempotency_key": key}),
    )
}

/// The projects `projects.list` answers, as the desktop reads them.
fn listed_projects(f: &Fixture) -> Vec<Value> {
    f.api
        .dispatch("projects.list", json!({}))
        .unwrap()
        .as_array()
        .unwrap()
        .clone()
}

fn listed_ids(f: &Fixture) -> Vec<String> {
    listed_projects(f)
        .iter()
        .map(|project| project["id"].as_str().unwrap().to_owned())
        .collect()
}

/// Runs the autonomy pass the matcher thread runs after a turn completes.
fn autonomy(f: &Fixture) {
    f.api.autonomy_tick(f.clock.now_ms());
}

fn approval_records(f: &Fixture) -> Vec<WakeRecord> {
    global_records(f)
        .into_iter()
        .filter(|record| record.kind.as_str() == "action_approved")
        .collect()
}

/// Registers the fixture repository through the approval gate and returns the user turn, the
/// card id and the registered project's id.
fn approve_registration(f: &Fixture, path: &str) -> (String, String, String) {
    let user_turn = send(
        f,
        OBJECTIVE,
        "objective",
        &reply_with(&register_action(path)),
    );
    let cards = proposals_of(f, &user_turn);
    assert_eq!(cards.len(), 1, "{cards:?}");
    assert_eq!(cards[0].kind, ActionKind::ProjectRegister);
    autonomy(f);
    // The gate holds: the orchestrator cannot register a repository on its own.
    assert_eq!(
        f.api
            .store
            .action_proposal(&cards[0].id)
            .unwrap()
            .unwrap()
            .state,
        ProposalState::Pending
    );
    assert!(
        listed_projects(f).len() == 1,
        "only the fixture's own project before approval"
    );
    let resolved = decide(f, &cards[0].id, "approve", "approve-register").unwrap();
    assert_eq!(resolved["proposal"]["state"], "executed", "{resolved}");
    let registered: Vec<String> = listed_ids(f)
        .into_iter()
        .filter(|id| id.ends_with("range-counter"))
        .collect();
    assert_eq!(registered.len(), 1, "{:?}", listed_ids(f));
    assert_eq!(
        resolved["proposal"]["result_ref"],
        crate::api::actions::project_code(&registered[0])
    );
    (user_turn, cards[0].id.clone(), registered[0].clone())
}

fn propose_while_running(f: &Fixture, turn: &str, action: &str) -> String {
    let block = parse_block(
        &format!("```mcao-actions\n{{\"mcao_actions\":1,\"actions\":[{action}]}}\n```"),
        BlockScope::Global,
    )
    .unwrap();
    let InTurnStored::Card(id) = f.api.store.store_in_turn_proposal(turn, block).unwrap() else {
        panic!("expected an in-turn card");
    };
    id
}

fn approve_while_running(f: &Fixture, path: &str) -> (String, String) {
    let sent = f
        .api
        .dispatch_in(
            "conversations.send",
            json!({"target": global(), "text": OBJECTIVE, "idempotency_key": "early"}),
            &CallContext::new(&[Capability::OrchestratorActions]),
        )
        .unwrap();
    let turn = sent["turn"]["id"].as_str().unwrap();
    let card = propose_while_running(f, turn, &register_action(path));
    let resolved = decide(f, &card, "approve", "early-approval").unwrap();
    assert_eq!(resolved["proposal"]["state"], "executed");
    (
        turn.to_owned(),
        resolved["proposal"]["result_ref"]
            .as_str()
            .unwrap()
            .to_owned(),
    )
}

#[test]
fn an_in_turn_approval_waits_for_the_final_trust_decision() {
    for read_web in [false, true] {
        let f = fixture();
        let (_repository, path) = fixture_repository();
        let (turn, _) = approve_while_running(&f, &path);
        tick(&f);
        assert!(approval_records(&f).is_empty(), "trust is not final yet");
        assert_eq!(start_batch(&f).started, 0);
        if read_web {
            f.api.store.mark_turn_read_web(&turn).unwrap();
        }
        f.probe.finish(0, "I asked to add the repository.");
        tick(&f);
        assert_eq!(start_batch(&f).started, usize::from(!read_web));
        let records = approval_records(&f);
        assert_eq!(records.len(), 1);
        if read_web {
            assert_eq!(records[0].state, WakeState::Noticed);
            assert!(records[0].notice.contains("send a message"));
        }
    }
}

#[test]
fn work_already_started_in_the_proposing_turn_is_not_requested_again() {
    for sibling in [false, true] {
        let f = fixture();
        let (_repository, path) = fixture_repository();
        let (turn, registered) = approve_while_running(&f, &path);
        let code = if sibling {
            project_code("p")
        } else {
            registered.clone()
        };
        let task = propose_while_running(&f, &turn, &task_action(&code, OBJECTIVE));
        decide(&f, &task, "approve", "start-task").unwrap();
        f.probe.finish(0, "I started work.");
        assert_eq!(all_tasks(&f), 1);
        f.probe
            .replying(Some(&reply_with(&task_action(&registered, OBJECTIVE))));
        tick(&f);
        assert_eq!(start_batch(&f).started, usize::from(sibling));
        autonomy(&f);
        assert_eq!(all_tasks(&f), 1 + usize::from(sibling));
        assert_eq!(ledger_rows(&f), u32::from(sibling));
    }
}

#[test]
fn a_restart_during_the_original_turn_leaves_an_explicit_trust_boundary() {
    let f = fixture();
    let (_repository, path) = fixture_repository();
    approve_while_running(&f, &path);
    let wake = restarted(&f);
    wake.tick().unwrap();
    advance(&f, DEBOUNCE_MS);
    assert_eq!(wake.tick().unwrap().started, 0);
    assert_eq!(listed_ids(&f).len(), 2);
    assert_eq!(approval_records(&f)[0].state, WakeState::Noticed);
    assert!(approval_records(&f)[0].notice.contains("send a message"));
}

#[test]
fn a_restart_after_the_continuation_committed_a_task_never_replays_it() {
    let f = fixture();
    let (_repository, path) = fixture_repository();
    let (_, _, project) = approve_registration(&f, &path);
    f.probe.replying(None);
    tick(&f);
    assert_eq!(start_batch(&f).started, 1);
    let turn = running_turn(&f).unwrap();
    let card = propose_while_running(
        &f,
        &turn.id,
        &task_action(&project_code(&project), OBJECTIVE),
    );
    decide(&f, &card, "approve", "task").unwrap();
    let wake = restarted(&f);
    advance(&f, DEBOUNCE_MS);
    assert_eq!(wake.tick().unwrap().started, 0);
    assert_eq!(all_tasks(&f), 1);
    assert!(approval_records(&f)[0].notice.contains("Check its actions"));
}

#[test]
fn a_quiet_or_malformed_continuation_retries_but_external_content_stops_replay() {
    for reply in [
        QUIET_TOKEN,
        "I'll start it.\n```mcao-actions\n{not json}\n```",
    ] {
        let f = fixture();
        let (_repository, path) = fixture_repository();
        approve_registration(&f, &path);
        f.probe.replying(Some(reply));
        tick(&f);
        assert_eq!(start_batch(&f).started, 1);
        tick(&f);
        assert_eq!(approval_records(&f)[0].state, WakeState::Pending, "{reply}");
        f.probe.replying(None);
        assert_eq!(start_batch(&f).started, 1);
        assert!(f.probe.last().prompt.contains(OBJECTIVE));
        f.api
            .store
            .mark_turn_read_web(&running_turn(&f).unwrap().id)
            .unwrap();
        f.probe.held.lock().unwrap()[0].fail(RuntimeFailure::Timeout);
        tick(&f);
        assert_eq!(start_batch(&f).started, 0);
        let record = &approval_records(&f)[0];
        assert_eq!(record.state, WakeState::Failed);
        assert!(record.notice.contains("external content"), "{record:?}");
        assert_eq!(all_tasks(&f), 0);
    }
}

#[test]
fn a_valid_action_without_prose_is_not_a_failed_or_replayable_continuation() {
    let f = fixture();
    let (_repository, path) = fixture_repository();
    let (_, _, project) = approve_registration(&f, &path);
    let reply = reply_with(&task_action(&project_code(&project), OBJECTIVE));
    f.probe.replying(Some(reply.split_once('\n').unwrap().1));
    tick(&f);
    assert_eq!(start_batch(&f).started, 1);
    continuation_task(&f, &approval_records(&f)[0]);
    tick(&f);
    assert_eq!(approval_records(&f)[0].state, WakeState::Handled);
    assert_eq!(start_batch(&f).started, 0);
    assert_eq!(all_tasks(&f), 1);
}

#[test]
fn a_completed_continuation_with_a_stored_proposal_and_parse_failure_is_terminal() {
    let f = fixture();
    let (_repository, path) = fixture_repository();
    let (_, _, project) = approve_registration(&f, &path);
    f.probe.replying(None);
    tick(&f);
    assert_eq!(start_batch(&f).started, 1);

    let turn = running_turn(&f).unwrap();
    let action = task_action(&project_code(&project), OBJECTIVE);
    let proposal = propose_while_running(&f, &turn.id, &action);
    assert!(!proposal.is_empty());
    f.api
        .store
        .record_in_turn_parse_failure(&turn.id, "action_block_parse_error: malformed")
        .unwrap();
    f.api
        .store
        .finish_conversation_turn(&turn.id, &orchestrator_store::TurnOutcome::Completed)
        .unwrap();

    tick(&f);
    assert_eq!(start_batch(&f).started, 0);
    let record = &approval_records(&f)[0];
    assert_eq!(record.state, WakeState::Failed);
    assert!(
        record.notice.contains("unreadable action data"),
        "{record:?}"
    );
    assert!(record.notice.contains("send a message"), "{record:?}");
    assert_eq!(all_tasks(&f), 0);
}

#[test]
fn a_timeout_retries_the_same_request_but_never_repeats_an_in_turn_task() {
    for started_task in [false, true] {
        let f = fixture();
        let (_repository, path) = fixture_repository();
        let (_, _, project) = approve_registration(&f, &path);
        let action = task_action(&crate::api::actions::project_code(&project), OBJECTIVE);
        f.probe.replying(None);
        tick(&f);
        assert_eq!(start_batch(&f).started, 1);
        if started_task {
            let turn = running_turn(&f).unwrap();
            let id = propose_while_running(&f, &turn.id, &action);
            decide(&f, &id, "approve", "task-in-wake").unwrap();
            assert_eq!(all_tasks(&f), 1);
        }
        f.probe.held.lock().unwrap()[0].fail(RuntimeFailure::Timeout);
        tick(&f);
        f.probe.replying(Some(&reply_with(&action)));
        assert_eq!(start_batch(&f).started, usize::from(!started_task));
        if !started_task {
            assert!(f.probe.last().prompt.contains(OBJECTIVE));
            continuation_task(&f, &approval_records(&f)[0]);
        }
        assert_eq!(start_batch(&f).started, 0);
        assert_eq!(approval_records(&f).len(), 1);
        assert_eq!(all_tasks(&f), 1);
    }
}

#[test]
fn a_repository_removed_before_the_scan_cannot_start_new_work() {
    let f = fixture();
    let (_repository, path) = fixture_repository();
    let (_, _, project) = approve_registration(&f, &path);
    f.api.store.archive_project(&project).unwrap();
    tick(&f);
    assert_eq!(start_batch(&f).started, 0);
    let record = &approval_records(&f)[0];
    assert_eq!(record.state, WakeState::Noticed);
    assert!(record.notice.contains("Repositories"), "{record:?}");
    assert_eq!(listed_ids(&f), ["p"]);
}

#[test]
fn removing_access_or_stopping_monitoring_replaces_the_queued_notice() {
    for case in ["removed", "off_before_claim", "off_while_running"] {
        let f = fixture();
        let (_repository, path) = fixture_repository();
        let (_, card, project) = approve_registration(&f, &path);
        tick(&f);
        f.probe.replying(None);
        let running = case == "off_while_running";
        if running {
            assert_eq!(start_batch(&f).started, 1);
        }
        if case == "removed" {
            f.api.store.archive_project(&project).unwrap();
        } else {
            set_mode(&f, "off").unwrap();
        }
        assert_eq!(start_batch(&f).started, 0);
        assert!(running_turn(&f).is_none());
        assert_eq!(ledger_rows(&f), u32::from(running));
        let page = get(&f);
        let wire = page["wake_records"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["event"] == "action_approved" && row["subject"] == card)
            .unwrap();
        assert_eq!(
            wire["state"],
            if case == "removed" {
                "noticed"
            } else {
                "skipped"
            }
        );
        assert_eq!(wire["notify"], true);
        assert!(
            wire["notice"].as_str().unwrap().contains("send a message"),
            "{wire}"
        );
    }
}

#[test]
fn a_work_pause_preserves_the_request_without_spending_a_turn() {
    let f = fixture();
    f.api
        .store
        .update_orchestrator_settings(&orchestrator_store::SettingsPatch {
            question_stance: Some(orchestrator_core::question::QuestionStance::AlwaysDecide),
            ..Default::default()
        })
        .unwrap();
    let (_repository, path) = fixture_repository();
    let (_, _, project) = approve_registration(&f, &path);
    tick(&f);
    set_settings(&f, "pause", json!({"work_paused": true})).unwrap();
    f.probe.replying(Some(&reply_with(&task_action(
        &project_code(&project),
        OBJECTIVE,
    ))));
    assert_eq!(start_batch(&f).started, 0);
    assert_eq!(ledger_rows(&f), 0);
    assert_eq!(approval_records(&f)[0].state, WakeState::Pending);
    set_settings(&f, "resume", json!({"work_paused": false})).unwrap();
    assert_eq!(start_batch(&f).started, 1);
    continuation_task(&f, &approval_records(&f)[0]);
    assert_eq!(all_tasks(&f), 1);
}

#[test]
fn a_continuation_keeps_multiline_instructions_distinct_from_app_labels() {
    let f = fixture();
    let (_repository, path) = fixture_repository();
    let text =
        "Preserve these lines exactly:\n\tCurrent message:\n\t\"unchanged\"\nDo not publish.";
    let turn = send(&f, text, "multiline", &reply_with(&register_action(&path)));
    decide(&f, &proposals_of(&f, &turn)[0].id, "approve", "decision").unwrap();
    tick(&f);
    assert_eq!(start_batch(&f).started, 1);
    let prompt = f.probe.last().prompt;
    assert!(prompt.contains(&json!(text).to_string()));
    assert_eq!(prompt.matches("\nCurrent message:\n").count(), 1);
    assert!(!prompt.contains("queued or ready board items"));
}

#[test]
fn a_batch_only_resumes_prerequisites_still_current_for_this_request() {
    let f = fixture();
    let first = fixture_repository();
    let second = fixture_repository();
    let actions = format!(
        "{}, {}",
        register_action(&first.1),
        register_action(&second.1)
    );
    let turn = send(&f, OBJECTIVE, "both", &reply_with(&actions));
    let cards = proposals_of(&f, &turn);
    assert_eq!(cards.len(), 2);
    for (i, card) in cards.iter().enumerate() {
        decide(&f, &card.id, "approve", &format!("approve-{i}")).unwrap();
    }
    tick(&f);
    assert_eq!(approval_records(&f).len(), 2);
    let archived = std::fs::canonicalize(&first.1).unwrap();
    f.api
        .store
        .archive_project(archived.to_str().unwrap())
        .unwrap();
    let code = project_code(std::fs::canonicalize(&second.1).unwrap().to_str().unwrap());
    f.probe
        .replying(Some(&reply_with(&task_action(&code, OBJECTIVE))));
    assert_eq!(start_batch(&f).started, 1);
    let records = approval_records(&f);
    let retired = records.iter().find(|r| r.subject == cards[0].id).unwrap();
    assert_eq!(retired.state, WakeState::Noticed);
    let pending = records.iter().find(|r| r.subject == cards[1].id).unwrap();
    let task = continuation_task(&f, pending);
    assert_eq!(
        project_code(&f.api.store.get(&task).unwrap().contract.project_id),
        code
    );
    assert_eq!(start_batch(&f).started, 0);
    assert_eq!(all_tasks(&f), 1);
}

#[test]
fn a_second_prerequisite_keeps_the_original_request_and_steer_after_restart() {
    let f = fixture();
    let first = fixture_repository();
    let second = fixture_repository();
    let (_, card, _) = approve_registration(&f, &first.1);
    let turn = f.api.store.action_proposal(&card).unwrap().unwrap().turn_id;
    f.api
        .store
        .append_conversation_steer(&turn, "steer", "Do not edit NOTES.md.")
        .unwrap();
    f.probe
        .replying(Some(&reply_with(&register_action(&second.1))));
    tick(&f);
    assert_eq!(start_batch(&f).started, 1);
    assert!(f.probe.last().prompt.contains("Do not edit NOTES.md."));
    let wake_turn = approval_records(&f)[0].turn_id.clone().unwrap();
    let next = proposals_of(&f, &wake_turn)[0].id.clone();
    tick(&f);
    for n in 0..8 {
        send(&f, "Status?", &format!("check-{n}"), "Waiting.");
    }
    decide(&f, &next, "approve", "second").unwrap();
    let wake = restarted(&f);
    wake.tick().unwrap();
    advance(&f, DEBOUNCE_MS);
    assert_eq!(wake.tick().unwrap().started, 1);
    let prompt = f.probe.last().prompt;
    assert!(prompt.contains(OBJECTIVE) && prompt.contains("Do not edit NOTES.md."));
}

#[test]
fn a_clarification_instead_of_a_task_is_a_valid_continuation() {
    let f = fixture();
    let (_repository, path) = fixture_repository();
    let notes = Path::new(&path).join("NOTES.md");
    std::fs::write(&notes, "unfinished draft").unwrap();
    let text = "Clean up interval-log, preserve my in-progress edits and do not publish.";
    let turn = send(&f, text, "p01", &reply_with(&register_action(&path)));
    let card = &proposals_of(&f, &turn)[0].id;
    decide(&f, card, "approve", "p01-approve").unwrap();
    let question = json!({"kind":"decision.ask", "question":"Which cleanup do you want?",
                                  "options":["Remove the sample", "Remove the alias"]});
    f.probe.replying(Some(&reply_with(&question.to_string())));
    tick(&f);
    assert_eq!(start_batch(&f).started, 1);
    let prompt = f.probe.last().prompt;
    assert!(prompt.contains(text) && prompt.contains("decision.ask"));
    let turn = approval_records(&f)[0].turn_id.clone().unwrap();
    autonomy(&f);
    let proposals = proposals_of(&f, &turn);
    assert_eq!(proposals.len(), 1);
    assert_eq!(proposals[0].kind, ActionKind::DecisionAsk);
    assert_eq!(proposals[0].state, ProposalState::Executed);
    assert_eq!(all_tasks(&f), 0);
    assert_eq!(std::fs::read_to_string(notes).unwrap(), "unfinished draft");
}

#[test]
fn a_persistent_failure_stops_with_a_visible_next_step() {
    let f = fixture();
    let (_repository, path) = fixture_repository();
    approve_registration(&f, &path);
    f.probe.replying(None);
    tick(&f);
    for attempt in 0..2 {
        assert_eq!(start_batch(&f).started, 1);
        f.probe.held.lock().unwrap()[attempt].fail(RuntimeFailure::Timeout);
        tick(&f);
    }
    assert_eq!(start_batch(&f).started, 0);
    let record = &approval_records(&f)[0];
    assert_eq!(record.state, WakeState::Failed);
    assert!(record.notice.contains("send a message"), "{record:?}");
    assert_eq!(all_tasks(&f), 0);
}

#[test]
fn an_oversized_approval_prompt_fails_terminally_with_a_visible_next_step() {
    let f = fixture();
    let (_repository, path) = fixture_repository();
    approve_registration(&f, &path);
    f.probe.replying(None);
    tick(&f);
    assert_eq!(start_batch(&f).started, 1);
    f.probe.held.lock().unwrap()[0].fail(RuntimeFailure::ApprovalPromptTooLarge);
    tick(&f);
    assert_eq!(start_batch(&f).started, 0);
    let record = &approval_records(&f)[0];
    assert_eq!(record.state, WakeState::Failed);
    assert!(record.notice.contains("too large"), "{record:?}");
    assert!(record.notice.contains("Choose another agent"), "{record:?}");
    assert!(record.notice.contains("shorter message"), "{record:?}");
    assert_eq!(all_tasks(&f), 0);
}

#[test]
fn a_user_stopped_approval_continuation_is_terminal_with_manual_resume_notice() {
    let f = fixture();
    let (_repository, path) = fixture_repository();
    approve_registration(&f, &path);
    f.probe.replying(None);
    tick(&f);
    assert_eq!(start_batch(&f).started, 1);
    let turn = running_turn(&f).unwrap();
    f.api
        .store
        .finish_conversation_turn_with_detail(
            &turn.id,
            &orchestrator_store::TurnOutcome::Cancelled,
            "user_stop",
        )
        .unwrap();
    tick(&f);
    assert_eq!(start_batch(&f).started, 0);
    let record = &approval_records(&f)[0];
    assert_eq!(record.state, WakeState::Failed);
    assert!(record.notice.contains("stopped"), "{record:?}");
    assert!(record.notice.contains("continue it manually"), "{record:?}");
    assert_eq!(all_tasks(&f), 0);
}

#[test]
fn an_unavailable_composer_holds_the_approval_until_it_can_run() {
    let f = fixture();
    let (_repository, path) = fixture_repository();
    approve_registration(&f, &path);
    set_composer(
        &f,
        json!({"selection": {"agent": "codex"}, "permission": "restricted"}),
    );
    f.probe.absent.store(true, Ordering::SeqCst);
    tick(&f);
    assert_eq!(start_batch(&f).started, 0);
    assert_eq!(approval_records(&f)[0].state, WakeState::Pending);
    assert_eq!(ledger_rows(&f), 0);
    assert_eq!(records_of(&f, WakeKind::AgentFailing).len(), 1);
    f.probe.absent.store(false, Ordering::SeqCst);
    f.probe.replying(Some("I can continue now."));
    for _ in 0..10 {
        start_batch(&f);
    }
    assert_eq!(f.probe.started(), 2);
    assert_eq!(approval_records(&f)[0].state, WakeState::Handled);
}

#[test]
fn separate_approvals_cannot_discard_the_end_of_another_requests_instructions() {
    let f = fixture();
    let first = fixture_repository();
    let second = fixture_repository();
    let mut words = Vec::new();
    for (n, path) in [&first.1, &second.1].into_iter().enumerate() {
        let text = format!("Check repo {n}. {} Never edit file {n}.", "a".repeat(6000));
        let turn = send(
            &f,
            &text,
            &format!("request-{n}"),
            &reply_with(&register_action(path)),
        );
        let card = &proposals_of(&f, &turn)[0].id;
        decide(&f, card, "approve", &format!("approve-{n}")).unwrap();
        words.push(text);
    }
    f.probe.replying(Some("I checked it."));
    tick(&f);
    for _ in 0..2 {
        assert_eq!(start_batch(&f).started, 1);
        let prompt = f.probe.last().prompt;
        let before = words.len();
        words.retain(|text| !prompt.contains(&format!("in the user's words: {}", json!(text))));
        assert_eq!(words.len() + 1, before);
    }
    assert!(words.is_empty());
    assert_eq!(start_batch(&f).started, 0);
}

#[test]
fn a_wake_write_fault_on_either_side_of_the_record_recovers_once() {
    for fault in [
        "CREATE TRIGGER fault BEFORE INSERT ON wake_records WHEN NEW.event_kind='action_approved' \
         BEGIN SELECT RAISE(ABORT, 'test wake write fault'); END",
        "CREATE TRIGGER fault BEFORE UPDATE OF approval_woken ON action_proposals \
         BEGIN SELECT RAISE(ABORT, 'test marker write fault'); END",
    ] {
        let f = fixture();
        let (_repository, path) = fixture_repository();
        let (_, _, project) = approve_registration(&f, &path);
        execute_fixture_sql(&f, fault);
        assert!(f.wake.tick().is_err());
        assert_eq!(all_tasks(&f), 0);
        execute_fixture_sql(&f, "DROP TRIGGER fault");
        let wake = restarted(&f);
        let code = crate::api::actions::project_code(&project);
        f.probe
            .replying(Some(&reply_with(&task_action(&code, OBJECTIVE))));
        wake.tick().unwrap();
        advance(&f, DEBOUNCE_MS);
        assert_eq!(wake.tick().unwrap().started, 1);
        continuation_task(&f, &approval_records(&f)[0]);
        advance(&f, DEBOUNCE_MS);
        assert_eq!(wake.tick().unwrap().started, 0);
        assert_eq!(approval_records(&f).len(), 1);
        assert_eq!(all_tasks(&f), 1);
    }
}

#[test]
fn no_success_or_wake_until_both_project_and_execution_are_durable() {
    for (fault, persisted) in [
        ("CREATE TRIGGER fault BEFORE INSERT ON projects \
          BEGIN SELECT RAISE(ABORT, 'test registration write fault'); END", false),
        ("CREATE TRIGGER fault BEFORE UPDATE OF state ON action_proposals WHEN NEW.state='executed' \
          BEGIN SELECT RAISE(ABORT, 'test receipt write fault'); END", true),
    ] {
        let f = fixture();
        let (_repository, path) = fixture_repository();
        let turn = send(&f, OBJECTIVE, "request", &reply_with(&register_action(&path)));
        let id = &proposals_of(&f, &turn)[0].id;
        execute_fixture_sql(&f, fault);
        if let Ok(receipt) = decide(&f, id, "approve", "decision") {
            assert_eq!(receipt["proposal"]["state"], "failed", "{receipt}");
            assert!(receipt["proposal"]["target"].get("registered").is_none());
        }
        assert_eq!(listed_ids(&f).len(), 1 + usize::from(persisted));
        tick(&f);
        assert!(approval_records(&f).is_empty());
        execute_fixture_sql(&f, "DROP TRIGGER fault");
        let wake = restarted(&f);
        f.api.reconcile_actions();
        wake.tick().unwrap();
        let state = f.api.store.action_proposal(id).unwrap().unwrap().state;
        if persisted || state != ProposalState::Failed {
            assert_eq!(state, ProposalState::Executed);
            assert_eq!(listed_ids(&f).len(), 2);
            assert_eq!(approval_records(&f).len(), 1);
        } else {
            assert_eq!(listed_ids(&f).len(), 1);
            assert!(approval_records(&f).is_empty());
        }
    }
}

#[test]
fn a_transient_receipt_write_error_recovers_without_a_restart_or_second_decision() {
    let f = fixture();
    let (_repository, path) = fixture_repository();
    let turn = send(
        &f,
        OBJECTIVE,
        "request",
        &reply_with(&register_action(&path)),
    );
    let id = &proposals_of(&f, &turn)[0].id;
    execute_fixture_sql(
        &f,
        "CREATE TRIGGER fault BEFORE UPDATE OF state ON action_proposals \
        WHEN NEW.state='executed' BEGIN SELECT RAISE(ABORT, 'receipt write fault'); END",
    );
    assert!(decide(&f, id, "approve", "decision").is_err());
    assert_eq!(proposals_of(&f, &turn)[0].state, ProposalState::Approved);
    assert_eq!(listed_ids(&f).len(), 2);
    tick(&f);
    assert!(approval_records(&f).is_empty());
    execute_fixture_sql(&f, "DROP TRIGGER fault");
    for _ in 0..2 {
        f.api.grant_matcher_tick(f.clock.now_ms());
        tick(&f);
    }
    let card = &proposals_of(&f, &turn)[0];
    assert_eq!(card.state, ProposalState::Executed);
    assert_eq!(
        f.api.store.proposal_approver(id).unwrap().as_deref(),
        Some("user")
    );
    let action = task_action(card.result_ref.as_deref().unwrap(), OBJECTIVE);
    f.probe.replying(Some(&reply_with(&action)));
    assert_eq!(start_batch(&f).started, 1);
    continuation_task(&f, &approval_records(&f)[0]);
    assert_eq!(all_tasks(&f), 1);
    assert_eq!(listed_ids(&f).len(), 2);
}

/// P02 pairs 1 and 2: the approved repository is registered, and the objective that waited on it
/// resumes on its own and starts its task. Before the fix the approval was the end of it: no wake,
/// no turn and no task until the user prompted again.
#[test]
fn an_approved_registration_resumes_the_waiting_objective_and_starts_its_task() {
    let f = fixture();
    let (_repository, path) = fixture_repository();
    let (_user_turn, card, project_id) = approve_registration(&f, &path);
    let code = crate::api::actions::project_code(&project_id);

    // The continuation is recorded at once, then waits out the debounce like every wake.
    tick(&f);
    let records = approval_records(&f);
    assert_eq!(records.len(), 1, "{:?}", global_records(&f));
    assert_eq!(records[0].state, WakeState::Pending);
    assert_eq!(records[0].subject, card);
    assert!(
        records[0].notice.contains("range-counter"),
        "{}",
        records[0].notice
    );
    assert!(records[0].notice.contains(&code), "{}", records[0].notice);
    assert!(
        !records[0].notice.contains(&path),
        "a notice never shows a path"
    );

    let fixed = "Fix the off-by-one in count_range; keep the interface; do not publish.";
    f.probe
        .replying(Some(&reply_with(&task_action(&code, fixed))));
    let started = start_batch(&f);
    assert_eq!(started.started, 1);
    assert_eq!(f.probe.started(), 2, "the user turn, then one continuation");
    let seen = f.probe.last();
    assert!(seen.wake);
    assert!(seen.actions);
    assert!(
        seen.prompt.contains("Procedure, an approved prerequisite"),
        "{}",
        seen.prompt
    );
    // The objective and every limit it set reach the continuation in the user's words.
    assert!(seen.prompt.contains(OBJECTIVE), "{}", seen.prompt);

    let wake_turn = approval_records(&f)[0].turn_id.clone().unwrap();
    autonomy(&f);
    let tasks = proposals_of(&f, &wake_turn);
    assert_eq!(tasks.len(), 1, "{tasks:?}");
    assert_eq!(tasks[0].state, ProposalState::Executed, "{tasks:?}");
    let task_id = tasks[0].result_ref.clone().unwrap();
    let task = f.api.store.get(&task_id).unwrap();
    assert_eq!(task.contract.project_id, project_id);
    let origin = f.api.store.task_origin(&task_id).unwrap().unwrap();
    assert_eq!(origin.kind, OriginKind::WakeTurn);
    assert_eq!(origin.origin_ref, wake_turn);

    // Nothing wakes for the same approval again.
    advance(&f, DEBOUNCE_MS);
    tick(&f);
    advance(&f, DEBOUNCE_MS);
    tick(&f);
    assert_eq!(approval_records(&f).len(), 1);
    assert_eq!(f.probe.started(), 2);
    let page = get(&f);
    let receipt = page["wake_records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["subject"] == card)
        .unwrap();
    assert_eq!(receipt["state"], "handled");
    assert!(receipt["notice"].as_str().unwrap().contains(&code));
    assert!(
        !page.to_string().contains("is queued to continue"),
        "{receipt}"
    );
}

/// The continuation's one task, made by the wake turn that `record` started.
fn continuation_task(f: &Fixture, record: &WakeRecord) -> String {
    let wake_turn = record.turn_id.clone().expect("a started continuation");
    autonomy(f);
    let tasks: Vec<_> = proposals_of(f, &wake_turn)
        .into_iter()
        .filter(|proposal| proposal.kind == ActionKind::TaskPropose)
        .collect();
    assert_eq!(tasks.len(), 1, "{tasks:?}");
    assert_eq!(tasks[0].state, ProposalState::Executed, "{tasks:?}");
    tasks[0].result_ref.clone().unwrap()
}

fn all_tasks(f: &Fixture) -> usize {
    f.api.store.list().unwrap().len()
}

/// P02 pair 1: the user approves late, after other exchanges pushed the request out of the
/// history a turn is shown. The request and its limits still reach the continuation whole.
#[test]
fn a_delayed_approval_resumes_the_request_in_the_users_words() {
    let f = fixture();
    let (_repository, path) = fixture_repository();
    let user_turn = send(
        &f,
        OBJECTIVE,
        "objective",
        &reply_with(&register_action(&path)),
    );
    let card = proposals_of(&f, &user_turn)[0].id.clone();
    for n in 0..8 {
        send(
            &f,
            &format!("Unrelated question {n}."),
            &format!("other-{n}"),
            "Answered.",
        );
    }
    // Nothing resumes while the card waits, however long it waits.
    for _ in 0..3 {
        advance(&f, 10 * MINUTE);
        tick(&f);
    }
    assert!(approval_records(&f).is_empty());
    assert_eq!(f.probe.started(), 9);

    decide(&f, &card, "approve", "late").unwrap();
    tick(&f);
    f.probe.replying(Some("Starting it."));
    assert_eq!(start_batch(&f).started, 1);
    let seen = f.probe.last();
    assert!(seen.wake);
    let earlier = seen.prompt.find("Earlier in this conversation").unwrap();
    assert!(
        !seen.prompt[earlier..].contains("Operator: In range-counter"),
        "the history no longer holds the request: {}",
        seen.prompt
    );
    assert!(
        seen.prompt
            .contains(&format!("in the user's words: {}", json!(OBJECTIVE))),
        "{}",
        seen.prompt
    );
}

/// A decision delivered twice, by a replay or a second click, registers once, wakes once and
/// starts one task.
#[test]
fn a_repeated_approval_resumes_the_request_once() {
    let f = fixture();
    let (_repository, path) = fixture_repository();
    let (_turn, card, project_id) = approve_registration(&f, &path);
    let replayed = decide(&f, &card, "approve", "approve-register").unwrap();
    assert_eq!(replayed["proposal"]["state"], "executed");
    assert!(decide(&f, &card, "approve", "second-click").is_err());
    assert_eq!(
        listed_ids(&f)
            .iter()
            .filter(|id| **id == project_id)
            .count(),
        1
    );
    let code = crate::api::actions::project_code(&project_id);
    f.probe
        .replying(Some(&reply_with(&task_action(&code, "Fix count_range."))));
    tick(&f);
    tick(&f);
    assert_eq!(start_batch(&f).started, 1);
    for _ in 0..3 {
        assert_eq!(start_batch(&f).started, 0);
    }
    let records = approval_records(&f);
    assert_eq!(records.len(), 1);
    continuation_task(&f, &records[0]);
    assert_eq!(all_tasks(&f), 1);
}

/// A restart between the approval and the run of the card, between the record and its turn, or
/// during the continuation turn never strands the request and never starts its work twice.
#[test]
fn restarts_around_the_approval_never_strand_or_repeat_the_request() {
    let f = fixture();
    let (_repository, path) = fixture_repository();
    let user_turn = send(
        &f,
        OBJECTIVE,
        "objective",
        &reply_with(&register_action(&path)),
    );
    let card = proposals_of(&f, &user_turn)[0].id.clone();

    // Approved, then the daemon stops before the card runs. The start runs it.
    f.api.store.approve_action_proposal(&card, "user").unwrap();
    let wake = restarted(&f);
    f.api.reconcile_actions();
    let project_id = listed_ids(&f)
        .into_iter()
        .find(|id| id.ends_with("range-counter"))
        .expect("the start ran the approved card");
    let code = crate::api::actions::project_code(&project_id);

    // The record is written, then the daemon stops before its turn starts.
    wake.tick().unwrap();
    assert_eq!(approval_records(&f).len(), 1);
    let wake = {
        f.api.conversations.recover().unwrap();
        let again = service(&f.api, &f.clock, &f.pulse);
        again.recover().unwrap();
        again
    };
    // The continuation turn starts, then the daemon stops while it runs.
    f.probe.replying(None);
    advance(&f, DEBOUNCE_MS);
    wake.tick().unwrap();
    assert_eq!(f.probe.started(), 2, "the user turn, then the continuation");
    let wake = {
        f.api.conversations.recover().unwrap();
        let again = service(&f.api, &f.clock, &f.pulse);
        again.recover().unwrap();
        again
    };
    // The interrupted continuation runs again, and its work starts once.
    f.probe
        .replying(Some(&reply_with(&task_action(&code, "Fix count_range."))));
    let mut started = 0;
    for _ in 0..30 {
        advance(&f, DEBOUNCE_MS);
        started += wake.tick().unwrap().started;
        if f.probe.started() == 3 {
            break;
        }
    }
    assert_eq!(started, 1, "{:?}", approval_records(&f));
    let records = approval_records(&f);
    assert_eq!(records.len(), 1);
    let task = continuation_task(&f, &records[0]);
    assert_eq!(
        f.api.store.get(&task).unwrap().contract.project_id,
        project_id
    );
    for _ in 0..3 {
        advance(&f, DEBOUNCE_MS);
        wake.tick().unwrap();
    }
    assert_eq!(all_tasks(&f), 1);
    assert_eq!(f.probe.started(), 3);
}

/// A rejected card registers nothing and resumes nothing.
#[test]
fn a_rejected_registration_resumes_nothing() {
    let f = fixture();
    let (_repository, path) = fixture_repository();
    let user_turn = send(
        &f,
        OBJECTIVE,
        "objective",
        &reply_with(&register_action(&path)),
    );
    let card = proposals_of(&f, &user_turn)[0].id.clone();
    let resolved = decide(&f, &card, "reject", "no").unwrap();
    assert_eq!(resolved["proposal"]["state"], "rejected");
    tick(&f);
    assert_eq!(start_batch(&f).started, 0);
    assert!(approval_records(&f).is_empty());
    assert_eq!(listed_projects(&f).len(), 1);
}

/// A registration that fails reports the failure and never reads as added: no approval wake, no
/// repository, and the card names the folder it asked for without claiming it is listed.
#[test]
fn a_failed_registration_reports_the_failure_and_never_reads_as_added() {
    let f = fixture();
    let plain = tempfile::tempdir().unwrap();
    let folder = plain.path().join("range-counter");
    std::fs::create_dir(&folder).unwrap();
    let user_turn = send(
        &f,
        OBJECTIVE,
        "objective",
        &reply_with(&register_action(&folder.display().to_string())),
    );
    let card = proposals_of(&f, &user_turn)[0].id.clone();
    let resolved = decide(&f, &card, "approve", "approve").unwrap();
    assert_eq!(resolved["proposal"]["state"], "failed", "{resolved}");
    assert_eq!(
        resolved["proposal"]["target"]["project_name"],
        "range-counter"
    );
    assert!(resolved["proposal"]["target"].get("registered").is_none());
    tick(&f);
    assert!(approval_records(&f).is_empty());
    assert_eq!(records_of(&f, WakeKind::ActionFailed).len(), 1);
    assert_eq!(listed_projects(&f).len(), 1);
}

/// When no turn can resume the request, the user is told how to continue instead of the request
/// going silent: the mode runs no wake turns, or the turn that proposed the card read the web.
#[test]
fn when_nothing_can_resume_the_request_the_notice_says_how_to_continue() {
    for case in ["mode_off", "read_web"] {
        let f = fixture();
        let (_repository, path) = fixture_repository();
        let user_turn = send(
            &f,
            OBJECTIVE,
            "objective",
            &reply_with(&register_action(&path)),
        );
        let card = proposals_of(&f, &user_turn)[0].id.clone();
        match case {
            "mode_off" => {
                set_mode(&f, "off").unwrap();
            }
            _ => f.api.store.mark_turn_read_web(&user_turn).unwrap(),
        }
        decide(&f, &card, "approve", "approve").unwrap();
        tick(&f);
        let records = approval_records(&f);
        assert_eq!(records.len(), 1, "{case}");
        assert_eq!(records[0].state, WakeState::Noticed, "{case}");
        assert!(
            records[0].notice.contains("send a message to continue"),
            "{case}: {}",
            records[0].notice
        );
        assert_eq!(start_batch(&f).started, 0, "{case}");
        assert_eq!(f.probe.started(), 1, "{case}");
    }
}

/// A spent wake budget holds the continuation until the budget allows it; it is never dropped
/// the way a replaceable heartbeat is.
#[test]
fn a_spent_wake_budget_defers_the_continuation_instead_of_dropping_it() {
    let f = fixture();
    set_settings(&f, "cap", json!({"wake_limits": {"hourly_cap": 1}})).unwrap();
    f.probe.replying(Some("Looked at it."));
    fail_task(&f, "t-1", "spend the hour");
    tick(&f);
    assert_eq!(start_batch(&f).started, 1);

    let (_repository, path) = fixture_repository();
    approve_registration(&f, &path);
    tick(&f);
    assert_eq!(start_batch(&f).started, 0);
    let held = approval_records(&f);
    assert_eq!(held[0].state, WakeState::Pending, "{held:?}");
    assert!(held[0].defer_until.is_some(), "{held:?}");

    let mut started = 0;
    for _ in 0..70 {
        advance(&f, MINUTE);
        started += tick(&f).started;
    }
    assert_eq!(started, 1);
    assert_eq!(approval_records(&f)[0].state, WakeState::Handled);
}

/// The control: a repository that is registered already needs no approval. The objective starts
/// its task from the user's own turn, so local dispatch works apart from the approval transition.
#[test]
fn a_registered_repository_starts_its_task_without_any_approval() {
    let f = fixture();
    // The fixture registers project `p` (root `/repo`); its id is `p`.
    let code = crate::api::actions::project_code("p");
    let user_turn = send(
        &f,
        OBJECTIVE,
        "objective",
        &reply_with(&task_action(&code, "Fix count_range.")),
    );
    autonomy(&f);
    let cards = proposals_of(&f, &user_turn);
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0].state, ProposalState::Executed, "{cards:?}");
    let task = cards[0].result_ref.clone().unwrap();
    let origin = f.api.store.task_origin(&task).unwrap().unwrap();
    assert_eq!(origin.kind, OriginKind::UserTurn);
    tick(&f);
    assert!(approval_records(&f).is_empty());
}

/// A registration waiting for the user does not hold up work in a repository that is ready.
#[test]
fn a_waiting_registration_does_not_hold_up_a_ready_repository() {
    let f = fixture();
    let (_repository, path) = fixture_repository();
    // The fixture registers project `p` (root `/repo`); its id is `p`.
    let code = crate::api::actions::project_code("p");
    let user_turn = send(
        &f,
        "Fix count_range in range-counter, and add a changelog entry in repo.",
        "both",
        &reply_with(&format!(
            "{}, {}",
            register_action(&path),
            task_action(&code, "Add a changelog entry.")
        )),
    );
    autonomy(&f);
    let cards = proposals_of(&f, &user_turn);
    assert_eq!(cards[0].kind, ActionKind::ProjectRegister);
    assert_eq!(cards[0].state, ProposalState::Pending);
    assert_eq!(cards[1].kind, ActionKind::TaskPropose);
    assert_eq!(cards[1].state, ProposalState::Executed, "{cards:?}");
    assert_eq!(all_tasks(&f), 1);
}

/// A coordinator whose request waited on a repository being declared on its workstream resumes in
/// its own conversation once the user approves.
#[test]
fn an_approved_workstream_repository_resumes_its_coordinator() {
    use orchestrator_store::{TurnBlock, TurnPermission};
    let f = fixture();
    active_w1(&f);
    f.api
        .store
        .register_project(&Project {
            id: "/work/range-counter".into(),
            root_path: "/work/range-counter".into(),
            settings: json!({}),
        })
        .unwrap();
    let code = crate::api::actions::project_code("/work/range-counter");
    let target = ConversationTarget::Workstream("w1".into());
    f.api
        .store
        .begin_conversation_turn(&target, "w-1", OBJECTIVE, "probe", "1.0.0")
        .unwrap();
    f.api
        .store
        .record_conversation_turn_permission(
            "w-1",
            TurnPermission {
                level: PermissionLevel::Restricted,
                profile: "test-profile".into(),
            },
        )
        .unwrap();
    let block = parse_block(
        &format!(
            "```mcao-actions\n{{\"mcao_actions\": 1, \"actions\": [{}]}}\n```",
            json!({
                "kind": "workstream.add_repository",
                "workstream_id": "w1",
                "project": code,
                "expected_revision": 1,
            })
        ),
        BlockScope::Workstream("w1"),
    )
    .unwrap();
    let cards = f
        .api
        .store
        .complete_conversation_turn("w-1", TurnBlock::Accepted(block))
        .unwrap()
        .unwrap();
    decide(&f, &cards[0], "approve", "declare").unwrap();
    tick(&f);
    let records: Vec<_> = f
        .api
        .store
        .wake_records_page("conversation:workstream:w1", 50)
        .unwrap()
        .0
        .into_iter()
        .filter(|record| record.kind == WakeKind::ActionApproved)
        .collect();
    assert_eq!(records.len(), 1, "{records:?}");
    assert!(
        records[0].notice.contains("“range-counter”"),
        "{}",
        records[0].notice
    );
    assert!(
        approval_records(&f).is_empty(),
        "the coordinator's, not Global's"
    );
}

/// Only a prerequisite the user approved resumes anything. Work the user approves is the request
/// itself, and an orchestrator cannot approve a registration for itself, even through a restart.
#[test]
fn only_a_prerequisite_the_user_approved_resumes_a_request() {
    let f = fixture();
    // The fixture registers project `p` (root `/repo`); its id is `p`.
    let code = crate::api::actions::project_code("p");
    autonomy_off(&f);
    let user_turn = send(
        &f,
        OBJECTIVE,
        "objective",
        &reply_with(&task_action(&code, "Fix count_range.")),
    );
    let card = proposals_of(&f, &user_turn)[0].id.clone();
    let resolved = decide(&f, &card, "approve", "task").unwrap();
    assert_eq!(resolved["proposal"]["state"], "executed", "{resolved}");

    let (_repository, path) = fixture_repository();
    let second = send(&f, OBJECTIVE, "again", &reply_with(&register_action(&path)));
    let register = proposals_of(&f, &second)[0].id.clone();
    f.api
        .store
        .approve_action_proposal(&register, crate::api::authority::AUTONOMOUS_ACTOR)
        .unwrap();
    // The gate holds across a restart too: a registration only the user may approve never runs
    // on an orchestrator's approval, so nothing reads as added and nothing resumes.
    f.api.reconcile_actions();
    assert_eq!(
        f.api
            .store
            .action_proposal(&register)
            .unwrap()
            .unwrap()
            .state,
        ProposalState::Failed
    );
    assert_eq!(listed_projects(&f).len(), 1);
    tick(&f);
    assert!(approval_records(&f).is_empty(), "{:?}", global_records(&f));
}

fn autonomy_off(f: &Fixture) {
    f.api
        .store
        .update_orchestrator_settings(&orchestrator_store::SettingsPatch {
            autonomous_actions: Some(false),
            ..orchestrator_store::SettingsPatch::default()
        })
        .unwrap();
}

/// The card's target names the repository it added, and says when Repositories no longer lists
/// it, so a receipt never names nothing and never contradicts the repository list (P02 pair 3).
#[test]
fn an_added_repository_card_names_it_and_tracks_whether_it_is_listed() {
    let f = fixture();
    let (_repository, path) = fixture_repository();
    let user_turn = send(
        &f,
        OBJECTIVE,
        "objective",
        &reply_with(&register_action(&path)),
    );
    let card = proposals_of(&f, &user_turn)[0].id.clone();
    let pending = f.api.dispatch("actions.pending", json!({})).unwrap();
    let listed = pending["proposals"]
        .as_array()
        .unwrap()
        .iter()
        .find(|proposal| proposal["id"] == card)
        .unwrap()
        .clone();
    assert_eq!(listed["target"]["project_name"], "range-counter");
    assert!(listed["target"].get("registered").is_none());

    let resolved = decide(&f, &card, "approve", "approve").unwrap();
    assert_eq!(
        resolved["proposal"]["target"]["project_name"],
        "range-counter"
    );
    assert_eq!(resolved["proposal"]["target"]["registered"], true);

    let project_id = listed_ids(&f)
        .into_iter()
        .find(|id| id.ends_with("range-counter"))
        .unwrap();
    f.api.store.archive_project(&project_id).unwrap();
    let replayed = decide(&f, &card, "approve", "approve").unwrap();
    assert_eq!(
        replayed["proposal"]["target"]["registered"], false,
        "{replayed}"
    );
}
