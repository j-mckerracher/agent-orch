//! Routing to workstreams (DPES-1108 E0) and the workstream coordinator: the routed request,
//! ownership, the parent channel and the retirement guard, through the daemon's own methods.

use orchestrator_core::orchestrator_action::{parse_block, BlockScope};
use orchestrator_core::permission::PermissionLevel;
use orchestrator_store::{
    ActionProposal, ConversationTarget, ProposalState, TurnBlock, TurnPermission, TurnTrigger,
};

use super::actions::project_code;
use super::actions_tests::{call, create_workstream, new_api, proposal, resolve};
use super::*;

const PROJECT: &str = "/repo/billing";

/// Registers the project, a repository that workstreams can declare.
fn register_project(api: &DaemonApi) {
    api.store
        .register_project(&orchestrator_core::records::Project {
            id: PROJECT.into(),
            root_path: PROJECT.into(),
            settings: json!({}),
        })
        .unwrap();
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

#[test]
fn archiving_an_idle_workstream_keeps_its_unanswered_request_as_history() {
    let (_directory, api) = new_api();
    register_project(&api);
    let workstream = create_workstream(&api, "Alpha", "alpha");
    api.store
        .add_workstream_repository(&workstream, 1, PROJECT, "user")
        .unwrap();
    let ids = propose(
        &api,
        &ConversationTarget::Global,
        BlockScope::Global,
        "g1",
        &route_block(&workstream),
    );
    assert_eq!(
        api.run_autonomous("g1", &ids, crate::executor::unix_now_ms()),
        1
    );
    assert_eq!(proposal(&api, &ids[0]).state, ProposalState::Executed);

    let target = orchestrator_store::CoordinatorTarget::Workstream(workstream.clone());
    let requests = api.store.routed_requests_for_target(&target, 10).unwrap();
    let [request] = requests.as_slice() else {
        panic!("expected one routed request, got {requests:?}");
    };
    assert_eq!(api.store.open_routed_request_count(&target).unwrap(), 1);
    assert_eq!(
        api.store.unwoken_routed_requests(10).unwrap()[0].id,
        request.id
    );
    let now = crate::executor::unix_now_ms();
    assert!(api
        .store
        .global_open_items(now, 10)
        .unwrap()
        .iter()
        .any(|item| item.id == request.id));
    let answer = propose(
        &api,
        &ConversationTarget::Workstream(workstream.clone()),
        BlockScope::Workstream(&workstream),
        "late-answer-turn",
        &format!(
            r#"{{"kind": "coordinator.report", "verb": "answer", "request": "{}", "note": "Late answer."}}"#,
            request.id
        ),
    );

    let archived = call(
        &api,
        "workstreams.update",
        json!({
            "workstream_id": workstream,
            "expected_revision": 2,
            "state": "archived",
            "idempotency_key": "archive-alpha",
        }),
    )
    .unwrap();
    assert_eq!(archived["state"], "archived");
    assert_eq!(api.store.open_routed_request_count(&target).unwrap(), 0);
    assert!(api.store.unwoken_routed_requests(10).unwrap().is_empty());
    assert!(!api
        .store
        .global_open_items(now, 10)
        .unwrap()
        .iter()
        .any(|item| item.id == request.id));
    assert_eq!(
        approve(&api, &answer[0], "approve-late-answer").state,
        ProposalState::Failed
    );
    let detail = call(
        &api,
        "workstreams.get",
        json!({ "workstream_id": workstream }),
    )
    .unwrap();
    assert_eq!(detail["coordinator"]["open_requests"], 0);
    assert_eq!(
        detail["coordinator"]["routed_requests"][0]["work"],
        "Fix the nightly export."
    );
    let historical = api.store.routed_request(&request.id).unwrap().unwrap();
    assert_eq!(historical.work, "Fix the nightly export.");
    assert!(!historical.answered);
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

/// Completes a global turn at Auto opened by `trigger` with `route` as its block, runs its
/// autonomous pass, and returns how many cards ran and the proposal ids.
fn routed_by(
    api: &DaemonApi,
    turn: &str,
    trigger: TurnTrigger,
    route: &str,
) -> (usize, Vec<String>) {
    api.store
        .begin_conversation_turn_as(
            &ConversationTarget::Global,
            turn,
            "Checking on 3 open items.",
            "test-runtime",
            "1.0.0",
            trigger,
            Vec::new(),
        )
        .unwrap();
    api.store
        .record_conversation_turn_permission(
            turn,
            TurnPermission {
                level: PermissionLevel::Auto,
                profile: "test-profile".into(),
            },
        )
        .unwrap();
    let held = format!("```mcao-actions\n{{\"mcao_actions\": 1, \"actions\": [{route}]}}\n```");
    let block = parse_block(&held, BlockScope::Global).unwrap();
    let ids = api
        .store
        .complete_conversation_turn(turn, TurnBlock::Accepted(block))
        .unwrap()
        .unwrap();
    let ran = api.run_autonomous(turn, &ids, crate::executor::unix_now_ms());
    (ran, ids)
}

/// A wake turn does not route work again to a workstream that still holds an open routed request:
/// rewording the work does not make it new, so the card fails with the open request named and no
/// second request is made. A user turn still routes there, and a wake still routes to a workstream
/// with no open request (DPES-1106).
#[test]
fn a_wake_turn_does_not_route_again_to_a_workstream_holding_an_open_request() {
    let (_directory, api) = new_api();
    let alpha = create_workstream(&api, "Alpha", "alpha");
    let beta = create_workstream(&api, "Beta", "beta");
    let alpha_target = orchestrator_store::CoordinatorTarget::Workstream(alpha.clone());

    let (ran, first) = routed_by(&api, "g-user-1", TurnTrigger::User, &route_block(&alpha));
    assert_eq!(ran, 1);
    let open = proposal(&api, &first[0])
        .result_ref
        .unwrap()
        .strip_prefix("request:")
        .unwrap()
        .to_owned();

    let reworded = format!(
        r#"{{"kind": "coordinator.route", "workstream_id": "{alpha}", "work": "Continue the nightly export fix without duplicating it."}}"#
    );
    let (ran, again) = routed_by(&api, "g-wake-1", TurnTrigger::Wake, &reworded);
    assert_eq!(ran, 0);
    let refused = proposal(&api, &again[0]);
    assert_eq!(refused.state, ProposalState::Failed);
    assert_eq!(refused.denial.as_deref(), Some("route_request_still_open"));
    assert_eq!(
        refused.error_detail.as_deref(),
        Some(
            format!(
                "Workstream Alpha still has unanswered routed request {open}, so a wake cannot \
                 route additional work to it. Wait for its coordinator's answer, answer its \
                 questions with decision.answer, or raise decision.ask if only the user can help."
            )
            .as_str()
        )
    );
    assert_eq!(
        api.store
            .routed_requests_for_target(&alpha_target, 10)
            .unwrap()
            .len(),
        1
    );

    let (ran, other) = routed_by(&api, "g-wake-2", TurnTrigger::Wake, &route_block(&beta));
    assert_eq!(ran, 1);
    assert_eq!(proposal(&api, &other[0]).state, ProposalState::Executed);

    let (ran, user) = routed_by(&api, "g-user-2", TurnTrigger::User, &reworded);
    assert_eq!(ran, 1);
    assert_eq!(proposal(&api, &user[0]).state, ProposalState::Executed);
    assert_eq!(
        api.store
            .routed_requests_for_target(&alpha_target, 10)
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn concurrent_approved_wake_routes_cannot_both_commit() {
    let (directory, api) = new_api();
    let workstream = create_workstream(&api, "Alpha", "alpha");
    let target = orchestrator_store::CoordinatorTarget::Workstream(workstream.clone());
    let origins: Vec<String> = ["Check the export", "Investigate the nightly export"]
        .into_iter()
        .enumerate()
        .map(|(index, work)| {
            let route =
                json!({"kind": "coordinator.route", "workstream_id": workstream, "work": work});
            let ids = wake_turn(
                &api,
                &ConversationTarget::Global,
                BlockScope::Global,
                &format!("race-{index}"),
                &route.to_string(),
            );
            api.store
                .approve_action_proposal(&ids[0], super::authority::WAKE_AUTONOMOUS_ACTOR)
                .unwrap();
            ids[0].clone()
        })
        .collect();
    let second =
        orchestrator_store::SqliteStore::new(&directory.path().join("store.sqlite")).unwrap();
    let start = std::sync::Barrier::new(2);
    let create = |store: &orchestrator_store::SqliteStore, index: usize| {
        start.wait();
        store.create_routed_request_for_target(
            &format!("r-{index:016x}"),
            &target,
            "Check the nightly export",
            &origins[index],
        )
    };
    let (first, second) = std::thread::scope(|scope| {
        let other = scope.spawn(|| create(&second, 1));
        (create(&api.store, 0), other.join().unwrap())
    });
    let (winner, loser) = match (first, second) {
        (Ok(winner), Err(loser)) | (Err(loser), Ok(winner)) => (winner, loser),
        results => panic!("expected one route and one refusal: {results:?}"),
    };
    assert_eq!(
        orchestrator_store::CoordinatorError::of(&loser),
        Some(orchestrator_store::CoordinatorError::RouteRequestStillOpen),
        "{loser:?}"
    );
    assert_eq!(
        api.store.routed_requests_for_target(&target, 10).unwrap(),
        vec![winner.clone()]
    );
    assert_eq!(
        api.store
            .create_routed_request_for_target(
                &winner.id,
                &target,
                &winner.work,
                &winner.origin_proposal_id
            )
            .unwrap(),
        winner
    );
}

#[test]
fn recovery_refuses_an_approved_wake_route_if_another_request_opened() {
    for claimed in [false, true] {
        let (_directory, api) = new_api();
        let workstream = create_workstream(&api, "Alpha", "alpha");
        let actions = format!(
            r#"{{"kind": "coordinator.route", "workstream_id": "{workstream}", "work": "Wake work."}}"#
        );
        let ids = wake_turn(
            &api,
            &ConversationTarget::Global,
            BlockScope::Global,
            "wake-1",
            &actions,
        );
        api.store
            .approve_action_proposal(&ids[0], super::authority::WAKE_AUTONOMOUS_ACTOR)
            .unwrap();
        if claimed {
            let key = crate::idempotency::stable_id("action", &ids[0]);
            let params = json!({
                "target_kind": "workstream",
                "target_id": &workstream,
                "work": "Wake work.",
                "request_id": super::actions::request_id(&key),
                "origin_proposal_id": &ids[0],
            });
            let encoded = serde_json::to_string(&("coordinator.route", params)).unwrap();
            let digest = crate::idempotency::stable_id("fingerprint", &encoded);
            api.store
                .begin_idempotency(
                    &key,
                    "coordinator.route",
                    digest.strip_prefix("fingerprint-").unwrap(),
                )
                .unwrap();
        }
        let (ran, _) = routed_by(&api, "user-1", TurnTrigger::User, &route_block(&workstream));
        assert_eq!(ran, 1);

        api.reconcile_actions();
        let refused = proposal(&api, &ids[0]);
        assert_eq!(refused.state, ProposalState::Failed);
        assert_eq!(
            refused.error_code.as_deref(),
            Some("route_request_still_open")
        );
        let target = orchestrator_store::CoordinatorTarget::Workstream(workstream);
        assert_eq!(
            api.store
                .routed_requests_for_target(&target, 10)
                .unwrap()
                .len(),
            1
        );
    }
}

#[test]
fn recovery_allows_a_user_approved_wake_route_with_an_open_request() {
    let (_directory, api) = new_api();
    let workstream = create_workstream(&api, "Alpha", "alpha");
    let (ran, _) = routed_by(&api, "user-1", TurnTrigger::User, &route_block(&workstream));
    assert_eq!(ran, 1);
    let actions = format!(
        r#"{{"kind": "coordinator.route", "workstream_id": "{workstream}", "work": "Another user-approved request."}}"#
    );
    let ids = wake_turn(
        &api,
        &ConversationTarget::Global,
        BlockScope::Global,
        "wake-1",
        &actions,
    );
    api.store.approve_action_proposal(&ids[0], "user").unwrap();

    api.reconcile_actions();
    assert_eq!(proposal(&api, &ids[0]).state, ProposalState::Executed);
    let target = orchestrator_store::CoordinatorTarget::Workstream(workstream);
    assert_eq!(
        api.store
            .routed_requests_for_target(&target, 10)
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn recovery_preserves_a_wake_route_whose_request_was_already_created() {
    let (_directory, api) = new_api();
    let workstream = create_workstream(&api, "Alpha", "alpha");
    let actions = route_block(&workstream);
    let ids = wake_turn(
        &api,
        &ConversationTarget::Global,
        BlockScope::Global,
        "wake-1",
        &actions,
    );
    api.store
        .approve_action_proposal(&ids[0], super::authority::WAKE_AUTONOMOUS_ACTOR)
        .unwrap();
    let key = crate::idempotency::stable_id("action", &ids[0]);
    let request_id = super::actions::request_id(&key);
    let target = orchestrator_store::CoordinatorTarget::Workstream(workstream);
    api.store
        .create_routed_request_for_target(&request_id, &target, "Fix the nightly export.", &ids[0])
        .unwrap();

    api.reconcile_actions();
    let recovered = proposal(&api, &ids[0]);
    assert_eq!(recovered.state, ProposalState::Executed);
    assert_eq!(
        recovered.result_ref.as_deref(),
        Some(format!("request:{request_id}").as_str())
    );
    assert_eq!(
        api.store
            .routed_requests_for_target(&target, 10)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn cutover_01_workstream_coordinator_under_global() {
    use orchestrator_core::workstream::{Workstream, WorkstreamState};
    use orchestrator_store::CoordinatorTarget;

    let (_dir, api) = new_api();
    register_project(&api);
    let code = project_code(PROJECT);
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

    // Workstream A owns supervision for its task.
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

    // Answering the request does not make its unfinished task safe to archive.
    let archive_err = api
        .store
        .update_workstream(ws_a, 2, None, None, Some(WorkstreamState::Archived), "user")
        .unwrap_err();
    assert!(matches!(
        &archive_err,
        orchestrator_store::WorkstreamStoreError::Store(e)
            if orchestrator_store::CoordinatorError::of(e)
                == Some(orchestrator_store::CoordinatorError::OpenWork)
    ));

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

    // Workstream charter renders scope and permitted repositories.
    let charter = super::conversation_runtime::workstream_charter_for_test(&api.store, ws_a);
    assert!(charter.contains("Alpha"));
    assert!(charter.contains("Owns alpha flow."));
    assert!(charter.contains("Permitted repositories:"));
    assert!(charter.contains("Idle by default:"));
}

/// A charter names only the repositories its workstream declares, never a registered one it does
/// not (DPES-1288).
#[test]
fn workstream_charter_lists_only_its_declared_repositories() {
    use orchestrator_core::workstream::Workstream;

    let (_dir, api) = new_api();
    register_project(&api);
    let other = "/repo/payments";
    api.store
        .register_project(&orchestrator_core::records::Project {
            id: other.into(),
            root_path: other.into(),
            settings: json!({}),
        })
        .unwrap();
    api.store
        .create_workstream(
            &Workstream::new("ws-a", "Alpha", "Owns alpha flow.").unwrap(),
            "user",
        )
        .unwrap();
    api.store
        .add_workstream_repository("ws-a", 1, PROJECT, "user")
        .unwrap();

    let charter = super::conversation_runtime::workstream_charter_for_test(&api.store, "ws-a");
    let declared = super::conversation_snapshot::project_label(PROJECT);
    let undeclared = super::conversation_snapshot::project_label(other);
    assert!(
        charter.contains(&format!("Permitted repositories: {declared}\n")),
        "{charter}"
    );
    assert!(!charter.contains(&undeclared), "{charter}");
}

/// With repositories registered and none declared, the Permitted line says so, and no
/// repository's label appears in the charter (DPES-1288).
#[test]
fn workstream_charter_says_none_declared_when_repositories_are_registered() {
    use orchestrator_core::workstream::Workstream;

    let (_dir, api) = new_api();
    register_project(&api);
    api.store
        .create_workstream(
            &Workstream::new("ws-a", "Alpha", "Owns alpha flow.").unwrap(),
            "user",
        )
        .unwrap();

    let charter = super::conversation_runtime::workstream_charter_for_test(&api.store, "ws-a");
    let registered = super::conversation_snapshot::project_label(PROJECT);
    assert!(
        charter.contains("Permitted repositories: none declared yet\n"),
        "{charter}"
    );
    assert!(!charter.contains(&registered), "{charter}");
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
    register_project(&api);
    let code = project_code(PROJECT);
    let block = format!(
        r#"{{"kind": "workstream.create", "ref": "a", "title": "Exports", "repositories": ["{code}"]}}, {{"kind": "coordinator.route", "workstream_ref": "a", "work": "Fix the nightly export."}}"#
    );
    let ids = global_user_turn_at(&api, "g1", PermissionLevel::Restricted, &block);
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
fn a_wake_block_cannot_route_two_requests_to_the_workstream_a_create_makes() {
    let (_directory, api) = new_api();
    register_project(&api);
    let code = project_code(PROJECT);
    let block = format!(
        r#"{{"kind": "workstream.create", "ref": "a", "title": "Exports", "repositories": ["{code}"]}}, {{"kind": "coordinator.route", "workstream_ref": "a", "work": "Do the first part."}}, {{"kind": "coordinator.route", "workstream_ref": "a", "work": "Do the second part."}}"#
    );
    let ids = wake_turn(
        &api,
        &ConversationTarget::Global,
        BlockScope::Global,
        "g1",
        &block,
    );
    assert_eq!(
        api.run_autonomous("g1", &ids, crate::executor::unix_now_ms()),
        2
    );
    assert_eq!(proposal(&api, &ids[0]).state, ProposalState::Executed);
    assert_eq!(proposal(&api, &ids[1]).state, ProposalState::Executed);
    let denied = proposal(&api, &ids[2]);
    assert_eq!(denied.state, ProposalState::Failed, "{denied:?}");
    assert_eq!(denied.denial.as_deref(), Some("route_request_still_open"));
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
    assert!(api
        .store
        .routed_requests_for_target(
            &orchestrator_store::CoordinatorTarget::Workstream(workstream),
            10
        )
        .unwrap()
        .is_empty());
}

/// Archives an idle workstream as the user does.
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
