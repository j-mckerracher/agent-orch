//! The shared candidate stamp (DPES-741): a worktree candidate and a review chain each carry the task's trailers, and
//! every commit MCAO writes is recorded for the task before any ref names it.

use std::path::{Path, PathBuf};
use std::process::Command;

use orchestrator_engine::candidate_stamp::{
    review_chain_held, stamp_review_chain, stamp_worktree_candidate, StampError,
};
use orchestrator_git::commit_trailers::{CandidateTrailers, TrailerError, Writer};
use orchestrator_store::SqliteStore;

const TASK: &str = "task-stamp";
const REQUESTER: &str =
    "hmac-sha256:0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0";
const OTHER_REQUESTER: &str =
    "hmac-sha256:1f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0";
const CORRELATION: &str = "0190d6e1-7c2a-7f00-8a00-000000000003";
const BRANCH: &str = "moa/stamp-candidate";
const REVIEW: &str = "cloud-review/run-1-a1";

struct Fixture {
    _directory: tempfile::TempDir,
    repo: PathBuf,
    store: SqliteStore,
    base: String,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let repo = directory.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        let base = commit(&repo, "base.txt");
        let store = SqliteStore::new(&directory.path().join("store.sqlite")).unwrap();
        Self {
            _directory: directory,
            repo,
            store,
            base,
        }
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/nonexistent-git-global")
        .env("GIT_CONFIG_SYSTEM", "/nonexistent-git-system")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn commit(dir: &Path, file: &str) -> String {
    std::fs::write(dir.join(file), file).unwrap();
    git(dir, &["add", file]);
    git(dir, &["commit", "-q", "-m", file]);
    git(dir, &["rev-parse", "HEAD"])
}

fn trailers() -> CandidateTrailers<'static> {
    CandidateTrailers {
        task_id: TASK,
        requester: REQUESTER,
        correlation_id: CORRELATION,
    }
}

fn other_trailers() -> CandidateTrailers<'static> {
    CandidateTrailers {
        task_id: TASK,
        requester: OTHER_REQUESTER,
        correlation_id: CORRELATION,
    }
}

fn message(dir: &Path, commit: &str) -> String {
    git(dir, &["log", "-1", "--format=%B", commit])
}

#[test]
fn a_worktree_candidate_is_stamped_and_its_commit_is_recorded_for_the_task() {
    let fixture = Fixture::new();
    git(&fixture.repo, &["checkout", "-q", "-b", BRANCH]);
    let candidate = commit(&fixture.repo, "feature.txt");

    let tip = stamp_worktree_candidate(
        &fixture.store,
        &fixture.repo,
        &fixture.base,
        BRANCH,
        &trailers(),
    )
    .unwrap();

    assert_ne!(tip, candidate);
    assert_eq!(git(&fixture.repo, &["rev-parse", "HEAD"]), tip);
    let stamped = message(&fixture.repo, &tip);
    assert!(
        stamped.lines().any(|line| line == format!("Task: {TASK}")),
        "{stamped}"
    );
    assert!(
        stamped
            .lines()
            .any(|line| line == format!("Requester: {REQUESTER}")),
        "{stamped}"
    );
    assert!(
        stamped
            .lines()
            .any(|line| line == format!("Correlation-Id: {CORRELATION}")),
        "{stamped}"
    );
    let recorded = fixture.store.stamped_commits(TASK).unwrap();
    assert_eq!(
        recorded
            .get(&tip)
            .map(|record| record.correlation_id.as_str()),
        Some(CORRELATION)
    );
}

#[test]
fn a_review_chain_is_stamped_and_recorded_without_any_ref_moving_to_it() {
    let fixture = Fixture::new();
    git(
        &fixture.repo,
        &["checkout", "-q", "--detach", &fixture.base],
    );
    let returned = commit(&fixture.repo, "returned.txt");
    git(&fixture.repo, &["checkout", "-q", "main"]);

    let tip = stamp_review_chain(
        &fixture.store,
        &fixture.repo,
        &fixture.base,
        &returned,
        REVIEW,
        &trailers(),
        Writer::Agent,
    )
    .unwrap();

    assert_ne!(tip, returned);
    let stamped = message(&fixture.repo, &tip);
    assert!(
        stamped
            .lines()
            .any(|line| line == format!("Correlation-Id: {CORRELATION}")),
        "{stamped}"
    );
    let recorded = fixture.store.stamped_commits(TASK).unwrap();
    assert_eq!(
        recorded.get(&tip).map(|record| record.requester.as_str()),
        Some(REQUESTER)
    );
    let review_ref = Command::new("git")
        .current_dir(&fixture.repo)
        .args([
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{REVIEW}"),
        ])
        .output()
        .unwrap();
    assert!(!review_ref.status.success());
}

