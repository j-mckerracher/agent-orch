//! Project coordinators (DPES-1108 phase 7) and routing to workstreams (DPES-1108 E0): the
//! routed request, ownership, the parent channel and the retirement guard, through the daemon's
//! own methods.

use orchestrator_core::orchestrator_action::{parse_block, BlockScope};
use orchestrator_core::permission::PermissionLevel;
use orchestrator_store::{
    ActionProposal, ConversationTarget, ProposalState, TurnBlock, TurnPermission, TurnTrigger,
};

use super::actions::project_code;
use super::actions_tests::{call, create_workstream, new_api, proposal, resolve};
use super::*;

const PROJECT: &str = "/repo/billing";
/// The open request a repository coordinator is seeded with.
const REQUEST: &str = "r-0a1b2c";

fn project_target() -> ConversationTarget {
    ConversationTarget::Project(PROJECT.into())
}

/// Registers the project. It has no coordinator until one is seeded.
fn register_project(api: &DaemonApi) {
    api.store
        .register_project(&orchestrator_core::records::Project {
            id: PROJECT.into(),
            root_path: PROJECT.into(),
            settings: json!({}),
        })
        .unwrap();
}

/// Registers the project and seeds its coordinator, as one added before DPES-1108 E0 is stored.
/// `coordinator.restore` no longer adds one.
fn with_coordinator(api: &DaemonApi) -> String {
    register_project(api);
    api.store.thaw_repository_coordination().unwrap();
    api.store.restore_coordinator(PROJECT).unwrap();
    project_code(PROJECT)
}

/// Stores one block as the proposals of a Restricted turn of `target`, parsed in `scope` as a
/// finished reply is. Returns the proposal ids.
fn propose(
    api: &DaemonApi,
    target: &ConversationTarget,
    scope: BlockScope<'_>,
    turn: &str,
    actions: &str,
) -> Vec<String> {
    api.store
        .begin_conversation_turn(target, turn, "hi", "test-runtime", "1.0.0")
        .unwrap();
    api.store
        .record_conversation_turn_permission(
            turn,
            TurnPermission {
                level: PermissionLevel::Restricted,
                profile: "test-profile".into(),
            },
        )
        .unwrap();
    let held = format!("```mcao-actions\n{{\"mcao_actions\": 1, \"actions\": [{actions}]}}\n```");
    let block = parse_block(&held, scope).unwrap();
    api.store
        .complete_conversation_turn(turn, TurnBlock::Accepted(block))
        .unwrap()
        .unwrap()
}

fn approve(api: &DaemonApi, id: &str, key: &str) -> ActionProposal {
    resolve(api, id, "approve", key).unwrap();
    proposal(api, id)
}

/// The `coordinator.route` action that hands `workstream` the nightly export work.
fn route_block(workstream: &str) -> String {
    format!(
        r#"{{"kind": "coordinator.route", "workstream_id": "{workstream}", "work": "Fix the nightly export."}}"#
    )
}

/// Stores an open request for the project's coordinator. Routing to a repository is refused now, so
/// the request is written directly. Its origin is a global route card approved but never run, since
/// a run would have made its own request and an origin backs only one.
fn open_request(api: &DaemonApi, turn: &str) -> String {
    let workstream = create_workstream(api, "Exports", &format!("{turn}-exports"));
    let ids = global_user_turn_at(
        api,
        turn,
        PermissionLevel::Restricted,
        &route_block(&workstream),
    );
    api.store.approve_action_proposal(&ids[0], "user").unwrap();
    api.store
        .create_routed_request(REQUEST, PROJECT, "Fix the nightly export.", &ids[0])
        .unwrap();
    REQUEST.to_owned()
}

