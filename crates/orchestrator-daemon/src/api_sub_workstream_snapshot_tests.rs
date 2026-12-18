//! Sub-workstreams, step I4: what each conversation's snapshot shows of the hierarchy, and the split
//! nudge. Every test drives an in-process `DaemonApi` over a real store and builds the snapshot
//! directly, so no agent CLI is launched.

use orchestrator_core::knowledge::DocumentKind;
use orchestrator_core::orchestrator_action::{parse_block, BlockScope};
use orchestrator_core::permission::PermissionLevel;
use orchestrator_core::workstream::{Workstream, MAX_CHILD_WORKSTREAMS};
use orchestrator_store::{
    ConversationTarget, DocumentInput, DocumentWriter, TurnBlock, TurnPermission,
};

use super::actions::project_code;
use super::actions_task_tests::{register_project, submit_queued, ALPHA};
use super::actions_tests::new_api;
use super::conversation_snapshot::{build_snapshot_from, build_turn_snapshot};
use super::split_nudge::{proposes_split, SplitNudges};
use super::*;

/// The snapshot's budget, in bytes.
const SNAPSHOT_BYTES: usize = 8 * 1024;
/// The words of the nudge line the snapshot shows, after its count.
const NUDGE_MARK: &str = "exceed the 10-task snapshot view";
const WORDS: &str = "Look at the workstream.";

fn held(actions: &str) -> String {
    format!("```mcao-actions\n{{\"mcao_actions\": 1, \"actions\": [{actions}]}}\n```")
}

/// A top-level workstream `id` that declares ALPHA. Registers ALPHA, so a test makes one.
fn top(api: &DaemonApi, id: &str) {
    register_project(api, ALPHA);
    api.store
        .create_workstream(
            &Workstream::new(id, format!("Top {id}"), "").unwrap(),
            "user",
        )
        .unwrap();
    api.store
        .add_workstream_repository(id, 1, ALPHA, "user")
        .unwrap();
}

/// A sub-workstream `id` of `parent` that declares ALPHA.
fn child(api: &DaemonApi, id: &str, title: &str, parent: &str) {
    let workstream = Workstream::new(id, title, "")
        .unwrap()
        .with_parent(parent)
        .unwrap()
        .with_repositories(vec![ALPHA.to_owned()])
        .unwrap();
    api.store.create_workstream(&workstream, "user").unwrap();
}

/// `count` queued tasks linked to `workstream`, each named by `prefix` and its index.
fn open_tasks(api: &DaemonApi, workstream: &str, prefix: &str, count: usize) -> Vec<String> {
    (0..count)
        .map(|index| {
            let task = submit_queued(
                api,
                &format!("{prefix}-{index}"),
                &format!("Work {prefix} {index}."),
            );
            api.store.link_task(workstream, &task, None).unwrap();
            task
        })
        .collect()
}

/// Begins a user turn named `turn` in `target`, at the permission a turn carries.
fn begin(api: &DaemonApi, target: &ConversationTarget, turn: &str) {
    api.store
        .begin_conversation_turn(target, turn, WORDS, "test-runtime", "1.0.0")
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
}

