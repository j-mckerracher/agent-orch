//! The authority model (DPES-1108 phase 5): which cards of a completed turn the orchestrator runs
//! on its own, and the bounds that keep the rest cards for the user. Every test drives an
//! in-process `DaemonApi` over a real store and calls the pass directly, as the matcher thread
//! does after a turn completes. No agent CLI is launched: the project roots do not exist.

use orchestrator_core::orchestrator_action::{parse_block, BlockScope, MAX_AUTONOMOUS_PER_TURN};
use orchestrator_core::question::MAX_REPLY_BYTES;
use orchestrator_core::task::{Session, SessionState, WaitReason};
use orchestrator_core::workstream::Workstream;
use orchestrator_store::{
    ConversationTarget, OriginKind, ProposalState, QuestionRaiser, ReplyKind, Store, TurnBlock,
    TurnPermission, TurnTrigger,
};

use super::actions::project_code;
use super::actions_task_tests::{
    chat_contract, failed_task, proposed_task_id, register_project, running_task, submit_queued,
    ALPHA,
};
use super::actions_tests::{call, new_api, proposal, resolve};
use super::authority::{AUTONOMOUS_ACTOR, WAKE_AUTONOMOUS_ACTOR};
use super::conversation_runtime::{level_may_act_unattended, offers_action_tool, TurnControl};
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
            Vec::new(),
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
    format!(
        r#"{{"kind": "workstream.create", "title": "{title}", "repositories": ["{}"]}}"#,
        project_code(ALPHA)
    )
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
        r#"{{"kind": "workstream.create", "ref": "w", "title": "Docs", "repositories": ["{code}"]}}, {{"kind": "objective.add", "workstream_ref": "w", "title": "Plan"}}, {}"#,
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