#[test]
fn a_review_chain_another_ref_holds_is_refused_and_nothing_is_recorded() {
    let fixture = Fixture::new();
    git(&fixture.repo, &["checkout", "-q", "-b", "operator-review"]);
    let returned = commit(&fixture.repo, "returned.txt");
    git(&fixture.repo, &["checkout", "-q", "main"]);

    let error = stamp_review_chain(
        &fixture.store,
        &fixture.repo,
        &fixture.base,
        &returned,
        REVIEW,
        &trailers(),
        Writer::Agent,
    )
    .unwrap_err();

    assert!(matches!(error, StampError::HeldElsewhere), "{error}");
    assert!(fixture.store.stamped_commits(TASK).unwrap().is_empty());
}

#[test]
fn a_review_chain_held_by_a_ref_of_the_review_name_is_refused_and_nothing_is_recorded() {
    let fixture = Fixture::new();
    git(
        &fixture.repo,
        &["checkout", "-q", "--detach", &fixture.base],
    );
    let returned = commit(&fixture.repo, "returned.txt");
    git(&fixture.repo, &["branch", REVIEW, &returned]);
    git(&fixture.repo, &["checkout", "-q", "main"]);

    let error = stamp_review_chain(
        &fixture.store,
        &fixture.repo,
        &fixture.base,
        &returned,
        REVIEW,
        &trailers(),
        Writer::Agent,
    )
    .unwrap_err();

    assert!(matches!(error, StampError::HeldElsewhere), "{error}");
    assert!(fixture.store.stamped_commits(TASK).unwrap().is_empty());
}

#[test]
fn a_recorded_prefix_held_elsewhere_is_not_a_competing_chain() {
    let fixture = Fixture::new();
    git(
        &fixture.repo,
        &["checkout", "-q", "--detach", &fixture.base],
    );
    let first = commit(&fixture.repo, "first.txt");
    git(&fixture.repo, &["checkout", "-q", "main"]);
    let prefix = stamp_review_chain(
        &fixture.store,
        &fixture.repo,
        &fixture.base,
        &first,
        REVIEW,
        &trailers(),
        Writer::Agent,
    )
    .unwrap();
    // The second chain builds on the stamped prefix, which the store records for the task.
    git(&fixture.repo, &["checkout", "-q", "--detach", &prefix]);
    let second = commit(&fixture.repo, "second.txt");
    git(&fixture.repo, &["checkout", "-q", "main"]);
    // Another ref holds the recorded prefix. The prefix is kept as it is, so it names no competing chain.
    git(&fixture.repo, &["branch", "elsewhere", &prefix]);
    let held = |branch: &str| {
        review_chain_held(
            &fixture.store,
            TASK,
            &fixture.repo,
            &fixture.base,
            &second,
            branch,
        )
        .unwrap()
    };
    assert!(
        !held(REVIEW),
        "a recorded prefix held elsewhere is not a competing chain"
    );
    // The review's own ref is not a competing holder either.
    git(&fixture.repo, &["branch", REVIEW, &second]);
    assert!(
        !held(REVIEW),
        "the review's own ref is not a competing holder"
    );
    // A rival holding the rewritten commit is.
    git(&fixture.repo, &["branch", "rival", &second]);
    assert!(
        held(REVIEW),
        "a rival holding the rewritten commit is a competing holder"
    );
}

