//! The authority model (DPES-1108 phase 5): which cards of a completed turn the orchestrator runs
//! on its own, and the bounds that keep the rest cards for the user. Every test drives an
//! in-process `DaemonApi` over a real store and calls the pass directly, as the matcher thread
//! does after a turn completes. No agent CLI is launched: the project roots do not exist.

use orchestrator_core::orchestrator_action::{parse_block, BlockScope, MAX_AUTONOMOUS_PER_TURN};
use orchestrator_core::question::MAX_REPLY_BYTES;
use orchestrator_core::task::{Session, SessionState, WaitReason};
use orchestrator_store::{
    ConversationTarget, ProposalState, QuestionRaiser, ReplyKind, TurnBlock, TurnPermission,
    TurnTrigger,
};

use super::actions::project_code;
use super::actions_task_tests::{
    proposed_task_id, register_project, running_task, submit_queued, ALPHA,
};
use super::actions_tests::{call, new_api, proposal, resolve};
use super::authority::AUTONOMOUS_ACTOR;
use super::conversation_runtime::level_may_act_unattended;
use super::*;
use crate::mcp_relay::SECRET_ENV;
use crate::mcp_server::{McpTurnServer, McpView, HELLO_KEY};
use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::time::Duration;

const WORDS: &str = "Please write the docs task and just send me a report.";

/// How a test turn was opened.
#[derive(Clone, Copy)]
enum Opened {
    User,
    Relay,
    Wake,
}

/// Stores one accepted block as the proposals of a completed global turn, as a finished reply
/// does, and returns the effective proposal ids in block order.
fn turn(api: &DaemonApi, id: &str, opened: Opened, actions: &str) -> Vec<String> {
    turn_at(api, id, opened, PermissionLevel::Restricted, actions)
}

/// Begins a user turn at `level`, as the runtime does before the reply: a relay's turn is marked as
/// one that read a report, and the level is recorded.
fn begin_turn_at(api: &DaemonApi, id: &str, opened: Opened, level: PermissionLevel) {
    let trigger = match opened {
        Opened::Wake => TurnTrigger::Wake,
        Opened::User | Opened::Relay => TurnTrigger::User,
    };
    api.store
        .begin_conversation_turn_as(
            &ConversationTarget::Global,
            id,
            WORDS,
            "test-runtime",
            "1.0.0",
            trigger,
        )
        .unwrap();
    if matches!(opened, Opened::Relay) {
        api.store.mark_turn_read_report(id).unwrap();
    }
    api.store
        .record_conversation_turn_permission(
            id,
            TurnPermission {
                level,
                profile: "test-profile".into(),
            },
        )
        .unwrap();
}

/// Completes a begun turn with `actions` as its block and returns the proposal ids in block order.
fn complete_turn(api: &DaemonApi, id: &str, actions: &str) -> Vec<String> {
    let held = format!("```mcao-actions\n{{\"mcao_actions\": 1, \"actions\": [{actions}]}}\n```");
    let block = parse_block(&held, BlockScope::Global).unwrap();
    api.store
        .complete_conversation_turn(id, TurnBlock::Accepted(block))
        .unwrap()
        .expect("the turn is open")
}

/// [`turn`] at a permission level: the level changes the turn, not the cards it proposes.
fn turn_at(
    api: &DaemonApi,
    id: &str,
    opened: Opened,
    level: PermissionLevel,
    actions: &str,
) -> Vec<String> {
    begin_turn_at(api, id, opened, level);
    complete_turn(api, id, actions)
}

fn run(api: &DaemonApi, turn_id: &str, ids: &[String]) -> usize {
    api.run_autonomous(turn_id, ids, crate::executor::unix_now_ms())
}

fn state(api: &DaemonApi, id: &str) -> ProposalState {
    proposal(api, id).state
}

fn propose_task(code: &str, objective: &str, delivery: &str) -> String {
    format!(
        r#"{{"kind": "task.propose", "execution_target": "local", "project": "{code}", "objective": "{objective}", "agent": "codex", "delivery": "{delivery}"}}"#
    )
}

