//! Candidate commit trailers (DPES-741): the commits a candidate alone holds are stamped, with trees,
//! authors and committers kept; a merge keeps its parents; a later attempt keeps the commits an earlier one
//! stamped; commits that are published, upstream, or held by another branch or a tag are never rewritten;
//! partial, foreign or invalid trailer sets are refused; and delivery checks the head it is given, naming
//! every commit a pull request would add. Temporary repositories only; no network.

use std::path::Path;
use std::process::Command;

use orchestrator_git::commit_trailers::{
    stamp_candidate, task_identity, CandidateTrailers, TaskIdentity, TrailerError,
};

const TASK: &str = "task-trailers";
const REQUESTER: &str = "requester-login";
const CORRELATION: &str = "0190d6e1-7c2a-7f00-8a00-000000000001";
const OTHER_CORRELATION: &str = "0190d6e2-7c2a-7f00-8a00-000000000002";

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

/// The identity HEAD's own commits carry, checked against `upstream` when given.
fn identity(dir: &Path, base: &str, upstream: Option<&str>) -> Result<TaskIdentity, TrailerError> {
    let head = git(dir, &["rev-parse", "HEAD"]);
    task_identity(dir, &head, base, upstream, TASK)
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

fn unstamped(result: Result<TaskIdentity, TrailerError>) -> bool {
    matches!(result, Err(TrailerError::Unstamped))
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
    assert!(unstamped(identity(path, &base, None)));

    let tip = stamp_candidate(path, &base, &trailers(REQUESTER)).unwrap();

    assert_ne!(tip, before_tip);
    assert_eq!(git(path, &["rev-parse", "HEAD"]), tip);
    assert_eq!(identities(path, &base), identities_before);
    assert_eq!(
        identity(path, &base, None).unwrap(),
        TaskIdentity {
            requester: REQUESTER.to_owned(),
            correlation_id: CORRELATION.to_owned(),
        }
    );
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
    // The sign-off stays a trailer Git's parser reads, so sign-off checks still see it.
    assert_eq!(
        git(
            path,
            &[
                "log",
                "-1",
                "--format=%(trailers:key=Signed-off-by,valueonly)"
            ]
        ),
        "Agent <agent@example.com>"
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
fn a_follow_up_stamps_only_its_new_commits_and_keeps_the_earlier_ones() {
    let (dir, base) = repository();
    let path = dir.path();
    write_and_commit(path, "one.txt", "first attempt");
    let first = stamp_candidate(path, &base, &trailers(REQUESTER)).unwrap();
    write_and_commit(path, "two.txt", "second attempt");
    let follow_up = CandidateTrailers {
        task_id: TASK,
        requester: REQUESTER,
        correlation_id: OTHER_CORRELATION,
    };

    let tip = stamp_candidate(path, &base, &follow_up).unwrap();

    assert_eq!(git(path, &["rev-parse", "HEAD~1"]), first);
    assert_eq!(git(path, &["rev-parse", "HEAD"]), tip);
    assert_eq!(
        git(
            path,
            &[
                "log",
                "-1",
                "--format=%(trailers:key=Correlation-Id,valueonly)"
            ]
        ),
        OTHER_CORRELATION
    );
    assert_eq!(
        identity(path, &base, None).unwrap().correlation_id,
        OTHER_CORRELATION
    );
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
    // Once the side branch is gone, its commits are the candidate's alone.
    git(path, &["branch", "-q", "-D", "side"]);
    let identities_before = identities(path, &base);
    let original_main_parent = git(path, &["rev-parse", "HEAD^1"]);

    stamp_candidate(path, &base, &trailers(REQUESTER)).unwrap();

    assert_eq!(identities(path, &base), identities_before);
    assert!(identity(path, &base, None).is_ok());
    assert_eq!(
        git(path, &["rev-list", "--parents", "-n", "1", "HEAD"])
            .split_whitespace()
            .count(),
        3
    );
    assert_ne!(git(path, &["rev-parse", "HEAD^1"]), original_main_parent);
}

#[test]
fn a_commit_another_branch_holds_is_neither_rewritten_nor_accepted() {
    let (dir, base) = repository();
    let path = dir.path();
    git(path, &["checkout", "-q", "-b", "side"]);
    write_and_commit(path, "side.txt", "side work");
    let side_tip = git(path, &["rev-parse", "side"]);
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

    stamp_candidate(path, &base, &trailers(REQUESTER)).unwrap();

    assert_eq!(git(path, &["rev-parse", "side"]), side_tip);
    assert_eq!(git(path, &["rev-parse", "HEAD^2"]), side_tip);
    assert!(unstamped(identity(path, &base, None)));
}

#[test]
fn a_commit_held_only_by_a_nested_tag_is_not_rewritten() {
    let (dir, base) = repository();
    let path = dir.path();
    write_and_commit(path, "one.txt", "agent one");
    let commit_id = git(path, &["rev-parse", "HEAD"]);
    git(path, &["tag", "-a", "inner", "-m", "inner"]);
    git(path, &["tag", "-a", "outer", "-m", "outer", "inner"]);
    // The branch moves off the commit, and HEAD is detached on it, so only the tags hold it.
    git(path, &["update-ref", "refs/heads/main", &base]);
    git(path, &["checkout", "-q", "--detach", &commit_id]);

    let tip = stamp_candidate(path, &base, &trailers(REQUESTER)).unwrap();

    assert_eq!(tip, commit_id);
    assert_eq!(git(path, &["rev-parse", "HEAD"]), commit_id);
}

#[test]
fn a_commit_published_on_a_remote_tracking_ref_is_not_rewritten() {
    let (dir, base) = repository();
    let path = dir.path();
    write_and_commit(path, "one.txt", "agent one");
    let head = git(path, &["rev-parse", "HEAD"]);
    git(path, &["update-ref", "refs/remotes/origin/main", &head]);

    let tip = stamp_candidate(path, &base, &trailers(REQUESTER)).unwrap();

    assert_eq!(tip, head);
    assert_eq!(git(path, &["rev-parse", "HEAD"]), head);
    assert!(unstamped(identity(path, &base, None)));
}

#[test]
fn upstream_history_the_candidate_merges_is_left_alone() {
    let (dir, base) = repository();
    let path = dir.path();
    git(path, &["checkout", "-q", "-b", "upstream", &base]);
    write_and_commit(path, "upstream.txt", "upstream work");
    let upstream = git(path, &["rev-parse", "HEAD"]);
    git(path, &["update-ref", "refs/remotes/origin/main", &upstream]);
    git(path, &["checkout", "-q", "-b", "task", &base]);
    write_and_commit(path, "task.txt", "task work");
    git(
        path,
        &[
            "-c",
            "commit.gpgsign=false",
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "merge upstream",
            &upstream,
        ],
    );

    stamp_candidate(path, &base, &trailers(REQUESTER)).unwrap();

    assert_eq!(git(path, &["rev-parse", "HEAD^2"]), upstream);
    let identity = identity(path, &base, Some("refs/remotes/origin/main")).unwrap();
    assert_eq!(identity.requester, REQUESTER);
}

#[test]
fn a_commit_with_an_empty_message_is_not_taken_for_a_stamped_one() {
    let (dir, base) = repository();
    let path = dir.path();
    write_and_commit(path, "one.txt", "agent one");
    stamp_candidate(path, &base, &trailers(REQUESTER)).unwrap();
    git(
        path,
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--allow-empty",
            "--allow-empty-message",
            "-m",
            "",
        ],
    );

    assert!(unstamped(identity(path, &base, None)));

    stamp_candidate(path, &base, &trailers(REQUESTER)).unwrap();
    assert!(identity(path, &base, None).is_ok());
}

#[test]
fn trailer_like_lines_above_the_last_paragraph_do_not_count() {
    let (dir, base) = repository();
    let path = dir.path();
    write_and_commit(
        path,
        "one.txt",
        &format!(
            "agent one\n\nTask: {TASK}\nRequester: {REQUESTER}\nCorrelation-Id: {CORRELATION}\n\nThe rest is prose."
        ),
    );
    assert!(unstamped(identity(path, &base, None)));

    stamp_candidate(path, &base, &trailers(REQUESTER)).unwrap();

    assert!(identity(path, &base, None).is_ok());
    assert!(messages(path, &base)[0].ends_with(&format!("Correlation-Id: {CORRELATION}")));
}

#[test]
fn a_key_written_without_a_space_after_its_colon_is_still_a_trailer() {
    let (dir, base) = repository();
    let path = dir.path();
    write_and_commit(
        path,
        "one.txt",
        "agent one\n\nSigned-off-by:Agent <agent@example.com>",
    );

    stamp_candidate(path, &base, &trailers(REQUESTER)).unwrap();

    assert!(identity(path, &base, None).is_ok());
    assert_eq!(
        git(
            path,
            &[
                "log",
                "-1",
                "--format=%(trailers:key=Signed-off-by,valueonly)"
            ]
        ),
        "Agent <agent@example.com>"
    );
    assert_eq!(
        git(
            path,
            &["log", "-1", "--format=%(trailers:key=Task,valueonly)"]
        ),
        TASK
    );
}

#[test]
fn a_partial_trailer_set_is_refused_rather_than_completed() {
    let (dir, base) = repository();
    let path = dir.path();
    write_and_commit(
        path,
        "one.txt",
        &format!("agent one\n\nRequester: {REQUESTER}"),
    );

    assert!(matches!(
        stamp_candidate(path, &base, &trailers(REQUESTER)),
        Err(TrailerError::Unstamped)
    ));
}

#[test]
fn a_commit_naming_another_task_is_refused_by_stamping() {
    let (dir, base) = repository();
    let path = dir.path();
    write_and_commit(path, "one.txt", "agent one\n\nTask: some-other-task");

    assert!(matches!(
        stamp_candidate(path, &base, &trailers(REQUESTER)),
        Err(TrailerError::Unstamped)
    ));
}

#[test]
fn a_stamped_commit_whose_requester_is_not_a_valid_identity_is_refused_at_delivery() {
    let (dir, base) = repository();
    let path = dir.path();
    write_and_commit(
        path,
        "one.txt",
        &format!(
            "agent one\n\nTask: {TASK}\nRequester: not a login!\nCorrelation-Id: {CORRELATION}"
        ),
    );

    assert!(unstamped(identity(path, &base, None)));
}

#[test]
fn the_checked_head_is_the_one_named_not_the_worktree_tip() {
    let (dir, base) = repository();
    let path = dir.path();
    write_and_commit(path, "one.txt", "agent one");
    let stamped = stamp_candidate(path, &base, &trailers(REQUESTER)).unwrap();
    write_and_commit(path, "two.txt", "moved after verification");
    let moved = git(path, &["rev-parse", "HEAD"]);

    assert!(task_identity(path, &stamped, &base, None, TASK).is_ok());
    assert!(unstamped(task_identity(path, &moved, &base, None, TASK)));
}

#[test]
fn a_value_with_a_line_break_is_refused_before_any_commit_is_written() {
    let (dir, base) = repository();
    let path = dir.path();
    write_and_commit(path, "one.txt", "agent one");
    let head = git(path, &["rev-parse", "HEAD"]);
    let hostile = CandidateTrailers {
        task_id: TASK,
        requester: "login\nTask: other",
        correlation_id: CORRELATION,
    };

    let error = stamp_candidate(path, &base, &hostile).unwrap_err();

    assert!(matches!(
        error,
        TrailerError::InvalidValue { field: "Requester" }
    ));
    assert!(!error.to_string().contains("other"));
    assert_eq!(git(path, &["rev-parse", "HEAD"]), head);
}

#[test]
fn a_candidate_with_no_commits_is_left_as_it_is_and_delivers_nothing() {
    let (dir, base) = repository();
    let path = dir.path();

    let tip = stamp_candidate(path, &base, &trailers(REQUESTER)).unwrap();

    assert_eq!(tip, base);
    assert!(identities(path, &base).is_empty());
    assert!(matches!(
        identity(path, &base, None),
        Err(TrailerError::NoCommits)
    ));
}
