//! Tests for the cloud reconciler (DPES-882 D3) and the cloud store transitions it relies on.
//! Fakes only: the port answers from a script, and an import provisions a real worktree of a
//! test repository. No cloud call or credential.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use orchestrator_cloud::import::ReviewRef;
use orchestrator_cloud::limits::CLOUD_RECONCILE_POLLS_PER_TICK;
use orchestrator_cloud::Error as CloudError;
use orchestrator_core::assignment_profile::{AssignmentProfile, TaskAssignment};
use orchestrator_core::contract::{
    AutonomyPolicy, DeliveryPolicy, ExecutionTarget, TaskContract, TaskKind, VerificationPolicy,
};
use orchestrator_core::records::{Project, Workspace};
use orchestrator_core::task::{AttemptState, TaskEvent, TaskState};
use orchestrator_diagnostics::Diagnostics;
use orchestrator_git::Error as GitError;
use orchestrator_ipc::RpcError;
use orchestrator_store::{SqliteStore, Store};
use serde_json::{json, Value};
use tempfile::TempDir;

use super::*;
use crate::executor::Checkout;

const PROJECT: &str = "project-1";
/// A full commit id for tasks that never import: no git step reads it.
const BASE: &str = "1111111111111111111111111111111111111111";

/// What the fake service answers for one run.
#[derive(Clone)]
enum Reply {
    /// A status in this state, with no failure.
    State(&'static str),
    /// A status that ended in this state, with a failure detail.
    Ended(&'static str),
    /// No answer: a transient failure.
    NoAnswer,
    /// A credential refresh that failed before any call was sent: a transient failure.
    Credentials,
    /// A refusal that the same call does not pass on.
    NotFound,
}

/// What the fake service answers for one import.
#[derive(Clone)]
enum Imported {
    Review(ReviewRef),
    NoAnswer,
    Credentials,
    Refused,
}

/// A scripted cloud service. Clones share the script and the record of status reads.
#[derive(Clone, Default)]
struct FakeRuns {
    replies: Rc<RefCell<BTreeMap<String, Reply>>>,
    imports: Rc<RefCell<VecDeque<Imported>>>,
    polled: Rc<RefCell<Vec<String>>>,
    /// The repository each import was asked to write into.
    imported: Rc<RefCell<Vec<PathBuf>>>,
}

impl FakeRuns {
    fn reply(&self, run_id: &str, reply: Reply) {
        self.replies.borrow_mut().insert(run_id.to_owned(), reply);
    }

    fn import_answers(&self, answers: impl IntoIterator<Item = Imported>) {
        self.imports.borrow_mut().extend(answers);
    }

    fn polls(&self) -> usize {
        self.polled.borrow().len()
    }
}

impl RunPort for FakeRuns {
    fn status(&self, run_id: &str) -> Result<Value, CloudError> {
        self.polled.borrow_mut().push(run_id.to_owned());
        let reply = self
            .replies
            .borrow()
            .get(run_id)
            .cloned()
            .unwrap_or(Reply::State("running"));
        match reply {
            Reply::State(state) => Ok(json!({"run_id": run_id, "state": state})),
            Reply::Ended(state) => Ok(json!({
                "run_id": run_id,
                "state": state,
                "failure": {"code": "checks_failed", "message": "a check failed"},
            })),
            Reply::NoAnswer => Err(CloudError::NoAnswer),
            Reply::Credentials => Err(CloudError::Credentials("token refresh failed".to_owned())),
            Reply::NotFound => Err(CloudError::Http {
                status: 404,
                code: "not_found".to_owned(),
                message: String::new(),
                retryable: false,
            }),
        }
    }

    fn import(&self, _run_id: &str, repo: &Path) -> Result<ReviewRef, ImportError> {
        self.imported.borrow_mut().push(repo.to_path_buf());
        let answer = self
            .imports
            .borrow_mut()
            .pop_front()
            .expect("an import answer is scripted");
        match answer {
            Imported::Review(review) => Ok(review),
            Imported::NoAnswer => Err(CloudError::NoAnswer.into()),
            Imported::Credentials => {
                Err(CloudError::Credentials("token refresh failed".to_owned()).into())
            }
            Imported::Refused => Err(CloudError::Http {
                status: 400,
                code: "invalid_request".to_owned(),
                message: String::new(),
                retryable: false,
            }
            .into()),
        }
    }
}

/// One pass over the running cloud tasks, reading the fake.
fn pass(store: &SqliteStore, fake: &FakeRuns, cursor: &mut i64) -> Vec<(String, String)> {
    reconcile_cloud_runs(
        store,
        &Diagnostics::memory(),
        || Ok::<_, RpcError>(fake.clone()),
        cursor,
    )
}

/// A store with one project rooted at `root`.
fn store_for(temp: &TempDir, root: &Path) -> SqliteStore {
    let store = SqliteStore::new(&temp.path().join("store.sqlite")).unwrap();
    store
        .register_project(&Project {
            id: PROJECT.into(),
            root_path: root.display().to_string(),
            settings: json!({}),
        })
        .unwrap();
    store
}

fn cloud_contract(id: &str) -> TaskContract {
    TaskContract {
        id: id.into(),
        project_id: PROJECT.into(),
        parent_id: None,
        objective: "verify candidate".into(),
        kind: TaskKind::Implement,
        agent: "pi".into(),
        dependencies: Vec::new(),
        verification: VerificationPolicy::None,
        delivery: DeliveryPolicy::LocalReview,
        autonomy: AutonomyPolicy::WorkspaceWrites,
        max_retries: 1,
        max_repairs: 1,
        model_selection: None,
        permission: Default::default(),
        work_item: None,
        execution_target: Some(ExecutionTarget::Cloud),
        title: None,
    }
}

/// Creates cloud task `id` pinned to `base`, and starts it as run `run_id`: Running, with its
/// attempt Running.
fn start_cloud_task(store: &SqliteStore, id: &str, run_id: &str, base: &str) {
    let contract = cloud_contract(id);
    let assignment = TaskAssignment::provisional(AssignmentProfile::Standard, &contract, base)
        .expect("a provisional assignment");
    store.create(&contract, &assignment).unwrap();
    store.transition(id, TaskEvent::Admit).unwrap();
    store
        .ensure_cloud_request(id, &format!("request-{id}"))
        .unwrap();
    store.start_cloud_run(id, run_id).unwrap();
}

/// The reason journaled with a task's failure.
fn failure_reason(store: &SqliteStore, id: &str) -> String {
    store
        .task_events_after(id, 0, 100)
        .unwrap()
        .iter()
        .find_map(|event| event.payload["reason"].as_str().map(str::to_owned))
        .expect("the failure journals its reason")
}

/// Runs git in `directory` with a fixed identity, and returns its trimmed stdout.
fn git(directory: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(directory)
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

/// A repository with one commit, `base`, and a commit `review` on top of it that no branch names.
fn repository(directory: &Path) -> (String, String) {
    fs::create_dir_all(directory).unwrap();
    git(directory, &["init", "-q"]);
    git(directory, &["commit", "-q", "--allow-empty", "-m", "base"]);
    let base = git(directory, &["rev-parse", "HEAD"]);
    let tree = git(directory, &["rev-parse", "HEAD^{tree}"]);
    let review = git(
        directory,
        &["commit-tree", &tree, "-p", &base, "-m", "review"],
    );
    (base, review)
}

/// Provisions a worktree of `repo` at `base` for `workspace_id`, on a branch of its own.
fn provision_at_base(
    repo: &Path,
    base: &str,
    root: &Path,
    workspace_id: &str,
) -> Result<Checkout, GitError> {
    let path = root.join(workspace_id);
    let branch = format!("{workspace_id}-branch");
    git(
        repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            &branch,
            &path.display().to_string(),
            base,
        ],
    );
    Ok(Checkout {
        path,
        branch,
        base_commit: base.to_owned(),
    })
}

/// A repository, and a store whose one project is rooted at it, with cloud task `task-1` pinned
/// to the repository's base and running as `run-1`. `review` is the commit the run's import names.
struct Candidate {
    store: SqliteStore,
    fake: FakeRuns,
    repo: PathBuf,
    root: PathBuf,
    base: String,
    review: String,
    _temp: TempDir,
}

fn candidate() -> Candidate {
    let temp = TempDir::new().unwrap();
    let repo = temp.path().join("repo");
    let (base, review) = repository(&repo);
    let root = temp.path().join("worktrees");
    fs::create_dir_all(&root).unwrap();
    let store = store_for(&temp, &repo);
    start_cloud_task(&store, "task-1", "run-1", &base);
    Candidate {
        store,
        fake: FakeRuns::default(),
        repo,
        root,
        base,
        review,
        _temp: temp,
    }
}

impl Candidate {
    fn review_ref(&self) -> ReviewRef {
        ReviewRef {
            branch: "cloud-review/run-1-a1".to_owned(),
            sha: self.review.clone(),
            base_sha: self.base.clone(),
        }
    }

    /// Imports the run as the import thread does, and returns the candidate attempt to verify.
    fn import(&self) -> Option<String> {
        let outcome = import_candidate(&self.store, &self.fake, "task-1", "run-1", |_, id, _| {
            provision_at_base(&self.repo, &self.base, &self.root, id)
        });
        settle_import(&self.store, &Diagnostics::memory(), "task-1", outcome)
    }
}

#[test]
fn a_succeeded_run_is_handed_to_import_and_its_task_stays_running_until_then() {
    let temp = TempDir::new().unwrap();
    let store = store_for(&temp, temp.path());
    start_cloud_task(&store, "task-1", "run-1", BASE);
    let fake = FakeRuns::default();
    fake.reply("run-1", Reply::State("succeeded"));
    let mut cursor = 0;
    let ready = pass(&store, &fake, &mut cursor);
    assert_eq!(ready, vec![("task-1".to_owned(), "run-1".to_owned())]);
    assert_eq!(store.get("task-1").unwrap().state, TaskState::Running);
}

#[test]
fn queued_to_reconciling_and_unknown_runs_keep_their_tasks_running() {
    let temp = TempDir::new().unwrap();
    let store = store_for(&temp, temp.path());
    let fake = FakeRuns::default();
    let states = [
        "queued",
        "dispatching",
        "starting",
        "running",
        "collecting",
        "reconciling",
        "unknown",
    ];
    for (index, &state) in states.iter().enumerate() {
        let id = format!("task-{index}");
        let run = format!("run-{index}");
        start_cloud_task(&store, &id, &run, BASE);
        fake.reply(&run, Reply::State(state));
    }
    let mut cursor = 0;
    assert!(pass(&store, &fake, &mut cursor).is_empty());
    for index in 0..states.len() {
        let task = store.get(&format!("task-{index}")).unwrap();
        assert_eq!(task.state, TaskState::Running, "task-{index}");
    }
}

#[test]
fn failed_timed_out_and_cancelled_runs_fail_their_tasks_with_the_run_and_state_and_free_the_slots()
{
    let temp = TempDir::new().unwrap();
    let store = store_for(&temp, temp.path());
    let fake = FakeRuns::default();
    let ends = [
        ("task-a", "failed"),
        ("task-b", "timed_out"),
        ("task-c", "cancelled"),
    ];
    for (id, state) in ends {
        let run = format!("run-{id}");
        start_cloud_task(&store, id, &run, BASE);
        fake.reply(&run, Reply::Ended(state));
    }
    assert_eq!(store.count_cloud_tasks(TaskState::Running, 10).unwrap(), 3);
    let mut cursor = 0;
    assert!(pass(&store, &fake, &mut cursor).is_empty());
    assert_eq!(store.count_cloud_tasks(TaskState::Running, 10).unwrap(), 0);
    for (id, state) in ends {
        assert_eq!(store.get(id).unwrap().state, TaskState::Failed);
        let reason = failure_reason(&store, id);
        assert!(
            reason.contains(&format!("run-{id}")) && reason.contains(state),
            "{reason}"
        );
    }
}

#[test]
fn a_transient_poll_error_keeps_its_task_running_and_a_permanent_one_fails_it_with_the_typed_reason(
) {
    let temp = TempDir::new().unwrap();
    let store = store_for(&temp, temp.path());
    start_cloud_task(&store, "task-t", "run-t", BASE);
    start_cloud_task(&store, "task-p", "run-p", BASE);
    start_cloud_task(&store, "task-c", "run-c", BASE);
    let fake = FakeRuns::default();
    fake.reply("run-t", Reply::NoAnswer);
    fake.reply("run-p", Reply::NotFound);
    fake.reply("run-c", Reply::Credentials);
    let mut cursor = 0;
    assert!(pass(&store, &fake, &mut cursor).is_empty());
    assert_eq!(store.get("task-t").unwrap().state, TaskState::Running);
    assert_eq!(store.get("task-c").unwrap().state, TaskState::Running);
    assert_eq!(store.get("task-p").unwrap().state, TaskState::Failed);
    assert!(failure_reason(&store, "task-p").contains("NotFound"));
}

#[test]
fn a_pass_polls_at_most_the_bound_and_passes_reach_every_running_task() {
    let temp = TempDir::new().unwrap();
    let store = store_for(&temp, temp.path());
    let total = 3 * CLOUD_RECONCILE_POLLS_PER_TICK;
    for index in 0..total {
        start_cloud_task(
            &store,
            &format!("task-{index:03}"),
            &format!("run-{index:03}"),
            BASE,
        );
    }
    let fake = FakeRuns::default();
    let mut cursor = 0;
    for _ in 0..3 {
        let before = fake.polls();
        pass(&store, &fake, &mut cursor);
        assert_eq!(fake.polls() - before, CLOUD_RECONCILE_POLLS_PER_TICK);
    }
    let polled: BTreeSet<String> = fake.polled.borrow().iter().cloned().collect();
    assert_eq!(polled.len(), total);
}

#[test]
fn a_succeeded_run_becomes_the_candidate_of_its_running_attempt() {
    let c = candidate();
    c.fake.import_answers([Imported::Review(c.review_ref())]);
    assert_eq!(c.import().as_deref(), Some("task-1-cloud-a1"));

    assert_eq!(c.store.get("task-1").unwrap().state, TaskState::Verifying);
    let attempts = c.store.attempts_for_task("task-1").unwrap();
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].state, AttemptState::CandidateReady);
    let workspaces = c.store.workspaces_for_task("task-1").unwrap();
    assert_eq!(workspaces.len(), 1);
    assert_eq!(workspaces[0].base_commit, c.base);
    assert_eq!(
        git(
            &c.repo,
            &["rev-parse", &format!("refs/heads/{}", workspaces[0].branch)]
        ),
        c.review
    );
    let journaled = c
        .store
        .task_events_after("task-1", 0, 100)
        .unwrap()
        .iter()
        .any(|event| {
            event.payload["run_id"] == "run-1"
                && event.payload["candidate_commit"] == c.review.as_str()
        });
    assert!(
        journaled,
        "the candidate event journals the run id and the candidate commit"
    );
}