/// A Full turn runs its autonomous cards on its own, as a turn at any level does (DPES-1108
/// Section G). Its user-word cards still wait for the user: see `a_full_turns_user_word_cards_stay_pending`.
#[test]
fn a_full_user_turn_leaves_its_cards_for_the_user_and_runs_them_on_approval() {
    a_user_turn_runs_its_autonomous_cards_at(PermissionLevel::Full);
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

/// A report read over the turn's MCP server does not take the turn's authority away (DPES-1108
/// Section C): the turn's autonomous cards run on their own, as they do without the read, and the
/// report stays findings, not instructions.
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
    assert_eq!(run(&api, "user-1", &ids), 3, "{level:?}");
    for id in &ids {
        assert_eq!(state(&api, id), ProposalState::Executed, "{level:?} {id}");
    }
    let origin = api
        .store
        .task_origin(&proposed_task_id(&ids[2]))
        .unwrap()
        .unwrap();
    assert_eq!(origin.kind, OriginKind::UserTurn, "{level:?}");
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

/// Every level may run its autonomous cards on its own (DPES-1108 Section G): the level sets the
/// turn's permission, while the bounds that stay (user words, web content, cap, policy) are separate.
#[test]
fn only_restricted_and_auto_may_act_unattended() {
    for level in [
        PermissionLevel::Restricted,
        PermissionLevel::Extended,
        PermissionLevel::Auto,
        PermissionLevel::Full,
    ] {
        assert!(level_may_act_unattended(level), "{level:?}");
    }
}

/// Revise, merge, remove and hold need the user's word, whatever the turn. At Full they still
/// wait for the user, as they do at Restricted.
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
            r#"{{"kind": "task.revise", "task_id": "{task}", "added_intent": "More."}}, {{"kind": "decision.hold", "task_id": "{task}", "until": "2099-01-01"}}, {{"kind": "project.remove", "project": "{code}"}}"#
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

/// A wake turn and a relay of an agent's report have the user's authority (DPES-1108 Section C):
/// each runs its autonomous cards on its own, a task among them, and cites its turn as the origin.
#[test]
fn a_wake_or_relay_turn_acts_on_existing_work_and_never_creates_a_task() {
    for (opened, turn_id, approver, origin) in [
        (
            Opened::Wake,
            "wake-1",
            WAKE_AUTONOMOUS_ACTOR,
            OriginKind::WakeTurn,
        ),
        (
            Opened::Relay,
            "relay-1",
            AUTONOMOUS_ACTOR,
            OriginKind::UserTurn,
        ),
    ] {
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
        assert_eq!(run(&api, turn_id, &ids), 3, "{turn_id}");
        for id in &ids {
            assert_eq!(state(&api, id), ProposalState::Executed, "{turn_id} {id}");
        }
        assert_eq!(
            api.store.proposal_approver(&ids[0]).unwrap().as_deref(),
            Some(approver),
            "{turn_id}"
        );
        let task_origin = api
            .store
            .task_origin(&proposed_task_id(&ids[0]))
            .unwrap()
            .unwrap();
        assert_eq!(task_origin.kind, origin, "{turn_id}");
    }
}

/// The restart path holds the same line for a wake turn: a task card the wake made, approved as the
/// wake, runs when the restart finishes it, and cites the wake turn as its origin (DPES-1108 C).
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
        .approve_action_proposal(&ids[0], WAKE_AUTONOMOUS_ACTOR)
        .unwrap();
    api.reconcile_actions();
    let stored = proposal(&api, &ids[0]);
    assert_eq!(stored.state, ProposalState::Executed, "{stored:?}");
    let origin = api
        .store
        .task_origin(&proposed_task_id(&ids[0]))
        .unwrap()
        .unwrap();
    assert_eq!(origin.kind, OriginKind::WakeTurn);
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
    register_project(&api, ALPHA);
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
    // The earlier turn ran with web content read, so its card stays pending for the later turn to match.
    let earlier = turn(&api, "wake-1", Opened::Wake, &workstream("Docs"));
    api.store.mark_turn_read_web("wake-1").unwrap();
    assert_eq!(run(&api, "wake-1", &earlier), 0);
    assert_eq!(state(&api, &earlier[0]), ProposalState::Pending);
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
            propose_task(&code, "Default delivery.", "PullRequest")
        ),
    );
    assert_eq!(run(&api, "user-1", &ids), 1);
    let approved = super::actions_tests::resolve(&api, &ids[1], "approve", "pr-default").unwrap();
    assert_eq!(approved["proposal"]["state"], "executed", "{approved}");
    let departed = api
        .store
        .task_overrides(&proposed_task_id(&ids[0]))
        .unwrap();
    assert_eq!(departed.len(), 1);
    assert_eq!(departed[0].field, "delivery");
    assert_eq!(departed[0].project_default, "PullRequest");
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
fn waiting_task(api: &DaemonApi, key: &str, adapter: &str) -> String {
    let id = running_task(api, key);
    api.store
        .add_session(
            &id,
            &Session {
                id: "session-1".into(),
                attempt_id: "attempt-1".into(),
                adapter: adapter.into(),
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

    let task = waiting_task(&api, "waiting-1", "codex");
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
    let asked = waiting_task(&api, "waiting-2", "codex");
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

/// A finished task reopens when its saved agent can resume at the task's level.
#[test]
fn tasks_message_reopens_a_finished_task_unless_its_agent_cannot_resume() {
    for (adapter, next_state) in [("codex", TaskState::Waiting), ("pi", TaskState::Failed)] {
        let (_directory, api) = new_api();
        register_project(&api, ALPHA);
        let task = waiting_task(&api, "finished-1", adapter);
        api.store
            .record_agent_session_id(&task, "session-1", "abc-123")
            .unwrap();
        api.store.fail_waiting_task(&task, "gone").unwrap();
        let message = call(
            &api,
            "tasks.message",
            json!({"task_id": task, "text": "Add a test.", "idempotency_key": "f-1"}),
        );
        if adapter == "codex" {
            assert_eq!(message.unwrap(), json!({"task_id": task, "queued": true}));
        } else {
            assert_eq!(message, Err(RpcError::Conflict));
        }
        assert_eq!(api.store.get(&task).unwrap().state, next_state);
    }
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
    register_project(&api, ALPHA);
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
    api.store
        .add_workstream_repository(ws, 1, ALPHA, "user")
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
                Vec::new(),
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
            Vec::new(),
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

    // Under "always decide and log" the same over-cap task is refused back to its coordinator
    // with the reason, so it never waits in the user's review.
    always_decide(&api);
    let decide_turn = "ws-wake-06-over-decide";
    begin_conversation_turn_in(&api, &ws_target, decide_turn, TurnTrigger::Wake);
    let held = format!(
        "```mcao-actions\n{{\"mcao_actions\": 1, \"actions\": [{{\"kind\": \"task.propose\", \"execution_target\": \"local\", \"project\": \"{code}\", \"workstream_id\": \"{ws}\", \"objective\": \"Goal 06 over cap again.\", \"agent\": \"codex\", \"request\": \"{req_id}\"}}]}}\n```"
    );
    let block = parse_block(&held, BlockScope::Workstream(ws)).unwrap();
    let decide_ids = api
        .store
        .complete_conversation_turn(decide_turn, TurnBlock::Accepted(block))
        .unwrap()
        .unwrap();
    assert_eq!(
        api.run_autonomous(decide_turn, &decide_ids, crate::executor::unix_now_ms()),
        0
    );
    assert_refused_back(&api, &decide_ids[0], "routed request already started");

    // 4. Unrequested work on a wake turn now runs with the user's authority (recorded as wake_turn
    //    origin and wake actor), unless the turn read web content.
    let rogue_turn = "ws-wake-06-rogue";
    api.store
        .begin_conversation_turn_as(
            &ws_target,
            rogue_turn,
            "wake",
            "test-runtime",
            "1.0.0",
            TurnTrigger::Wake,
            Vec::new(),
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
        1
    );
    assert_eq!(proposal(&api, &rogue_ids[0]).state, ProposalState::Executed);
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

/// A wake turn has the user's authority: its task runs on its own at Auto, Extended and Full, is
/// approved as the wake, and cites the wake turn as its origin (DPES-1108 Sections C and G).
#[test]
fn a_wake_turn_runs_its_task_on_its_own_at_auto_extended_and_full() {
    for level in [
        PermissionLevel::Auto,
        PermissionLevel::Extended,
        PermissionLevel::Full,
    ] {
        let (_directory, api) = new_api();
        register_project(&api, ALPHA);
        let code = project_code(ALPHA);
        let ids = turn_at(
            &api,
            "wake-1",
            Opened::Wake,
            level,
            &propose_task(&code, "New work.", "LocalReview"),
        );
        assert_eq!(run(&api, "wake-1", &ids), 1, "{level:?}");
        assert_eq!(state(&api, &ids[0]), ProposalState::Executed, "{level:?}");
        assert_eq!(
            api.store.proposal_approver(&ids[0]).unwrap().as_deref(),
            Some(WAKE_AUTONOMOUS_ACTOR),
            "{level:?}"
        );
        let origin = api
            .store
            .task_origin(&proposed_task_id(&ids[0]))
            .unwrap()
            .unwrap();
        assert_eq!(origin.kind, OriginKind::WakeTurn, "{level:?}");
        assert_eq!(origin.origin_ref, "wake-1", "{level:?}");
    }
}

/// A wake or a Full turn that fetched web content acts on nothing on its own, at any level, and
/// its cards stay pending (DPES-1108 Sections C and G).
#[test]
fn a_wake_or_full_turn_that_fetched_the_web_acts_on_nothing() {
    for (opened, turn_id, level) in [
        (Opened::Wake, "wake-1", PermissionLevel::Auto),
        (Opened::User, "full-1", PermissionLevel::Full),
    ] {
        let (_directory, api) = new_api();
        register_project(&api, ALPHA);
        let code = project_code(ALPHA);
        begin_turn_at(&api, turn_id, opened, level);
        api.store.mark_turn_read_web(turn_id).unwrap();
        let ids = complete_turn(
            &api,
            turn_id,
            &propose_task(&code, "New work.", "LocalReview"),
        );
        assert_eq!(run(&api, turn_id, &ids), 0, "{turn_id}");
        assert_eq!(state(&api, &ids[0]), ProposalState::Pending, "{turn_id}");
    }
}

/// The notice a wake would give for a failed `task_id`, from the task's stored facts.
fn failed_notice(api: &DaemonApi, task_id: &str) -> String {
    let facts = api.store.task_wake_facts(task_id).unwrap();
    let event = orchestrator_store::StreamEvent {
        sequence: 1,
        task_id: task_id.to_owned(),
        session_id: None,
        kind: "task.transition".into(),
        payload: json!({"state": "Failed"}),
        created_at: "2026-12-17 20:03:00".into(),
    };
    super::wake_events::classify(&event, facts.as_ref())
        .unwrap()
        .notice
}

/// A task a wake turn starts was asked for by no one: the wake's brief is the daemon's text, so the
/// task records no request and its notices never say what the user asked. A task a user turn
/// starts keeps the user's words (DPES-1106).
#[test]
fn a_task_a_wake_turn_starts_records_no_user_request() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    let code = project_code(ALPHA);
    let woke = turn_at(
        &api,
        "wake-1",
        Opened::Wake,
        PermissionLevel::Auto,
        &propose_task(&code, "Diagnose dispatch failures.", "LocalReview"),
    );
    assert_eq!(run(&api, "wake-1", &woke), 1);
    let woke_task = proposed_task_id(&woke[0]);
    let task = call(&api, "tasks.get", json!({"task_id": woke_task})).unwrap();
    assert_eq!(task["request_text"], Value::Null, "{task}");
    let notice = failed_notice(&api, &woke_task);
    assert!(!notice.contains("the user asked"), "{notice}");

    let asked = turn_at(
        &api,
        "user-1",
        Opened::User,
        PermissionLevel::Auto,
        &propose_task(&code, "Write the docs.", "LocalReview"),
    );
    assert_eq!(run(&api, "user-1", &asked), 1);
    let asked_task = proposed_task_id(&asked[0]);
    let task = call(&api, "tasks.get", json!({"task_id": asked_task})).unwrap();
    assert_eq!(task["request_text"], WORDS, "{task}");
    let notice = failed_notice(&api, &asked_task);
    assert!(
        notice.ends_with(&format!("(Write the docs.; the user asked: {WORDS}) failed.")),
        "{notice}"
    );
}

/// The turn cap and the unattended task policy hold for a wake turn: at most
/// `MAX_AUTONOMOUS_PER_TURN` of its cards run, and a pull-request task stays a card.
#[test]
fn a_wake_turn_keeps_the_turn_cap_and_the_pull_request_card() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    let code = project_code(ALPHA);
    let cards = (0..=MAX_AUTONOMOUS_PER_TURN)
        .map(|n| workstream(&format!("Work {n}")))
        .collect::<Vec<_>>()
        .join(", ");
    let ids = turn(&api, "wake-1", Opened::Wake, &cards);
    assert_eq!(run(&api, "wake-1", &ids), MAX_AUTONOMOUS_PER_TURN);
    assert_eq!(state(&api, ids.last().unwrap()), ProposalState::Pending);

    let ids = turn(
        &api,
        "wake-2",
        Opened::Wake,
        &propose_task(&code, "Open a pull request.", "PullRequest"),
    );
    assert_eq!(run(&api, "wake-2", &ids), 0);
    assert_eq!(state(&api, &ids[0]), ProposalState::Pending);
}

fn always_decide(api: &DaemonApi) {
    api.store
        .update_orchestrator_settings(&orchestrator_store::SettingsPatch {
            question_stance: Some(orchestrator_core::question::QuestionStance::AlwaysDecide),
            ..orchestrator_store::SettingsPatch::default()
        })
        .unwrap();
}

/// Begins a turn of `target` at Restricted, as the runtime does before the reply.
fn begin_conversation_turn_in(
    api: &DaemonApi,
    target: &ConversationTarget,
    id: &str,
    trigger: TurnTrigger,
) {
    api.store
        .begin_conversation_turn_as(
            target,
            id,
            WORDS,
            "test-runtime",
            "1.0.0",
            trigger,
            Vec::new(),
        )
        .unwrap();
    api.store
        .record_conversation_turn_permission(
            id,
            TurnPermission {
                level: PermissionLevel::Restricted,
                profile: "test-profile".into(),
            },
        )
        .unwrap();
}

/// The card failed back to its orchestrator under "always decide and log", with words that name
/// why, and is not pending for the user.
fn assert_refused_back(api: &DaemonApi, id: &str, why: &str) {
    let refused = proposal(api, id);
    assert_eq!(refused.state, ProposalState::Failed, "{refused:?}");
    assert_eq!(
        refused.error_code.as_deref(),
        Some("action_denied"),
        "{refused:?}"
    );
    assert_eq!(
        refused.denial.as_deref(),
        Some("always_decide_refused"),
        "{refused:?}"
    );
    assert!(
        refused
            .error_detail
            .as_deref()
            .unwrap_or_default()
            .contains(why),
        "{refused:?}"
    );
}

/// Under "always decide and log" unrun cards that do not need the user's word are refused back;
/// `task.revise` and workstream archival remain pending for the user.
#[test]
fn always_decide_refuses_unrun_cards_except_those_needing_the_users_word() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    let code = project_code(ALPHA);
    always_decide(&api);
    let task = submit_queued(&api, "queued-1", "Queued work.");
    let ws_id = api
        .store
        .create_workstream(
            &orchestrator_core::workstream::Workstream::new(
                "ws-retire",
                "Retire me",
                "Stale stream",
            )
            .unwrap(),
            "user",
        )
        .unwrap()
        .id;
    let cards = (0..=MAX_AUTONOMOUS_PER_TURN)
        .map(|n| workstream(&format!("Work {n}")))
        .chain(std::iter::once(format!(
            r#"{{"kind": "decision.ask", "task_id": "{task}", "question": "Merge the finished branch into main?"}}"#
        )))
        .collect::<Vec<_>>()
        .join(", ");
    let capped = turn(&api, "user-1", Opened::User, &cards);
    assert_eq!(run(&api, "user-1", &capped), MAX_AUTONOMOUS_PER_TURN);
    assert_refused_back(&api, &capped[MAX_AUTONOMOUS_PER_TURN], "later reply");
    assert_refused_back(&api, capped.last().unwrap(), "later reply");

    let ids = turn(
        &api,
        "wake-1",
        Opened::Wake,
        &format!(
            r#"{{"kind": "task.revise", "task_id": "{task}", "added_intent": "Also cover the edge cases."}}, {}, {{"kind": "workstream.update", "workstream_id": "{ws_id}", "expected_revision": 1, "state": "archived"}}"#,
            propose_task(&code, "Open a pull request.", "PullRequest")
        ),
    );
    assert_eq!(run(&api, "wake-1", &ids), 0);
    assert_eq!(state(&api, &ids[0]), ProposalState::Pending);
    assert_refused_back(&api, &ids[1], "pull-request");
    assert_eq!(state(&api, &ids[2]), ProposalState::Pending);
    // Archiving waits for the user, and has not executed.
    assert_eq!(
        api.store.get_workstream(&ws_id).unwrap().state,
        orchestrator_core::workstream::WorkstreamState::Active
    );

    let web_ids = turn(&api, "web-1", Opened::User, &workstream("After web"));
    api.store.mark_turn_read_web("web-1").unwrap();
    assert_eq!(run(&api, "web-1", &web_ids), 0);
    assert_refused_back(&api, &web_ids[0], "web content");

    let pending = api.store.pending_action_proposals(10).unwrap();
    assert_eq!(pending.len(), 2, "{pending:?}");
}

#[test]
fn always_decide_keeps_user_word_cards_for_review_and_approval() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    always_decide(&api);
    let code = project_code(ALPHA);
    let ids = turn(
        &api,
        "user-word",
        Opened::User,
        &format!(
            r#"{{"kind":"memory.set","document":"shared","key":"pr-size","text":"Keep pull requests small."}}, {{"kind":"project.remove","project":"{code}"}}"#
        ),
    );
    assert_eq!(run(&api, "user-word", &ids), 0);
    let pending = call(&api, "actions.pending", json!({})).unwrap();
    for id in &ids {
        assert_eq!(state(&api, id), ProposalState::Pending);
        assert!(
            pending["proposals"]
                .as_array()
                .unwrap()
                .iter()
                .any(|card| card["id"] == *id),
            "{pending}"
        );
    }

    for (index, id) in ids.iter().enumerate() {
        let result = resolve(&api, id, "approve", &format!("user-word-{index}")).unwrap();
        assert_eq!(result["proposal"]["state"], "executed", "{result}");
        assert_eq!(
            api.store.proposal_approver(id).unwrap().as_deref(),
            Some("user")
        );
    }
    let memory = call(
        &api,
        "memory.list",
        json!({"kind":"preference","scope":"global"}),
    )
    .unwrap();
    assert!(
        memory["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["key"] == "pr-size" && entry["text"] == "Keep pull requests small."),
        "{memory}"
    );
    assert!(api.store.project_is_archived(ALPHA).unwrap());
}

#[test]
fn always_decide_keeps_user_word_cards_when_paused_disabled_or_untrusted() {
    for (autonomous_actions, work_paused, web) in [
        (false, false, false),
        (true, true, false),
        (true, false, true),
    ] {
        let (_directory, api) = new_api();
        register_project(&api, ALPHA);
        api.store
            .update_orchestrator_settings(&orchestrator_store::SettingsPatch {
                autonomous_actions: Some(autonomous_actions),
                work_paused: Some(work_paused),
                question_stance: Some(orchestrator_core::question::QuestionStance::AlwaysDecide),
                ..orchestrator_store::SettingsPatch::default()
            })
            .unwrap();
        let code = project_code(ALPHA);
        let ids = turn(
            &api,
            "blocked-user-word",
            Opened::User,
            &format!(
                r#"{{"kind":"memory.set","document":"shared","key":"pr-size","text":"Keep pull requests small."}}, {{"kind":"project.remove","project":"{code}"}}"#
            ),
        );
        if web {
            api.store.mark_turn_read_web("blocked-user-word").unwrap();
        }
        assert_eq!(run(&api, "blocked-user-word", &ids), 0);
        for id in &ids {
            assert_eq!(
                state(&api, id),
                ProposalState::Pending,
                "{autonomous_actions} {work_paused} {web}"
            );
        }
    }
}

#[test]
fn always_decide_snapshot_describes_review_and_refusal_even_when_paused() {
    let (_directory, api) = new_api();
    always_decide(&api);
    for paused in [false, true] {
        api.store
            .update_orchestrator_settings(&orchestrator_store::SettingsPatch {
                work_paused: Some(paused),
                ..orchestrator_store::SettingsPatch::default()
            })
            .unwrap();
        let snap = super::conversation_snapshot::build_snapshot_from(
            &api.store,
            &crate::api::project_root::FakeRoots::new(),
            &ConversationTarget::Global,
            true,
            &api.config.load.read(std::time::Instant::now()),
            &[],
            None,
        );
        assert!(
            snap.contains("Cards needing the user's word and their prerequisites wait in Review"),
            "{snap}"
        );
        assert!(
            snap.contains("Other cards that cannot run on their own are refused back"),
            "{snap}"
        );
    }
}

#[test]
fn always_decide_preserves_user_word_prerequisites_in_each_refusal_path() {
    for path in ["disabled", "paused", "web", "cap", "sweep"] {
        let (_directory, api) = new_api();
        register_project(&api, ALPHA);
        always_decide(&api);
        api.store
            .update_orchestrator_settings(&orchestrator_store::SettingsPatch {
                autonomous_actions: Some(path != "disabled"),
                work_paused: Some(path == "paused"),
                ..orchestrator_store::SettingsPatch::default()
            })
            .unwrap();
        let mut actions = if path == "cap" {
            (0..MAX_AUTONOMOUS_PER_TURN)
                .map(|n| workstream(&format!("Other {n}")))
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        actions.push(format!(
            r#"{{"kind":"workstream.create","ref":"w","title":"Docs","repositories":["{}"]}}"#,
            project_code(ALPHA)
        ));
        actions.push(r#"{"kind":"knowledge.set","workstream_ref":"w","document":"instructions","key":"rules","title":"Rules","summary":"Rules.","body":"Follow the rules."}"#.into());
        let ids = turn(&api, "prerequisites", Opened::User, &actions.join(", "));
        let parent = &ids[ids.len() - 2];
        let child = ids.last().unwrap();
        assert_eq!(
            proposal(&api, child).depends_on.as_deref(),
            Some(parent.as_str())
        );
        if path == "web" {
            api.store.mark_turn_read_web("prerequisites").unwrap();
        }
        if path != "sweep" {
            run(&api, "prerequisites", &ids);
        }
        api.refuse_pending_proposals_for_always_decide();
        assert_eq!(state(&api, parent), ProposalState::Pending, "{path}");
        assert_eq!(state(&api, child), ProposalState::Pending, "{path}");
    }
}

#[test]
fn always_decide_sweep_refuses_legacy_unparseable_route() {
    use sqlx::Connection;

    let (directory, api) = new_api();
    let ids = turn(
        &api,
        "legacy-route",
        Opened::User,
        r#"{"kind":"coordinator.route","workstream_id":"ws-legacy","work":"Fix the export."}"#,
    );
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let url = format!("sqlite://{}", directory.path().join("store.sqlite").display());
        let mut connection = sqlx::SqliteConnection::connect(&url).await.unwrap();
        let mut transaction = connection.begin().await.unwrap();
        sqlx::query("DROP TRIGGER action_proposals_fixed_parameters")
            .execute(&mut *transaction).await.unwrap();
        sqlx::query("UPDATE action_proposals SET params_json = ? WHERE id = ?")
            .bind(r#"{"kind":"coordinator.route","project":"p-12345678","work":"Fix the export."}"#)
            .bind(&ids[0]).execute(&mut *transaction).await.unwrap();
        sqlx::query("CREATE TRIGGER action_proposals_fixed_parameters BEFORE UPDATE OF id, scope, turn_id, idx, kind, params_json, digest, subject, depends_on, created_at ON action_proposals BEGIN SELECT RAISE(ABORT, 'action proposal parameters never change'); END")
            .execute(&mut *transaction).await.unwrap();
        transaction.commit().await.unwrap();
    });
    always_decide(&api);
    api.refuse_pending_proposals_for_always_decide();
    assert_refused_back(&api, &ids[0], "Always decide and log");
}

#[test]
fn always_decide_web_turn_cannot_use_grant_to_add_repository() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    let workstream = api
        .store
        .create_workstream(
            &Workstream::new("ws-grant", "Grant", "Test").unwrap(),
            "user",
        )
        .unwrap()
        .id;
    always_decide(&api);
    call(
        &api,
        "grants.create",
        json!({
            "scope": {"kind":"workstream", "id":workstream},
            "kinds":["workstream.add_repository"],
            "token_budget":5000,
            "idempotency_key":"web-grant"
        }),
    )
    .unwrap();
    let ids = turn(
        &api,
        "web-grant",
        Opened::User,
        &json!({
            "kind":"workstream.add_repository",
            "workstream_id":workstream,
            "project":project_code(ALPHA),
            "expected_revision":1
        })
        .to_string(),
    );
    api.store.mark_turn_read_web("web-grant").unwrap();
    assert_eq!(run(&api, "web-grant", &ids), 0);
    assert_eq!(
        api.grant_matcher_tick(crate::executor::unix_now_ms())
            .approved,
        0
    );
    assert_eq!(state(&api, &ids[0]), ProposalState::Pending);
    assert!(api
        .store
        .get_workstream(&workstream)
        .unwrap()
        .repositories
        .is_empty());
}

#[test]
fn switching_to_always_decide_sweeps_questions_but_keeps_user_word_cards() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    let code = project_code(ALPHA);
    let task = submit_queued(&api, "sweep-task", "Queued work.");
    let ids = turn(
        &api,
        "before-switch",
        Opened::User,
        &format!(
            r#"{{"kind":"memory.set","document":"shared","key":"pr-size","text":"Keep pull requests small."}}, {{"kind":"project.remove","project":"{code}"}}, {{"kind":"decision.ask","task_id":"{task}","question":"Which cache layer?"}}"#
        ),
    );
    call(
        &api,
        "settings.set",
        json!({
            "idempotency_key":"switch-user-word",
            "question_stance":"always_decide"
        }),
    )
    .unwrap();
    assert_eq!(state(&api, &ids[0]), ProposalState::Pending);
    assert_eq!(state(&api, &ids[1]), ProposalState::Pending);
    assert_refused_back(&api, &ids[2], "Always decide and log");
}

