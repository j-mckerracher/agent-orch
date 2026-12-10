//! Sub-workstreams, step I2: a top-level workstream's coordinator splits work off on its own
//! wake turn, and the bounds that no agent can widen (depth, breadth, repository subset, direct
//! children only). Every test drives an in-process `DaemonApi` over a real store and calls the
//! autonomy pass directly, as the matcher thread does. No agent CLI is launched: the project
//! roots do not exist.

use std::sync::Arc;

use orchestrator_agents::modes::{self, ModeRequest, ResolvedMode};
use orchestrator_core::orchestrator_action::{parse_block, BlockScope};
use orchestrator_core::question::QuestionStance;
use orchestrator_core::supervision::ManualClock;
use orchestrator_core::workstream::{Objective, Workstream, MAX_CHILD_WORKSTREAMS};
use orchestrator_diagnostics::Diagnostics;
use orchestrator_store::{
    ConversationTarget, CoordinatorTarget, ProposalState, SettingsPatch, TurnBlock, TurnPermission,
    TurnTrigger, WakeKind,
};

use super::actions::project_code;
use super::actions_task_tests::{assert_failed, register_project, submit_queued, ALPHA};
use super::actions_tests::{call, new_api, proposal};
use super::authority::WAKE_AUTONOMOUS_ACTOR;
use super::conversation_runtime::{
    Choice, ConversationRuntime, ConversationService, ReplySink, RuntimeFailure, RuntimeIdentity,
    TurnControl, TurnRequest,
};
use super::conversation_snapshot::build_snapshot;
use super::wake::WakeService;
use super::*;
use crate::activity::ActivityBoard;

const BETA: &str = "/private/canary-root/beta";
const WORDS: &str = "Split the work.";

/// A top-level workstream that declares ALPHA.
fn top_declaring_alpha(api: &DaemonApi, id: &str) {
    register_project(api, ALPHA);
    api.store
        .create_workstream(&Workstream::new(id, "Top", "").unwrap(), "user")
        .unwrap();
    api.store
        .add_workstream_repository(id, 1, ALPHA, "user")
        .unwrap();
}

fn sub_of(api: &DaemonApi, id: &str, parent: &str, repositories: &[&str]) {
    api.store
        .create_workstream(
            &Workstream::new(id, "Sub", "")
                .unwrap()
                .with_parent(parent)
                .unwrap()
                .with_repositories(repositories.iter().map(|r| (*r).to_owned()).collect())
                .unwrap(),
            "user",
        )
        .unwrap();
}