fn workstream(title: &str) -> String {
    format!(r#"{{"kind": "workstream.create", "title": "{title}"}}"#)
}

fn autonomy_off(api: &DaemonApi) {
    api.store
        .update_orchestrator_settings(&orchestrator_store::SettingsPatch {
            autonomous_actions: Some(false),
            ..orchestrator_store::SettingsPatch::default()
        })
        .unwrap();
}

/// The block of the autonomous-path tests: a workstream, its objective and a task for it.
fn workstream_objective_and_task(code: &str) -> String {
    format!(
        r#"{{"kind": "workstream.create", "ref": "w", "title": "Docs"}}, {{"kind": "objective.add", "workstream_ref": "w", "title": "Plan"}}, {}"#,
        propose_task(code, "Write the docs.", "LocalReview")
    )
}

/// A user turn at a level that may act unattended runs its autonomous cards at once, in block
/// order, approved by the orchestrator, and a task it starts cites the turn as its origin.
fn a_user_turn_runs_its_autonomous_cards_at(level: PermissionLevel) {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    let code = project_code(ALPHA);
    let ids = turn_at(
        &api,
        "user-1",
        Opened::User,
        level,
        &workstream_objective_and_task(&code),
    );
    assert_eq!(run(&api, "user-1", &ids), 3, "{level:?}");
    for id in &ids {
        assert_eq!(state(&api, id), ProposalState::Executed, "{level:?} {id}");
        assert_eq!(
            api.store.proposal_approver(id).unwrap().as_deref(),
            Some(AUTONOMOUS_ACTOR)
        );
    }
    let task_id = proposed_task_id(&ids[2]);
    assert_eq!(api.store.get(&task_id).unwrap().state, TaskState::Queued);
    let origin = api.store.task_origin(&task_id).unwrap().unwrap();
    assert_eq!(origin.origin_ref, "user-1");
    assert_eq!(origin.proposal_id, ids[2]);

    // The card says it ran on its own.
    let page = call(
        &api,
        "conversations.get",
        json!({"target": {"kind": "global"}}),
    )
    .unwrap();
    let card = page["proposals"]
        .as_array()
        .unwrap()
        .iter()
        .find(|card| card["id"] == ids[2])
        .unwrap()
        .clone();
    assert_eq!(card["autonomous"], true, "{card}");
    assert_eq!(card["grant_id"], Value::Null, "{card}");
}

#[test]
fn a_restricted_user_turn_runs_its_autonomous_cards_at_once() {
    a_user_turn_runs_its_autonomous_cards_at(PermissionLevel::Restricted);
}

#[test]
fn an_auto_user_turn_runs_its_autonomous_cards_at_once() {
    a_user_turn_runs_its_autonomous_cards_at(PermissionLevel::Auto);
}

/// Chat PR delivery is on by default (migration 0081), but a pull-request task is still a card:
/// the orchestrator never runs one on its own, whatever the switch says.
#[test]
fn a_pull_request_task_stays_a_card_when_chat_pr_delivery_is_on_by_default() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    api.store
        .set_project_defaults(&orchestrator_store::ProjectDefaultsRow {
            project_id: ALPHA.to_owned(),
            mode: "direct-pr".to_owned(),
            base_branch: None,
            branch_prefix: None,
            checks: Vec::new(),
            focused_checks: Vec::new(),
            merge_method: "squash".to_owned(),
            agent: None,
            rules: None,
            updated_at: String::new(),
            cloud_execution: false,
        })
        .unwrap();
    assert!(api.store.orchestrator_settings().unwrap().chat_pr_delivery);
    let code = project_code(ALPHA);
    let ids = turn_at(
        &api,
        "user-1",
        Opened::User,
        PermissionLevel::Auto,
        &propose_task(
            &code,
            "Open a pull request for the retry module.",
            "PullRequest",
        ),
    );
    assert_eq!(run(&api, "user-1", &ids), 0);
    assert_eq!(state(&api, &ids[0]), ProposalState::Pending);
    assert_eq!(api.store.list().unwrap().len(), 0);
}

/// A Full turn proposes like any turn, but its cards wait for the user: the orchestrator does not
/// run them on its own at Full (DPES-1105 round 2). The user's approval still runs each one.
#[test]
fn a_full_user_turn_leaves_its_cards_for_the_user_and_runs_them_on_approval() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    let code = project_code(ALPHA);
    let ids = turn_at(
        &api,
        "user-1",
        Opened::User,
        PermissionLevel::Full,
        &workstream_objective_and_task(&code),
    );
    assert_eq!(ids.len(), 3);
    assert_eq!(run(&api, "user-1", &ids), 0);
    for id in &ids {
        assert_eq!(state(&api, id), ProposalState::Pending, "{id}");
        assert_eq!(
            api.autonomous_refusal(&proposal(&api, id)).unwrap(),
            Some("user_word_required"),
            "{id}"
        );
    }
    assert!(api.store.list_workstreams(None).unwrap().is_empty());
    for id in &ids {
        resolve(&api, id, "approve", &format!("approve-{id}")).unwrap();
        assert_eq!(state(&api, id), ProposalState::Executed, "{id}");
        assert_ne!(
            api.store.proposal_approver(id).unwrap().as_deref(),
            Some(AUTONOMOUS_ACTOR),
            "{id}"
        );
    }
}