/// Under "always decide and log" a standing grant still gets its try at a card the pass leaves,
/// before the card is refused back, so a task past the turn cap that a grant covers still runs.
#[test]
fn always_decide_lets_a_standing_grant_take_a_card_before_refusing_it() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    let code = project_code(ALPHA);
    always_decide(&api);
    call(
        &api,
        "grants.create",
        json!({
            "scope": {"kind": "project", "id": code},
            "kinds": ["task.propose"],
            "token_budget": 5000,
            "idempotency_key": "decide-grant-1",
        }),
    )
    .unwrap();
    let cards = (0..MAX_AUTONOMOUS_PER_TURN)
        .map(|n| workstream(&format!("Work {n}")))
        .chain(std::iter::once(propose_task(
            &code,
            "Write the docs.",
            "LocalReview",
        )))
        .collect::<Vec<_>>()
        .join(", ");
    let ids = turn(&api, "user-1", Opened::User, &cards);
    assert_eq!(run(&api, "user-1", &ids), MAX_AUTONOMOUS_PER_TURN);
    let task_card = ids.last().unwrap();
    let approver = api.store.proposal_approver(task_card).unwrap();
    assert!(
        approver
            .as_deref()
            .is_some_and(|actor| actor.starts_with("grant:")),
        "{approver:?} {:?}",
        proposal(&api, task_card)
    );
}