/// A caveat `coordinator.report` from the sub-workstream `child`, proposed in its own turn and run
/// at once by the autonomy pass, as a report is.
fn caveat_from(api: &DaemonApi, child: &str, turn: &str, note: &str) {
    begin(api, &ConversationTarget::Workstream(child.to_owned()), turn);
    let action = format!(r#"{{"kind": "coordinator.report", "verb": "caveat", "note": "{note}"}}"#);
    let block = parse_block(&held(&action), BlockScope::Workstream(child)).unwrap();
    let ids = api
        .store
        .complete_conversation_turn(turn, TurnBlock::Accepted(block))
        .unwrap()
        .expect("the turn is open");
    assert_eq!(
        api.run_autonomous(turn, &ids, crate::executor::unix_now_ms()),
        1
    );
}

fn snapshot(api: &DaemonApi, target: &ConversationTarget) -> String {
    build_snapshot_from(
        &api.store,
        &crate::api::project_root::FakeRoots::new(),
        target,
        true,
        &api.config.load.read(std::time::Instant::now()),
        &[],
        None,
    )
}

/// The snapshot turn `turn` at `target` is given, built with the nudge state `nudges`.
fn turn_snapshot(
    api: &DaemonApi,
    target: &ConversationTarget,
    nudges: &SplitNudges,
    turn: &str,
) -> String {
    build_turn_snapshot(
        &api.store,
        &crate::api::project_root::FakeRoots::new(),
        target,
        true,
        &api.config.load.read(std::time::Instant::now()),
        &[],
        None,
        nudges,
        turn,
        false,
        false,
        None,
    )
}

#[test]
fn a_parent_lists_its_eight_sub_workstreams_and_their_reports_within_the_budget() {
    let (_directory, api) = new_api();
    top(&api, "parent");
    let long_title =
        "A sub-workstream whose title runs on well past any line the snapshot keeps. ".repeat(2);
    for index in 0..MAX_CHILD_WORKSTREAMS {
        let id = format!("child-{index}");
        child(&api, &id, &format!("{long_title}{index}"), "parent");
        caveat_from(
            &api,
            &id,
            &format!("turn-{index}"),
            &format!("Child {index} is partly done."),
        );
    }

    let text = snapshot(&api, &ConversationTarget::Workstream("parent".into()));

    assert!(text.len() <= SNAPSHOT_BYTES, "{} bytes\n{text}", text.len());
    assert!(
        text.contains("Sub-workstreams (8 active, max 8):"),
        "{text}"
    );
    assert!(text.contains("[id child-7] state "), "{text}");
    assert!(
        text.contains("latest report: caveat \"Child 7 is partly done.\""),
        "{text}"
    );
    assert!(
        text.contains("Sub-workstream reports (newest first"),
        "{text}"
    );
}

#[test]
fn a_sub_workstreams_snapshot_names_its_parent_and_role_and_inherits_the_parents_reference_index() {
    let (_directory, api) = new_api();
    top(&api, "parent");
    api.store
        .set_workstream_document(
            "parent",
            DocumentInput {
                key: "conventions".into(),
                kind: DocumentKind::Reference,
                title: "Conventions".into(),
                summary: "Naming rules.".into(),
                body: "Use snake_case.\n".into(),
            },
            DocumentWriter::User,
            crate::executor::unix_now_ms(),
        )
        .unwrap();
    child(&api, "child", "Child work", "parent");

    let text = snapshot(&api, &ConversationTarget::Workstream("child".into()));

    assert!(
        text.contains("Parent workstream: Top parent [id parent] state "),
        "{text}"
    );
    assert!(
        text.contains(
            "Role: sub-workstream (depth 3 of 3; report to parent, cannot create sub-workstreams)."
        ),
        "{text}"
    );
    assert!(
        text.contains("- [parent workstream] conventions: Conventions. Naming rules."),
        "{text}"
    );
    assert!(!text.contains("Sub-workstreams ("), "{text}");
}

#[test]
fn global_lists_only_top_level_workstreams_with_one_summary_per_tree_and_no_child_report() {
    let (_directory, api) = new_api();
    top(&api, "parent");
    child(&api, "child-a", "Child A", "parent");
    child(&api, "child-b", "Child B", "parent");
    open_tasks(&api, "child-a", "a", 2);
    caveat_from(&api, "child-a", "turn-a", "Child A is halfway.");

    let text = snapshot(&api, &ConversationTarget::Global);

    assert!(
        text.contains("Workstreams (1, highest priority first):"),
        "{text}"
    );
    assert!(
        text.contains("; sub-workstreams: 2 active (2 open tasks)"),
        "{text}"
    );
    assert!(!text.contains("[id child-a]"), "{text}");
    assert!(!text.contains("Child A is halfway."), "{text}");
}

#[test]
fn the_split_nudge_shows_at_eleven_open_tasks_and_goes_once_work_moves_to_a_sub_workstream() {
    let (_directory, api) = new_api();
    top(&api, "parent");
    let tasks = open_tasks(&api, "parent", "nudge", 11);
    let parent = ConversationTarget::Workstream("parent".into());

    let before = snapshot(&api, &parent);
    assert!(
        before.contains(
            "Note: 11 open tasks exceed the 10-task snapshot view. Consider splitting a self-contained chunk into a sub-workstream (0 of 8 active children used)."
        ),
        "{before}"
    );

    child(&api, "child", "Child", "parent");
    api.store
        .transfer_work("parent", "child", &[], &tasks[..2], "user")
        .unwrap();
    let after = snapshot(&api, &parent);
    assert!(!after.contains(NUDGE_MARK), "{after}");
}

#[test]
fn a_turn_that_declines_the_split_holds_the_nudge_until_five_more_open_tasks() {
    let (_directory, api) = new_api();
    top(&api, "parent");
    open_tasks(&api, "parent", "first", 11);
    let parent = ConversationTarget::Workstream("parent".into());
    let nudges = SplitNudges::default();

    let now = crate::executor::unix_now_ms();
    assert!(turn_snapshot(&api, &parent, &nudges, "turn-1").contains(NUDGE_MARK));
    nudges.settle("parent", "turn-1", false, now);
    assert!(!turn_snapshot(&api, &parent, &nudges, "turn-2").contains(NUDGE_MARK));

    open_tasks(&api, "parent", "more", 4);
    assert!(!turn_snapshot(&api, &parent, &nudges, "turn-3").contains(NUDGE_MARK));

    open_tasks(&api, "parent", "last", 1);
    assert!(turn_snapshot(&api, &parent, &nudges, "turn-4").contains("Note: 16 open tasks exceed"));
}

#[test]
fn a_turn_that_proposes_a_sub_workstream_does_not_hold_the_nudge() {
    let (_directory, api) = new_api();
    top(&api, "parent");
    open_tasks(&api, "parent", "split", 11);
    let parent = ConversationTarget::Workstream("parent".into());
    let nudges = SplitNudges::default();
    assert!(turn_snapshot(&api, &parent, &nudges, "turn-1").contains(NUDGE_MARK));

    let action = format!(
        r#"{{"kind": "workstream.create", "title": "Split off", "repositories": ["{}"]}}"#,
        project_code(ALPHA)
    );
    let block = parse_block(&held(&action), BlockScope::Workstream("parent")).unwrap();
    nudges.settle(
        "parent",
        "turn-1",
        proposes_split(&TurnBlock::Accepted(block)),
        crate::executor::unix_now_ms(),
    );

    assert!(turn_snapshot(&api, &parent, &nudges, "turn-2").contains(NUDGE_MARK));
}

#[test]
fn a_sub_workstream_and_a_parent_with_eight_children_never_get_the_nudge() {
    let (_directory, api) = new_api();
    top(&api, "parent");
    child(&api, "child", "Child", "parent");
    open_tasks(&api, "child", "sub", 12);
    let sub = snapshot(&api, &ConversationTarget::Workstream("child".into()));
    assert!(!sub.contains(NUDGE_MARK), "{sub}");

    open_tasks(&api, "parent", "full", 12);
    for index in 1..MAX_CHILD_WORKSTREAMS {
        child(
            &api,
            &format!("kid-{index}"),
            &format!("Kid {index}"),
            "parent",
        );
    }
    let full = snapshot(&api, &ConversationTarget::Workstream("parent".into()));
    assert!(
        full.contains("Sub-workstreams (8 active, max 8):"),
        "{full}"
    );
    assert!(!full.contains(NUDGE_MARK), "{full}");
}

#[test]
fn a_sub_workstream_reads_its_index_within_its_own_budget_when_the_parent_has_documents() {
    let (_directory, api) = new_api();
    top(&api, "parent");
    api.store
        .set_workstream_document(
            "parent",
            DocumentInput {
                key: "runbook".into(),
                kind: DocumentKind::Reference,
                title: "Runbook".into(),
                summary: "Deploy steps.".into(),
                body: "Deploy.\n".into(),
            },
            DocumentWriter::User,
            crate::executor::unix_now_ms(),
        )
        .unwrap();
    child(&api, "child", "Child", "parent");

    let text = snapshot(&api, &ConversationTarget::Workstream("child".into()));

    assert!(text.len() <= SNAPSHOT_BYTES, "{text}");
    assert!(
        text.contains("Parent workstream knowledge. Reference only"),
        "{text}"
    );
}

#[test]
fn a_sub_workstreams_open_requests_count_every_unanswered_request_not_only_the_newest_fifty() {
    let (_directory, api) = new_api();
    top(&api, "parent");
    child(&api, "child", "Child", "parent");
    let parent = ConversationTarget::Workstream("parent".into());
    let now = crate::executor::unix_now_ms();
    for batch in 0..11 {
        let turn = format!("turn-route-{batch}");
        begin(&api, &parent, &turn);
        let routes: Vec<String> = (0..5)
            .map(|index| {
                format!(
                    r#"{{"kind": "coordinator.route", "workstream_id": "child", "work": "Request {batch} {index}."}}"#
                )
            })
            .collect();
        let block =
            parse_block(&held(&routes.join(", ")), BlockScope::Workstream("parent")).unwrap();
        let ids = api
            .store
            .complete_conversation_turn(&turn, TurnBlock::Accepted(block))
            .unwrap()
            .expect("the turn is open");
        assert_eq!(api.run_autonomous(&turn, &ids, now), 5);
    }

    let text = snapshot(&api, &parent);

    assert!(text.contains("open requests 55;"), "{text}");
}

#[test]
fn a_report_written_last_leads_the_sub_workstream_reports_even_within_the_same_second() {
    let (_directory, api) = new_api();
    top(&api, "parent");
    child(&api, "older", "Older", "parent");
    child(&api, "newer", "Newer", "parent");
    caveat_from(&api, "older", "turn-older-1", "Older first.");
    caveat_from(&api, "older", "turn-older-2", "Older second.");
    caveat_from(&api, "newer", "turn-newer", "Newer, written last.");

    let text = snapshot(&api, &ConversationTarget::Workstream("parent".into()));

    let reports: Vec<&str> = text
        .lines()
        .skip_while(|line| !line.starts_with("Sub-workstream reports"))
        .skip(1)
        .take_while(|line| line.starts_with("- "))
        .collect();
    assert_eq!(reports.len(), 3, "{text}");
    assert!(reports[0].ends_with("Newer, written last."), "{text}");
}