fn begin_turn(api: &DaemonApi, target: &ConversationTarget, id: &str, trigger: TurnTrigger) {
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

fn held(actions: &str) -> String {
    format!("```mcao-actions\n{{\"mcao_actions\": 1, \"actions\": [{actions}]}}\n```")
}

/// Completes a begun turn of the top-level workstream `workstream` as the runtime does: parsed in
/// its scope, with each create's parent filled in.
fn complete_workstream_turn(
    api: &DaemonApi,
    workstream: &str,
    turn: &str,
    actions: &str,
) -> Vec<String> {
    let block = parse_block(&held(actions), BlockScope::Workstream(workstream))
        .unwrap()
        .with_create_parent(workstream);
    api.store
        .complete_conversation_turn(turn, TurnBlock::Accepted(block))
        .unwrap()
        .expect("the turn is open")
}

/// A Global user turn, completed with `actions`.
fn complete_global_turn(api: &DaemonApi, turn: &str, actions: &str) -> Vec<String> {
    begin_turn(api, &ConversationTarget::Global, turn, TurnTrigger::User);
    let block = parse_block(&held(actions), BlockScope::Global).unwrap();
    api.store
        .complete_conversation_turn(turn, TurnBlock::Accepted(block))
        .unwrap()
        .expect("the turn is open")
}

fn run(api: &DaemonApi, turn: &str, ids: &[String]) -> usize {
    api.run_autonomous(turn, ids, crate::executor::unix_now_ms())
}

fn always_decide(api: &DaemonApi) {
    api.store
        .update_orchestrator_settings(&SettingsPatch {
            question_stance: Some(QuestionStance::AlwaysDecide),
            ..SettingsPatch::default()
        })
        .unwrap();
}

fn create_in(code: &str, extra: &str) -> String {
    format!(
        r#"{{"kind": "workstream.create", "title": "Fixes in {code}", "repositories": ["{code}"]{extra}}}"#
    )
}

/// The card was refused for good with `code`, and the words say why.
fn assert_denied(api: &DaemonApi, id: &str, code: &str, words: &str) {
    let card = proposal(api, id);
    assert_eq!(card.state, ProposalState::Failed, "{card:?}");
    assert_eq!(
        card.error_code.as_deref(),
        Some("action_denied"),
        "{card:?}"
    );
    assert_eq!(card.denial.as_deref(), Some(code), "{card:?}");
    assert!(
        card.error_detail
            .as_deref()
            .unwrap_or_default()
            .contains(words),
        "{card:?}"
    );
}

#[test]
fn a_top_level_wake_turn_splits_moves_work_and_routes_in_one_block_with_no_approval() {
    let (_directory, api) = new_api();
    top_declaring_alpha(&api, "ws-top");
    api.store
        .add_objective(
            &Objective::new("obj-1", "ws-top", "Plan the export fixes", "", Vec::new()).unwrap(),
            "user",
        )
        .unwrap();
    let with_objective = submit_queued(&api, "k-1", "Part of the objective.");
    api.store
        .link_task("ws-top", &with_objective, Some("obj-1"))
        .unwrap();
    let loose = submit_queued(&api, "k-2", "A task of its own.");
    api.store.link_task("ws-top", &loose, None).unwrap();

    let code = project_code(ALPHA);
    let actions = format!(
        r#"{create}, {{"kind": "workstream.transfer_work", "target_workstream_ref": "a", "objective_ids": ["obj-1"], "task_ids": ["{loose}"]}}, {{"kind": "coordinator.route", "workstream_ref": "a", "work": "Fix the nightly export."}}"#,
        create = create_in(&code, r#", "ref": "a""#),
    );
    begin_turn(
        &api,
        &ConversationTarget::Workstream("ws-top".into()),
        "wake-1",
        TurnTrigger::Wake,
    );
    let ids = complete_workstream_turn(&api, "ws-top", "wake-1", &actions);

    assert_eq!(run(&api, "wake-1", &ids), 3);
    for id in &ids {
        let card = proposal(&api, id);
        assert_eq!(card.state, ProposalState::Executed, "{card:?}");
        assert_eq!(
            api.store.proposal_approver(id).unwrap().as_deref(),
            Some(WAKE_AUTONOMOUS_ACTOR)
        );
    }
    let child = proposal(&api, &ids[0]).result_ref.unwrap();
    let made = api.store.get_workstream(&child).unwrap();
    assert_eq!(made.parent_id.as_deref(), Some("ws-top"));
    assert_eq!(made.repositories, [ALPHA.to_owned()]);
    // The objective and both tasks follow the transfer.
    assert_eq!(
        api.store.get_objective("obj-1").unwrap().workstream_id,
        child
    );
    for task in [&with_objective, &loose] {
        let link = api.store.workstream_task_link(task).unwrap().unwrap();
        assert_eq!(link.workstream_id, child, "{task}");
    }
    assert_eq!(
        api.store
            .workstream_task_link(&with_objective)
            .unwrap()
            .unwrap()
            .objective_id
            .as_deref(),
        Some("obj-1")
    );
    // The route reached the child, and its origin is the parent's own card.
    let request = proposal(&api, &ids[2])
        .result_ref
        .unwrap()
        .strip_prefix("request:")
        .unwrap()
        .to_owned();
    let stored = api.store.routed_request(&request).unwrap().unwrap();
    assert_eq!(stored.target, CoordinatorTarget::Workstream(child));
    assert_eq!(stored.origin_proposal_id, ids[2]);
}

#[test]
fn workstreams_get_gives_a_sub_workstream_its_routed_requests_and_a_top_level_one_none() {
    let (_directory, api) = new_api();
    top_declaring_alpha(&api, "ws-top");
    let code = project_code(ALPHA);
    let actions = format!(
        r#"{create}, {{"kind": "coordinator.route", "workstream_ref": "a", "work": "Fix the nightly export."}}"#,
        create = create_in(&code, r#", "ref": "a""#),
    );
    begin_turn(
        &api,
        &ConversationTarget::Workstream("ws-top".into()),
        "wake-1",
        TurnTrigger::Wake,
    );
    let ids = complete_workstream_turn(&api, "ws-top", "wake-1", &actions);
    assert_eq!(run(&api, "wake-1", &ids), 2);
    let child = proposal(&api, &ids[0]).result_ref.unwrap();

    let sub = call(&api, "workstreams.get", json!({"workstream_id": child})).unwrap();
    assert_eq!(sub["workstream"]["parent_id"], "ws-top");
    assert_eq!(sub["coordinator"]["open_requests"], 1);
    assert_eq!(
        sub["coordinator"]["routed_requests"][0]["work"],
        "Fix the nightly export."
    );
    assert_eq!(sub["coordinator"]["routed_requests"][0]["answered"], false);
    assert_eq!(sub["coordinator"]["reports"], json!([]));

    let top = call(&api, "workstreams.get", json!({"workstream_id": "ws-top"})).unwrap();
    assert_eq!(top["active_children"], 1);
    assert!(top.get("coordinator").is_none(), "{top}");
}

#[test]
fn a_ninth_sub_workstream_is_refused_for_good_and_writes_one_breadth_cap_hit() {
    let (_directory, api) = new_api();
    top_declaring_alpha(&api, "ws-top");
    for index in 0..MAX_CHILD_WORKSTREAMS {
        sub_of(&api, &format!("kid-{index}"), "ws-top", &[ALPHA]);
    }
    let code = project_code(ALPHA);
    let actions = format!(
        r#"{create}, {{"kind": "workstream.transfer_work", "target_workstream_ref": "a", "task_ids": ["task-1"]}}, {{"kind": "coordinator.route", "workstream_ref": "a", "work": "Fix it."}}"#,
        create = create_in(&code, r#", "ref": "a""#),
    );
    begin_turn(
        &api,
        &ConversationTarget::Workstream("ws-top".into()),
        "wake-1",
        TurnTrigger::Wake,
    );
    let ids = complete_workstream_turn(&api, "ws-top", "wake-1", &actions);

    assert_eq!(run(&api, "wake-1", &ids), 0);
    assert_denied(&api, &ids[0], "breadth_cap_reached", "most sub-workstreams");
    // What hung off the refused create fails with it and writes nothing of its own.
    for dependent in &ids[1..] {
        assert_eq!(proposal(&api, dependent).state, ProposalState::Failed);
    }
    let counts = api.store.workstream_cap_hit_counts("ws-top").unwrap();
    assert_eq!((counts.breadth, counts.depth), (1, 0));
    assert_eq!(api.store.list_child_workstreams("ws-top").unwrap().len(), 8);

    // Looking at the same turn again, as the restart path does, records nothing more.
    assert_eq!(run(&api, "wake-1", &ids), 0);
    assert_eq!(
        api.store
            .workstream_cap_hit_counts("ws-top")
            .unwrap()
            .breadth,
        1
    );

    // A freed slot takes the next create.
    let mut archived = api.store.get_workstream("kid-0").unwrap();
    archived.state = orchestrator_core::workstream::WorkstreamState::Archived;
    api.store
        .update_workstream(
            "kid-0",
            archived.revision,
            None,
            None,
            Some(archived.state),
            "user",
        )
        .unwrap();
    begin_turn(
        &api,
        &ConversationTarget::Workstream("ws-top".into()),
        "wake-2",
        TurnTrigger::Wake,
    );
    let again = complete_workstream_turn(&api, "ws-top", "wake-2", &create_in(&code, ""));
    assert_eq!(run(&api, "wake-2", &again), 1);
    assert_eq!(proposal(&api, &again[0]).state, ProposalState::Executed);
}

#[test]
fn a_child_may_declare_only_repositories_its_parent_declares() {
    let (_directory, api) = new_api();
    top_declaring_alpha(&api, "ws-top");
    register_project(&api, BETA);
    begin_turn(
        &api,
        &ConversationTarget::Workstream("ws-top".into()),
        "wake-1",
        TurnTrigger::Wake,
    );
    let ids = complete_workstream_turn(
        &api,
        "ws-top",
        "wake-1",
        &format!(
            "{}, {}",
            create_in(&project_code(BETA), ""),
            create_in(&project_code(ALPHA), "")
        ),
    );

    assert_eq!(run(&api, "wake-1", &ids), 1);
    assert_denied(
        &api,
        &ids[0],
        "repository_not_in_parent",
        "only repositories its parent",
    );
    assert_eq!(proposal(&api, &ids[1]).state, ProposalState::Executed);
    // A subset is no cap hit, and only the second create made a child.
    let counts = api.store.workstream_cap_hit_counts("ws-top").unwrap();
    assert_eq!((counts.breadth, counts.depth), (0, 0));
    assert_eq!(api.store.list_child_workstreams("ws-top").unwrap().len(), 1);
}

#[test]
fn a_workstream_routes_and_moves_work_only_to_its_own_sub_workstreams() {
    let (_directory, api) = new_api();
    top_declaring_alpha(&api, "ws-top");
    api.store
        .create_workstream(&Workstream::new("ws-other", "Other", "").unwrap(), "user")
        .unwrap();
    sub_of(&api, "kid", "ws-top", &[ALPHA]);
    begin_turn(
        &api,
        &ConversationTarget::Workstream("ws-top".into()),
        "wake-1",
        TurnTrigger::Wake,
    );
    let ids = complete_workstream_turn(
        &api,
        "ws-top",
        "wake-1",
        r#"{"kind": "coordinator.route", "workstream_id": "ws-other", "work": "Not mine."},
           {"kind": "workstream.transfer_work", "target_workstream_id": "ws-other", "task_ids": ["task-1"]},
           {"kind": "coordinator.route", "workstream_id": "kid", "work": "Mine."}"#,
    );

    assert_eq!(run(&api, "wake-1", &ids), 1);
    assert_denied(
        &api,
        &ids[0],
        "route_target_not_direct_child",
        "only to its own",
    );
    assert_denied(
        &api,
        &ids[1],
        "transfer_target_not_direct_child",
        "only into its own",
    );
    assert_eq!(proposal(&api, &ids[2]).state, ProposalState::Executed);
}

#[test]
fn a_refused_transfer_fails_with_the_stores_own_code_and_moves_nothing() {
    let (_directory, api) = new_api();
    top_declaring_alpha(&api, "ws-top");
    sub_of(&api, "kid", "ws-top", &[ALPHA]);
    let task = submit_queued(&api, "k-1", "Stays where it is.");
    api.store.link_task("ws-top", &task, None).unwrap();
    begin_turn(
        &api,
        &ConversationTarget::Workstream("ws-top".into()),
        "wake-1",
        TurnTrigger::Wake,
    );
    let ids = complete_workstream_turn(
        &api,
        "ws-top",
        "wake-1",
        &format!(
            r#"{{"kind": "workstream.transfer_work", "target_workstream_id": "kid", "objective_ids": ["obj-ghost"], "task_ids": ["{task}"]}}"#
        ),
    );

    assert_eq!(run(&api, "wake-1", &ids), 1);
    let card = proposal(&api, &ids[0]);
    assert_eq!(card.state, ProposalState::Failed, "{card:?}");
    assert_eq!(
        card.error_code.as_deref(),
        Some("objective_not_in_source"),
        "{card:?}"
    );
    // The detail names what blocked it.
    assert!(
        card.error_detail
            .as_deref()
            .is_some_and(|detail| detail.contains("obj-ghost")),
        "{card:?}"
    );
    // Nothing moved: the store refuses a whole transfer or none of it.
    let link = api.store.workstream_task_link(&task).unwrap().unwrap();
    assert_eq!(link.workstream_id, "ws-top");
}

#[test]
fn global_routes_to_a_top_level_workstream_but_never_directly_to_a_sub_workstream() {
    let (_directory, api) = new_api();
    top_declaring_alpha(&api, "ws-top");
    sub_of(&api, "kid", "ws-top", &[ALPHA]);
    let ids = complete_global_turn(
        &api,
        "g-1",
        r#"{"kind": "coordinator.route", "workstream_id": "kid", "work": "Straight to the child."},
           {"kind": "coordinator.route", "workstream_id": "ws-top", "work": "Through the parent."}"#,
    );

    assert_eq!(run(&api, "g-1", &ids), 1);
    assert_denied(
        &api,
        &ids[0],
        "sub_workstream_direct_route_refused",
        "Route the work to its parent",
    );
    assert_eq!(proposal(&api, &ids[1]).state, ProposalState::Executed);

    // A user's approval of the same card meets the store's own refusal, with the same code.
    let approved = complete_global_turn(
        &api,
        "g-2",
        r#"{"kind": "coordinator.route", "workstream_id": "kid", "work": "Straight to the child, again."}"#,
    );
    let direct = super::actions_tests::resolve(&api, &approved[0], "approve", "k-direct").unwrap();
    assert_failed(&direct, "sub_workstream_direct_route_refused");
    // The card says how to proceed, not only the code.
    assert!(
        proposal(&api, &approved[0])
            .error_detail
            .as_deref()
            .is_some_and(|detail| detail.contains("Route the work to its parent workstream")),
        "{direct}"
    );
    assert!(api
        .store
        .routed_requests_for_target(&CoordinatorTarget::Workstream("kid".into()), 10)
        .unwrap()
        .is_empty());
}

#[test]
fn under_always_decide_every_refused_split_is_refused_back_with_its_own_reason_and_none_waits() {
    let (_directory, api) = new_api();
    top_declaring_alpha(&api, "ws-top");
    register_project(&api, BETA);
    api.store
        .create_workstream(&Workstream::new("ws-other", "Other", "").unwrap(), "user")
        .unwrap();
    always_decide(&api);
    begin_turn(
        &api,
        &ConversationTarget::Workstream("ws-top".into()),
        "wake-1",
        TurnTrigger::Wake,
    );
    let ids = complete_workstream_turn(
        &api,
        "ws-top",
        "wake-1",
        &format!(
            r#"{outside}, {{"kind": "coordinator.route", "workstream_id": "ws-other", "work": "Not mine."}}, {{"kind": "workstream.transfer_work", "target_workstream_id": "ws-other", "task_ids": ["task-1"]}}"#,
            outside = create_in(&project_code(BETA), "")
        ),
    );

    assert_eq!(run(&api, "wake-1", &ids), 0);
    assert_denied(
        &api,
        &ids[0],
        "repository_not_in_parent",
        "only repositories its parent",
    );
    assert_denied(
        &api,
        &ids[1],
        "route_target_not_direct_child",
        "only to its own",
    );
    assert_denied(
        &api,
        &ids[2],
        "transfer_target_not_direct_child",
        "only into its own",
    );

    // The breadth cap too, and Global's route to a sub-workstream.
    for index in 0..MAX_CHILD_WORKSTREAMS {
        sub_of(&api, &format!("kid-{index}"), "ws-top", &[ALPHA]);
    }
    begin_turn(
        &api,
        &ConversationTarget::Workstream("ws-top".into()),
        "wake-2",
        TurnTrigger::Wake,
    );
    let capped = complete_workstream_turn(
        &api,
        "ws-top",
        "wake-2",
        &create_in(&project_code(ALPHA), ""),
    );
    assert_eq!(run(&api, "wake-2", &capped), 0);
    assert_denied(
        &api,
        &capped[0],
        "breadth_cap_reached",
        "most sub-workstreams",
    );
    let global = complete_global_turn(
        &api,
        "g-1",
        r#"{"kind": "coordinator.route", "workstream_id": "kid-1", "work": "Straight down."}"#,
    );
    assert_eq!(run(&api, "g-1", &global), 0);
    assert_denied(
        &api,
        &global[0],
        "sub_workstream_direct_route_refused",
        "its parent",
    );

    assert!(api
        .store
        .pending_action_proposals(usize::MAX)
        .unwrap()
        .is_empty());
}

/// Answers every turn with `reply`.
struct ReplyRuntime {
    reply: String,
}

struct NoControl;

impl TurnControl for NoControl {
    fn cancel(&self) {}
}

impl ConversationRuntime for ReplyRuntime {
    fn permission(
        &self,
        _choice: Option<&Choice>,
        mode: &ModeRequest,
    ) -> Result<Option<ResolvedMode>, RuntimeFailure> {
        Ok(modes::resolve("codex", mode))
    }

    fn identity(&self, _choice: Option<&Choice>) -> RuntimeIdentity {
        RuntimeIdentity {
            name: "test-runtime".into(),
            version: "1.0.0".into(),
        }
    }

    fn start_turn(
        &self,
        _request: TurnRequest,
        sink: ReplySink,
    ) -> Result<Box<dyn TurnControl>, RuntimeFailure> {
        let _ = sink.delta(&self.reply);
        sink.complete();
        Ok(Box::new(NoControl))
    }
}

fn api_replying(reply: &str) -> (tempfile::TempDir, DaemonApi) {
    let directory = tempfile::tempdir().unwrap();
    let mut api = DaemonApi::new(directory.path()).unwrap();
    api.conversations = ConversationService::new(
        api.store.clone(),
        api.project_roots.clone(),
        Arc::new(ReplyRuntime {
            reply: reply.to_owned(),
        }),
        Arc::new(super::conversation_agent::StoreWorkstreams(
            api.store.clone(),
        )),
        true,
        api.config.load.clone(),
        api.config.provider_limits.clone(),
    );
    (directory, api)
}

fn send_to_workstream(api: &DaemonApi, workstream: &str, key: &str) -> Value {
    api.dispatch_in(
        "conversations.send",
        json!({
            "target": {"kind": "workstream", "workstream_id": workstream},
            "text": WORDS,
            "idempotency_key": key,
            "permission": "restricted",
        }),
        &CallContext::new(&[Capability::OrchestratorActions]),
    )
    .unwrap()
}

/// A parent workstream and its direct child each keep their own conversation, and Global keeps
/// its own: a send is stored in the conversation it names and in no other.
#[test]
fn conversations_and_reports_serve_global_workstreams_and_sub_workstreams() {
    let (_directory, api) = api_replying("Noted.");
    top_declaring_alpha(&api, "ws-top");
    sub_of(&api, "kid", "ws-top", &[ALPHA]);
    let global = json!({"kind": "global"});
    let parent = json!({"kind": "workstream", "workstream_id": "ws-top"});
    let child = json!({"kind": "workstream", "workstream_id": "kid"});
    for (target, key, text) in [
        (&global, "k-global", "GLOBAL-ISOLATION-MSG"),
        (&parent, "k-parent", "PARENT-ISOLATION-MSG"),
        (&child, "k-child", "CHILD-ISOLATION-MSG"),
    ] {
        api.dispatch(
            "conversations.send",
            json!({"target": target, "text": text, "idempotency_key": key, "permission": "restricted"}),
        )
        .unwrap();
    }
    for (target, expected) in [
        (&global, "GLOBAL-ISOLATION-MSG"),
        (&parent, "PARENT-ISOLATION-MSG"),
        (&child, "CHILD-ISOLATION-MSG"),
    ] {
        let page = api
            .dispatch(
                "conversations.get",
                json!({"target": target, "after_sequence": 0}),
            )
            .unwrap();
        let user_messages: Vec<&str> = page["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|entry| entry["kind"] == "user_message")
            .filter_map(|entry| entry["body"].as_str())
            .collect();
        assert_eq!(user_messages, vec![expected], "{page}");
    }
    let reports = api.dispatch("reports.list", json!({})).unwrap();
    assert!(reports["reports"].is_array(), "{reports}");
}

#[test]
fn a_sub_workstream_cannot_split_and_each_refused_action_writes_one_depth_cap_hit() {
    let reply = format!(
        "Splitting.\n{}",
        held(
            r#"{"kind": "workstream.create", "ref": "a", "title": "Deeper", "repositories": ["p-3fa9c1d2"]},
               {"kind": "workstream.transfer_work", "target_workstream_ref": "a", "task_ids": ["task-1"]},
               {"kind": "coordinator.route", "workstream_ref": "a", "work": "Deeper work."},
               {"kind": "workstream.update", "workstream_id": "kid", "expected_revision": 1, "title": "Renamed"}"#
        )
    );
    let (_directory, api) = api_replying(&reply);
    top_declaring_alpha(&api, "ws-top");
    sub_of(&api, "kid", "ws-top", &[ALPHA]);

    let sent = send_to_workstream(&api, "kid", "k-1");
    assert_eq!(sent["turn"]["action_block"], "accepted", "{sent}");

    // Three of the four actions were the third level: one row each, on the sub-workstream that
    // refused. Its own update is no cap hit.
    let counts = api.store.workstream_cap_hit_counts("kid").unwrap();
    assert_eq!((counts.depth, counts.breadth), (3, 0));
    assert_eq!(
        api.store.workstream_cap_hit_counts("ws-top").unwrap().depth,
        0
    );
    assert_eq!(api.store.list_child_workstreams("kid").unwrap().len(), 0);

    // The next snapshot tells it why, and what to do instead.
    let text = build_snapshot(
        &api.store,
        &ConversationTarget::Workstream("kid".into()),
        true,
        &api.config.load.read(std::time::Instant::now()),
    );
    assert!(
        text.contains("action 0 workstream.create refused: depth_cap_reached"),
        "{text}"
    );
    assert!(
        text.contains("action 2 coordinator.route refused: depth_cap_reached"),
        "{text}"
    );
    assert!(text.contains("split sideways"), "{text}");
}

#[test]
fn a_top_level_reply_that_splits_stores_the_card_with_its_parent_filled_in() {
    let reply = format!(
        "Splitting.\n{}",
        held(r#"{"kind": "workstream.create", "title": "Export fixes", "repositories": ["p-3fa9c1d2"]}"#)
    );
    let (_directory, api) = api_replying(&reply);
    top_declaring_alpha(&api, "ws-top");
    // No cap hit is written for a create that is allowed.
    let sent = send_to_workstream(&api, "ws-top", "k-1");
    assert_eq!(sent["turn"]["action_block"], "accepted", "{sent}");
    let pending = call(&api, "actions.pending", json!({})).unwrap();
    let cards = pending["proposals"].as_array().unwrap();
    assert_eq!(cards.len(), 1, "{pending}");
    assert!(
        cards
            .iter()
            .all(|card| card["params"]["parent_workstream_id"] == "ws-top"),
        "{pending}"
    );
    let counts = api.store.workstream_cap_hit_counts("ws-top").unwrap();
    assert_eq!((counts.depth, counts.breadth), (0, 0));
}

/// The wake service of `api` on `clock`, whose time the test moves by hand.
fn wake_on(api: &DaemonApi, clock: &Arc<ManualClock>) -> WakeService {
    WakeService::new(
        api.store.clone(),
        api.conversations.clone(),
        Arc::new(ActivityBoard::default()),
        clock.clone(),
        api.config.load.clone(),
        Diagnostics::memory(),
        api.stalls.clone(),
    )
}

/// A top-level `ws-top` that splits one child off and routes to it on its own wake turn. Returns the
/// child's id and the id of the request routed to it.
fn split_off_and_route(api: &DaemonApi) -> (String, String) {
    top_declaring_alpha(api, "ws-top");
    let code = project_code(ALPHA);
    let actions = format!(
        r#"{create}, {{"kind": "coordinator.route", "workstream_ref": "a", "work": "Fix the nightly export."}}"#,
        create = create_in(&code, r#", "ref": "a""#),
    );
    begin_turn(
        api,
        &ConversationTarget::Workstream("ws-top".into()),
        "wake-1",
        TurnTrigger::Wake,
    );
    let ids = complete_workstream_turn(api, "ws-top", "wake-1", &actions);
    assert_eq!(run(api, "wake-1", &ids), 2);
    let child = proposal(api, &ids[0]).result_ref.unwrap();
    let request = proposal(api, &ids[1])
        .result_ref
        .unwrap()
        .strip_prefix("request:")
        .unwrap()
        .to_owned();
    (child, request)
}

#[test]
fn a_stalled_sub_workstream_gives_its_parent_exactly_one_notice() {
    let (_directory, api) = new_api();
    split_off_and_route(&api);
    let clock = Arc::new(ManualClock::new(crate::executor::unix_now_ms()));
    let base_interval_secs = api
        .store
        .orchestrator_settings()
        .unwrap()
        .supervision
        .base_interval_secs;
    clock.advance(u64::from(base_interval_secs) * 2 * 1000 + 60_000);
    let wake = wake_on(&api, &clock);
    wake.tick().unwrap();
    wake.tick().unwrap();

    let parent = api
        .store
        .wake_records_page("conversation:workstream:ws-top", 50)
        .unwrap()
        .0;
    let notices: Vec<_> = parent
        .iter()
        .filter(|record| record.dedupe_key.starts_with("child_stall:"))
        .collect();
    assert_eq!(notices.len(), 1, "{parent:?}");
    assert_eq!(notices[0].kind, WakeKind::CoordinatorReport);
    let global = api
        .store
        .wake_records_page("conversation:global", 50)
        .unwrap()
        .0;
    assert!(global
        .iter()
        .all(|record| !record.dedupe_key.starts_with("child_stall:")));
}

#[test]
fn a_sub_workstreams_report_wakes_its_parent_and_never_global() {
    let (_directory, api) = new_api();
    let (child, request) = split_off_and_route(&api);
    begin_turn(
        &api,
        &ConversationTarget::Workstream(child.clone()),
        "wake-kid",
        TurnTrigger::Wake,
    );
    let report = format!(
        r#"{{"kind": "coordinator.report", "verb": "answer", "request": "{request}", "note": "The export runs again."}}"#
    );
    let block = parse_block(&held(&report), BlockScope::SubWorkstream(&child)).unwrap();
    let ids = api
        .store
        .complete_conversation_turn("wake-kid", TurnBlock::Accepted(block))
        .unwrap()
        .expect("the turn is open");
    assert_eq!(run(&api, "wake-kid", &ids), 1);

    let clock = Arc::new(ManualClock::new(crate::executor::unix_now_ms()));
    wake_on(&api, &clock).tick().unwrap();
    let parent = api
        .store
        .wake_records_page("conversation:workstream:ws-top", 50)
        .unwrap()
        .0;
    assert!(
        parent
            .iter()
            .any(|record| record.kind == WakeKind::CoordinatorReport),
        "{parent:?}"
    );
    let global = api
        .store
        .wake_records_page("conversation:global", 50)
        .unwrap()
        .0;
    assert!(
        global
            .iter()
            .all(|record| record.kind != WakeKind::CoordinatorReport),
        "{global:?}"
    );
}

#[test]
fn a_top_level_workstreams_report_still_wakes_global() {
    let (_directory, api) = new_api();
    top_declaring_alpha(&api, "ws-top");
    api.store
        .begin_conversation_turn_as(
            &ConversationTarget::Global,
            "g-wake",
            WORDS,
            "test-runtime",
            "1.0.0",
            TurnTrigger::Wake,
            Vec::new(),
        )
        .unwrap();
    api.store
        .record_conversation_turn_permission(
            "g-wake",
            TurnPermission {
                level: PermissionLevel::Auto,
                profile: "test-profile".into(),
            },
        )
        .unwrap();
    let route = r#"{"kind": "coordinator.route", "workstream_id": "ws-top", "work": "Fix the nightly export."}"#;
    let block = parse_block(&held(route), BlockScope::Global).unwrap();
    let ids = api
        .store
        .complete_conversation_turn("g-wake", TurnBlock::Accepted(block))
        .unwrap()
        .expect("the turn is open");
    assert_eq!(run(&api, "g-wake", &ids), 1);
    let request = proposal(&api, &ids[0])
        .result_ref
        .unwrap()
        .strip_prefix("request:")
        .unwrap()
        .to_owned();

    begin_turn(
        &api,
        &ConversationTarget::Workstream("ws-top".into()),
        "wake-top",
        TurnTrigger::Wake,
    );
    let report = format!(
        r#"{{"kind": "coordinator.report", "verb": "answer", "request": "{request}", "note": "The export runs again."}}"#
    );
    let ids = complete_workstream_turn(&api, "ws-top", "wake-top", &report);
    assert_eq!(run(&api, "wake-top", &ids), 1);

    let clock = Arc::new(ManualClock::new(crate::executor::unix_now_ms()));
    wake_on(&api, &clock).tick().unwrap();
    let global = api
        .store
        .wake_records_page("conversation:global", 50)
        .unwrap()
        .0;
    assert!(
        global
            .iter()
            .any(|record| record.kind == WakeKind::CoordinatorReport),
        "{global:?}"
    );
}