/// Under "always decide and log" every orchestrator `decision.ask` is refused with its code and
/// reason, so no question reaches the user's review queue (DPES-1108 G).
#[test]
fn always_decide_refuses_every_orchestrator_question() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    api.store
        .update_orchestrator_settings(&orchestrator_store::SettingsPatch {
            question_stance: Some(orchestrator_core::question::QuestionStance::AlwaysDecide),
            ..orchestrator_store::SettingsPatch::default()
        })
        .unwrap();
    let task = submit_queued(&api, "queued-1", "Queued work.");
    let ids = turn(
        &api,
        "user-1",
        Opened::User,
        &format!(
            r#"{{"kind": "decision.ask", "task_id": "{task}", "question": "Which cache layer should it use?"}}, {{"kind": "decision.ask", "task_id": "{task}", "question": "Merge the finished branch into main?"}}"#
        ),
    );
    assert_eq!(run(&api, "user-1", &ids), 2);
    for id in &ids {
        let refused = proposal(&api, id);
        assert_eq!(refused.state, ProposalState::Failed, "{refused:?}");
        assert_eq!(refused.error_code.as_deref(), Some("always_decide_refused"));
        assert!(
            refused
                .error_detail
                .as_deref()
                .unwrap_or_default()
                .contains("Always decide and log"),
            "{refused:?}"
        );
    }
    let review = api
        .store
        .open_questions_for_routing(orchestrator_core::question::QuestionRouting::User)
        .unwrap();
    assert!(review.is_empty(), "{review:?}");
}