#[test]
fn an_open_request_of_an_existing_repository_coordinator_is_served_and_answered_by_it() {
    let (_directory, api) = new_api();
    let code = with_coordinator(&api);
    let request = open_request(&api, "g1");
    assert!(
        orchestrator_core::charter::is_request_id(&request),
        "{request}"
    );

    // The coordinator proposes the task for the request; it owns it, outside "Global tasks".
    let ids = propose(
        &api,
        &project_target(),
        BlockScope::Project(&code),
        "c1",
        &format!(
            r#"{{"kind": "task.propose", "execution_target": "local", "project": "{code}", "objective": "Fix the export.", "agent": "codex", "request": "{request}"}}"#
        ),
    );
    let made = approve(&api, &ids[0], "c1-approve");
    assert_eq!(made.state, ProposalState::Executed, "{made:?}");
    let task_id = made.result_ref.unwrap();
    assert_eq!(
        api.store.task_coordinator(&task_id).unwrap(),
        Some((PROJECT.to_owned(), Some(request.clone())))
    );
    assert!(api.store.workstream_task_link(&task_id).unwrap().is_none());
    assert_eq!(
        api.store.task_wake_facts(&task_id).unwrap().unwrap().scope,
        "conversation:project:/repo/billing"
    );

    // Retiring the coordinator is refused while it owns open work.
    let refused = call(
        &api,
        "coordinator.remove",
        json!({"project_id": PROJECT, "idempotency_key": "remove-1"}),
    );
    assert_eq!(refused.unwrap_err(), RpcError::Conflict);

    // The coordinator answers; the request closes, and a second answer is refused.
    let ids = propose(
        &api,
        &project_target(),
        BlockScope::Project(&code),
        "c2",
        &format!(
            r#"{{"kind": "coordinator.report", "verb": "answer", "request": "{request}", "note": "The export runs again."}}"#
        ),
    );
    let answered = approve(&api, &ids[0], "c2-approve");
    assert_eq!(answered.state, ProposalState::Executed, "{answered:?}");
    assert!(
        api.store
            .routed_request(&request)
            .unwrap()
            .unwrap()
            .answered
    );

    let view = call(
        &api,
        "conversations.get",
        json!({"target": {"kind": "project", "project_id": PROJECT}}),
    )
    .unwrap();
    let coordinator = &view["coordinator"];
    assert_eq!(coordinator["open_tasks"], 1, "{view}");
    assert_eq!(coordinator["open_requests"], 0, "{view}");
    assert_eq!(coordinator["routed_requests"][0]["id"], request.as_str());
    assert_eq!(coordinator["reports"][0]["verb"], "answer");

    // The task finishes, so the coordinator may go.
    call(
        &api,
        "tasks.cancel",
        json!({"task_id": task_id, "idempotency_key": "cancel-1"}),
    )
    .unwrap();
    let removed = call(
        &api,
        "coordinator.remove",
        json!({"project_id": PROJECT, "idempotency_key": "remove-2"}),
    )
    .unwrap();
    assert_eq!(removed["removed"], true, "{removed}");
}

#[test]
fn a_coordinator_never_routes_and_the_global_conversation_never_reports() {
    let (_directory, api) = new_api();
    let code = with_coordinator(&api);
    let request = open_request(&api, "g1");
    let workstream = create_workstream(&api, "Billing", "billing-ws");
    // A route stored under a coordinator's conversation (parsed as global, as a forged store
    // row would be) fails closed at execution: depth stays two.
    let ids = propose(
        &api,
        &project_target(),
        BlockScope::Global,
        "c1",
        &route_block(&workstream),
    );
    let refused = approve(&api, &ids[0], "c1-approve");
    assert_eq!(refused.state, ProposalState::Failed, "{refused:?}");
    assert_eq!(refused.error_code.as_deref(), Some("invalid"));
    assert_eq!(api.store.routed_requests(PROJECT, 10).unwrap().len(), 1);
    assert!(api
        .store
        .routed_requests_for_target(
            &orchestrator_store::CoordinatorTarget::Workstream(workstream),
            10
        )
        .unwrap()
        .is_empty());

    // A report stored under the global conversation fails closed too.
    let ids = propose(
        &api,
        &ConversationTarget::Global,
        BlockScope::Project(&code),
        "g2",
        &format!(
            r#"{{"kind": "coordinator.report", "verb": "answer", "request": "{request}", "note": "Done."}}"#
        ),
    );
    let refused = approve(&api, &ids[0], "g2-approve");
    assert_eq!(refused.state, ProposalState::Failed, "{refused:?}");
    assert!(
        !api.store
            .routed_request(&request)
            .unwrap()
            .unwrap()
            .answered
    );
}

#[test]
fn a_route_to_an_archived_workstream_stays_a_card_and_routes_nothing() {
    let (_directory, api) = new_api();
    let workstream = create_workstream(&api, "Old", "old-ws");
    archive(&api, &workstream);
    let ids = propose(
        &api,
        &ConversationTarget::Global,
        BlockScope::Global,
        "g1",
        &route_block(&workstream),
    );
    assert_eq!(
        api.run_autonomous("g1", &ids, crate::executor::unix_now_ms()),
        0
    );
    assert_eq!(proposal(&api, &ids[0]).state, ProposalState::Pending);
    assert!(api
        .store
        .routed_requests_for_target(
            &orchestrator_store::CoordinatorTarget::Workstream(workstream.clone()),
            10
        )
        .unwrap()
        .is_empty());
    // Approved by hand, the store refuses the route as it refuses any target that is not active.
    let refused = approve(&api, &ids[0], "g1-approve");
    assert_eq!(refused.state, ProposalState::Failed, "{refused:?}");
    assert_eq!(refused.error_code.as_deref(), Some("not_found"));
    assert!(api
        .store
        .routed_requests_for_target(
            &orchestrator_store::CoordinatorTarget::Workstream(workstream),
            10
        )
        .unwrap()
        .is_empty());
}