/// Reads a task's stored report over a turn's own MCP server, as the agent does, and returns the
/// reply. The turn's view names the turn, so the read is the turn's read.
fn read_report_over_mcp(api: &DaemonApi, turn: &str, task: &str) -> Value {
    let view = Arc::new(McpView::new(
        api.store.clone(),
        Arc::new(crate::api::project_root::FakeRoots::new()),
        turn.to_owned(),
    ));
    let server = McpTurnServer::start(view, ConversationTarget::Global).unwrap();
    let secret = server
        .relay_launch()
        .env
        .into_iter()
        .find(|(name, _)| name == SECRET_ENV)
        .unwrap()
        .1;
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, server.port())).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    writeln!(stream, "{}", json!({ HELLO_KEY: secret })).unwrap();
    writeln!(
        stream,
        "{}",
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
               "params": {"name": "task_report", "arguments": {"task_id": task}}})
    )
    .unwrap();
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

/// A report read over the turn's MCP server counts as reading a report: the proposals the same
/// turn makes do not run on their own and cite no user turn (DPES-1105 round 2).
fn a_report_read_over_mcp_keeps_the_proposals_from_running_on_their_own(level: PermissionLevel) {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    let task = submit_queued(&api, "scout-1", "Find the slow query.");
    api.store
        .capture_task_report(
            &task,
            "attempt-1",
            "UNIQUE-MCP-READ",
            false,
            "2026-01-01T00:00:00Z",
        )
        .unwrap();
    begin_turn_at(&api, "user-1", Opened::User, level);

    let reply = read_report_over_mcp(&api, "user-1", &task);
    let text = reply["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("UNIQUE-MCP-READ"), "{reply}");
    assert!(api.store.turn_read_report("user-1").unwrap(), "{level:?}");

    let code = project_code(ALPHA);
    let ids = complete_turn(&api, "user-1", &workstream_objective_and_task(&code));
    assert_eq!(run(&api, "user-1", &ids), 0, "{level:?}");
    for id in &ids {
        assert_eq!(state(&api, id), ProposalState::Pending, "{level:?} {id}");
    }
    assert_eq!(
        api.autonomous_refusal(&proposal(&api, &ids[2])).unwrap(),
        Some("no_user_origin"),
        "{level:?}"
    );
}

/// A turn that started a web fetch or search keeps its proposals from running on their own, as a
/// turn that read a report does, and the proposal-time check names the reason (`web_content_read`).
#[test]
fn a_turn_that_fetched_the_web_keeps_its_proposals_from_running_on_their_own() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    begin_turn_at(&api, "user-1", Opened::User, PermissionLevel::Auto);
    api.store.mark_turn_read_web("user-1").unwrap();

    let code = project_code(ALPHA);
    let ids = complete_turn(&api, "user-1", &workstream_objective_and_task(&code));

    assert_eq!(run(&api, "user-1", &ids), 0);
    for id in &ids {
        assert_eq!(state(&api, id), ProposalState::Pending, "{id}");
    }
    assert_eq!(
        api.autonomous_refusal(&proposal(&api, &ids[2])).unwrap(),
        Some("web_content_read")
    );
}

#[test]
fn a_restricted_turn_that_read_a_report_over_mcp_proposes_without_running_on_its_own() {
    a_report_read_over_mcp_keeps_the_proposals_from_running_on_their_own(
        PermissionLevel::Restricted,
    );
}

#[test]
fn an_auto_turn_that_read_a_report_over_mcp_proposes_without_running_on_its_own() {
    a_report_read_over_mcp_keeps_the_proposals_from_running_on_their_own(PermissionLevel::Auto);
}

#[test]
fn only_restricted_and_auto_may_act_unattended() {
    for (level, expected) in [
        (PermissionLevel::Restricted, true),
        (PermissionLevel::Auto, true),
        (PermissionLevel::Extended, false),
        (PermissionLevel::Full, false),
    ] {
        assert_eq!(level_may_act_unattended(level), expected, "{level:?}");
    }
}

/// Cancel, revise, merge, remove and hold need the user's word, whatever the turn.
/// Cancel, revise, merge, remove and hold need the user's word, whatever the turn. At Full they
/// still wait for the user, as they do at Restricted.
fn user_word_cards_stay_pending_at(level: PermissionLevel) {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    let task = submit_queued(&api, "queued-1", "Queued work.");
    let code = project_code(ALPHA);
    let ids = turn_at(
        &api,
        "user-1",
        Opened::User,
        level,
        &format!(
            r#"{{"kind": "task.cancel", "task_id": "{task}"}}, {{"kind": "task.revise", "task_id": "{task}", "added_intent": "More."}}, {{"kind": "decision.hold", "task_id": "{task}", "until": "2099-01-01"}}, {{"kind": "project.remove", "project": "{code}"}}"#
        ),
    );
    assert_eq!(run(&api, "user-1", &ids), 0, "{level:?}");
    for id in &ids {
        assert_eq!(state(&api, id), ProposalState::Pending, "{level:?} {id}");
    }
    assert_eq!(api.store.get(&task).unwrap().state, TaskState::Queued);
}