/// Under "always decide and log", turning autonomous actions off or pausing work still refuses new
/// proposals back instead of leaving them pending in Review, and saving always_decide sweeps
/// pre-existing pending proposals without executing them.
#[test]
fn always_decide_refuses_when_autonomous_off_paused_or_preexisting_pending() {
    for (autonomous_actions, work_paused) in [(false, false), (true, true)] {
        let (_directory, api) = new_api();
        register_project(&api, ALPHA);
        api.store
            .update_orchestrator_settings(&orchestrator_store::SettingsPatch {
                autonomous_actions: Some(autonomous_actions),
                work_paused: Some(work_paused),
                question_stance: Some(orchestrator_core::question::QuestionStance::AlwaysDecide),
                ..orchestrator_store::SettingsPatch::default()
            })
            .unwrap();
        let ids = turn(&api, "user-1", Opened::User, &workstream("Blocked"));
        assert_eq!(run(&api, "user-1", &ids), 0);
        assert_refused_back(&api, &ids[0], "Always decide and log");
        assert!(api.store.pending_action_proposals(50).unwrap().is_empty());
    }

    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    let ids = turn(&api, "user-old", Opened::User, &workstream("Preexisting"));
    assert_eq!(proposal(&api, &ids[0]).state, ProposalState::Pending);
    call(
        &api,
        "settings.set",
        json!({
            "idempotency_key": "sweep-always-decide",
            "question_stance": "always_decide",
        }),
    )
    .unwrap();
    assert_refused_back(&api, &ids[0], "Always decide and log");
    assert!(api.store.pending_action_proposals(50).unwrap().is_empty());
}

/// The orchestrator cancels a task on its own, from a wake and at Full alike: a cancel only stops
/// work, which a retry restarts.
#[test]
fn a_cancel_runs_on_its_own_for_a_wake_and_at_full() {
    for (opened, turn_id, level) in [
        (Opened::Wake, "wake-1", PermissionLevel::Auto),
        (Opened::User, "full-1", PermissionLevel::Full),
    ] {
        let (_directory, api) = new_api();
        register_project(&api, ALPHA);
        let task = submit_queued(&api, "queued-1", "Queued work.");
        let ids = turn_at(
            &api,
            turn_id,
            opened,
            level,
            &format!(r#"{{"kind": "task.cancel", "task_id": "{task}"}}"#),
        );
        assert_eq!(run(&api, turn_id, &ids), 1, "{turn_id}");
        assert_eq!(state(&api, &ids[0]), ProposalState::Executed, "{turn_id}");
        assert_eq!(
            api.store.get(&task).unwrap().state,
            TaskState::Cancelled,
            "{turn_id}"
        );
    }
}

/// A wake that read an agent's report keeps its authority: its task still runs on its own (DPES-1108
/// Section C), because reading a report takes no authority away.
#[test]
fn a_wake_that_read_a_report_still_acts_on_its_own() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    let code = project_code(ALPHA);
    begin_turn_at(&api, "wake-1", Opened::Wake, PermissionLevel::Auto);
    api.store.mark_turn_read_report("wake-1").unwrap();
    let ids = complete_turn(
        &api,
        "wake-1",
        &propose_task(&code, "New work.", "LocalReview"),
    );
    assert_eq!(run(&api, "wake-1", &ids), 1);
    assert_eq!(state(&api, &ids[0]), ProposalState::Executed);
}

/// A second repository, which the workstream declares in the tests that need one.
const BETA: &str = "/private/canary-root/beta";

