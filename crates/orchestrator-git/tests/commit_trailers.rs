//! Candidate commit trailers (DPES-741): every commit in `base..HEAD` names the task, the requester and
//! the correlation id; the trees, authors and committers are kept; a merge keeps its two parents; a second
//! stamp changes nothing; and a value with a line break is refused before any commit is written. Temporary
//! repositories only; no network.

use std::path::Path;
use std::process::Command;

use orchestrator_git::commit_trailers::{
    names_task_on_every_commit, stamp_candidate, CandidateTrailers, TrailerError,
};

const TASK: &str = "task-trailers";
const REQUESTER: &str = "requester-login";
const CORRELATION: &str = "0190d6e1-7c2a-7f00-8a00-000000000001";

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Agent")
        .env("GIT_AUTHOR_EMAIL", "agent@example.com")
        .env("GIT_COMMITTER_NAME", "Agent")
        .env("GIT_COMMITTER_EMAIL", "agent@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .args(args)
        .output()
        .expect("git runs");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn commit(dir: &Path, message: &str) {
    git(
        dir,
        &["-c", "commit.gpgsign=false", "commit", "-q", "-m", message],
    );
}

/// A repository on `main` with one base commit, and that commit's id.
fn repository() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q", "-b", "main"]);
    write_and_commit(dir.path(), "base.txt", "base");
    let base = git(dir.path(), &["rev-parse", "HEAD"]);
    (dir, base)
}

fn write_and_commit(dir: &Path, file: &str, message: &str) {
    std::fs::write(dir.join(file), format!("{file}\n")).unwrap();
    git(dir, &["add", file]);
    commit(dir, message);
}

fn trailers(requester: &str) -> CandidateTrailers<'_> {
    CandidateTrailers {
        task_id: TASK,
        requester,
        correlation_id: CORRELATION,
    }
}

/// Each commit in `base..HEAD` as its tree, author and committer, with dates in raw form.
fn identities(dir: &Path, base: &str) -> Vec<String> {
    git(
        dir,
        &[
            "log",
            "--reverse",
            "--format=%T|%an|%ae|%ad|%cn|%ce|%cd",
            "--date=raw",
            &format!("{base}..HEAD"),
        ],
    )
    .lines()
    .map(str::to_owned)
    .collect()
}

/// The message of each commit in `base..HEAD`, oldest first.
fn messages(dir: &Path, base: &str) -> Vec<String> {
    git(
        dir,
        &[
            "log",
            "--reverse",
            "--format=%B%x00",
            &format!("{base}..HEAD"),
        ],
    )
    .split('\0')
    .map(|message| message.trim().to_owned())
    .filter(|message| !message.is_empty())
    .collect()
}

#[test]
fn every_commit_of_a_candidate_names_the_task_and_keeps_its_tree_and_identities() {
    let (dir, base) = repository();
    let path = dir.path();
    write_and_commit(path, "one.txt", "agent one\n\nThe first body line.");
    write_and_commit(
        path,
        "two.txt",
        "agent two\n\nSigned-off-by: Agent <agent@example.com>",
    );
    let before_tip = git(path, &["rev-parse", "HEAD"]);
    let identities_before = identities(path, &base);
    assert!(!names_task_on_every_commit(path, &base, TASK).unwrap());

    let tip = stamp_candidate(path, &base, &trailers(REQUESTER)).unwrap();

    assert_ne!(tip, before_tip);
    assert_eq!(git(path, &["rev-parse", "HEAD"]), tip);
    assert_eq!(identities(path, &base), identities_before);
    assert!(names_task_on_every_commit(path, &base, TASK).unwrap());
    let stamped = messages(path, &base);
    assert_eq!(stamped.len(), 2);
    assert!(stamped[0].starts_with("agent one\n\nThe first body line."));
    assert!(stamped[1].starts_with("agent two\n\nSigned-off-by: Agent <agent@example.com>"));
    for message in &stamped {
        assert!(message.lines().any(|line| line == format!("Task: {TASK}")));
        assert!(message
            .lines()
            .any(|line| line == format!("Requester: {REQUESTER}")));
        assert!(message
            .lines()
            .any(|line| line == format!("Correlation-Id: {CORRELATION}")));
    }
    assert_eq!(
        git(
            path,
            &["log", "-1", "--format=%(trailers:key=Task,valueonly)"]
        ),
        TASK
    );
}

#[test]
fn a_second_stamp_changes_nothing() {
    let (dir, base) = repository();
    let path = dir.path();
    write_and_commit(path, "one.txt", "agent one");
    let tip = stamp_candidate(path, &base, &trailers(REQUESTER)).unwrap();

    let again = stamp_candidate(path, &base, &trailers(REQUESTER)).unwrap();

    assert_eq!(again, tip);
    assert_eq!(git(path, &["rev-parse", "HEAD"]), tip);
}

#[test]
fn a_merge_keeps_both_parents_and_names_the_rewritten_side() {
    let (dir, base) = repository();
    let path = dir.path();
    git(path, &["checkout", "-q", "-b", "side"]);
    write_and_commit(path, "side.txt", "side work");
    git(path, &["checkout", "-q", "main"]);
    write_and_commit(path, "main.txt", "main work");
    git(
        path,
        &[
            "-c",
            "commit.gpgsign=false",
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "merge side",
            "side",
        ],
    );
    let identities_before = identities(path, &base);
    let original_main_parent = git(path, &["rev-parse", "HEAD^1"]);

    stamp_candidate(path, &base, &trailers(REQUESTER)).unwrap();

    assert_eq!(identities(path, &base), identities_before);
    assert!(names_task_on_every_commit(path, &base, TASK).unwrap());
    assert_eq!(
        git(path, &["rev-list", "--parents", "-n", "1", "HEAD"])
            .split_whitespace()
            .count(),
        3
    );
    assert_ne!(git(path, &["rev-parse", "HEAD^1"]), original_main_parent);
}

#[test]
fn a_value_with_a_line_break_is_refused_before_any_commit_is_written() {
    let (dir, base) = repository();
    let path = dir.path();
    write_and_commit(path, "one.txt", "agent one");
    let head = git(path, &["rev-parse", "HEAD"]);

    let error = stamp_candidate(path, &base, &trailers("login\nTask: other")).unwrap_err();

    assert!(matches!(
        error,
        TrailerError::InvalidValue { field: "Requester" }
    ));
    assert!(!error.to_string().contains("other"));
    assert_eq!(git(path, &["rev-parse", "HEAD"]), head);
}

#[test]
fn a_candidate_with_no_commits_is_left_as_it_is() {
    let (dir, base) = repository();
    let path = dir.path();

    let tip = stamp_candidate(path, &base, &trailers(REQUESTER)).unwrap();

    assert_eq!(tip, base);
    assert!(identities(path, &base).is_empty());
}