#[test]
fn user_word_cards_stay_pending() {
    user_word_cards_stay_pending_at(PermissionLevel::Restricted);
}

#[test]
fn a_full_turns_user_word_cards_stay_pending() {
    user_word_cards_stay_pending_at(PermissionLevel::Full);
}

/// A wake turn may raise a decision on existing work, but may not create a task or a
/// workstream: those stay cards. A relay of an agent's report is held to the same rule.
#[test]
fn a_wake_or_relay_turn_acts_on_existing_work_and_never_creates_a_task() {
    for (opened, turn_id) in [(Opened::Wake, "wake-1"), (Opened::Relay, "relay-1")] {
        let (_directory, api) = new_api();
        register_project(&api, ALPHA);
        let task = submit_queued(&api, "queued-1", "Queued work.");
        let code = project_code(ALPHA);
        let ids = turn(
            &api,
            turn_id,
            opened,
            &format!(
                r#"{}, {}, {{"kind": "decision.ask", "task_id": "{task}", "question": "Which branch?"}}"#,
                propose_task(&code, "New work.", "LocalReview"),
                workstream("New initiative")
            ),
        );
        assert_eq!(run(&api, turn_id, &ids), 1, "{turn_id}");
        assert_eq!(state(&api, &ids[0]), ProposalState::Pending, "{turn_id}");
        assert_eq!(state(&api, &ids[1]), ProposalState::Pending, "{turn_id}");
        assert_eq!(state(&api, &ids[2]), ProposalState::Executed, "{turn_id}");
        assert!(api.store.get(&proposed_task_id(&ids[0])).is_err());
    }
}

/// The restart path holds the same line: a task card from a wake turn that somehow ended up
/// approved by the orchestrator fails with `no_user_origin` and makes no task.
#[test]
fn a_restart_never_runs_a_wake_task_the_orchestrator_approved() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    let code = project_code(ALPHA);
    let ids = turn(
        &api,
        "wake-1",
        Opened::Wake,
        &propose_task(&code, "New work.", "LocalReview"),
    );
    api.store
        .approve_action_proposal(&ids[0], AUTONOMOUS_ACTOR)
        .unwrap();
    api.reconcile_actions();
    let stored = proposal(&api, &ids[0]);
    assert_eq!(stored.state, ProposalState::Failed);
    assert_eq!(stored.error_code.as_deref(), Some("no_user_origin"));
    assert!(api.store.get(&proposed_task_id(&ids[0])).is_err());
}

/// A task for a project that is not registered, or that the user removed, stays a card.
#[test]
fn a_task_for_an_unregistered_or_removed_project_stays_a_card() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    api.store.archive_project(ALPHA).unwrap();
    let ids = turn(
        &api,
        "user-1",
        Opened::User,
        &format!(
            "{}, {}",
            propose_task(&project_code(ALPHA), "Removed project.", "LocalReview"),
            propose_task("p-00000000", "Unknown project.", "LocalReview")
        ),
    );
    assert_eq!(run(&api, "user-1", &ids), 0);
    for id in &ids {
        assert_eq!(state(&api, id), ProposalState::Pending, "{id}");
    }
}

/// With the switch off every card waits for the user; a turn the pass already looked at is not
/// picked up again when the switch comes back on.
#[test]
fn the_switch_off_leaves_every_card_pending_and_turning_it_on_runs_no_old_card() {
    let (_directory, api) = new_api();
    autonomy_off(&api);
    let ids = turn(&api, "user-1", Opened::User, &workstream("Docs"));
    assert_eq!(run(&api, "user-1", &ids), 0);
    assert_eq!(state(&api, &ids[0]), ProposalState::Pending);

    api.store
        .update_orchestrator_settings(&orchestrator_store::SettingsPatch {
            autonomous_actions: Some(true),
            ..orchestrator_store::SettingsPatch::default()
        })
        .unwrap();
    // The thread only runs turns queued by a completion; nothing re-queues this one.
    api.autonomy_tick(crate::executor::unix_now_ms());
    assert_eq!(state(&api, &ids[0]), ProposalState::Pending);
}