/// A workstream that declares BETA. Work in ALPHA, which it does not declare, is for the person.
fn workstream_declaring_beta(api: &DaemonApi) -> String {
    register_project(api, ALPHA);
    register_project(api, BETA);
    api.store
        .create_workstream(&Workstream::new("ws-docs", "Docs", "").unwrap(), "user")
        .unwrap();
    api.store
        .add_workstream_repository("ws-docs", 1, BETA, "user")
        .unwrap();
    "ws-docs".to_owned()
}

/// A task proposal in workstream `workstream`, for the project at `root`.
fn workstream_task(workstream: &str, root: &str, objective: &str) -> String {
    format!(
        r#"{{"kind": "task.propose", "execution_target": "local", "project": "{}", "workstream_id": "{workstream}", "objective": "{objective}", "agent": "codex"}}"#,
        project_code(root)
    )
}

/// The actions of a block that workstream `workstream`'s turn `turn` completes with, in block order.
/// The turn is begun by [`begin_conversation_turn_in`]. Returns the proposal ids.
fn complete_workstream_turn(
    api: &DaemonApi,
    workstream: &str,
    turn: &str,
    actions: &str,
) -> Vec<String> {
    let held = format!("```mcao-actions\n{{\"mcao_actions\": 1, \"actions\": [{actions}]}}\n```");
    let block = parse_block(&held, BlockScope::Workstream(workstream)).unwrap();
    api.store
        .complete_conversation_turn(turn, TurnBlock::Accepted(block))
        .unwrap()
        .expect("the turn is open")
}

/// The card `id` as the app reads it in its pending list.
fn pending_card(api: &DaemonApi, id: &str) -> Value {
    let page = call(api, "actions.pending", json!({})).unwrap();
    page["proposals"]
        .as_array()
        .unwrap()
        .iter()
        .find(|card| card["id"] == id)
        .cloned()
        .unwrap_or_else(|| panic!("{id} is not pending: {page}"))
}

/// A queued task in `project`, stored as the chat envelope fixes it.
fn queued_task_in(api: &DaemonApi, project: &str, id: &str) -> String {
    let mut contract = chat_contract(id, "Work in another repository.");
    contract.project_id = project.to_owned();
    api.store
        .create(&contract, &crate::base_resolver::test_assignment(&contract))
        .unwrap();
    id.to_owned()
}

/// A workstream conversation's task in a repository the workstream does not declare stays a card
/// with the reason the person needs. The same task in a declared repository runs on its own.
#[test]
fn a_workstream_task_outside_its_declared_repositories_stays_a_card() {
    let (_directory, api) = new_api();
    let workstream = workstream_declaring_beta(&api);
    begin_conversation_turn_in(
        &api,
        &ConversationTarget::Workstream(workstream.clone()),
        "ws-1",
        TurnTrigger::User,
    );
    let ids = complete_workstream_turn(
        &api,
        &workstream,
        "ws-1",
        &format!(
            "{}, {}",
            workstream_task(&workstream, ALPHA, "Outside the declared repositories."),
            workstream_task(&workstream, BETA, "Inside the declared repository."),
        ),
    );

    assert_eq!(run(&api, "ws-1", &ids), 1);
    assert_eq!(state(&api, &ids[0]), ProposalState::Pending);
    assert_eq!(state(&api, &ids[1]), ProposalState::Executed);
    assert_eq!(
        pending_card(&api, &ids[0])["card_reason_code"],
        "undeclared_repository"
    );
    assert_eq!(
        pending_card(&api, &ids[0])["undeclared_repository"],
        json!({
            "workstream_id": workstream,
            "workstream_title": "Docs",
            "workstream_revision": 2,
            "project_code": project_code(ALPHA),
            "project_name": "alpha",
        })
    );
}

/// A workstream conversation's retry of a task in an undeclared repository, and its link of such a
/// task into the workstream, stay cards. The link of a task in a declared repository runs on its
/// own.
#[test]
fn a_retry_or_link_outside_the_declared_repositories_stays_a_card_and_a_declared_link_runs() {
    let (_directory, api) = new_api();
    let workstream = workstream_declaring_beta(&api);
    let failed = failed_task(&api, "k-failed");
    let loose = submit_queued(&api, "k-loose", "Not linked yet.");
    let in_beta = queued_task_in(&api, BETA, "t-beta");
    api.store.link_task(&workstream, &failed, None).unwrap();
    begin_conversation_turn_in(
        &api,
        &ConversationTarget::Workstream(workstream.clone()),
        "ws-2",
        TurnTrigger::User,
    );
    let ids = complete_workstream_turn(
        &api,
        &workstream,
        "ws-2",
        &format!(
            r#"{{"kind": "task.retry", "task_id": "{failed}"}}, {{"kind": "workstream.link_task", "workstream_id": "{workstream}", "task_id": "{loose}"}}, {{"kind": "workstream.link_task", "workstream_id": "{workstream}", "task_id": "{in_beta}"}}"#
        ),
    );

    assert_eq!(run(&api, "ws-2", &ids), 1);
    for card in &ids[..2] {
        assert_eq!(state(&api, card), ProposalState::Pending);
        assert_eq!(
            pending_card(&api, card)["card_reason_code"],
            "undeclared_repository"
        );
    }
    assert_eq!(state(&api, &ids[2]), ProposalState::Executed);
}

/// A global task that names a workstream follows that workstream's declarations, as its own card
/// would. A global task that names none runs as it always did.
#[test]
fn a_global_task_naming_a_workstream_follows_its_declarations_and_one_naming_none_runs() {
    let (_directory, api) = new_api();
    let workstream = workstream_declaring_beta(&api);
    let ids = turn(
        &api,
        "g-1",
        Opened::User,
        &format!(
            "{}, {}, {}",
            workstream_task(&workstream, ALPHA, "Outside the declared repositories."),
            workstream_task(&workstream, BETA, "Inside the declared repository."),
            propose_task(
                &project_code(ALPHA),
                "Named by no workstream.",
                "LocalReview"
            ),
        ),
    );

    assert_eq!(run(&api, "g-1", &ids), 2);
    assert_eq!(state(&api, &ids[0]), ProposalState::Pending);
    assert_eq!(
        pending_card(&api, &ids[0])["card_reason_code"],
        "undeclared_repository"
    );
    assert_eq!(state(&api, &ids[1]), ProposalState::Executed);
    assert_eq!(state(&api, &ids[2]), ProposalState::Executed);
}

/// A global task whose `workstream_ref` names a create in the same block follows the declarations
/// that create made, once it has run.
#[test]
fn a_global_task_by_ref_follows_the_declarations_of_the_create_it_depends_on() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    register_project(&api, BETA);
    let (code_alpha, code_beta) = (project_code(ALPHA), project_code(BETA));
    let ids = turn(
        &api,
        "g-2",
        Opened::User,
        &format!(
            r#"{{"kind": "workstream.create", "ref": "a", "title": "Beta docs", "repositories": ["{code_beta}"]}}, {{"kind": "task.propose", "execution_target": "local", "project": "{code_alpha}", "workstream_ref": "a", "objective": "Outside the declared repositories.", "agent": "codex"}}, {{"kind": "workstream.create", "ref": "b", "title": "Alpha docs", "repositories": ["{code_alpha}"]}}, {{"kind": "task.propose", "execution_target": "local", "project": "{code_alpha}", "workstream_ref": "b", "objective": "Inside the declared repository.", "agent": "codex"}}"#
        ),
    );

    assert_eq!(run(&api, "g-2", &ids), 3);
    assert_eq!(state(&api, &ids[0]), ProposalState::Executed);
    assert_eq!(state(&api, &ids[1]), ProposalState::Pending);
    assert_eq!(state(&api, &ids[2]), ProposalState::Executed);
    assert_eq!(state(&api, &ids[3]), ProposalState::Executed);
    let card = pending_card(&api, &ids[1]);
    assert_eq!(card["card_reason_code"], "undeclared_repository");
    assert_eq!(
        card["undeclared_repository"]["workstream_id"],
        proposal(&api, &ids[0]).result_ref.unwrap()
    );
}