#[test]
fn a_signed_commit_is_refused_and_nothing_is_recorded() {
    let fixture = Fixture::new();
    let tree_spec = format!("{}^{{tree}}", fixture.base);
    let tree = git(&fixture.repo, &["rev-parse", tree_spec.as_str()]);
    // A commit carrying a signature header, as a signing repository writes one. The signature need not verify: the
    // stamp refuses the header before it reads anything else.
    let signed = format!(
        "tree {tree}\nparent {base}\nauthor Test <test@example.com> 1700000000 +0000\ncommitter Test <test@example.com> 1700000000 +0000\ngpgsig -----BEGIN PGP SIGNATURE-----\n dummy\n -----END PGP SIGNATURE-----\n\nsigned\n",
        base = fixture.base
    );
    std::fs::write(fixture.repo.join("signed.commit"), signed).unwrap();
    let signed_commit = git(
        &fixture.repo,
        &["hash-object", "-t", "commit", "-w", "signed.commit"],
    );

    let error = stamp_review_chain(
        &fixture.store,
        &fixture.repo,
        &fixture.base,
        &signed_commit,
        REVIEW,
        &trailers(),
        Writer::Agent,
    )
    .unwrap_err();

    assert!(
        matches!(error, StampError::Trailer(TrailerError::SignedCommit)),
        "{error}"
    );
    assert!(fixture.store.stamped_commits(TASK).unwrap().is_empty());
}

#[test]
fn a_retry_of_an_attempts_review_chain_keeps_the_requester_of_its_first_stamp() {
    let fixture = Fixture::new();
    git(
        &fixture.repo,
        &["checkout", "-q", "--detach", &fixture.base],
    );
    let returned = commit(&fixture.repo, "returned.txt");
    git(&fixture.repo, &["checkout", "-q", "main"]);
    let first = stamp_review_chain(
        &fixture.store,
        &fixture.repo,
        &fixture.base,
        &returned,
        REVIEW,
        &trailers(),
        Writer::Agent,
    )
    .unwrap();

    let retry = stamp_review_chain(
        &fixture.store,
        &fixture.repo,
        &fixture.base,
        &returned,
        REVIEW,
        &other_trailers(),
        Writer::Agent,
    )
    .unwrap();

    assert_eq!(retry, first);
    let recorded = fixture.store.stamped_commits(TASK).unwrap();
    assert_eq!(
        recorded.get(&first).map(|record| record.requester.as_str()),
        Some(REQUESTER)
    );
}

fn cloud_message(requester: &str, correlation: &str) -> String {
    format!("mao-cloud: returned work\n\nTask: {TASK}\nRequester: {requester}\nCorrelation-Id: {correlation}")
}

fn commit_message(dir: &Path, file: &str, message: &str) -> String {
    std::fs::write(dir.join(file), file).unwrap();
    git(dir, &["add", file]);
    git(dir, &["commit", "-q", "-m", message]);
    git(dir, &["rev-parse", "HEAD"])
}

#[test]
fn a_review_commit_the_cloud_worker_wrote_for_this_candidate_is_recorded_as_written() {
    let fixture = Fixture::new();
    git(
        &fixture.repo,
        &["checkout", "-q", "--detach", &fixture.base],
    );
    let returned = commit_message(
        &fixture.repo,
        "returned.txt",
        &cloud_message(REQUESTER, CORRELATION),
    );
    git(&fixture.repo, &["checkout", "-q", "main"]);

    let tip = stamp_review_chain(
        &fixture.store,
        &fixture.repo,
        &fixture.base,
        &returned,
        REVIEW,
        &trailers(),
        Writer::CloudWorker,
    )
    .unwrap();

    assert_eq!(tip, returned);
    let recorded = fixture.store.stamped_commits(TASK).unwrap();
    assert_eq!(
        recorded
            .get(&returned)
            .map(|record| record.requester.as_str()),
        Some(REQUESTER)
    );
    assert_eq!(
        recorded
            .get(&returned)
            .map(|record| record.correlation_id.as_str()),
        Some(CORRELATION)
    );
}

#[test]
fn a_cloud_review_commit_naming_another_requester_is_refused_and_nothing_is_recorded() {
    let fixture = Fixture::new();
    git(
        &fixture.repo,
        &["checkout", "-q", "--detach", &fixture.base],
    );
    let returned = commit_message(
        &fixture.repo,
        "returned.txt",
        &cloud_message(REQUESTER, CORRELATION),
    );
    git(&fixture.repo, &["checkout", "-q", "main"]);

    let error = stamp_review_chain(
        &fixture.store,
        &fixture.repo,
        &fixture.base,
        &returned,
        REVIEW,
        &other_trailers(),
        Writer::CloudWorker,
    )
    .unwrap_err();

    assert!(
        matches!(error, StampError::Trailer(TrailerError::MismatchedTrailers)),
        "{error}"
    );
    assert!(fixture.store.stamped_commits(TASK).unwrap().is_empty());
}
