//! Tests for the cloud reconciler (DPES-882 D3) and the cloud store transitions it relies on.
//! Fakes only: the port answers from a script, and an import provisions a real worktree of a
//! test repository. No cloud call or credential.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

use orchestrator_cloud::import::{FetchedResult, ReviewRef, ReviewStamp};
use orchestrator_cloud::limits::CLOUD_RECONCILE_POLLS_PER_TICK;
use orchestrator_cloud::Error as CloudError;
use orchestrator_core::approval::{Approval, ApprovalState};
use orchestrator_core::assignment_profile::{AssignmentProfile, TaskAssignment};
use orchestrator_core::authorization;
use orchestrator_core::contract::{
    AutonomyPolicy, DeliveryPolicy, ExecutionTarget, TaskContract, TaskKind, VerificationPolicy,
};
use orchestrator_core::records::Project;
use orchestrator_core::task::{AttemptState, TaskEvent, TaskState};
use orchestrator_diagnostics::Diagnostics;
use orchestrator_engine::verify::{pending_verifications, verify_attempt_bound, Verified};
use orchestrator_git::Error as GitError;
use orchestrator_ipc::RpcError;
use orchestrator_store::{SqliteStore, Store};
use serde_json::{json, Value};
use tempfile::TempDir;

use super::*;
use crate::api::load::tests::{at, close_gate, cpu};
use crate::api::load::LoadHandle;
use std::time::{Duration, Instant};
use crate::executor::{Checkout, Executor, ExecutorConfig};

const PROJECT: &str = "project-1";
/// A full commit id for tasks that never import: no git step reads it.
const BASE: &str = "1111111111111111111111111111111111111111";

/// The protocol run id a bundle-backed result carries. Its review branch is named after it.
const RUN_ID: &str = "run_0123456789abcdef0123456789abcdef";

/// What the fake service answers for one run.
#[derive(Clone)]
enum Reply {
    /// A status in this state, with no failure.
    State(&'static str),
    /// A status that ended in this state, with a failure detail.
    Ended(&'static str, Value),
    /// No answer: a transient failure.
    NoAnswer,
    /// A credential refresh that failed before any call was sent: a transient failure.
    Credentials,
    /// A refusal that the same call does not pass on.
    NotFound,
    /// A refusal that does not say whether the run ended, such as a grant the service no longer honours.
    Forbidden,
}

/// What the fake service answers for one import.
#[derive(Clone)]
enum Imported {
    Review(ReviewRef),
    NoAnswer,
    Credentials,
    Refused,
    Fetched(FetchedResult),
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
            Reply::State(state) => Ok(json!({"run": {"run_id": run_id, "state": state}})),
            Reply::Ended(state, failure) => Ok(json!({
                "run": {"run_id": run_id, "state": state, "failure": failure},
            })),
            Reply::NoAnswer => Err(CloudError::NoAnswer),
            Reply::Credentials => Err(CloudError::Credentials("token refresh failed".to_owned())),
            Reply::Forbidden => Err(CloudError::Http {
                status: 403,
                code: "forbidden".to_owned(),
                message: String::new(),
                retryable: false,
            }),
            Reply::NotFound => Err(CloudError::Http {
                status: 404,
                code: "not_found".to_owned(),
                message: String::new(),
                retryable: false,
            }),
        }
    }