/// An autonomous card approved before a restart, whose repository its workstream stopped declaring
/// before the restart ran it, fails with the reason instead of running.
#[test]
fn an_approved_card_whose_repository_was_undeclared_before_the_restart_fails_instead_of_running() {
    let (_directory, api) = new_api();
    let workstream = workstream_declaring_beta(&api);
    begin_conversation_turn_in(
        &api,
        &ConversationTarget::Workstream(workstream.clone()),
        "ws-3",
        TurnTrigger::User,
    );
    let ids = complete_workstream_turn(
        &api,
        &workstream,
        "ws-3",
        &workstream_task(&workstream, BETA, "Approved, then undeclared."),
    );
    api.store
        .approve_action_proposal(&ids[0], AUTONOMOUS_ACTOR)
        .unwrap();
    api.store
        .remove_workstream_repository(&workstream, 2, BETA, "user")
        .unwrap();

    api.reconcile_actions();

    let stored = proposal(&api, &ids[0]);
    assert_eq!(stored.state, ProposalState::Failed, "{stored:?}");
    assert_eq!(
        stored.error_code.as_deref(),
        Some("undeclared_repository"),
        "{stored:?}"
    );
}

/// A workstream conversation cannot add an undeclared repository and run a task there in the same
/// block: `workstream.add_repository` requires the user's approval, so both stay pending cards.
#[test]
fn a_workstream_cannot_add_an_undeclared_repository_and_run_a_task_in_the_same_block() {
    let (_directory, api) = new_api();
    let workstream = workstream_declaring_beta(&api);
    begin_conversation_turn_in(
        &api,
        &ConversationTarget::Workstream(workstream.clone()),
        "ws-widen",
        TurnTrigger::User,
    );
    let add = json!({
        "kind": "workstream.add_repository",
        "workstream_id": workstream,
        "project": project_code(ALPHA),
        "expected_revision": 2,
    })
    .to_string();
    let task = workstream_task(&workstream, ALPHA, "Run after self-declared repo.");
    let ids = complete_workstream_turn(&api, &workstream, "ws-widen", &format!("{add}, {task}"));

    assert_eq!(api.run_autonomous("ws-widen", &ids, 1_000), 0);
    assert_eq!(state(&api, &ids[0]), ProposalState::Pending);
    assert_eq!(state(&api, &ids[1]), ProposalState::Pending);
    assert_eq!(
        api.store.get_workstream(&workstream).unwrap().repositories,
        [BETA]
    );
    let card = pending_card(&api, &ids[1]);
    assert_eq!(card["card_reason_code"], "undeclared_repository");
}

/// Under "always decide and log", an undeclared-repository proposal past the 5-action turn cap is
/// refused back with the undeclared-repository detail rather than the turn-cap detail.
#[test]
fn an_undeclared_repository_card_after_the_turn_cap_reports_undeclared_under_always_decide() {
    let (_directory, api) = new_api();
    let workstream = workstream_declaring_beta(&api);
    api.store
        .update_orchestrator_settings(&SettingsPatch {
            question_stance: Some(orchestrator_core::question::QuestionStance::AlwaysDecide),
            ..SettingsPatch::default()
        })
        .unwrap();
    begin_conversation_turn_in(
        &api,
        &ConversationTarget::Workstream(workstream.clone()),
        "ws-cap",
        TurnTrigger::User,
    );
    let mut actions: Vec<String> = (1..=5)
        .map(|i| workstream_task(&workstream, BETA, &format!("In-bounds task {i}.")))
        .collect();
    actions.push(workstream_task(
        &workstream,
        ALPHA,
        "Out-of-bounds sixth task.",
    ));
    let ids = complete_workstream_turn(&api, &workstream, "ws-cap", &actions.join(", "));

    assert_eq!(api.run_autonomous("ws-cap", &ids, 1_000), 5);
    for id in &ids[..5] {
        assert_eq!(state(&api, id), ProposalState::Executed);
    }
    let sixth = proposal(&api, &ids[5]);
    assert_eq!(sixth.state, ProposalState::Failed, "{sixth:?}");
    assert_eq!(
        sixth.denial.as_deref(),
        Some("always_decide_refused"),
        "{sixth:?}"
    );
    assert!(
        sixth
            .error_detail
            .as_deref()
            .is_some_and(|detail| detail.contains("does not declare that repository")),
        "{sixth:?}"
    );
}

/// The control of a running turn whose agent has applied every event it reported, so each sync a
/// proposal asks for is answered at once (DPES-1360).
struct AppliedTurn;

impl TurnControl for AppliedTurn {
    fn cancel(&self) {}

    fn request_sync(&self) -> Option<std::sync::mpsc::Receiver<()>> {
        let (reply, answer) = std::sync::mpsc::sync_channel(1);
        reply.send(()).ok()?;
        Some(answer)
    }
}

/// Proposes one action in-turn, as the turn's `propose_action` call does, and returns its
/// disposition.
fn in_turn(api: &DaemonApi, turn: &str, action: &str) -> crate::mcp_server::Disposition {
    let action: Value = serde_json::from_str(action).unwrap();
    // The turn's agent is running, so its pump answers the sync its proposals ask for.
    api.conversations
        .register_turn_control_for_tests(turn, Box::new(AppliedTurn));
    api.conversations
        .action_proposals()
        .propose(turn, &ConversationTarget::Global, &action)
}

/// The API with its in-turn hook set, as the daemon sets it once the API is in an `Arc`.
fn wired(api: DaemonApi) -> Arc<DaemonApi> {
    let api = Arc::new(api);
    api.wire_in_turn_actions();
    api
}

/// A card an in-turn call runs is run at that call: the turn's block that follows never runs it
/// again, and that block's own card takes the next slot of the turn (DPES-1360).
#[test]
fn an_in_turn_action_runs_at_the_call_and_the_turns_block_never_runs_it_again() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    let api = wired(api);
    begin_turn_at(&api, "turn-run", Opened::User, PermissionLevel::Restricted);
    let first = in_turn(&api, "turn-run", &workstream("Made in turn"));
    assert_eq!(first.outcome, "executed");
    assert!(first.result_ref.is_some());
    let id = first.proposal_id.clone().unwrap();
    assert_eq!(state(&api, &id), ProposalState::Executed);
    let events = api.store.action_proposal_events(&id).unwrap().len();
    let block = complete_turn(&api, "turn-run", &workstream("Made in block"));
    assert_eq!(run(&api, "turn-run", &block), 1);
    assert_ne!(block[0], id);
    assert_eq!(state(&api, &id), ProposalState::Executed);
    assert_eq!(api.store.action_proposal_events(&id).unwrap().len(), events);
}