#[test]
fn a_candidate_is_imported_into_the_repository_the_task_is_provisioned_from() {
    let c = candidate();
    c.fake.import_answers([Imported::Review(c.review_ref())]);
    assert_eq!(c.import().as_deref(), Some("task-1-cloud-a1"));
    // The fixture's project id is not its root path: the import uses the id, which is the
    // repository the local launch provisions from.
    assert_eq!(*c.fake.imported.borrow(), vec![PathBuf::from(PROJECT)]);
}

#[test]
fn a_transient_import_keeps_the_task_running_and_the_next_import_completes_it() {
    let c = candidate();
    c.fake.import_answers([
        Imported::NoAnswer,
        Imported::Credentials,
        Imported::Review(c.review_ref()),
    ]);
    for _ in 0..2 {
        let retried = import_candidate(&c.store, &c.fake, "task-1", "run-1", |_, id, _| {
            provision_at_base(&c.repo, &c.base, &c.root, id)
        });
        assert!(matches!(retried, Err(ImportError::Retry)));
        assert_eq!(c.store.get("task-1").unwrap().state, TaskState::Running);
        assert!(c.store.workspaces_for_task("task-1").unwrap().is_empty());
    }
    assert_eq!(c.import().as_deref(), Some("task-1-cloud-a1"));
    assert_eq!(c.store.get("task-1").unwrap().state, TaskState::Verifying);
}