/// At most `MAX_AUTONOMOUS_PER_TURN` cards of one turn run on their own.
#[test]
fn a_turn_runs_at_most_the_cap_and_the_rest_stay_cards() {
    let (_directory, api) = new_api();
    let actions: Vec<String> = (0..=MAX_AUTONOMOUS_PER_TURN)
        .map(|index| workstream(&format!("Initiative {index}")))
        .collect();
    let ids = turn(&api, "user-1", Opened::User, &actions.join(", "));
    assert_eq!(run(&api, "user-1", &ids), MAX_AUTONOMOUS_PER_TURN);
    let executed = ids
        .iter()
        .filter(|id| state(&api, id) == ProposalState::Executed)
        .count();
    assert_eq!(executed, MAX_AUTONOMOUS_PER_TURN);
    assert_eq!(state(&api, ids.last().unwrap()), ProposalState::Pending);
}

/// A card an earlier turn made, that a later block only matched, is not the later turn's to run.
#[test]
fn a_matched_card_of_an_earlier_turn_is_not_run_by_a_later_turn() {
    let (_directory, api) = new_api();
    let earlier = turn(&api, "wake-1", Opened::Wake, &workstream("Docs"));
    assert_eq!(run(&api, "wake-1", &earlier), 0);
    let later = turn(&api, "user-1", Opened::User, &workstream("Docs"));
    assert_eq!(later, earlier);
    assert_eq!(run(&api, "user-1", &later), 0);
    assert_eq!(state(&api, &earlier[0]), ProposalState::Pending);
}

/// A user's departure from the project's default delivery is stored on that task with the
/// user's words, and a task that takes the default records nothing.
#[test]
fn a_departure_from_the_default_delivery_is_kept_on_that_task_only() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    let code = project_code(ALPHA);
    let ids = turn(
        &api,
        "user-1",
        Opened::User,
        &format!(
            "{}, {}",
            propose_task(&code, "Report only.", "ReportOnly"),
            propose_task(&code, "Default delivery.", "LocalReview")
        ),
    );
    assert_eq!(run(&api, "user-1", &ids), 2);
    let departed = api
        .store
        .task_overrides(&proposed_task_id(&ids[0]))
        .unwrap();
    assert_eq!(departed.len(), 1);
    assert_eq!(departed[0].field, "delivery");
    assert_eq!(departed[0].project_default, "LocalReview");
    assert_eq!(departed[0].chosen, "ReportOnly");
    assert_eq!(departed[0].user_words, WORDS);
    assert!(api
        .store
        .task_overrides(&proposed_task_id(&ids[1]))
        .unwrap()
        .is_empty());
}

/// `tasks.discard` records the user's word for a finished task only.
#[test]
fn tasks_discard_takes_a_finished_task_only() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    let task = submit_queued(&api, "queued-1", "Queued work.");
    assert_eq!(
        call(
            &api,
            "tasks.discard",
            json!({"task_id": task, "idempotency_key": "d-1"})
        ),
        Err(RpcError::Conflict)
    );
    call(
        &api,
        "tasks.cancel",
        json!({"task_id": task, "idempotency_key": "c-1"}),
    )
    .unwrap();
    let discarded = call(
        &api,
        "tasks.discard",
        json!({"task_id": task, "idempotency_key": "d-2"}),
    )
    .unwrap();
    assert_eq!(discarded["discarded"], true, "{discarded}");
    assert!(api.store.task_discarded(&task).unwrap());
    assert_eq!(
        call(
            &api,
            "tasks.discard",
            json!({"task_id": "no-such-task", "idempotency_key": "d-3"})
        ),
        Err(RpcError::NotFound)
    );
}

/// A task whose worker reported a wait, as the executor leaves it.
fn waiting_task(api: &DaemonApi, key: &str) -> String {
    let id = running_task(api, key);
    api.store
        .add_session(
            &id,
            &Session {
                id: "session-1".into(),
                attempt_id: "attempt-1".into(),
                adapter: "codex".into(),
                state: SessionState::Spawning,
            },
        )
        .unwrap();
    api.store
        .update_session_state(&id, "session-1", SessionState::Running)
        .unwrap();
    api.store
        .enter_waiting(&id, "attempt-1", "session-1", WaitReason::Blocker, &[])
        .unwrap();
    id
}