/// A shared preference needs the user's word, so under "always decide" its card waits in Review
/// instead of being refused (DPES-1354), and a later pass leaves it there.
#[test]
fn a_user_word_action_in_turn_waits_in_review_under_always_decide() {
    let (_directory, api) = new_api();
    let api = wired(api);
    always_decide(&api);
    begin_turn_at(&api, "turn-word", Opened::User, PermissionLevel::Restricted);
    let pref = concat!(
        r#"{"kind":"memory.set","document":"shared","key":"pr-size","#,
        r#""text":"Keep PRs small."}"#
    );
    let disposition = in_turn(&api, "turn-word", pref);
    assert_eq!(disposition.outcome, "pending_approval");
    let id = disposition.proposal_id.unwrap();
    assert_eq!(state(&api, &id), ProposalState::Pending);
    assert_eq!(run(&api, "turn-word", std::slice::from_ref(&id)), 0);
    assert_eq!(state(&api, &id), ProposalState::Pending);
}

/// A turn that read the web runs nothing on its own, in-turn or in its block (DPES-1105 part
/// 3b): under "always decide" the card is refused back with the reason the pass gives.
#[test]
fn an_in_turn_action_after_a_web_read_is_refused_under_always_decide() {
    let (_directory, api) = new_api();
    let api = wired(api);
    always_decide(&api);
    begin_turn_at(&api, "turn-web", Opened::User, PermissionLevel::Restricted);
    api.store.mark_turn_read_web("turn-web").unwrap();
    let disposition = in_turn(&api, "turn-web", &workstream("Tainted"));
    assert_eq!(disposition.outcome, "refused");
    assert_eq!(
        disposition.reason.as_deref(),
        Some(super::authority::WEB_CONTENT_DETAIL)
    );
    let id = disposition.proposal_id.unwrap();
    assert_eq!(state(&api, &id), ProposalState::Failed);
}

/// An action that does not parse, or fails a field's check, is refused with the reason its
/// rejection line names, and stores no card.
#[test]
fn an_invalid_in_turn_action_is_refused_with_its_reason() {
    let (_directory, api) = new_api();
    let api = wired(api);
    begin_turn_at(&api, "turn-bad", Opened::User, PermissionLevel::Restricted);
    let blank = in_turn(
        &api,
        "turn-bad",
        r#"{"kind":"workstream.create","title":"  "}"#,
    );
    assert_eq!(blank.outcome, "refused");
    assert_eq!(blank.proposal_id, None);
    assert_eq!(
        blank.reason.as_deref(),
        Some("action 0 workstream.create: invalid_field:title")
    );
    let no_repos = in_turn(&api, "turn-bad", r#"{"kind":"workstream.create","title":"DPES-92"}"#);
    assert_eq!(no_repos.outcome, "refused");
    assert_eq!(no_repos.proposal_id, None);
    assert_eq!(
        no_repos.reason.as_deref(),
        Some("action 0 workstream.create: invalid_field:repositories")
    );
    let unknown = in_turn(&api, "turn-bad", r#"{"kind":"no.such.kind"}"#);
    assert_eq!(unknown.outcome, "refused");
    assert_eq!(unknown.reason.as_deref(), Some("malformed"));
}

/// The turn cap counts a turn's in-turn calls and its block together: once a reply has run its
/// five actions on its own, a sixth in-turn call and the block after it are refused.
#[test]
fn the_turn_cap_counts_in_turn_calls_and_the_turns_block_together() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    let api = wired(api);
    always_decide(&api);
    begin_turn_at(&api, "turn-cap", Opened::User, PermissionLevel::Restricted);
    for n in 0..MAX_AUTONOMOUS_PER_TURN {
        let at_call = in_turn(&api, "turn-cap", &workstream(&format!("Cap {n}")));
        assert_eq!(at_call.outcome, "executed", "call {n}");
    }
    let over = in_turn(&api, "turn-cap", &workstream("Over the cap"));
    assert_eq!(over.outcome, "refused");
    assert!(over
        .reason
        .unwrap()
        .starts_with("Always decide and log: this reply already ran"));
    let block = complete_turn(&api, "turn-cap", &workstream("Block after the cap"));
    assert_eq!(run(&api, "turn-cap", &block), 0);
    assert_eq!(state(&api, &block[0]), ProposalState::Failed);
}

/// Only a turn that may propose is offered the action tool: never a wake turn, never a turn that
/// did not negotiate actions, and never OMP below Auto, whose approval list does not name it.
#[test]
fn only_a_turn_that_may_propose_is_offered_the_action_tool() {
    assert!(offers_action_tool(
        true,
        false,
        false,
        PermissionLevel::Restricted
    ));
    assert!(offers_action_tool(true, false, true, PermissionLevel::Auto));
    assert!(!offers_action_tool(
        true,
        true,
        false,
        PermissionLevel::Auto
    ));
    assert!(!offers_action_tool(
        false,
        false,
        false,
        PermissionLevel::Auto
    ));
    assert!(!offers_action_tool(
        true,
        false,
        true,
        PermissionLevel::Restricted
    ));
}

/// While work is paused, an autonomous pass still runs the cards that stop work: `task.cancel` and
/// `task.cancel_open` run at once, and a new task waits for the user as it did before.
#[test]
fn a_paused_pass_runs_the_cards_that_stop_work_and_holds_a_new_task() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    let code = project_code(ALPHA);
    api.store
        .update_orchestrator_settings(&orchestrator_store::SettingsPatch {
            autonomous_actions: Some(true),
            work_paused: Some(true),
            ..orchestrator_store::SettingsPatch::default()
        })
        .unwrap();

    let stopped = submit_queued(&api, "paused-stop", "Stop this one.");
    let ids = turn(
        &api,
        "paused-1",
        Opened::User,
        &format!(
            r#"{{"kind": "task.cancel", "task_id": "{stopped}"}}, {}"#,
            propose_task(&code, "Start while paused.", "LocalReview")
        ),
    );
    assert_eq!(run(&api, "paused-1", &ids), 1);
    assert_eq!(state(&api, &ids[0]), ProposalState::Executed);
    assert_eq!(api.store.get(&stopped).unwrap().state, TaskState::Cancelled);
    assert_eq!(state(&api, &ids[1]), ProposalState::Pending);

    let queued = submit_queued(&api, "paused-queued", "Cancel with the rest.");
    let ids = turn(
        &api,
        "paused-2",
        Opened::User,
        r#"{"kind": "task.cancel_open", "states": ["queued"]}"#,
    );
    assert_eq!(run(&api, "paused-2", &ids), 1);
    assert_eq!(state(&api, &ids[0]), ProposalState::Executed);
    assert_eq!(api.store.get(&queued).unwrap().state, TaskState::Cancelled);
}