#[test]
fn the_scope_sentence_is_set_by_the_user_and_shown_in_the_coordinator_view() {
    let (_directory, api) = new_api();
    with_coordinator(&api);
    let set = call(
        &api,
        "coordinator.set_scope",
        json!({"project_id": PROJECT, "scope_sentence": "Payments and invoices.", "idempotency_key": "s1"}),
    )
    .unwrap();
    assert_eq!(set["scope_sentence"], "Payments and invoices.");
    let view = call(
        &api,
        "conversations.get",
        json!({"target": {"kind": "project", "project_id": PROJECT}}),
    )
    .unwrap();
    assert_eq!(
        view["coordinator"]["scope_sentence"],
        "Payments and invoices."
    );
    assert_eq!(view["coordinator"]["open_tasks"], 0);

    let two_lines = call(
        &api,
        "coordinator.set_scope",
        json!({"project_id": PROJECT, "scope_sentence": "a\nb", "idempotency_key": "s2"}),
    );
    assert_eq!(two_lines.unwrap_err(), RpcError::InvalidParams);
    let cleared = call(
        &api,
        "coordinator.set_scope",
        json!({"project_id": PROJECT, "scope_sentence": "  ", "idempotency_key": "s3"}),
    )
    .unwrap();
    assert_eq!(cleared["scope_sentence"], Value::Null);
    let unknown = call(
        &api,
        "coordinator.set_scope",
        json!({"project_id": "/repo/none", "scope_sentence": "X.", "idempotency_key": "s4"}),
    );
    assert_eq!(unknown.unwrap_err(), RpcError::NotFound);
}

/// Stores one block of a completed wake turn of `target` (no user words), as a finished reply to a
/// routed-request wake does. Returns the proposal ids.
fn wake_turn(
    api: &DaemonApi,
    target: &ConversationTarget,
    scope: BlockScope<'_>,
    turn: &str,
    actions: &str,
) -> Vec<String> {
    api.store
        .begin_conversation_turn_as(
            target,
            turn,
            "Work was routed to you.",
            "test-runtime",
            "1.0.0",
            TurnTrigger::Wake,
            Vec::new(),
        )
        .unwrap();
    api.store
        .record_conversation_turn_permission(
            turn,
            TurnPermission {
                level: PermissionLevel::Restricted,
                profile: "test-profile".into(),
            },
        )
        .unwrap();
    let held = format!("```mcao-actions\n{{\"mcao_actions\": 1, \"actions\": [{actions}]}}\n```");
    let block = parse_block(&held, scope).unwrap();
    api.store
        .complete_conversation_turn(turn, TurnBlock::Accepted(block))
        .unwrap()
        .unwrap()
}

/// With the authority model (DPES-1108 integration), a Restricted user turn routes work on its own,
/// to a workstream that is not archived. Its coordinator, woken with no user words, starts the task
/// for the open request on its own: the request is the task's origin. It reports on its own too. A
/// task with no request stays its own work, origin the wake turn.
#[test]
fn routed_work_runs_on_its_own_and_its_request_originates_the_workstream_coordinators_task() {
    let (_directory, api) = new_api();
    register_project(&api);
    let code = project_code(PROJECT);
    let workstream = create_workstream(&api, "Alpha", "alpha");
    api.store
        .add_workstream_repository(&workstream, 1, PROJECT, "user")
        .unwrap();
    let archived = create_workstream(&api, "Old", "old-ws");
    archive(&api, &archived);
    let ids = propose(
        &api,
        &ConversationTarget::Global,
        BlockScope::Global,
        "g1",
        &format!(
            r#"{{"kind": "coordinator.route", "workstream_id": "{workstream}", "work": "Fix the nightly export."}}, {}"#,
            route_block(&archived)
        ),
    );
    assert_eq!(
        api.run_autonomous("g1", &ids, crate::executor::unix_now_ms()),
        1
    );
    let routed = proposal(&api, &ids[0]);
    assert_eq!(routed.state, ProposalState::Executed, "{routed:?}");
    assert_eq!(
        api.store.proposal_approver(&ids[0]).unwrap().as_deref(),
        Some(super::authority::AUTONOMOUS_ACTOR)
    );
    let request = routed
        .result_ref
        .unwrap()
        .strip_prefix("request:")
        .unwrap()
        .to_owned();
    // The route to the archived workstream keeps its card for the user.
    assert_eq!(proposal(&api, &ids[1]).state, ProposalState::Pending);

    let target = ConversationTarget::Workstream(workstream.clone());
    let ids = wake_turn(
        &api,
        &target,
        BlockScope::Workstream(&workstream),
        "w1",
        &format!(
            r#"{{"kind": "task.propose", "execution_target": "local", "project": "{code}", "workstream_id": "{workstream}", "objective": "Fix the export.", "agent": "codex", "request": "{request}"}}, {{"kind": "task.propose", "execution_target": "local", "project": "{code}", "workstream_id": "{workstream}", "objective": "Work of my own.", "agent": "codex"}}, {{"kind": "coordinator.report", "verb": "caveat", "request": "{request}", "note": "CI is slow today."}}"#
        ),
    );
    assert_eq!(
        api.run_autonomous("w1", &ids, crate::executor::unix_now_ms()),
        3
    );
    let made = proposal(&api, &ids[0]);
    assert_eq!(made.state, ProposalState::Executed, "{made:?}");
    let task_id = made.result_ref.unwrap();
    assert_eq!(
        api.store.task_supervisor(&task_id).unwrap(),
        Some((
            orchestrator_store::CoordinatorTarget::Workstream(workstream.clone()),
            Some(request.clone())
        ))
    );
    let origin = api.store.task_origin(&task_id).unwrap().unwrap();
    assert_eq!(origin.kind, orchestrator_store::OriginKind::RoutedRequest);
    assert_eq!(origin.origin_ref, request);
    assert_eq!(origin.proposal_id, ids[0]);
    // A wake turn starts its own work too, and cites the wake turn as that task's origin.
    assert_eq!(proposal(&api, &ids[1]).state, ProposalState::Executed);
    let own = proposal(&api, &ids[1]).result_ref.unwrap();
    assert_eq!(
        api.store.task_origin(&own).unwrap().unwrap().kind,
        orchestrator_store::OriginKind::WakeTurn
    );
    assert_eq!(proposal(&api, &ids[2]).state, ProposalState::Executed);
    let reports = api
        .store
        .coordinator_reports_for_target(
            &orchestrator_store::CoordinatorTarget::Workstream(workstream),
            10,
        )
        .unwrap();
    assert!(
        reports.iter().any(|report| report.verb == "caveat"),
        "{reports:?}"
    );
}