/// `tasks.message` queues the user's words for queued, running, and waiting tasks, and the same key
/// queues once.
#[test]
fn tasks_message_takes_a_waiting_task_and_refuses_the_rest() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    let queued = submit_queued(&api, "queued-1", "Queued work.");
    assert_eq!(
        call(
            &api,
            "tasks.message",
            json!({"task_id": queued, "text": "Hello.", "idempotency_key": "m-1"})
        )
        .unwrap(),
        json!({"task_id": queued, "queued": true}),
        "a task that has not started keeps the message for its launch"
    );
    let running = running_task(&api, "running-1");
    assert_eq!(
        call(
            &api,
            "tasks.message",
            json!({"task_id": running, "text": "Hello.", "idempotency_key": "m-0"})
        )
        .unwrap(),
        json!({"task_id": running, "queued": true})
    );
    assert_eq!(
        call(
            &api,
            "tasks.message",
            json!({"task_id": "no-such-task", "text": "Hello.", "idempotency_key": "m-2"})
        ),
        Err(RpcError::NotFound)
    );

    let task = waiting_task(&api, "waiting-1");
    let long = "x".repeat(MAX_REPLY_BYTES + 1);
    for (key, text) in [("m-3", " \n"), ("m-4", "ok\u{7}"), ("m-5", long.as_str())] {
        assert_eq!(
            call(
                &api,
                "tasks.message",
                json!({"task_id": task, "text": text, "idempotency_key": key})
            ),
            Err(RpcError::InvalidParams),
            "{key}"
        );
    }

    // A worker that waits on an open question takes no user message until it closes.
    let asked = waiting_task(&api, "waiting-2");
    api.store
        .raise_question(
            "q-asked",
            &asked,
            "Which?",
            &[],
            None,
            QuestionRaiser::Worker,
        )
        .unwrap();
    assert_eq!(
        call(
            &api,
            "tasks.message",
            json!({"task_id": asked, "text": "Hello.", "idempotency_key": "m-7"})
        ),
        Err(RpcError::Conflict)
    );

    let sent = json!({"task_id": task, "text": "Use the other branch.", "idempotency_key": "m-6"});
    let reply = call(&api, "tasks.message", sent.clone()).unwrap();
    assert_eq!(reply, json!({"task_id": task, "queued": true}));
    assert_eq!(call(&api, "tasks.message", sent).unwrap(), reply);
    let replies = api.store.pending_replies(&task).unwrap();
    assert_eq!(replies.len(), 1, "{replies:?}");
    assert_eq!(replies[0].kind, ReplyKind::UserMessage);
    assert_eq!(replies[0].text, "Use the other branch.");
}

/// A finished task takes the user's message: it goes back to waiting under a new attempt. The
/// agent's own refusal (Codex at Auto) is checked first, so the task stays as it was.
#[test]
fn tasks_message_reopens_a_finished_task_unless_its_agent_cannot_resume() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    let task = waiting_task(&api, "finished-1");
    api.store
        .record_agent_session_id(&task, "session-1", "abc-123")
        .unwrap();
    api.store.fail_waiting_task(&task, "gone").unwrap();
    let sent = |key: &str| json!({"task_id": task, "text": "Add a test.", "idempotency_key": key});
    // The fixture task is Codex at the default level, which cannot resume.
    let refused = call(&api, "tasks.message", sent("f-1"));
    assert_eq!(refused, Err(RpcError::Conflict), "{refused:?}");
    assert_eq!(api.store.get(&task).unwrap().state, TaskState::Failed);
}

/// The switch is on by default, read by `settings.get`, and turned off by `settings.set`.
#[test]
fn settings_carry_the_autonomy_switch_on_by_default() {
    let (_directory, api) = new_api();
    assert_eq!(
        call(&api, "settings.get", Value::Null).unwrap()["autonomous_actions"],
        true
    );
    let set = call(
        &api,
        "settings.set",
        json!({"idempotency_key": "s-1", "autonomous_actions": false}),
    )
    .unwrap();
    assert_eq!(set["autonomous_actions"], false, "{set}");
    assert!(
        !api.store
            .orchestrator_settings()
            .unwrap()
            .autonomous_actions
    );
}

/// An approval the orchestrator makes on its own is a decision too, written as the agent's.
#[test]
fn an_autonomous_approval_writes_a_decision_as_the_agent() {
    let (_directory, api) = new_api();
    let ids = turn(&api, "user-1", Opened::User, &workstream("Docs"));
    assert_eq!(run(&api, "user-1", &ids), 1);
    let decisions = api.store.recent_decisions("global", None, 10).unwrap();
    assert_eq!(decisions.len(), 1, "{decisions:?}");
    assert_eq!(decisions[0].actor, "agent");
    assert_eq!(decisions[0].decision, "approved");
    assert_eq!(
        decisions[0].reason.as_deref(),
        Some("workstream.create: Docs (run at once)")
    );
}

/// A task the orchestrator starts on its own keeps the words the user asked with, and the record of
/// the task shows them (DPES-1220).
#[test]
fn a_task_the_orchestrator_starts_shows_the_words_the_user_asked_with() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    let code = project_code(ALPHA);
    let ids = turn_at(
        &api,
        "user-1",
        Opened::User,
        PermissionLevel::Auto,
        &workstream_objective_and_task(&code),
    );
    assert_eq!(run(&api, "user-1", &ids), 3);
    let task_id = proposed_task_id(&ids[2]);
    let task = call(&api, "tasks.get", json!({"task_id": task_id})).unwrap();
    assert_eq!(task["request_text"], WORDS, "{task}");
    // The approved `task.propose` decision links to the created task once execution finishes.
    let decisions = api.store.recent_decisions("global", None, 10).unwrap();
    let propose_decision = decisions
        .iter()
        .find(|d| {
            d.reason
                .as_deref()
                .is_some_and(|r| r.starts_with("task.propose:"))
        })
        .expect("task.propose decision recorded");
    assert_eq!(propose_decision.task_id.as_deref(), Some(task_id.as_str()));
}

