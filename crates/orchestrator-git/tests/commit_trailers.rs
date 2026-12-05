//! Candidate commit trailers (DPES-741). The commits a candidate alone holds are stamped, with trees, authors
//! and committers kept; a merge keeps its parents; a later attempt keeps the commits an earlier one stamped;
//! commits that are published, upstream, held by another branch or held by a tag are never rewritten; a
//! commit the agent wrote with trailers MCAO did not write is refused; a worker on another branch stops the
//! stamp; replacement objects are ignored; and delivery accepts only commits MCAO recorded, which the ledger
//! below stands in for. Temporary repositories only; no network.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::Command;

use orchestrator_git::commit_trailers::{
    delivered_commits, finish_stamp, is_ancestor, prepare_commit_stamp, prepare_stamp,
    CandidateTrailers, TrailerError, Writer,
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

/// What the daemon's store holds for a task: each commit MCAO wrote, with the requester and audit id it
/// recorded for it. Delivery accepts a commit only when it is here.
#[derive(Default)]
struct Ledger {
    records: HashMap<String, Recorded>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Recorded {
    requester: String,
    correlation_id: String,
}

impl Ledger {
    /// Stamps the candidate on `branch` the way the daemon does: prepare the stamp, record every commit it
    /// writes, then move the branch.
    fn stamp(
        &mut self,
        path: &Path,
        base: &str,
        branch: &str,
        trailers: &CandidateTrailers<'_>,
    ) -> Result<String, TrailerError> {
        let known: HashSet<String> = self.records.keys().cloned().collect();
        let stamp = prepare_stamp(path, base, branch, trailers, &known)?;
        for rewrite in stamp.rewrites() {
            let recorded = if rewrite.fresh {
                Recorded {
                    requester: trailers.requester.to_owned(),
                    correlation_id: trailers.correlation_id.to_owned(),
                }
            } else {
                self.records[&rewrite.previous].clone()
            };
            self.records.insert(rewrite.commit.clone(), recorded);
        }
        finish_stamp(path, &stamp)?;
        Ok(stamp.tip().to_owned())
    }

    /// The record of the newest commit a pull request from HEAD would add, once every such commit is recorded.
    fn deliver(&self, path: &Path, upstream: &str) -> Result<Recorded, &'static str> {
        let head = git(path, &["rev-parse", "HEAD"]);
        let commits = delivered_commits(path, &head, upstream).map_err(|_| "git")?;
        let newest = commits.last().ok_or("no commits")?;
        if commits
            .iter()
            .any(|commit| !self.records.contains_key(commit))
        {
            return Err("unstamped");
        }
        Ok(self.records[newest].clone())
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

fn recorded(requester: &str) -> Recorded {
    Recorded {
        requester: requester.to_owned(),
        correlation_id: CORRELATION.to_owned(),
    }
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
    let mut ledger = Ledger::default();
    assert_eq!(ledger.deliver(path, &base), Err("unstamped"));

    let tip = ledger
        .stamp(path, &base, "main", &trailers(REQUESTER))
        .unwrap();

    assert_ne!(tip, before_tip);
    assert_eq!(git(path, &["rev-parse", "HEAD"]), tip);
    assert_eq!(identities(path, &base), identities_before);
    assert_eq!(ledger.deliver(path, &base), Ok(recorded(REQUESTER)));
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
    let mut ledger = Ledger::default();
    let tip = ledger
        .stamp(path, &base, "main", &trailers(REQUESTER))
        .unwrap();

    let again = ledger
        .stamp(path, &base, "main", &trailers(REQUESTER))
        .unwrap();

    assert_eq!(again, tip);
    assert_eq!(git(path, &["rev-parse", "HEAD"]), tip);
}

#[test]
fn a_follow_up_stamps_only_its_new_commits_and_keeps_the_earlier_ones() {
    let (dir, base) = repository();
    let path = dir.path();
    write_and_commit(path, "one.txt", "first attempt");
    let mut ledger = Ledger::default();
    let first = ledger
        .stamp(path, &base, "main", &trailers(REQUESTER))
        .unwrap();
    write_and_commit(path, "two.txt", "second attempt");
    let follow_up = CandidateTrailers {
        task_id: TASK,
        requester: REQUESTER,
        correlation_id: OTHER_CORRELATION,
    };

    let tip = ledger.stamp(path, &base, "main", &follow_up).unwrap();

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
        ledger.deliver(path, &base).unwrap().correlation_id,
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
    let mut ledger = Ledger::default();

    ledger
        .stamp(path, &base, "main", &trailers(REQUESTER))
        .unwrap();

    assert_eq!(identities(path, &base), identities_before);
    assert!(ledger.deliver(path, &base).is_ok());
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
    let mut ledger = Ledger::default();

    ledger
        .stamp(path, &base, "main", &trailers(REQUESTER))
        .unwrap();

    assert_eq!(git(path, &["rev-parse", "side"]), side_tip);
    assert_eq!(git(path, &["rev-parse", "HEAD^2"]), side_tip);
    assert_eq!(ledger.deliver(path, &base), Err("unstamped"));
}

#[test]
fn a_commit_held_only_by_a_nested_tag_is_not_rewritten() {
    let (dir, base) = repository();
    let path = dir.path();
    write_and_commit(path, "one.txt", "agent one");
    let commit_id = git(path, &["rev-parse", "HEAD"]);
    git(path, &["tag", "-a", "inner", "-m", "inner"]);
    git(path, &["tag", "-a", "outer", "-m", "outer", "inner"]);
    let mut ledger = Ledger::default();

    let tip = ledger
        .stamp(path, &base, "main", &trailers(REQUESTER))
        .unwrap();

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
    let mut ledger = Ledger::default();

    let tip = ledger
        .stamp(path, &base, "main", &trailers(REQUESTER))
        .unwrap();

    assert_eq!(tip, head);
    assert_eq!(git(path, &["rev-parse", "HEAD"]), head);
    assert_eq!(ledger.deliver(path, &base), Err("unstamped"));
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
    let mut ledger = Ledger::default();

    ledger
        .stamp(path, &base, "task", &trailers(REQUESTER))
        .unwrap();

    assert_eq!(git(path, &["rev-parse", "HEAD^2"]), upstream);
    assert_eq!(
        ledger.deliver(path, &upstream).unwrap().requester,
        REQUESTER
    );
}

#[test]
fn a_commit_with_an_empty_message_is_stamped_and_recorded_not_taken_for_a_stamped_one() {
    let (dir, base) = repository();
    let path = dir.path();
    write_and_commit(path, "one.txt", "agent one");
    let mut ledger = Ledger::default();
    ledger
        .stamp(path, &base, "main", &trailers(REQUESTER))
        .unwrap();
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

    assert_eq!(ledger.deliver(path, &base), Err("unstamped"));

    ledger
        .stamp(path, &base, "main", &trailers(REQUESTER))
        .unwrap();
    assert_eq!(ledger.deliver(path, &base), Ok(recorded(REQUESTER)));
}

#[test]
fn trailer_like_lines_above_the_last_paragraph_are_not_a_trailer_block() {
    let (dir, base) = repository();
    let path = dir.path();
    write_and_commit(
        path,
        "one.txt",
        &format!(
            "agent one\n\nTask: {TASK}\nRequester: {REQUESTER}\nCorrelation-Id: {CORRELATION}\n\nThe rest is prose."
        ),
    );
    let mut ledger = Ledger::default();

    // Those lines are prose to Git, so the commit is the agent's and is stamped like any other.
    ledger
        .stamp(path, &base, "main", &trailers(REQUESTER))
        .unwrap();

    assert_eq!(ledger.deliver(path, &base), Ok(recorded(REQUESTER)));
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
    let mut ledger = Ledger::default();

    ledger
        .stamp(path, &base, "main", &trailers(REQUESTER))
        .unwrap();

    assert!(ledger.deliver(path, &base).is_ok());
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
fn a_partial_trailer_set_the_agent_wrote_is_refused_by_stamping() {
    let (dir, base) = repository();
    let path = dir.path();
    write_and_commit(
        path,
        "one.txt",
        &format!("agent one\n\nRequester: {REQUESTER}"),
    );
    let mut ledger = Ledger::default();

    assert!(matches!(
        ledger.stamp(path, &base, "main", &trailers(REQUESTER)),
        Err(TrailerError::ForeignTrailers)
    ));
}

#[test]
fn a_commit_naming_another_task_is_refused_by_stamping() {
    let (dir, base) = repository();
    let path = dir.path();
    write_and_commit(path, "one.txt", "agent one\n\nTask: some-other-task");
    let mut ledger = Ledger::default();

    assert!(matches!(
        ledger.stamp(path, &base, "main", &trailers(REQUESTER)),
        Err(TrailerError::ForeignTrailers)
    ));
}

#[test]
fn a_complete_trailer_set_the_agent_wrote_is_not_trusted_as_ours() {
    // The agent cannot attribute its work to another requester by writing the trailers itself.
    let (dir, base) = repository();
    let path = dir.path();
    write_and_commit(
        path,
        "one.txt",
        &format!(
            "agent one\n\nTask: {TASK}\nRequester: someone-else\nCorrelation-Id: {OTHER_CORRELATION}"
        ),
    );
    let mut ledger = Ledger::default();

    assert!(matches!(
        ledger.stamp(path, &base, "main", &trailers(REQUESTER)),
        Err(TrailerError::ForeignTrailers)
    ));
    assert_eq!(ledger.deliver(path, &base), Err("unstamped"));
}

#[test]
fn trailer_keys_match_as_git_matches_them_and_continuations_count() {
    let (dir, base) = repository();
    let path = dir.path();
    write_and_commit(path, "one.txt", "agent one\n\ntask: some-other-task");
    let mut ledger = Ledger::default();
    assert!(matches!(
        ledger.stamp(path, &base, "main", &trailers(REQUESTER)),
        Err(TrailerError::ForeignTrailers)
    ));

    git(path, &["reset", "-q", "--hard", &base]);
    write_and_commit(
        path,
        "two.txt",
        "agent two\n\nRequester: login\n  continued",
    );
    assert!(matches!(
        ledger.stamp(path, &base, "main", &trailers(REQUESTER)),
        Err(TrailerError::ForeignTrailers)
    ));
}

#[test]
fn delivery_reads_the_head_it_is_given() {
    let (dir, base) = repository();
    let path = dir.path();
    write_and_commit(path, "one.txt", "agent one");
    let mut ledger = Ledger::default();
    let stamped = ledger
        .stamp(path, &base, "main", &trailers(REQUESTER))
        .unwrap();
    write_and_commit(path, "two.txt", "moved after verification");
    let moved = git(path, &["rev-parse", "HEAD"]);

    assert!(delivered_commits(path, &stamped, &base)
        .unwrap()
        .iter()
        .all(|commit| ledger.records.contains_key(commit)));
    assert!(delivered_commits(path, &moved, &base)
        .unwrap()
        .iter()
        .any(|commit| !ledger.records.contains_key(commit)));
}

#[test]
fn a_candidate_on_another_branch_is_refused_and_nothing_moves() {
    let (dir, base) = repository();
    let path = dir.path();
    git(path, &["checkout", "-q", "-b", "side"]);
    write_and_commit(path, "side.txt", "side work");
    let side_tip = git(path, &["rev-parse", "HEAD"]);
    let mut ledger = Ledger::default();

    assert!(matches!(
        ledger.stamp(path, &base, "main", &trailers(REQUESTER)),
        Err(TrailerError::WrongBranch)
    ));
    assert_eq!(git(path, &["rev-parse", "HEAD"]), side_tip);
}

#[test]
fn replacement_objects_do_not_change_what_is_stamped() {
    let (dir, base) = repository();
    let path = dir.path();
    write_and_commit(path, "real.txt", "real message");
    let real = git(path, &["rev-parse", "HEAD"]);
    let tree = git(path, &["rev-parse", &format!("{real}^{{tree}}")]);
    let replacement = git(
        path,
        &[
            "-c",
            "commit.gpgsign=false",
            "commit-tree",
            &tree,
            "-p",
            &base,
            "-m",
            &format!("replacement\n\nTask: {TASK}\nRequester: {REQUESTER}\nCorrelation-Id: {CORRELATION}"),
        ],
    );
    git(path, &["replace", &real, &replacement]);
    let mut ledger = Ledger::default();

    let tip = ledger
        .stamp(path, &base, "main", &trailers(REQUESTER))
        .unwrap();

    assert_ne!(tip, real);
    let stamped_message = git(path, &["log", "-1", "--format=%B", &tip]);
    assert!(
        stamped_message.starts_with("real message"),
        "{stamped_message}"
    );
    assert!(!stamped_message.starts_with("replacement"));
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
    let mut ledger = Ledger::default();

    let error = ledger.stamp(path, &base, "main", &hostile).unwrap_err();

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
    let mut ledger = Ledger::default();

    let tip = ledger
        .stamp(path, &base, "main", &trailers(REQUESTER))
        .unwrap();

    assert_eq!(tip, base);
    assert!(identities(path, &base).is_empty());
    assert_eq!(ledger.deliver(path, &base), Err("no commits"));
}

fn assert_the_trailers_git_reads_survive_stamping(message: &str) {
    let (dir, base) = repository();
    let path = dir.path();
    write_and_commit(path, "one.txt", message);
    let before = git(path, &["log", "-1", "--format=%(trailers)", "HEAD"]);
    let mut ledger = Ledger::default();

    let tip = ledger
        .stamp(path, &base, "main", &trailers(REQUESTER))
        .unwrap();

    let after = git(path, &["log", "-1", "--format=%(trailers)", &tip]);
    for line in before.lines() {
        assert!(
            after.lines().any(|kept| kept == line),
            "{line} was lost by the stamp"
        );
    }
    assert!(after.contains(&format!("Task: {TASK}")));
}

#[test]
fn a_sign_off_in_a_mixed_paragraph_is_still_a_trailer_after_stamping() {
    assert_the_trailers_git_reads_survive_stamping(
        "agent one\n\nSigned-off-by: Agent <agent@example.com>\nA note for the reviewer.",
    );
}

#[test]
fn a_sign_off_after_a_whitespace_only_separator_is_still_a_trailer_after_stamping() {
    assert_the_trailers_git_reads_survive_stamping(
        "agent one\n \nSigned-off-by: Agent <agent@example.com>",
    );
}

#[test]
fn a_checkout_moved_after_preparation_is_refused_and_the_branch_stays_where_it_was() {
    let (dir, base) = repository();
    let path = dir.path();
    write_and_commit(path, "one.txt", "agent one");
    let head = git(path, &["rev-parse", "HEAD"]);
    let stamp = prepare_stamp(path, &base, "main", &trailers(REQUESTER), &HashSet::new()).unwrap();
    git(path, &["checkout", "-q", "-b", "other", &head]);

    let error = finish_stamp(path, &stamp).unwrap_err();

    assert!(matches!(error, TrailerError::WrongBranch));
    assert_eq!(git(path, &["rev-parse", "refs/heads/main"]), head);
}

#[test]
fn a_trailer_below_a_patch_divider_is_refused_as_foreign() {
    // Git's commit trailer reader reads a `Task:` block below a `---` line, so the stamp must refuse it as well.
    let (dir, base) = repository();
    let path = dir.path();
    write_and_commit(
        path,
        "one.txt",
        "agent one\n\nSigned-off-by: Agent <agent@example.com>\n---\n\nTask: other-task",
    );
    let mut ledger = Ledger::default();

    assert!(matches!(
        ledger.stamp(path, &base, "main", &trailers(REQUESTER)),
        Err(TrailerError::ForeignTrailers)
    ));
}

#[test]
fn a_sign_off_above_a_patch_divider_is_still_read_after_stamping() {
    assert_the_trailers_git_reads_survive_stamping(
        "agent one\n\nSigned-off-by: Agent <agent@example.com>\n---",
    );
}

#[test]
fn a_repository_whose_git_does_not_read_the_trailers_is_refused_and_nothing_moves() {
    let (dir, base) = repository();
    let path = dir.path();
    git(path, &["config", "trailer.separators", "="]);
    write_and_commit(path, "one.txt", "agent one");
    let head = git(path, &["rev-parse", "HEAD"]);
    let mut ledger = Ledger::default();

    assert!(matches!(
        ledger.stamp(path, &base, "main", &trailers(REQUESTER)),
        Err(TrailerError::Unreadable)
    ));
    assert_eq!(git(path, &["rev-parse", "HEAD"]), head);
}

#[test]
fn a_candidate_whose_range_passes_a_shallow_boundary_is_refused_and_nothing_moves() {
    // The clone's shallow file marks one of the candidate's own commits as a boundary, so the walk cannot see beneath it.
    let (dir, base) = repository();
    let path = dir.path();
    write_and_commit(path, "one.txt", "agent one");
    let boundary = git(path, &["rev-parse", "HEAD"]);
    write_and_commit(path, "two.txt", "agent two");
    std::fs::write(path.join(".git").join("shallow"), format!("{boundary}\n")).unwrap();
    let head = git(path, &["rev-parse", "HEAD"]);
    let mut ledger = Ledger::default();

    assert!(matches!(
        ledger.stamp(path, &base, "main", &trailers(REQUESTER)),
        Err(TrailerError::TruncatedHistory)
    ));
    assert_eq!(git(path, &["rev-parse", "HEAD"]), head);
}

#[test]
fn a_delivery_whose_range_passes_a_shallow_boundary_is_refused() {
    let (dir, base) = repository();
    let path = dir.path();
    write_and_commit(path, "one.txt", "agent one");
    let boundary = git(path, &["rev-parse", "HEAD"]);
    write_and_commit(path, "two.txt", "agent two");
    std::fs::write(path.join(".git").join("shallow"), format!("{boundary}\n")).unwrap();
    let head = git(path, &["rev-parse", "HEAD"]);

    assert!(matches!(
        delivered_commits(path, &head, &base),
        Err(TrailerError::TruncatedHistory)
    ));
}

#[test]
fn a_commit_over_the_size_limit_is_refused_and_nothing_moves() {
    let (dir, base) = repository();
    let path = dir.path();
    // Two mebibytes of message: more than MCAO reads from one commit, so the stamp refuses it before loading it.
    let message = format!("agent one\n\n{}", "x".repeat(2 << 20));
    std::fs::write(path.join("message.txt"), message).unwrap();
    std::fs::write(path.join("big.txt"), "big\n").unwrap();
    git(path, &["add", "big.txt"]);
    git(
        path,
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "-F",
            "message.txt",
        ],
    );
    let head = git(path, &["rev-parse", "HEAD"]);
    let mut ledger = Ledger::default();

    assert!(matches!(
        ledger.stamp(path, &base, "main", &trailers(REQUESTER)),
        Err(TrailerError::Oversized)
    ));
    assert_eq!(git(path, &["rev-parse", "HEAD"]), head);
}

#[test]
fn a_repository_with_a_graft_is_refused_and_nothing_moves() {
    // A graft can change the parents of a commit on either side of the walk, so the stamp refuses the whole repository.
    let (dir, base) = repository();
    let path = dir.path();
    write_and_commit(path, "one.txt", "agent one");
    let head = git(path, &["rev-parse", "HEAD"]);
    std::fs::create_dir_all(path.join(".git").join("info")).unwrap();
    std::fs::write(
        path.join(".git").join("info").join("grafts"),
        format!("{base}\n"),
    )
    .unwrap();
    let mut ledger = Ledger::default();

    assert!(matches!(
        ledger.stamp(path, &base, "main", &trailers(REQUESTER)),
        Err(TrailerError::TruncatedHistory)
    ));
    assert_eq!(git(path, &["rev-parse", "HEAD"]), head);
}

#[test]
fn a_boundary_on_the_base_side_refuses_a_merge_of_older_history_and_nothing_moves() {
    // The base's history is cut at a boundary, so the walk from the base cannot see the commit beneath it. A merge of
    // that commit would count as the candidate's own, and stamping would rewrite a commit the base already holds.
    let (dir, _) = repository();
    let path = dir.path();
    write_and_commit(path, "older.txt", "older");
    let older = git(path, &["rev-parse", "HEAD"]);
    write_and_commit(path, "boundary.txt", "boundary");
    let boundary = git(path, &["rev-parse", "HEAD"]);
    write_and_commit(path, "tip.txt", "tip");
    let base = git(path, &["rev-parse", "HEAD"]);
    std::fs::write(path.join(".git").join("shallow"), format!("{boundary}\n")).unwrap();
    git(path, &["checkout", "-q", "-b", "task"]);
    // The task branch holds a merge of the older commit, which the walk from the base cannot reach past the boundary.
    let tree = git(path, &["rev-parse", "HEAD^{tree}"]);
    let merge = git(
        path,
        &[
            "commit-tree",
            &tree,
            "-p",
            &base,
            "-p",
            &older,
            "-m",
            "merge older history",
        ],
    );
    git(path, &["update-ref", "refs/heads/task", &merge]);
    let mut ledger = Ledger::default();

    assert!(matches!(
        ledger.stamp(path, &base, "task", &trailers(REQUESTER)),
        Err(TrailerError::TruncatedHistory)
    ));
    assert_eq!(git(path, &["rev-parse", "HEAD"]), merge);
}

#[test]
fn a_ref_created_while_the_stamp_is_prepared_refuses_it_and_the_branch_stays() {
    // The exclusions are read when the stamp is prepared. A ref created after that which holds the candidate's commit
    // would share a commit the stamp rewrites, so the stamp refuses before it moves the branch.
    let (dir, base) = repository();
    let path = dir.path();
    git(path, &["checkout", "-q", "-b", "task"]);
    write_and_commit(path, "one.txt", "agent one");
    let head = git(path, &["rev-parse", "HEAD"]);
    let stamp = prepare_stamp(path, &base, "task", &trailers(REQUESTER), &HashSet::new()).unwrap();
    git(path, &["update-ref", "refs/heads/late", &head]);

    assert!(matches!(
        finish_stamp(path, &stamp),
        Err(TrailerError::ConcurrentRef)
    ));
    assert_eq!(git(path, &["rev-parse", "refs/heads/task"]), head);
}

#[test]
fn a_ref_at_a_kept_stamped_commit_does_not_refuse_a_follow_up_stamp() {
    // A follow-up keeps the commits an earlier stamp wrote unless a parent moved. A ref at one of those kept commits
    // holds nothing the follow-up rewrites, so the stamp goes through.
    let (dir, base) = repository();
    let path = dir.path();
    git(path, &["checkout", "-q", "-b", "task"]);
    write_and_commit(path, "one.txt", "agent one");
    let mut ledger = Ledger::default();
    ledger
        .stamp(path, &base, "task", &trailers(REQUESTER))
        .unwrap();
    let kept = git(path, &["rev-parse", "HEAD"]);
    write_and_commit(path, "two.txt", "agent two");
    let known: HashSet<String> = ledger.records.keys().cloned().collect();
    let stamp = prepare_stamp(path, &base, "task", &trailers(REQUESTER), &known).unwrap();
    git(path, &["tag", "kept", &kept]);

    finish_stamp(path, &stamp).unwrap();
    assert_eq!(git(path, &["rev-parse", "refs/heads/task"]), stamp.tip());
}

#[test]
fn a_stamp_that_rewrites_nothing_is_refused_once_the_branch_has_moved() {
    // A stamp with nothing to rewrite moves nothing, so the check that the branch still names the head it read is the only
    // guard against accepting a candidate that moved after the read.
    let (dir, base) = repository();
    let path = dir.path();
    git(path, &["checkout", "-q", "-b", "task"]);
    write_and_commit(path, "one.txt", "agent one");
    let mut ledger = Ledger::default();
    let stamped = ledger
        .stamp(path, &base, "task", &trailers(REQUESTER))
        .unwrap();
    let known: HashSet<String> = ledger.records.keys().cloned().collect();
    let stamp = prepare_stamp(path, &base, "task", &trailers(REQUESTER), &known).unwrap();
    assert_eq!(stamp.tip(), stamped);
    write_and_commit(path, "two.txt", "agent two");
    let moved = git(path, &["rev-parse", "HEAD"]);

    assert!(matches!(
        finish_stamp(path, &stamp),
        Err(TrailerError::BranchMoved)
    ));
    assert_eq!(git(path, &["rev-parse", "refs/heads/task"]), moved);
}

#[test]
fn a_target_rewritten_past_the_commit_read_first_is_not_an_ancestor_of_its_replacement() {
    // The target read before a pull request opens must still be an ancestor of the target read right before it. A
    // rewrite breaks that and a forward move keeps it.
    let (dir, base) = repository();
    let path = dir.path();
    write_and_commit(path, "one.txt", "one");
    let read_first = git(path, &["rev-parse", "HEAD"]);
    let tree = git(path, &["rev-parse", "HEAD^{tree}"]);
    let rewritten = git(
        path,
        &["commit-tree", &tree, "-p", &base, "-m", "rewritten target"],
    );
    let forward = git(
        path,
        &[
            "commit-tree",
            &tree,
            "-p",
            &read_first,
            "-m",
            "forward target",
        ],
    );

    assert!(is_ancestor(path, &read_first, &read_first).unwrap());
    assert!(is_ancestor(path, &read_first, &forward).unwrap());
    assert!(!is_ancestor(path, &read_first, &rewritten).unwrap());
}

/// Writes `input` to `git <args>` run in `dir` and returns what it prints, trimmed. For objects git does not build itself,
/// such as a commit with a `mergetag` header.
fn git_with_input(dir: &Path, args: &[&str], input: &[u8]) -> String {
    use std::io::Write;
    use std::process::Stdio;

    let mut child = Command::new("git")
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Agent")
        .env("GIT_AUTHOR_EMAIL", "agent@example.com")
        .env("GIT_COMMITTER_NAME", "Agent")
        .env("GIT_COMMITTER_EMAIL", "agent@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("git runs");
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(input).unwrap();
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// The size in bytes of the object `object` names.
fn object_size(dir: &Path, object: &str) -> usize {
    git(dir, &["cat-file", "-s", object]).parse().unwrap()
}

#[test]
fn a_merge_whose_embedded_tag_names_a_commit_the_stamp_would_rewrite_is_refused_and_nothing_moves()
{
    // A merge's `mergetag` header copies a signed tag that names one of its parents. Rewriting that parent would leave
    // the copied tag naming a commit the merge no longer has, so the stamp refuses the merge.
    let (dir, base) = repository();
    let path = dir.path();
    git(path, &["checkout", "-q", "-b", "task"]);
    let tree = git(path, &["rev-parse", "HEAD^{tree}"]);
    let tagged = git_with_input(
        path,
        &["hash-object", "-t", "commit", "-w", "--stdin"],
        format!("tree {tree}\nparent {base}\nauthor Agent <agent@example.com> 1700000000 +0000\ncommitter Agent <agent@example.com> 1700000000 +0000\n\ntagged\n").as_bytes(),
    );
    let tag = git_with_input(
        path,
        &["mktag"],
        format!("object {tagged}\ntype commit\ntag signed-tag\ntagger Agent <agent@example.com> 1700000000 +0000\n\nrelease\n").as_bytes(),
    );
    let mut mergetag = String::new();
    let raw_tag = Command::new("git")
        .current_dir(path)
        .args(["cat-file", "tag", &tag])
        .output()
        .unwrap()
        .stdout;
    for (index, line) in String::from_utf8_lossy(&raw_tag).lines().enumerate() {
        mergetag.push_str(if index == 0 { "mergetag " } else { " " });
        mergetag.push_str(line);
        mergetag.push('\n');
    }
    let merge = git_with_input(
        path,
        &["hash-object", "-t", "commit", "-w", "--stdin"],
        format!("tree {tree}\nparent {base}\nparent {tagged}\nauthor Agent <agent@example.com> 1700000000 +0000\ncommitter Agent <agent@example.com> 1700000000 +0000\n{mergetag}\nmerge with a signed tag\n").as_bytes(),
    );
    git(path, &["update-ref", "refs/heads/task", &merge]);
    let mut ledger = Ledger::default();

    assert!(matches!(
        ledger.stamp(path, &base, "task", &trailers(REQUESTER)),
        Err(TrailerError::MergeTagNamesRewrite)
    ));
    assert_eq!(git(path, &["rev-parse", "HEAD"]), merge);
}

#[test]
fn a_commit_under_the_size_limit_whose_trailers_would_push_it_over_is_refused_and_nothing_moves() {
    // Stamping adds trailer lines, so a commit a few bytes under the limit would be over it once written. MCAO refuses
    // it before writing anything, so no later stamp meets an object it cannot read.
    let (dir, base) = repository();
    let path = dir.path();
    git(path, &["checkout", "-q", "-b", "task"]);
    let tree = git(path, &["rev-parse", "HEAD^{tree}"]);
    let limit: usize = 1 << 20;
    let commit_with = |len: usize| {
        git_with_input(
            path,
            &["commit-tree", &tree, "-p", &base],
            "x".repeat(len).as_bytes(),
        )
    };
    let probe = commit_with(1000);
    let overhead = object_size(path, &probe) - 1000;
    let head = commit_with(limit - 50 - overhead);
    assert_eq!(object_size(path, &head), limit - 50);
    git(path, &["update-ref", "refs/heads/task", &head]);
    let mut ledger = Ledger::default();

    assert!(matches!(
        ledger.stamp(path, &base, "task", &trailers(REQUESTER)),
        Err(TrailerError::Oversized)
    ));
    assert_eq!(git(path, &["rev-parse", "HEAD"]), head);
}

/// The message the cloud worker writes on the commit it returns for a run that names `requester` (DPES-741).
fn cloud_written(task: &str, requester: &str, correlation: &str) -> String {
    format!("mao-cloud: returned work\n\nTask: {task}\nRequester: {requester}\nCorrelation-Id: {correlation}")
}

#[test]
fn a_commit_the_cloud_worker_wrote_for_this_candidate_is_kept_as_written() {
    let (dir, base) = repository();
    let path = dir.path();
    write_and_commit(
        path,
        "returned.txt",
        &cloud_written(TASK, REQUESTER, CORRELATION),
    );
    let head = git(path, &["rev-parse", "HEAD"]);

    let stamp = prepare_commit_stamp(
        path,
        &base,
        &head,
        "main",
        &trailers(REQUESTER),
        &HashSet::new(),
        Writer::CloudWorker,
    )
    .unwrap();

    assert!(stamp.rewrites().is_empty());
    assert_eq!(stamp.attested(), std::slice::from_ref(&head));
    assert_eq!(stamp.tip(), head.as_str());
}

#[test]
fn a_cloud_written_commit_whose_trailers_name_another_candidate_is_refused() {
    let cases = [
        cloud_written("some-other-task", REQUESTER, CORRELATION),
        cloud_written(TASK, "someone-else", CORRELATION),
        cloud_written(TASK, REQUESTER, OTHER_CORRELATION),
        format!("mao-cloud: returned work\n\nTask: {TASK}\nRequester: {REQUESTER}"),
        format!(
            "{}\nTask: {TASK}",
            cloud_written(TASK, REQUESTER, CORRELATION)
        ),
    ];
    for message in cases {
        let (dir, base) = repository();
        let path = dir.path();
        write_and_commit(path, "returned.txt", &message);
        let head = git(path, &["rev-parse", "HEAD"]);

        let refused = prepare_commit_stamp(
            path,
            &base,
            &head,
            "main",
            &trailers(REQUESTER),
            &HashSet::new(),
            Writer::CloudWorker,
        );

        assert!(
            matches!(refused, Err(TrailerError::MismatchedTrailers)),
            "{message}"
        );
    }
}

#[test]
fn a_commit_without_trailers_is_stamped_when_the_cloud_worker_writes_the_candidate() {
    let (dir, base) = repository();
    let path = dir.path();
    write_and_commit(path, "returned.txt", "mao-cloud: returned work");
    let head = git(path, &["rev-parse", "HEAD"]);

    let stamp = prepare_commit_stamp(
        path,
        &base,
        &head,
        "main",
        &trailers(REQUESTER),
        &HashSet::new(),
        Writer::CloudWorker,
    )
    .unwrap();

    assert!(stamp.attested().is_empty());
    let [rewrite] = stamp.rewrites() else {
        panic!("the one commit is rewritten");
    };
    assert!(rewrite.fresh);
    assert_eq!(rewrite.previous, head);
    assert_eq!(stamp.tip(), rewrite.commit.as_str());
    let stamped = git(path, &["log", "-1", "--format=%B", &rewrite.commit]);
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
}

#[test]
fn a_cloud_written_commit_re_pointed_by_a_restamped_parent_keeps_its_message() {
    let (dir, base) = repository();
    let path = dir.path();
    write_and_commit(path, "agent.txt", "agent work");
    write_and_commit(
        path,
        "returned.txt",
        &cloud_written(TASK, REQUESTER, CORRELATION),
    );
    let head = git(path, &["rev-parse", "HEAD"]);

    let stamp = prepare_commit_stamp(
        path,
        &base,
        &head,
        "main",
        &trailers(REQUESTER),
        &HashSet::new(),
        Writer::CloudWorker,
    )
    .unwrap();

    assert!(stamp.attested().is_empty());
    let rewrites = stamp.rewrites();
    assert_eq!(rewrites.len(), 2);
    assert_eq!(rewrites[1].previous, head);
    assert!(rewrites[1].fresh);
    assert_eq!(stamp.tip(), rewrites[1].commit.as_str());
    assert_eq!(
        git(path, &["log", "-1", "--format=%B", &rewrites[1].commit]),
        git(path, &["log", "-1", "--format=%B", &head])
    );
}