    fn import(
        &self,
        _run_id: &str,
        repo: &Path,
        stamp: &dyn ReviewStamp,
        _candidate_only: bool,
    ) -> Result<(ReviewRef, Option<orchestrator_store::DeliveryClaim>), ImportError> {
        self.imported.borrow_mut().push(repo.to_path_buf());
        let answer = self
            .imports
            .borrow_mut()
            .pop_front()
            .expect("an import answer is scripted");
        match answer {
            Imported::Review(review) => Ok((review, None)),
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
            Imported::Fetched(fetched) => {
                orchestrator_cloud::import::create_review_ref(repo, &fetched, stamp)
                    .map(|review| (review, None))
                    .map_err(ImportError::from)
            }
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

/// A store whose one project is named by its root. A cloud task's import reads its project id as the
/// repository to write into, so this store makes that id the repository itself.
fn store_for_repository(temp: &TempDir, root: &Path) -> SqliteStore {
    let store = SqliteStore::new(&temp.path().join("store.sqlite")).unwrap();
    let id = root.display().to_string();
    store
        .register_project(&Project {
            id: id.clone(),
            root_path: id,
            settings: json!({}),
        })
        .unwrap();
    store
}

fn cloud_contract(id: &str) -> TaskContract {
    TaskContract {
        cloud_overflow: None,
        id: id.into(),
        project_id: PROJECT.into(),
        parent_id: None,
        objective: "verify candidate".into(),
        kind: TaskKind::Implement,
        agent: "deepagents".into(),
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
    start_cloud_task_in(store, PROJECT, id, run_id, base);
}

/// As [`start_cloud_task`], for a task of project `project`.
fn start_cloud_task_in(store: &SqliteStore, project: &str, id: &str, run_id: &str, base: &str) {
    let contract = TaskContract {
        project_id: project.into(),
        ..cloud_contract(id)
    };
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
    // A task branch is `<prefix>/<task id>`, the name a provisioned task worktree gets.
    let branch = "agent/task-1".to_owned();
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
    candidate_pinned(None)
}

/// As [`candidate`], with the task pinned to `pin` instead of the repository's base.
fn candidate_pinned(pin: Option<&str>) -> Candidate {
    let temp = TempDir::new().unwrap();
    let repo = temp.path().join("repo");
    let (base, review) = repository(&repo);
    let root = temp.path().join("worktrees");
    fs::create_dir_all(&root).unwrap();
    let store = store_for_repository(&temp, &repo);
    let project = repo.display().to_string();
    start_cloud_task_in(
        &store,
        &project,
        "task-1",
        "run-1",
        pin.unwrap_or(base.as_str()),
    );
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

    /// Imports the run as the import thread does, and settles the outcome.
    fn import(&self) {
        let approvals = CandidateApprovals::local().unwrap();
        let outcome = import_candidate(
            &self.store,
            &self.fake,
            &approvals,
            "requester",
            &Diagnostics::memory(),
            "task-1",
            "run-1",
        );
        settle_import(&self.store, &Diagnostics::memory(), "task-1", outcome);
    }

    /// The check approvals of the task's candidates.
    fn check_approvals(&self) -> Vec<Approval> {
        candidate_approvals(&self.store, "task-1")
    }

    /// Grants the candidate's check approval, as the user does through `approvals.resolve`.
    fn grant(&self) -> String {
        let (actor, allowlist) = crate::api::local_approval_policy().unwrap();
        let approval = self
            .check_approvals()
            .pop()
            .expect("the import requested a check approval");
        self.store
            .approve_approval(&approval.id, &actor, &allowlist)
            .unwrap();
        approval.id
    }
}

/// The check approvals of task `id`.
fn candidate_approvals(store: &SqliteStore, id: &str) -> Vec<Approval> {
    store
        .approval_records_for_task(id)
        .unwrap()
        .into_iter()
        .filter(|approval| approval.action.kind() == ApprovalActionKind::CandidateCheck)
        .collect()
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
    for (index, state) in states.iter().enumerate() {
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
    let details = [
        (
            "failed",
            json!({"code": "checks_failed", "message": "a check failed"}),
            "checks_failed: a check failed",
        ),
        (
            "timed_out",
            json!({"message": "deadline reached"}),
            "no failure detail",
        ),
        ("cancelled", json!({"code": 42}), "no failure detail"),
    ];
    for (state, failure, _) in &details {
        let run_id = format!("run-{state}");
        start_cloud_task(&store, state, &run_id, BASE);
        fake.reply(&run_id, Reply::Ended(state, failure.clone()));
    }
    assert_eq!(store.count_cloud_tasks(TaskState::Running, 10).unwrap(), 3);
    let mut cursor = 0;
    assert!(pass(&store, &fake, &mut cursor).is_empty());
    assert_eq!(store.count_cloud_tasks(TaskState::Running, 10).unwrap(), 0);
    for (state, _, expected_detail) in details {
        assert_eq!(store.get(state).unwrap().state, TaskState::Failed);
        assert_eq!(
            failure_reason(&store, state),
            format!("cloud run run-{state} ended {state}: {expected_detail}")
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
    assert_eq!(
        failure_reason(&store, "task-p"),
        "cloud run run-p status returned NotFound"
    );
}

#[test]
fn a_refused_status_keeps_its_run_unresolved_until_the_service_settles_it() {
    let temp = TempDir::new().unwrap();
    let store = store_for(&temp, temp.path());
    start_cloud_task(&store, "task-1", "run-1", BASE);
    let fake = FakeRuns::default();
    fake.reply("run-1", Reply::Forbidden);
    let mut cursor = 0;
    assert!(pass(&store, &fake, &mut cursor).is_empty());
    assert_eq!(store.get("task-1").unwrap().state, TaskState::Running);
    fake.reply("run-1", Reply::State("cancelled"));
    let mut cursor = 0;
    assert!(pass(&store, &fake, &mut cursor).is_empty());
    assert_eq!(store.get("task-1").unwrap().state, TaskState::Failed);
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
fn a_succeeded_run_stops_at_a_pending_candidate_awaiting_its_check_approval() {
    let c = candidate();
    c.fake.import_answers([Imported::Review(c.review_ref())]);
    c.import();

    assert_eq!(c.store.get("task-1").unwrap().state, TaskState::Verifying);
    let attempts = c.store.attempts_for_task("task-1").unwrap();
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].state, AttemptState::CandidateReady);
    assert!(
        c.store.workspaces_for_task("task-1").unwrap().is_empty(),
        "nothing is provisioned before the approval"
    );
    let approvals = c.check_approvals();
    assert_eq!(approvals.len(), 1);
    assert_eq!(approvals[0].state, ApprovalState::Requested);
    assert_eq!(
        approvals[0].action.candidate_commit().as_str(),
        c.review.as_str()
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
fn a_granted_candidate_is_reset_to_its_commit_and_only_then_checked() {
    let c = candidate();
    c.fake.import_answers([Imported::Review(c.review_ref())]);
    c.import();
    let approval_id = c.grant();

    let mut cursor = 0;
    let granted = decide_candidates(&c.store, &Diagnostics::memory(), &mut cursor);
    assert_eq!(granted, vec![("task-1".to_owned(), approval_id.clone())]);
    assert!(c.store.workspaces_for_task("task-1").unwrap().is_empty());

    let attempt = prepare_candidate(
        &c.store,
        "task-1",
        &approval_id,
        &AtomicBool::new(false),
        |_, id, _| provision_at_base(&c.repo, &c.base, &c.root, id),
    );
    assert_eq!(
        attempt.unwrap().map(|(id, _)| id).as_deref(),
        Some("task-1-cloud-a1")
    );
    let workspaces = c.store.workspaces_for_task("task-1").unwrap();
    assert_eq!(workspaces.len(), 1);
    assert_eq!(
        git(
            &c.repo,
            &["rev-parse", &format!("refs/heads/{}", workspaces[0].branch)]
        ),
        c.review
    );

    let verified = verify_attempt_bound(
        &c.store,
        "task-1",
        "task-1-cloud-a1",
        Some(c.review.as_str()),
        &AtomicBool::new(false),
        None,
    );
    assert!(
        matches!(verified, Ok(Verified::NotRun { .. })),
        "{verified:?}"
    );
    assert_eq!(c.store.get("task-1").unwrap().state, TaskState::Succeeded);
}

#[test]
fn a_candidate_slot_switched_to_another_branch_is_refused_before_any_write() {
    let c = candidate();
    c.fake.import_answers([Imported::Review(c.review_ref())]);
    c.import();
    let approval_id = c.grant();
    prepare_candidate(
        &c.store,
        "task-1",
        &approval_id,
        &AtomicBool::new(false),
        |_, id, _| provision_at_base(&c.repo, &c.base, &c.root, id),
    )
    .unwrap();
    let workspace = c.store.workspaces_for_task("task-1").unwrap().remove(0);
    // Another lease takes the slot: it now has a different branch checked out.
    let slot = Path::new(&workspace.path);
    git(slot, &["switch", "-c", "other-lease", &c.base]);
    let other_head = git(slot, &["rev-parse", "HEAD"]);

    let refused = prepare_candidate(
        &c.store,
        "task-1",
        &approval_id,
        &AtomicBool::new(false),
        |_, _, _| panic!("an existing workspace is reused, not provisioned"),
    );
    assert!(refused.unwrap_err().contains("no longer has"));
    assert_eq!(git(slot, &["rev-parse", "HEAD"]), other_head);
}

#[test]
fn a_reset_candidate_slot_holds_no_stale_untracked_or_ignored_files() {
    let c = candidate();
    c.fake.import_answers([Imported::Review(c.review_ref())]);
    c.import();
    let approval_id = c.grant();
    prepare_candidate(
        &c.store,
        "task-1",
        &approval_id,
        &AtomicBool::new(false),
        |_, id, _| provision_at_base(&c.repo, &c.base, &c.root, id),
    )
    .unwrap();
    let workspace = c.store.workspaces_for_task("task-1").unwrap().remove(0);
    let slot = Path::new(&workspace.path);
    // Leftovers of an interrupted check: an untracked file and an ignored output.
    std::fs::create_dir_all(c.repo.join(".git").join("info")).unwrap();
    std::fs::write(
        c.repo.join(".git").join("info").join("exclude"),
        "ignored.log\n",
    )
    .unwrap();
    std::fs::write(slot.join("stale.txt"), "left by an interrupted check").unwrap();
    std::fs::write(slot.join("ignored.log"), "ignored output").unwrap();

    prepare_candidate(
        &c.store,
        "task-1",
        &approval_id,
        &AtomicBool::new(false),
        |_, _, _| panic!("an existing workspace is reused, not provisioned"),
    )
    .unwrap();
    assert!(!slot.join("stale.txt").exists());
    assert!(!slot.join("ignored.log").exists());
}

#[test]
fn a_candidate_branch_moved_off_its_approved_commit_fails_before_any_check() {
    let c = candidate();
    c.fake.import_answers([Imported::Review(c.review_ref())]);
    c.import();
    let approval_id = c.grant();
    prepare_candidate(
        &c.store,
        "task-1",
        &approval_id,
        &AtomicBool::new(false),
        |_, id, _| provision_at_base(&c.repo, &c.base, &c.root, id),
    )
    .unwrap();
    let workspace = c.store.workspaces_for_task("task-1").unwrap().remove(0);
    // The branch moves after the reset, to a commit nobody approved.
    git(
        &c.repo,
        &[
            "update-ref",
            &format!("refs/heads/{}", workspace.branch),
            &c.base,
        ],
    );

    let verified = verify_attempt_bound(
        &c.store,
        "task-1",
        "task-1-cloud-a1",
        Some(c.review.as_str()),
        &AtomicBool::new(false),
        None,
    );
    assert!(
        matches!(&verified, Ok(Verified::Failed { reason, .. }) if reason.contains("approved commit")),
        "{verified:?}"
    );
}

#[test]
fn an_ungranted_candidate_is_neither_provisioned_nor_reset() {
    let c = candidate();
    c.fake.import_answers([Imported::Review(c.review_ref())]);
    c.import();
    let approval_id = c.check_approvals()[0].id.clone();

    let mut cursor = 0;
    assert!(decide_candidates(&c.store, &Diagnostics::memory(), &mut cursor).is_empty());
    let refused = prepare_candidate(
        &c.store,
        "task-1",
        &approval_id,
        &AtomicBool::new(false),
        |_, _, _| panic!("an ungranted candidate is never provisioned"),
    );
    assert!(refused.is_err());
    assert!(c.store.workspaces_for_task("task-1").unwrap().is_empty());
    assert_eq!(c.store.get("task-1").unwrap().state, TaskState::Verifying);
}

#[test]
fn a_rejected_candidate_is_discarded_and_holds_no_workspace() {
    let c = candidate();
    c.fake.import_answers([Imported::Review(c.review_ref())]);
    c.import();
    let (actor, allowlist) = crate::api::local_approval_policy().unwrap();
    let approval = c.check_approvals().pop().unwrap();
    c.store
        .reject_approval(&approval.id, &actor, &allowlist)
        .unwrap();

    let mut cursor = 0;
    assert!(decide_candidates(&c.store, &Diagnostics::memory(), &mut cursor).is_empty());
    assert_eq!(c.store.get("task-1").unwrap().state, TaskState::Cancelled);
    assert!(c.store.workspaces_for_task("task-1").unwrap().is_empty());
}

#[test]
fn a_newer_request_supersedes_a_granted_candidate_so_nothing_runs_on_it() {
    let c = candidate();
    c.fake.import_answers([Imported::Review(c.review_ref())]);
    c.import();
    let granted_id = c.grant();
    // A check for another attempt of the same task supersedes the granted approval.
    let newer = authorization::candidate_check(
        "task-1",
        "run-1",
        "task-1-cloud-a9",
        &c.base,
        "cloud-review/run-1-a9",
        &c.review,
    );
    let (actor, allowlist) = crate::api::local_approval_policy().unwrap();
    let parameters = serde_json::to_value(&newer).unwrap();
    c.store
        .request_approval_with_parameters(
            "newer",
            &approval_action(&newer).unwrap(),
            &actor,
            &allowlist,
            &parameters,
        )
        .unwrap();

    let mut cursor = 0;
    assert!(decide_candidates(&c.store, &Diagnostics::memory(), &mut cursor).is_empty());
    let refused = prepare_candidate(
        &c.store,
        "task-1",
        &granted_id,
        &AtomicBool::new(false),
        |_, _, _| panic!("a superseded approval runs nothing"),
    );
    assert!(refused.is_err());
    assert!(c.store.workspaces_for_task("task-1").unwrap().is_empty());
}

#[test]
fn a_restart_resumes_no_cloud_candidate_on_its_own() {
    let c = candidate();
    c.fake.import_answers([Imported::Review(c.review_ref())]);
    c.import();
    assert!(pending_verifications(&c.store).unwrap().is_empty());
    c.grant();
    // A granted candidate is checked by the approval path, never by the restart path.
    assert!(pending_verifications(&c.store).unwrap().is_empty());
}

#[test]
fn a_transient_import_keeps_the_task_running_and_the_next_import_completes_it() {
    let c = candidate();
    c.fake.import_answers([
        Imported::NoAnswer,
        Imported::Credentials,
        Imported::Review(c.review_ref()),
    ]);
    let approvals = CandidateApprovals::local().unwrap();
    for _ in 0..2 {
        let retried = import_candidate(
            &c.store,
            &c.fake,
            &approvals,
            "requester",
            &Diagnostics::memory(),
            "task-1",
            "run-1",
        );
        assert!(matches!(retried, Err(ImportError::Retry)));
        assert_eq!(c.store.get("task-1").unwrap().state, TaskState::Running);
        assert!(
            c.check_approvals().is_empty(),
            "a retried import requests no approval"
        );
    }
    c.import();
    assert_eq!(c.store.get("task-1").unwrap().state, TaskState::Verifying);
    assert_eq!(c.check_approvals().len(), 1);
}

#[test]
fn a_refused_import_fails_its_task_with_the_typed_reason() {
    let c = candidate();
    c.fake.import_answers([Imported::Refused]);
    c.import();
    assert_eq!(c.store.get("task-1").unwrap().state, TaskState::Failed);
    assert!(failure_reason(&c.store, "task-1").contains("invalid_request"));
    assert!(c.check_approvals().is_empty());
}

#[test]
fn a_repeated_request_for_the_same_candidate_adds_no_approval() {
    let c = candidate();
    c.fake.import_answers([Imported::Review(c.review_ref())]);
    c.import();
    let approvals = CandidateApprovals::local().unwrap();
    approvals
        .request(
            &c.store,
            "task-1",
            "run-1",
            "task-1-cloud-a1",
            &c.base,
            &c.review_ref(),
        )
        .unwrap();
    assert_eq!(c.check_approvals().len(), 1);
}

#[test]
fn a_candidate_is_imported_into_the_repository_the_task_is_provisioned_from() {
    let c = candidate();
    c.fake.import_answers([Imported::Review(c.review_ref())]);
    c.import();
    // The import writes into the task's project, which is the repository itself.
    assert_eq!(*c.fake.imported.borrow(), vec![c.repo.clone()]);
}

#[test]
fn a_pass_over_a_verifying_task_polls_nothing_and_changes_nothing() {
    let c = candidate();
    c.fake.import_answers([Imported::Review(c.review_ref())]);
    c.import();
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
fn a_refused_cloud_start_records_one_failed_attempt_and_no_run_id() {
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
    // A launch refused before its run started counts one attempt against the retry bound (base policy).
    let attempts = store.attempts_for_task("task-1").unwrap();
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].state, AttemptState::Failed);
    assert_eq!(
        attempts[0].failure_reason.as_deref(),
        Some("refused before the start")
    );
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

#[test]
fn a_cancel_during_preparation_stops_the_reset() {
    let c = candidate();
    c.fake.import_answers([Imported::Review(c.review_ref())]);
    c.import();
    let approval_id = c.grant();
    let cancelled = AtomicBool::new(true);
    let prepared = prepare_candidate(&c.store, "task-1", &approval_id, &cancelled, |_, id, _| {
        provision_at_base(&c.repo, &c.base, &c.root, id)
    });
    assert_eq!(prepared.unwrap(), None);
    let workspaces = c.store.workspaces_for_task("task-1").unwrap();
    assert_eq!(workspaces.len(), 1, "the workspace was provisioned");
    assert_eq!(
        git(
            &c.repo,
            &["rev-parse", &format!("refs/heads/{}", workspaces[0].branch)]
        ),
        c.base,
        "a cancelled preparation leaves the workspace at its base"
    );
}

#[test]
fn a_queued_entry_that_cannot_start_keeps_its_place_and_later_entries_still_start() {
    let entry = |task: &str| (task.to_owned(), format!("run-{task}"));
    let mut queue = VecDeque::new();
    enqueue(&mut queue, vec![entry("a"), entry("b"), entry("c")]);
    enqueue(&mut queue, vec![entry("b"), entry("d")]);
    assert_eq!(queue.len(), 4, "an entry is queued once");
    let mut free = 1;
    let mut attempted = Vec::new();
    start_in_order(&mut queue, |(task, _)| {
        attempted.push(task.clone());
        if task != "a" && free > 0 {
            free -= 1;
            true
        } else {
            false
        }
    });
    assert_eq!(attempted, ["a", "b", "c", "d"]);
    let waiting: Vec<&str> = queue.iter().map(|(task, _)| task.as_str()).collect();
    assert_eq!(waiting, ["a", "c", "d"]);
}

fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_closed_load_gate_holds_a_granted_candidate_check_until_the_gate_opens() {
    let c = candidate();
    c.fake.import_answers([Imported::Review(c.review_ref())]);
    c.import();
    c.grant();
    let Candidate { store, _temp, .. } = c;
    let store = Arc::new(store);
    let load = Arc::new(LoadHandle::default());
    let last = close_gate(&load);
    let mut config = ExecutorConfig::for_data_dir(_temp.path());
    config.load = Arc::clone(&load);
    let executor = Executor::start(Arc::clone(&store), config).unwrap();
    let inner = Arc::clone(executor.inner());
    // The executor's startup pass is the only pass until this test drives one.
    wait_until("the executor's startup cloud pass", || {
        inner.cloud_reconcile.last_started.lock().unwrap().is_some()
            && !inner.cloud_reconcile.polling.load(Ordering::Acquire)
    });
    let queued = || -> Vec<String> {
        inner
            .cloud_reconcile
            .check_queue
            .lock()
            .unwrap()
            .iter()
            .map(|(task, _)| task.clone())
            .collect()
    };

    inner.run_cloud_pass();
    assert_eq!(queued(), ["task-1"]);
    assert!(inner.cloud_reconcile.checks.lock().unwrap().is_empty());
    assert!(store.workspaces_for_task("task-1").unwrap().is_empty());
    assert_eq!(store.get("task-1").unwrap().state, TaskState::Verifying);

    for n in 1..=8 {
        load.record(cpu(0.0), at(last, n));
    }
    inner.run_cloud_pass();
    assert!(queued().is_empty(), "the open gate starts the held check");
    wait_until("the started check to end", || {
        inner.cloud_reconcile.checks.lock().unwrap().is_empty()
    });
    assert_eq!(store.get("task-1").unwrap().state, TaskState::Succeeded);
    executor.shutdown();
}

#[test]
fn import_retry_budget_fails_at_the_limit_clears_on_settle_and_isolates_tasks() {
    let mut retries = BTreeMap::new();
    for _ in 1..CLOUD_IMPORT_RETRY_LIMIT {
        assert!(matches!(
            bound_import_retry(&mut retries, "task-a", Err(ImportError::Retry)),
            Err(ImportError::Retry)
        ));
    }
    // Another task's count is independent and does not disturb task-a.
    assert!(matches!(
        bound_import_retry(&mut retries, "task-b", Err(ImportError::Retry)),
        Err(ImportError::Retry)
    ));
    assert!(matches!(
        &bound_import_retry(&mut retries, "task-a", Err(ImportError::Retry)),
        Err(ImportError::Fail(reason)) if reason.contains(&CLOUD_IMPORT_RETRY_LIMIT.to_string())
    ));
    assert!(!retries.contains_key("task-a"));
    assert_eq!(retries.get("task-b"), Some(&1));

    // A success clears a task's count, so a later retry starts from one again.
    assert!(bound_import_retry(&mut retries, "task-b", Ok(())).is_ok());
    assert!(!retries.contains_key("task-b"));

    // A permanent failure also clears the count.
    assert!(matches!(
        bound_import_retry(&mut retries, "task-c", Err(ImportError::Retry)),
        Err(ImportError::Retry)
    ));
    assert!(matches!(
        &bound_import_retry(&mut retries, "task-c", Err(ImportError::Fail("bad".to_owned()))),
        Err(ImportError::Fail(reason)) if reason == "bad"
    ));
    assert!(!retries.contains_key("task-c"));
}

/// Bundles the candidate's review commit on top of its base, as the service returns a result, and names the result.
fn returned_result(c: &Candidate, run_id: &str) -> FetchedResult {
    let range = format!("{}..cloud-result", c.base);
    git(&c.repo, &["branch", "cloud-result", &c.review]);
    let bundle = c._temp.path().join("returned.bundle");
    git(
        &c.repo,
        &["bundle", "create", bundle.to_str().unwrap(), range.as_str()],
    );
    git(&c.repo, &["branch", "-D", "cloud-result"]);
    FetchedResult {
        run_id: run_id.to_owned(),
        attempt: 1,
        base_sha: c.base.clone(),
        final_sha: c.review.clone(),
        bundle,
        result: json!({"outcome": "succeeded"}),
    }
}

/// The commit a ref names, or None when the ref does not exist.
fn named(c: &Candidate, reference: &str) -> Option<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(&c.repo)
        .args(["rev-parse", "--verify", "--quiet", reference])
        .output()
        .unwrap();
    output
        .status
        .success()
        .then(|| String::from_utf8(output.stdout).unwrap().trim().to_owned())
}

/// The tree of `commit` in the candidate's repository.
fn tree_of(c: &Candidate, commit: &str) -> String {
    let spec = format!("{commit}^{{tree}}");
    git(&c.repo, &["rev-parse", spec.as_str()])
}

/// The commit the run's check approval names.
fn approved_commit(c: &Candidate) -> String {
    c.check_approvals()
        .pop()
        .expect("the import requested a check approval")
        .action
        .candidate_commit()
        .as_str()
        .to_owned()
}

#[test]
fn an_imported_candidate_is_stamped_before_approval_and_its_review_ref_names_the_stamp() {
    let c = candidate();
    c.fake
        .import_answers([Imported::Fetched(returned_result(&c, RUN_ID))]);
    let approvals = CandidateApprovals::local().unwrap();
    let outcome = import_candidate(
        &c.store,
        &c.fake,
        &approvals,
        "requester",
        &Diagnostics::memory(),
        "task-1",
        "run-1",
    );
    assert!(outcome.is_ok(), "{outcome:?}");
    let stamped = approved_commit(&c);
    assert_ne!(stamped, c.review);
    assert_eq!(tree_of(&c, &stamped), tree_of(&c, &c.review));
    assert_eq!(
        named(&c, &format!("refs/heads/cloud-review/{RUN_ID}-a1")),
        Some(stamped.clone())
    );
    let task = c.store.get("task-1").unwrap();
    assert_eq!(task.state, TaskState::Verifying);
    let correlation = c
        .store
        .ensure_attempt_correlation_id("task-1", &task.attempts[0].id)
        .unwrap();
    let recorded = c.store.stamped_commits("task-1").unwrap();
    let record = recorded
        .get(&stamped)
        .expect("the stamped commit has a record");
    assert_eq!(record.requester, "requester");
    assert_eq!(record.correlation_id, correlation);
}

/// The reconciler is the sole writer of `cloud-review/<run>-a<attempt>` refs (W0-04): the import
/// creates the ref, and the requested check approval binds that branch and the stamped commit
/// with nothing else requested.
#[test]
fn import_candidate_creates_the_review_ref_and_binds_it_with_one_check_approval() {
    let c = candidate();
    c.fake
        .import_answers([Imported::Fetched(returned_result(&c, RUN_ID))]);
    let approvals = CandidateApprovals::local().unwrap();
    import_candidate(
        &c.store,
        &c.fake,
        &approvals,
        "requester",
        &Diagnostics::memory(),
        "task-1",
        "run-1",
    )
    .unwrap();

    let branch = format!("cloud-review/{RUN_ID}-a1");
    let stamped = approved_commit(&c);
    assert_eq!(
        named(&c, &format!("refs/heads/{branch}")),
        Some(stamped.clone())
    );
    let task = c.store.get("task-1").unwrap();
    assert_eq!(task.state, TaskState::Verifying);
    let checks = c.check_approvals();
    assert_eq!(checks.len(), 1, "exactly one check approval: {checks:?}");
    assert_eq!(
        checks[0].action,
        approval_action(&authorization::candidate_check(
            "task-1",
            "run-1",
            &task.attempts[0].id,
            &c.base,
            &branch,
            &stamped
        ))
        .unwrap()
    );
}

#[test]
fn a_repeated_import_of_the_same_result_names_the_same_stamped_commit() {
    let c = candidate();
    let fetched = returned_result(&c, RUN_ID);
    c.fake.import_answers([Imported::Fetched(fetched.clone())]);
    let approvals = CandidateApprovals::local().unwrap();
    import_candidate(
        &c.store,
        &c.fake,
        &approvals,
        "requester",
        &Diagnostics::memory(),
        "task-1",
        "run-1",
    )
    .unwrap();
    let stamped = approved_commit(&c);
    let attempt = c.store.get("task-1").unwrap().attempts[0].id.clone();
    let diag = Diagnostics::memory();
    let stamper = CandidateStamper {
        store: &c.store,
        diag: &diag,
        task_id: "task-1",
        attempt_id: &attempt,
        requester: "requester",
        expected_base: &c.base,
        merge_from: None,
    };
    let again = orchestrator_cloud::import::create_review_ref(&c.repo, &fetched, &stamper).unwrap();
    assert_eq!(again.sha, stamped);
}

#[test]
fn a_result_built_on_another_base_is_refused_before_any_record_ref_or_approval() {
    let c = candidate_pinned(Some(BASE));
    c.fake
        .import_answers([Imported::Fetched(returned_result(&c, RUN_ID))]);
    let approvals = CandidateApprovals::local().unwrap();
    let outcome = import_candidate(
        &c.store,
        &c.fake,
        &approvals,
        "requester",
        &Diagnostics::memory(),
        "task-1",
        "run-1",
    );
    match &outcome {
        Err(ImportError::Fail(reason)) => {
            assert!(reason.contains("not the task's pinned base"), "{reason}")
        }
        other => panic!("a result on another base is refused: {other:?}"),
    }
    assert!(c.store.stamped_commits("task-1").unwrap().is_empty());
    assert_eq!(
        named(&c, &format!("refs/heads/cloud-review/{RUN_ID}-a1")),
        None
    );
    assert!(c.check_approvals().is_empty());
    assert_eq!(c.store.get("task-1").unwrap().state, TaskState::Running);
}

/// A user's cancel of a placed run settles the task as Cancelled, and a run the cloud cancelled unasked still fails
/// the task (DPES-1296).
mod placed_cancel {
    use super::*;
    use orchestrator_core::contract::CloudOverflowConsent;
    use orchestrator_store::{CloudPlacement, ProjectDefaultsRow};

    /// Creates a local task of `PROJECT` that consents to overflow, places it on the cloud at `BASE`, and starts its run
    /// `run_id`.
    fn placed_run(store: &SqliteStore, id: &str, run_id: &str) {
        store
            .set_project_defaults(&ProjectDefaultsRow {
                project_id: PROJECT.to_owned(),
                mode: "direct-pr".to_owned(),
                base_branch: None,
                branch_prefix: None,
                checks: Vec::new(),
                focused_checks: Vec::new(),
                merge_method: "squash".to_owned(),
                agent: None,
                rules: None,
                updated_at: String::new(),
                cloud_execution: true,
            })
            .unwrap();
        store.set_cloud_overflow(PROJECT, true).unwrap();
        let contract = TaskContract {
            cloud_overflow: Some(CloudOverflowConsent {
                agent: "deepagents".to_owned(),
                model: "gemini-3.8-flash".to_owned(),
                thinking: "low".to_owned(),
            }),
            execution_target: Some(ExecutionTarget::Local),
            ..cloud_contract(id)
        };
        let assignment = TaskAssignment::provisional(AssignmentProfile::Standard, &contract, BASE)
            .expect("a provisional assignment");
        store.create(&contract, &assignment).unwrap();
        store.transition(id, TaskEvent::Admit).unwrap();
        let placement = CloudPlacement {
            base_commit: BASE.to_owned(),
            reason_json: "{}".to_owned(),
        };
        assert!(store.place_on_cloud(id, &placement).unwrap());
        store
            .ensure_cloud_request(id, &format!("request-{id}"))
            .unwrap();
        store.start_cloud_run(id, run_id).unwrap();
    }

    #[test]
    fn a_cancel_the_user_asked_for_settles_the_placed_run_as_cancelled() {
        let temp = TempDir::new().unwrap();
        let store = store_for(&temp, temp.path());
        placed_run(&store, "cancelled", RUN_ID);
        store
            .request_placed_run_cancel("cancelled")
            .unwrap()
            .expect("the placed run has a cancel to request");
        let fake = FakeRuns::default();
        fake.reply(RUN_ID, Reply::State("cancelled"));
        let mut cursor = 0;
        pass(&store, &fake, &mut cursor);
        assert_eq!(store.get("cancelled").unwrap().state, TaskState::Cancelled);
    }

    #[test]
    fn a_placed_run_the_cloud_cancelled_unasked_fails_the_task() {
        let temp = TempDir::new().unwrap();
        let store = store_for(&temp, temp.path());
        placed_run(&store, "unasked", RUN_ID);
        let fake = FakeRuns::default();
        fake.reply(
            RUN_ID,
            Reply::Ended(
                "cancelled",
                json!({"code": "checks_failed", "message": "a check failed"}),
            ),
        );
        let mut cursor = 0;
        pass(&store, &fake, &mut cursor);
        assert_eq!(store.get("unasked").unwrap().state, TaskState::Failed);
    }
}

#[test]
fn repair_import_refuses_raw_publication_outcomes_even_with_malformed_receipts() {
    for report in [
        json!({"outcome": "pr_opened", "branch": "wrong"}),
        json!({"outcome": "pushed_pr_failed"}),
        json!({"outcome": "not_attempted", "reason": "candidate_only", "branch": "unexpected"}),
        Value::Null,
    ] {
        assert!(matches!(delivery_for_import(RUN_ID, &json!({"delivery": report}), true), Err(ImportError::Fail(_))));
    }
    assert!(delivery_for_import(RUN_ID, &json!({
        "delivery": {"outcome": "not_attempted", "reason": "candidate_only"}
    }), true).unwrap().is_none());
}

#[test]
fn a_bad_pr_url_does_not_discard_a_valid_pushed_commit() {
    for (url, expected) in [
        ("https://github.com/acme/widgets/pull/7", Some(("acme/widgets".to_owned(), 7))),
        ("https://example.test/acme/widgets/pull/7", None),
    ] {
        let claim = delivery_claim(RUN_ID, &json!({"delivery": {
            "outcome": "pr_opened", "branch": format!("chore/mcao-{RUN_ID}"),
            "pushed_sha": BASE, "pr_url": url
        }})).unwrap();
        assert_eq!(claim.pushed_sha, BASE);
        assert_eq!(claim.opened_pr, expected);
    }
}

/// A remote whose branch heads are scripted: a branch the map omits has no head, and an `Err` is a read that failed.
struct ScriptedHeads(std::collections::BTreeMap<String, Result<Option<String>, String>>);

impl DeliveryRemote for ScriptedHeads {
    fn head(&self, _root: &Path, branch: &str) -> Result<Option<String>, String> {
        self.0.get(branch).cloned().unwrap_or(Ok(None))
    }
}

/// Starts a cloud task whose run pushed `pushed` to `chore/mcao-<run>` and records that claim (DPES-1292).
fn delivered(store: &SqliteStore, id: &str, run: &str, pushed: &str) {
    start_cloud_task(store, id, run, &"b".repeat(40));
    let claim = orchestrator_store::DeliveryClaim {
        branch: format!("chore/mcao-{run}"),
        pushed_sha: pushed.to_owned(),
        opened_pr: None,
    };
    assert!(store.record_delivery_claim(id, &claim).unwrap());
}

#[test]
fn a_recorded_push_is_verified_when_origin_holds_its_commit_and_not_found_otherwise() {
    let temp = TempDir::new().unwrap();
    let store = store_for(&temp, &temp.path().join("repo"));
    let pushed = "1".repeat(40);
    delivered(&store, "landed", "run-1", &pushed);
    delivered(&store, "missing", "run-2", &pushed);
    let heads = ScriptedHeads(std::collections::BTreeMap::from([(
        "chore/mcao-run-1".to_owned(),
        Ok(Some(pushed.clone())),
    )]));
    check_pending_deliveries(&store, &heads, &Diagnostics::memory());
    let check = |id: &str| store.delivery_record(id).unwrap().unwrap().check;
    assert_eq!(check("landed"), orchestrator_store::DeliveryCheck::Verified);
    assert_eq!(
        check("missing"),
        orchestrator_store::DeliveryCheck::NotFound
    );
}

#[test]
fn a_check_the_remote_cannot_answer_stays_pending_until_its_attempts_run_out() {
    let temp = TempDir::new().unwrap();
    let store = store_for(&temp, &temp.path().join("repo"));
    delivered(&store, "offline", "run-1", &"1".repeat(40));
    let offline = ScriptedHeads(std::collections::BTreeMap::from([(
        "chore/mcao-run-1".to_owned(),
        Err("offline".to_owned()),
    )]));
    let diagnostics = Diagnostics::memory();
    check_pending_deliveries(&store, &offline, &diagnostics);
    let check = || store.delivery_record("offline").unwrap().unwrap().check;
    assert_eq!(check(), orchestrator_store::DeliveryCheck::Pending);
    for _ in 1..DELIVERY_CHECK_ATTEMPTS {
        check_pending_deliveries(&store, &offline, &diagnostics);
    }
    assert_eq!(check(), orchestrator_store::DeliveryCheck::Unreadable);
}