#[test]
fn global_wake_turn_routes_autonomously_to_an_active_workstream() {
    let (_directory, api) = new_api();
    let workstream = create_workstream(&api, "Alpha", "alpha");
    api.store
        .begin_conversation_turn_as(
            &ConversationTarget::Global,
            "g-wake-route",
            "wake",
            "test-runtime",
            "1.0.0",
            orchestrator_store::TurnTrigger::Wake,
            Vec::new(),
        )
        .unwrap();
    api.store
        .record_conversation_turn_permission(
            "g-wake-route",
            TurnPermission {
                level: PermissionLevel::Auto,
                profile: "test-profile".into(),
            },
        )
        .unwrap();
    let held = format!(
        "```mcao-actions\n{{\"mcao_actions\": 1, \"actions\": [{}]}}\n```",
        route_block(&workstream)
    );
    let block = parse_block(&held, BlockScope::Global).unwrap();
    let ids = api
        .store
        .complete_conversation_turn("g-wake-route", TurnBlock::Accepted(block))
        .unwrap()
        .unwrap();
    assert_eq!(
        api.run_autonomous("g-wake-route", &ids, crate::executor::unix_now_ms()),
        1
    );
    assert_eq!(proposal(&api, &ids[0]).state, ProposalState::Executed);
}