#[test]
fn a_refused_import_fails_its_task_with_the_typed_reason() {
    let c = candidate();
    c.fake.import_answers([Imported::Refused]);
    assert_eq!(c.import(), None);
    assert_eq!(c.store.get("task-1").unwrap().state, TaskState::Failed);
    assert!(failure_reason(&c.store, "task-1").contains("invalid_request"));
}

#[test]
fn a_retried_import_reuses_the_workspace_its_attempt_already_provisioned() {
    let c = candidate();
    // The earlier import provisioned this attempt's workspace, then stopped before recording the
    // candidate.
    let existing =
        provision_at_base(&c.repo, &c.base, &c.root, "task-1-cloud-workspace-1").unwrap();
    c.store
        .add_workspace(&Workspace {
            id: "task-1-cloud-workspace-1".to_owned(),
            task_id: "task-1".to_owned(),
            path: existing.path.display().to_string(),
            branch: existing.branch.clone(),
            base_commit: existing.base_commit.clone(),
        })
        .unwrap();
    c.fake.import_answers([Imported::Review(c.review_ref())]);
    let outcome = import_candidate(&c.store, &c.fake, "task-1", "run-1", |_, _, _| {
        panic!("a retried import reuses its workspace")
    });
    assert_eq!(
        settle_import(&c.store, &Diagnostics::memory(), "task-1", outcome).as_deref(),
        Some("task-1-cloud-a1")
    );
    assert_eq!(c.store.workspaces_for_task("task-1").unwrap().len(), 1);
    assert_eq!(
        git(
            &c.repo,
            &["rev-parse", &format!("refs/heads/{}", existing.branch)]
        ),
        c.review
    );
}