#[test]
fn cutover_06_keep_assigning_work_inside_a_durable_user_goal() {
    use orchestrator_core::orchestrator_action::MAX_AUTONOMOUS_TASKS_PER_REQUEST;
    use orchestrator_core::workstream::Workstream;

    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    let code = project_code(ALPHA);
    let ws = "ws-goal-06";
    api.store
        .create_workstream(
            &Workstream::new(ws.to_owned(), "Goal 06", "Durable user goal.").unwrap(),
            "user",
        )
        .unwrap();

    // 1. User gives Global a durable goal; Global routes it to the workstream coordinator.
    let route_ids = turn(
        &api,
        "g-goal-06",
        Opened::User,
        &format!(
            r#"{{"kind": "coordinator.route", "workstream_id": "{ws}", "work": "Deliver goal 06 across multiple tasks."}}"#
        ),
    );
    assert_eq!(
        api.run_autonomous("g-goal-06", &route_ids, crate::executor::unix_now_ms()),
        1
    );
    let routed = proposal(&api, &route_ids[0]);
    assert_eq!(routed.state, ProposalState::Executed);
    let req_id = routed
        .result_ref
        .unwrap()
        .strip_prefix("request:")
        .unwrap()
        .to_owned();

    // 2. Across multiple autonomous wake turns, the workstream coordinator keeps assigning
    // tasks inside that durable routed goal, up to MAX_AUTONOMOUS_TASKS_PER_REQUEST.
    let ws_target = ConversationTarget::Workstream(ws.to_owned());
    let mut created_tasks = Vec::new();
    for i in 0..MAX_AUTONOMOUS_TASKS_PER_REQUEST {
        let turn_id = format!("ws-wake-06-{i}");
        api.store
            .begin_conversation_turn_as(
                &ws_target,
                &turn_id,
                "wake",
                "test-runtime",
                "1.0.0",
                TurnTrigger::Wake,
            )
            .unwrap();
        api.store
            .record_conversation_turn_permission(
                &turn_id,
                TurnPermission {
                    level: PermissionLevel::Restricted,
                    profile: "test-profile".into(),
                },
            )
            .unwrap();
        let held = format!(
            "```mcao-actions\n{{\"mcao_actions\": 1, \"actions\": [{{\"kind\": \"task.propose\", \"execution_target\": \"local\", \"project\": \"{code}\", \"workstream_id\": \"{ws}\", \"objective\": \"Goal 06 step {i}.\", \"agent\": \"codex\", \"request\": \"{req_id}\"}}]}}\n```"
        );
        let block = parse_block(&held, BlockScope::Workstream(ws)).unwrap();
        let ids = api
            .store
            .complete_conversation_turn(&turn_id, TurnBlock::Accepted(block))
            .unwrap()
            .unwrap();
        assert_eq!(
            api.run_autonomous(&turn_id, &ids, crate::executor::unix_now_ms()),
            1,
            "step {i} should run autonomously under durable goal"
        );
        let made = proposal(&api, &ids[0]);
        assert_eq!(made.state, ProposalState::Executed);
        created_tasks.push(made.result_ref.unwrap());
    }
    assert_eq!(
        api.store.routed_request_origin_count(&req_id).unwrap(),
        MAX_AUTONOMOUS_TASKS_PER_REQUEST
    );

    // 3. One more task beyond the cap stays pending for the user (cannot exceed goal cap).
    let over_turn = "ws-wake-06-over";
    api.store
        .begin_conversation_turn_as(
            &ws_target,
            over_turn,
            "wake",
            "test-runtime",
            "1.0.0",
            TurnTrigger::Wake,
        )
        .unwrap();
    api.store
        .record_conversation_turn_permission(
            over_turn,
            TurnPermission {
                level: PermissionLevel::Restricted,
                profile: "test-profile".into(),
            },
        )
        .unwrap();
    let held = format!(
        "```mcao-actions\n{{\"mcao_actions\": 1, \"actions\": [{{\"kind\": \"task.propose\", \"execution_target\": \"local\", \"project\": \"{code}\", \"workstream_id\": \"{ws}\", \"objective\": \"Goal 06 over cap.\", \"agent\": \"codex\", \"request\": \"{req_id}\"}}]}}\n```"
    );
    let block = parse_block(&held, BlockScope::Workstream(ws)).unwrap();
    let over_ids = api
        .store
        .complete_conversation_turn(over_turn, TurnBlock::Accepted(block))
        .unwrap()
        .unwrap();
    assert_eq!(
        api.run_autonomous(over_turn, &over_ids, crate::executor::unix_now_ms()),
        0
    );
    assert_eq!(proposal(&api, &over_ids[0]).state, ProposalState::Pending);

    // 4. Unrequested work (without citing the routed request) on a wake turn stays pending.
    let rogue_turn = "ws-wake-06-rogue";
    api.store
        .begin_conversation_turn_as(
            &ws_target,
            rogue_turn,
            "wake",
            "test-runtime",
            "1.0.0",
            TurnTrigger::Wake,
        )
        .unwrap();
    api.store
        .record_conversation_turn_permission(
            rogue_turn,
            TurnPermission {
                level: PermissionLevel::Restricted,
                profile: "test-profile".into(),
            },
        )
        .unwrap();
    let rogue_held = format!(
        "```mcao-actions\n{{\"mcao_actions\": 1, \"actions\": [{{\"kind\": \"task.propose\", \"execution_target\": \"local\", \"project\": \"{code}\", \"workstream_id\": \"{ws}\", \"objective\": \"Self-invented work.\", \"agent\": \"codex\"}}]}}\n```"
    );
    let rogue_block = parse_block(&rogue_held, BlockScope::Workstream(ws)).unwrap();
    let rogue_ids = api
        .store
        .complete_conversation_turn(rogue_turn, TurnBlock::Accepted(rogue_block))
        .unwrap()
        .unwrap();
    assert_eq!(
        api.run_autonomous(rogue_turn, &rogue_ids, crate::executor::unix_now_ms()),
        0
    );
    assert_eq!(proposal(&api, &rogue_ids[0]).state, ProposalState::Pending);
}

