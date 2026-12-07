//! Black-box checks for `orchestrator-cli pr-outcomes` (DPES-748): counts by UTC day and week
//! from stored pull requests, the project filter, and the JSON form. All data is synthetic.

use std::path::Path;
use std::process::{Command, Output};

use orchestrator_core::assignment_profile::{AssignmentProfile, TaskAssignment};
use orchestrator_core::contract::{
    AutonomyPolicy, DeliveryPolicy, ExecutionTarget, TaskContract, TaskKind, VerificationPolicy,
};
use orchestrator_core::landing::{ChangeRef, CheckState, PrState, RevertFact};
use orchestrator_core::records::Project;
use orchestrator_store::{PullRequestSeen, SqliteStore, Store, StoredCheck};
use serde_json::json;

const CLI: &str = env!("CARGO_BIN_EXE_orchestrator-cli");
const NOW: i64 = 1_794_901_798_000;

fn contract(id: &str, project: &str) -> TaskContract {
    TaskContract {
        cloud_overflow: None,
        id: id.into(),
        project_id: project.into(),
        parent_id: None,
        objective: "count pull request outcomes".into(),
        kind: TaskKind::Implement,
        agent: "codex".into(),
        dependencies: Vec::new(),
        verification: VerificationPolicy::None,
        delivery: DeliveryPolicy::PullRequest,
        autonomy: AutonomyPolicy::ApprovalRequired,
        max_retries: 0,
        max_repairs: 0,
        model_selection: None,
        permission: Default::default(),
        work_item: None,
        execution_target: Some(ExecutionTarget::Local),
        title: None,
    }
}

fn seen(
    task: &str,
    project: &str,
    number: u64,
    state: PrState,
    at: Option<&str>,
) -> PullRequestSeen {
    PullRequestSeen {
        task_id: task.to_owned(),
        project_id: project.to_owned(),
        number,
        branch: format!("moa/{task}"),
        base_branch: "main".to_owned(),
        state,
        head_sha: "a".repeat(40),
        mergeable: Some(true),
        checks: vec![StoredCheck {
            name: "build".to_owned(),
            state: CheckState::Passed,
        }],
        title: "Synthetic".to_owned(),
        merged_at: at.filter(|_| state == PrState::Merged).map(str::to_owned),
        closed_at: at.filter(|_| state == PrState::Closed).map(str::to_owned),
    }
}

/// p1 has one merged and one closed pull request on 2026-11-28 and one open one. p2 has one merged.
fn seed_store(data_dir: &Path) {
    let store = SqliteStore::new(&data_dir.join("store.sqlite")).expect("open store");
    for project in ["p1", "p2"] {
        store
            .register_project(&Project {
                id: project.into(),
                root_path: format!("/work/{project}"),
                settings: json!({}),
            })
            .expect("register project");
    }
    let rows = [
        ("t1", "p1", 1, PrState::Merged, Some("2026-11-28T10:00:00Z")),
        ("t2", "p1", 2, PrState::Closed, Some("2026-11-28T11:00:00Z")),
        ("t3", "p1", 3, PrState::Open, None),
        ("t4", "p2", 4, PrState::Merged, Some("2026-11-30T09:00:00Z")),
    ];
    for (task, project, number, state, at) in rows {
        let contract = contract(task, project);
        let assignment = TaskAssignment::provisional(
            AssignmentProfile::Standard,
            &contract,
            "1111111111111111111111111111111111111111",
        )
        .expect("provisional standard assignment");
        store.create(&contract, &assignment).expect("create task");
        store
            .observe_pull_request(&seen(task, project, number, PrState::Open, None), NOW)
            .expect("observe open");
        if state != PrState::Open {
            store
                .observe_pull_request(&seen(task, project, number, state, at), NOW + 60_000)
                .expect("observe settled");
        }
    }
}

fn run(data_dir: &Path, args: &[&str]) -> Output {
    Command::new(CLI)
        .arg("--data-dir")
        .arg(data_dir)
        .arg("pr-outcomes")
        .args(args)
        .output()
        .expect("run orchestrator-cli pr-outcomes")
}

fn stdout(output: &Output) -> String {
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout.clone()).expect("utf-8 stdout")
}

#[test]
fn the_table_counts_every_project_by_day_and_week() {
    let directory = tempfile::tempdir().expect("temp dir");
    seed_store(directory.path());

    let table = stdout(&run(directory.path(), &[]));

    assert_eq!(
        table,
        "\
| span | period | merged | closed_unmerged | reverted |
| --- | --- | --- | --- | --- |
| day | 2026-11-28 | 1 | 1 | 0 |
| day | 2026-11-30 | 1 | 0 | 0 |
| week | 2026-11-23 | 1 | 1 | 0 |
| week | 2026-11-30 | 1 | 0 | 0 |
| unknown_time | - | 0 | 0 | 0 |

| project | base | reverts | scanned_at |
| --- | --- | --- | --- |
| p1 | main | not_scanned | - |
| p2 | main | not_scanned | - |
"
    );
}

#[test]
fn the_project_flag_limits_the_json_counts_to_that_project() {
    let directory = tempfile::tempdir().expect("temp dir");
    seed_store(directory.path());

    let parsed: serde_json::Value = serde_json::from_str(&stdout(&run(
        directory.path(),
        &["--project", "p1", "--json"],
    )))
    .expect("json output");

    assert_eq!(
        parsed,
        json!({
            "days": [{"period": "2026-11-28", "merged": 1, "closed_unmerged": 1, "reverted": 0}],
            "weeks": [{"period": "2026-11-23", "merged": 1, "closed_unmerged": 1, "reverted": 0}],
            "unknown_time": {"merged": 0, "closed_unmerged": 0, "reverted": 0},
            "revert_coverage": [{"project_id": "p1", "base_branch": "main", "state": "not_scanned", "scanned_at": null}]
        })
    );
}

#[test]
fn the_table_counts_a_merged_pull_request_that_a_revert_names_in_its_merge_period() {
    let directory = tempfile::tempdir().expect("temp dir");
    seed_store(directory.path());
    let store = SqliteStore::new(&directory.path().join("store.sqlite")).expect("open store");
    store
        .observe_pull_request_reverts(
            "p1",
            "main",
            &[RevertFact {
                reverting: ChangeRef::PullRequest(50),
                reverted: ChangeRef::PullRequest(1),
            }],
            true,
            "2026-11-30T12:00:00Z",
        )
        .expect("record revert");
    drop(store);

    let table = stdout(&run(directory.path(), &[]));

    assert_eq!(
        table,
        "\
| span | period | merged | closed_unmerged | reverted |
| --- | --- | --- | --- | --- |
| day | 2026-11-28 | 1 | 1 | 1 |
| day | 2026-11-30 | 1 | 0 | 0 |
| week | 2026-11-23 | 1 | 1 | 1 |
| week | 2026-11-30 | 1 | 0 | 0 |
| unknown_time | - | 0 | 0 | 0 |

| project | base | reverts | scanned_at |
| --- | --- | --- | --- |
| p1 | main | complete | 2026-11-30T12:00:00Z |
| p2 | main | not_scanned | - |
"
    );
}