#[test]
fn cutover_01_workstream_and_project_coordinators_under_global() {
    use orchestrator_core::workstream::{Workstream, WorkstreamState};
    use orchestrator_store::CoordinatorTarget;

    let (_dir, api) = new_api();
    let code = with_coordinator(&api);
    let ws_a = "ws-alpha";
    let ws_b = "ws-beta";
    api.store
        .create_workstream(
            &Workstream::new(ws_a.to_owned(), "Alpha", "Owns alpha flow.").unwrap(),
            "user",
        )
        .unwrap();
    api.store
        .create_workstream(
            &Workstream::new(ws_b.to_owned(), "Beta", "Owns beta flow.").unwrap(),
            "user",
        )
        .unwrap();
    api.store
        .add_workstream_repository(ws_a, 1, PROJECT, "user")
        .unwrap();

    // Authenticated Global routes an exact goal to workstream A.
    let route_ids = propose(
        &api,
        &ConversationTarget::Global,
        BlockScope::Global,
        "g-route-ws",
        &format!(
            r#"{{"kind": "coordinator.route", "workstream_id": "{ws_a}", "work": "Ship alpha parser."}}"#
        ),
    );
    let routed = approve(&api, &route_ids[0], "g-route-ws-approve");
    assert_eq!(routed.state, ProposalState::Executed, "{routed:?}");
    let request_id = routed
        .result_ref
        .unwrap()
        .strip_prefix("request:")
        .unwrap()
        .to_owned();

    let stored_req = api.store.routed_request(&request_id).unwrap().unwrap();
    assert_eq!(
        stored_req.target,
        CoordinatorTarget::Workstream(ws_a.to_owned())
    );
    assert!(!stored_req.answered);

    // Workstream A wakes and dispatches a task serving that routed request.
    let ws_a_target = ConversationTarget::Workstream(ws_a.to_owned());
    api.store
        .begin_conversation_turn_as(
            &ws_a_target,
            "ws-a-wake",
            "wake",
            "test-runtime",
            "1.0.0",
            orchestrator_store::TurnTrigger::Wake,
            Vec::new(),
        )
        .unwrap();
    api.store
        .record_conversation_turn_permission(
            "ws-a-wake",
            TurnPermission {
                level: PermissionLevel::Restricted,
                profile: "test-profile".into(),
            },
        )
        .unwrap();
    let held = format!(
        "```mcao-actions\n{{\"mcao_actions\": 1, \"actions\": [{{\"kind\": \"task.propose\", \"execution_target\": \"local\", \"project\": \"{code}\", \"workstream_id\": \"{ws_a}\", \"objective\": \"Build alpha parser.\", \"agent\": \"codex\", \"request\": \"{request_id}\"}}]}}\n```"
    );
    let block = parse_block(&held, BlockScope::Workstream(ws_a)).unwrap();
    let ws_a_ids = api
        .store
        .complete_conversation_turn("ws-a-wake", TurnBlock::Accepted(block))
        .unwrap()
        .unwrap();
    assert_eq!(
        api.run_autonomous("ws-a-wake", &ws_a_ids, crate::executor::unix_now_ms()),
        1
    );
    let made = proposal(&api, &ws_a_ids[0]);
    assert_eq!(made.state, ProposalState::Executed, "{made:?}");
    let task_id = made.result_ref.unwrap();
    let origin = api.store.task_origin(&task_id).unwrap().unwrap();
    assert_eq!(origin.kind, orchestrator_store::OriginKind::RoutedRequest);
    assert_eq!(origin.origin_ref, request_id);

    // Verify workstream owns supervision for its task and project coordinator gets no control.
    assert_eq!(
        api.store.task_wake_facts(&task_id).unwrap().unwrap().scope,
        format!("conversation:workstream:{ws_a}")
    );
    assert_eq!(
        api.store.task_supervisor(&task_id).unwrap(),
        Some((
            CoordinatorTarget::Workstream(ws_a.to_owned()),
            Some(request_id.clone())
        ))
    );
    // Also test a task that has both a project coordinator owner and a workstream link:
    // workstream owns supervision and the project coordinator gets no implicit control.
    let dual_ids = propose(
        &api,
        &project_target(),
        BlockScope::Project(&code),
        "proj-dual",
        &format!(
            r#"{{"kind": "task.propose", "execution_target": "local", "project": "{code}", "objective": "Dual task.", "agent": "codex"}}"#
        ),
    );
    let dual_task = approve(&api, &dual_ids[0], "proj-dual-approve")
        .result_ref
        .unwrap();
    api.store.link_task(ws_a, &dual_task, None).unwrap();
    assert_eq!(
        api.store
            .task_wake_facts(&dual_task)
            .unwrap()
            .unwrap()
            .scope,
        format!("conversation:workstream:{ws_a}")
    );
    assert_eq!(
        api.store.task_supervisor(&dual_task).unwrap(),
        Some((CoordinatorTarget::Workstream(ws_a.to_owned()), None))
    );

    // Project coordinator cannot act on workstream A's task even though it is in PROJECT.
    let proj_cancel_ids = propose(
        &api,
        &project_target(),
        BlockScope::Project(&code),
        "proj-hijack",
        &format!(r#"{{"kind": "task.cancel", "task_id": "{task_id}"}}"#),
    );
    let proj_cancel = approve(&api, &proj_cancel_ids[0], "proj-hijack-approve");
    assert_eq!(proj_cancel.state, ProposalState::Failed);

    // Sibling workstream B cannot act on A's task or answer A's routed request.
    let ws_b_target = ConversationTarget::Workstream(ws_b.to_owned());
    let sib_cancel_ids = propose(
        &api,
        &ws_b_target,
        BlockScope::Workstream(ws_b),
        "ws-b-hijack-task",
        &format!(r#"{{"kind": "task.cancel", "task_id": "{task_id}"}}"#),
    );
    assert_eq!(
        approve(&api, &sib_cancel_ids[0], "ws-b-hijack-task-approve").state,
        ProposalState::Failed
    );
    let sib_ans_ids = propose(
        &api,
        &ws_b_target,
        BlockScope::Workstream(ws_b),
        "ws-b-hijack-req",
        &format!(
            r#"{{"kind": "coordinator.report", "verb": "answer", "request": "{request_id}", "note": "Stolen answer."}}"#
        ),
    );
    assert_eq!(
        approve(&api, &sib_ans_ids[0], "ws-b-hijack-req-approve").state,
        ProposalState::Failed
    );

    // Unfinished workstream A cannot be archived while it owns open work or unanswered request.
    let archive_err = api
        .store
        .update_workstream(ws_a, 2, None, None, Some(WorkstreamState::Archived), "user")
        .unwrap_err();
    assert!(matches!(
        &archive_err,
        orchestrator_store::WorkstreamStoreError::Store(e)
            if orchestrator_store::CoordinatorError::of(e)
                == Some(orchestrator_store::CoordinatorError::OpenWork)
    ),);

    // Workstream A answers its routed request once; a second answer is refused.
    let ans_ids = propose(
        &api,
        &ws_a_target,
        BlockScope::Workstream(ws_a),
        "ws-a-answer",
        &format!(
            r#"{{"kind": "coordinator.report", "verb": "answer", "request": "{request_id}", "note": "Alpha parser shipped."}}"#
        ),
    );
    let ans = approve(&api, &ans_ids[0], "ws-a-answer-approve");
    assert_eq!(ans.state, ProposalState::Executed, "{ans:?}");
    assert!(
        api.store
            .routed_request(&request_id)
            .unwrap()
            .unwrap()
            .answered
    );

    let ans2_ids = propose(
        &api,
        &ws_a_target,
        BlockScope::Workstream(ws_a),
        "ws-a-answer-2",
        &format!(
            r#"{{"kind": "coordinator.report", "verb": "answer", "request": "{request_id}", "note": "Duplicate answer."}}"#
        ),
    );
    assert_eq!(
        approve(&api, &ans2_ids[0], "ws-a-answer-2-approve").state,
        ProposalState::Failed
    );

    // Workstream conversation view exposes routed requests and reports.
    let ws_view = call(
        &api,
        "conversations.get",
        json!({"target": {"kind": "workstream", "workstream_id": ws_a}}),
    )
    .unwrap();
    assert_eq!(
        ws_view["coordinator"]["routed_requests"][0]["id"],
        request_id
    );
    assert_eq!(
        ws_view["coordinator"]["routed_requests"][0]["answered"],
        true
    );
    assert_eq!(ws_view["coordinator"]["reports"][0]["verb"], "answer");

    // Workstream charter renders scope and permitted projects.
    let charter = super::conversation_runtime::workstream_charter_for_test(&api.store, ws_a);
    assert!(charter.contains("Alpha"));
    assert!(charter.contains("Owns alpha flow."));
    assert!(charter.contains("Permitted projects:"));
    assert!(charter.contains("Idle by default:"));
}

/// A user turn at `level` that proposes `actions` on the global conversation, as the runtime opens
/// and completes it.
fn global_user_turn_at(
    api: &DaemonApi,
    turn: &str,
    level: PermissionLevel,
    actions: &str,
) -> Vec<String> {
    api.store
        .begin_conversation_turn_as(
            &ConversationTarget::Global,
            turn,
            "Route it.",
            "test-runtime",
            "1.0.0",
            orchestrator_store::TurnTrigger::User,
            Vec::new(),
        )
        .unwrap();
    api.store
        .record_conversation_turn_permission(
            turn,
            TurnPermission {
                level,
                profile: "test-profile".into(),
            },
        )
        .unwrap();
    let held = format!("```mcao-actions\n{{\"mcao_actions\": 1, \"actions\": [{actions}]}}\n```");
    let block = parse_block(&held, BlockScope::Global).unwrap();
    api.store
        .complete_conversation_turn(turn, TurnBlock::Accepted(block))
        .unwrap()
        .unwrap()
}

/// A Full or Extended user turn routes its work to an active workstream on its own, as a
/// Restricted or Auto turn does (DPES-1108 Section G).
#[test]
fn a_full_or_extended_user_turn_routes_its_work_on_its_own() {
    for level in [PermissionLevel::Extended, PermissionLevel::Full] {
        let (_directory, api) = new_api();
        let workstream = create_workstream(&api, "Alpha", "alpha");
        let ids = global_user_turn_at(&api, "g-1", level, &route_block(&workstream));
        assert_eq!(
            api.run_autonomous("g-1", &ids, crate::executor::unix_now_ms()),
            1,
            "{level:?}"
        );
        assert_eq!(
            proposal(&api, &ids[0]).state,
            ProposalState::Executed,
            "{level:?}"
        );
    }
}

#[test]
fn a_restricted_user_turn_routes_to_an_active_workstream_on_its_own() {
    let (_directory, api) = new_api();
    let workstream = create_workstream(&api, "Alpha", "alpha");
    let ids = global_user_turn_at(
        &api,
        "g1",
        PermissionLevel::Restricted,
        &route_block(&workstream),
    );
    assert_eq!(
        api.run_autonomous("g1", &ids, crate::executor::unix_now_ms()),
        1
    );
    let routed = proposal(&api, &ids[0]);
    assert_eq!(routed.state, ProposalState::Executed, "{routed:?}");
    let request = routed
        .result_ref
        .unwrap()
        .strip_prefix("request:")
        .unwrap()
        .to_owned();
    let stored = api.store.routed_request(&request).unwrap().unwrap();
    assert_eq!(
        stored.target,
        orchestrator_store::CoordinatorTarget::Workstream(workstream.clone())
    );
    assert!(!stored.answered);
    // The request is what wakes the workstream's coordinator: the wake scan writes it into that
    // workstream's conversation.
    let unwoken = api.store.unwoken_routed_requests(10).unwrap();
    assert!(
        unwoken.iter().any(|open| open.id == request
            && open.target.scope_id() == format!("conversation:workstream:{workstream}")),
        "{unwoken:?}"
    );
}

#[test]
fn a_block_that_creates_a_workstream_and_routes_to_it_runs_end_to_end() {
    let (_directory, api) = new_api();
    let block = r#"{"kind": "workstream.create", "ref": "a", "title": "Exports"}, {"kind": "coordinator.route", "workstream_ref": "a", "work": "Fix the nightly export."}"#;
    let ids = global_user_turn_at(&api, "g1", PermissionLevel::Restricted, block);
    assert_eq!(
        api.run_autonomous("g1", &ids, crate::executor::unix_now_ms()),
        2
    );
    let created = proposal(&api, &ids[0]);
    assert_eq!(created.state, ProposalState::Executed, "{created:?}");
    let workstream = created.result_ref.unwrap();
    assert!(api.store.get_workstream(&workstream).is_ok());
    let routed = proposal(&api, &ids[1]);
    assert_eq!(routed.state, ProposalState::Executed, "{routed:?}");
    let request = routed
        .result_ref
        .unwrap()
        .strip_prefix("request:")
        .unwrap()
        .to_owned();
    let stored = api.store.routed_request(&request).unwrap().unwrap();
    assert_eq!(
        stored.target,
        orchestrator_store::CoordinatorTarget::Workstream(workstream.clone())
    );
    assert_eq!(stored.origin_proposal_id, ids[1]);
    let unwoken = api.store.unwoken_routed_requests(10).unwrap();
    assert!(
        unwoken.iter().any(|open| open.id == request
            && open.target.scope_id() == format!("conversation:workstream:{workstream}")),
        "{unwoken:?}"
    );
}

#[test]
fn a_stored_repository_route_is_refused_at_execution_and_runs_nothing() {
    let (directory, api) = new_api();
    register_project(&api);
    let code = project_code(PROJECT);
    let workstream = create_workstream(&api, "Alpha", "alpha");
    let ids = global_user_turn_at(
        &api,
        "g1",
        PermissionLevel::Restricted,
        &route_block(&workstream),
    );
    // The card as an earlier build stored it: it names a repository, which no longer parses.
    store_params_before_e0(
        directory.path(),
        &ids[0],
        &format!(
            r#"{{"kind": "coordinator.route", "project": "{code}", "work": "Fix the nightly export."}}"#
        ),
    );
    let refused = approve(&api, &ids[0], "g1-approve");
    assert_eq!(refused.state, ProposalState::Failed, "{refused:?}");
    assert_eq!(
        refused.error_code.as_deref(),
        Some("repository_route_refused")
    );
    assert_eq!(
        refused.error_detail.as_deref(),
        Some(
            "Work is routed only to workstreams now. This request named a repository, so it did not run. Route it to a workstream instead."
        )
    );
    assert!(api.store.routed_requests(PROJECT, 10).unwrap().is_empty());
    assert!(api
        .store
        .routed_requests_for_target(
            &orchestrator_store::CoordinatorTarget::Workstream(workstream),
            10
        )
        .unwrap()
        .is_empty());
}

/// An earlier build made the route's request, then stopped before it recorded the outcome. The
/// next start records the route as run, with that request, instead of refusing it.
#[test]
fn a_stored_repository_route_whose_request_was_made_is_recorded_as_run() {
    let (directory, api) = new_api();
    let code = with_coordinator(&api);
    let workstream = create_workstream(&api, "Alpha", "alpha");
    let ids = global_user_turn_at(
        &api,
        "g1",
        PermissionLevel::Restricted,
        &route_block(&workstream),
    );
    api.store.approve_action_proposal(&ids[0], "user").unwrap();
    let request = super::actions::request_id(&crate::idempotency::stable_id("action", &ids[0]));
    api.store
        .create_routed_request(&request, PROJECT, "Fix the nightly export.", &ids[0])
        .unwrap();
    store_params_before_e0(
        directory.path(),
        &ids[0],
        &format!(
            r#"{{"kind": "coordinator.route", "project": "{code}", "work": "Fix the nightly export."}}"#
        ),
    );

    api.reconcile_actions();

    let ran = proposal(&api, &ids[0]);
    assert_eq!(ran.state, ProposalState::Executed, "{ran:?}");
    assert_eq!(ran.result_ref, Some(format!("request:{request}")));
    assert_eq!(api.store.routed_requests(PROJECT, 10).unwrap().len(), 1);
}

#[test]
fn coordinator_restore_is_refused_and_a_project_never_gains_a_coordinator() {
    let (_directory, api) = new_api();
    register_project(&api);
    assert_eq!(
        call(
            &api,
            "coordinator.restore",
            json!({"project_id": PROJECT, "idempotency_key": "add"}),
        ),
        Err(RpcError::InvalidParamsDetail(
            "Repository coordinators can no longer be added. Work is routed to workstreams."
                .to_owned()
        ))
    );
    assert!(api.store.coordinator_scope(PROJECT).unwrap().removed);
    for (method, params) in [
        (
            "coordinator.set_scope",
            json!({"project_id": PROJECT, "scope_sentence": "Payments.", "idempotency_key": "s1"}),
        ),
        (
            "coordinator.propose",
            json!({"project_id": PROJECT, "proposal": "Plan it.", "idempotency_key": "p1"}),
        ),
        (
            "coordinator.send_message",
            json!({"project_id": PROJECT, "text": "Plan it.", "idempotency_key": "m1"}),
        ),
    ] {
        assert_eq!(
            call(&api, method, params),
            Err(RpcError::NotFound),
            "{method}"
        );
    }
    assert!(api
        .store
        .coordinator_entries_after(PROJECT, 0, 10)
        .unwrap()
        .is_empty());
    assert!(api.store.coordinator_scope(PROJECT).unwrap().removed);
}

/// Archives an empty workstream, as the user does. The store refuses an archive while work is open.
fn archive(api: &DaemonApi, workstream: &str) {
    let revision = api.store.get_workstream(workstream).unwrap().revision;
    api.store
        .update_workstream(
            workstream,
            revision,
            None,
            None,
            Some(orchestrator_core::workstream::WorkstreamState::Archived),
            "user",
        )
        .unwrap();
}

/// Rewrites a stored proposal's parameters to `params`, as a card an earlier build stored reads.
/// The fixed-parameters trigger refuses any UPDATE of them, so it is lifted for this transaction
/// alone and put back before the commit.
fn store_params_before_e0(directory: &std::path::Path, proposal: &str, params: &str) {
    use sqlx::Connection;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let url = format!("sqlite://{}", directory.join("store.sqlite").display());
        let mut connection = sqlx::SqliteConnection::connect(&url).await.unwrap();
        let mut transaction = connection.begin().await.unwrap();
        sqlx::query("DROP TRIGGER action_proposals_fixed_parameters")
            .execute(&mut *transaction)
            .await
            .unwrap();
        sqlx::query("UPDATE action_proposals SET params_json = ? WHERE id = ?")
            .bind(params)
            .bind(proposal)
            .execute(&mut *transaction)
            .await
            .unwrap();
        sqlx::query(
            "CREATE TRIGGER action_proposals_fixed_parameters \
             BEFORE UPDATE OF id, scope, turn_id, idx, kind, params_json, digest, subject, \
             depends_on, created_at ON action_proposals \
             BEGIN SELECT RAISE(ABORT, 'action proposal parameters never change'); END",
        )
        .execute(&mut *transaction)
        .await
        .unwrap();
        transaction.commit().await.unwrap();
    });
}