#[test]
fn work_paused_stops_autonomous_actions_and_grant_matching_and_announces_pause_in_snapshot() {
    let (_dir, api) = new_api();
    register_project(&api, ALPHA);
    let code = project_code(ALPHA);
    let target = ConversationTarget::Global;

    // Create a matching standing grant BEFORE the proposal so its proposal floor covers the card.
    call(
        &api,
        "grants.create",
        json!({
            "scope": {"kind": "project", "id": code},
            "kinds": ["task.propose"],
            "token_budget": 5000,
            "idempotency_key": "pause-grant-1",
        }),
    )
    .unwrap();

    api.store
        .update_orchestrator_settings(&orchestrator_store::SettingsPatch {
            autonomous_actions: Some(true),
            work_paused: Some(true),
            ..Default::default()
        })
        .unwrap();

    // 1. Snapshot tells every orchestrator that work assignment is paused.
    let snap = super::conversation_snapshot::build_snapshot_from(
        &api.store,
        &crate::api::project_root::FakeRoots::new(),
        &target,
        true,
        &api.config.load.read(std::time::Instant::now()),
        true,
        &[],
        None,
    );
    assert!(
        snap.contains("Work assignment: paused by the user"),
        "{snap}"
    );

    // 2. Autonomous actions do not execute while work is paused.
    let action = format!(
        "{{\"kind\": \"task.propose\", \"execution_target\": \"local\", \"project\": \"{code}\", \"objective\": \"Should not start while paused.\", \"agent\": \"codex\"}}"
    );
    let ids = turn(&api, "pause-turn-1", Opened::User, &action);
    let now_ms = crate::executor::unix_now_ms();
    assert_eq!(api.run_autonomous("pause-turn-1", &ids, now_ms), 0);
    assert_eq!(proposal(&api, &ids[0]).state, ProposalState::Pending);

    // 3. Standing-grant matching also stops while work is paused, leaving the card untried.
    let report = api.grant_matcher_tick(now_ms);
    assert_eq!(report.approved, 0);
    assert_eq!(report.tried, 0);
    assert_eq!(proposal(&api, &ids[0]).state, ProposalState::Pending);

    // 4. An already-approved autonomous proposal is deferred (not failed) while paused,
    // and executes once work resumes.
    let approved = api
        .store
        .approve_action_proposal(&ids[0], AUTONOMOUS_ACTOR)
        .unwrap();
    api.reconcile_actions();
    assert_eq!(proposal(&api, &approved.id).state, ProposalState::Approved);

    api.store
        .update_orchestrator_settings(&orchestrator_store::SettingsPatch {
            work_paused: Some(false),
            ..Default::default()
        })
        .unwrap();
    let resumed = api.grant_matcher_tick(now_ms);
    assert_eq!(resumed.reconciled, 1);
    assert_eq!(proposal(&api, &approved.id).state, ProposalState::Executed);
}