#[test]
fn a_pass_over_a_verifying_task_polls_nothing_and_changes_nothing() {
    let c = candidate();
    c.fake.import_answers([Imported::Review(c.review_ref())]);
    assert_eq!(c.import().as_deref(), Some("task-1-cloud-a1"));
    let mut cursor = 0;
    assert!(pass(&c.store, &c.fake, &mut cursor).is_empty());
    assert_eq!(c.fake.polls(), 0);
    assert_eq!(c.store.get("task-1").unwrap().state, TaskState::Verifying);
}

#[test]
fn a_started_cloud_run_records_its_running_attempt_in_the_start_transaction() {
    let temp = TempDir::new().unwrap();
    let store = store_for(&temp, temp.path());
    start_cloud_task(&store, "task-1", "run-1", BASE);
    let attempts = store.attempts_for_task("task-1").unwrap();
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].id, "task-1-cloud-a1");
    assert_eq!(attempts[0].attempt_number, 1);
    assert_eq!(attempts[0].state, AttemptState::Running);
    assert_eq!(
        store.cloud_run_id("task-1").unwrap().as_deref(),
        Some("run-1")
    );
}

#[test]
fn a_refused_cloud_start_records_no_attempt_and_no_run_id() {
    let temp = TempDir::new().unwrap();
    let store = store_for(&temp, temp.path());
    let contract = cloud_contract("task-1");
    let assignment = TaskAssignment::provisional(AssignmentProfile::Standard, &contract, BASE)
        .expect("a provisional assignment");
    store.create(&contract, &assignment).unwrap();
    store.transition("task-1", TaskEvent::Admit).unwrap();
    store
        .ensure_cloud_request("task-1", "request-task-1")
        .unwrap();
    store
        .fail_cloud_task("task-1", "refused before the start", None)
        .unwrap();
    assert!(store.start_cloud_run("task-1", "run-1").is_err());
    assert!(store.attempts_for_task("task-1").unwrap().is_empty());
    assert_eq!(store.cloud_run_id("task-1").unwrap(), None);
}

#[test]
fn failing_a_running_cloud_task_settles_its_attempt_with_the_reason() {
    let temp = TempDir::new().unwrap();
    let store = store_for(&temp, temp.path());
    start_cloud_task(&store, "task-1", "run-1", BASE);
    store
        .fail_cloud_task("task-1", "the run failed", None)
        .unwrap();
    let attempts = store.attempts_for_task("task-1").unwrap();
    assert_eq!(attempts[0].state, AttemptState::Failed);
    assert_eq!(
        attempts[0].failure_reason.as_deref(),
        Some("the run failed")
    );
}