/// The E0 flow end to end: the global orchestrator creates a workstream that declares its repository
/// and routes work to it. The workstream's coordinator then starts a task in that repository on its
/// own, with no card left for the person.
#[test]
fn a_workstream_created_with_its_repository_runs_its_coordinators_task_on_its_own() {
    let (_directory, api) = new_api();
    register_project(&api);
    let code = project_code(PROJECT);
    let ids = global_user_turn_at(
        &api,
        "g1",
        PermissionLevel::Restricted,
        &format!(
            r#"{{"kind": "workstream.create", "ref": "a", "title": "Exports", "repositories": ["{code}"]}}, {{"kind": "coordinator.route", "workstream_ref": "a", "work": "Fix the nightly export."}}"#
        ),
    );
    assert_eq!(
        api.run_autonomous("g1", &ids, crate::executor::unix_now_ms()),
        2
    );
    let created = proposal(&api, &ids[0]);
    assert_eq!(created.state, ProposalState::Executed, "{created:?}");
    let workstream = created.result_ref.unwrap();
    assert_eq!(
        api.store.get_workstream(&workstream).unwrap().repositories,
        [PROJECT]
    );

    let ids = wake_turn(
        &api,
        &ConversationTarget::Workstream(workstream.clone()),
        BlockScope::Workstream(&workstream),
        "w1",
        &format!(
            r#"{{"kind": "task.propose", "execution_target": "local", "project": "{code}", "workstream_id": "{workstream}", "objective": "Fix the export.", "agent": "codex"}}"#
        ),
    );
    assert_eq!(
        api.run_autonomous("w1", &ids, crate::executor::unix_now_ms()),
        1
    );
    assert_eq!(proposal(&api, &ids[0]).state, ProposalState::Executed);
}
