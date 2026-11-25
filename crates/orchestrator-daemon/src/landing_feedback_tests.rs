//! The review feedback poll and `pulls.feedback` (DPES-852). Most tests drive an in-process
//! `DaemonApi` over a real store with `FakeGitHub`: no network, no `gh`, no agent. The
//! `through_gh` tests run the same poll through the real `GhCli` against a stub `gh` script.
//! The clock is a parameter of each pass, so no test sleeps.

use orchestrator_core::pr_feedback::{
    Comment, Feedback, FeedbackFault, BACKOFF_BASE_MS, POLL_INTERVAL_MS,
};
use serde_json::{json, Value};

use super::landing_feedback::FEEDBACK_TICK_MS;
use super::landing_tests::{landing, now, set_mode, succeeded_pr_task, view, Landing, NUMBER};

fn comment(id: &str) -> Comment {
    Comment {
        id: id.to_owned(),
        author: Some("bob".to_owned()),
        body: "Please split this.".to_owned(),
        url: format!("https://github.com/acme/widgets/pull/{NUMBER}#issuecomment-{id}"),
        created_at: "2026-11-25T09:00:00Z".to_owned(),
    }
}

/// A complete read whose conversation comments are `ids`.
fn read(ids: &[&str]) -> Feedback {
    Feedback {
        comments: ids.iter().map(|id| comment(id)).collect(),
        complete: true,
        ..Feedback::default()
    }
}

/// The items `pulls.feedback` lists.
fn items(l: &Landing) -> Vec<Value> {
    l.api.pulls_feedback(Value::Null).unwrap()["items"]
        .as_array()
        .unwrap()
        .clone()
}

fn only_item(l: &Landing) -> Value {
    let mut listed = items(l);
    assert_eq!(listed.len(), 1, "one pull request is listed: {listed:?}");
    listed.remove(0)
}

#[test]
fn the_first_read_observes_and_each_later_item_is_alerted_once() {
    let l = landing();
    let first = now();
    l.tick(first);
    l.github.set_feedback(&l.repo, NUMBER, Ok(read(&["IC_1"])));
    assert_eq!(l.api.feedback_tick(first), 1);
    let observed = only_item(&l);
    assert_eq!(
        observed["new_keys"],
        json!([]),
        "the first read alerts on nothing"
    );
    assert_eq!(observed["feedback"]["comments"][0]["id"], json!("IC_1"));

    l.github
        .set_feedback(&l.repo, NUMBER, Ok(read(&["IC_1", "IC_2"])));
    let later = first + POLL_INTERVAL_MS;
    assert_eq!(l.api.feedback_tick(later), 1);
    let alerted = only_item(&l);
    assert_eq!(alerted["new_keys"], json!(["comment:IC_2"]));
    assert_eq!(
        alerted["url"],
        json!(format!("https://github.com/acme/widgets/pull/{NUMBER}"))
    );

    l.github
        .set_feedback(&l.repo, NUMBER, Ok(read(&["IC_1", "IC_2"])));
    assert_eq!(l.api.feedback_tick(later + POLL_INTERVAL_MS), 1);
    assert_eq!(
        only_item(&l)["new_keys"],
        json!([]),
        "a key already alerted is not alerted again"
    );
}

#[test]
fn a_pass_waits_for_its_gate_and_a_read_waits_for_its_interval() {
    let l = landing();
    let first = now();
    l.tick(first);
    l.github.set_feedback(&l.repo, NUMBER, Ok(read(&[])));
    assert_eq!(l.api.feedback_tick(first), 1);
    assert_eq!(
        l.api.feedback_tick(first + 1_000),
        0,
        "no pass before its gate"
    );
    assert_eq!(
        l.api.feedback_tick(first + FEEDBACK_TICK_MS),
        0,
        "the pull request waits out its interval"
    );
    assert_eq!(l.github.feedback_calls().len(), 1);
}

#[test]
fn a_failed_read_is_a_typed_fault_per_pull_request_that_backs_off_by_doubling() {
    let l = landing();
    let first = now();
    l.tick(first);
    l.github
        .set_feedback(&l.repo, NUMBER, Err(FeedbackFault::NotAuthenticated));
    assert_eq!(l.api.feedback_tick(first), 1);
    let failed = only_item(&l);
    assert_eq!(failed["fault"], json!({"kind": "not_authenticated"}));
    assert_eq!(failed["next_poll_at_ms"], json!(first + BACKOFF_BASE_MS));

    assert_eq!(
        l.api.feedback_tick(first + FEEDBACK_TICK_MS),
        0,
        "not due before its backoff"
    );
    assert_eq!(
        l.api.feedback_tick(first + BACKOFF_BASE_MS),
        1,
        "due once its backoff has passed"
    );
    assert_eq!(
        only_item(&l)["next_poll_at_ms"],
        json!(first + BACKOFF_BASE_MS + 2 * BACKOFF_BASE_MS)
    );
    assert_eq!(l.github.feedback_calls().len(), 2, "no tight loop of reads");
}

#[test]
fn a_rate_limit_is_recorded_on_every_pull_request_with_one_call_and_holds_passes_to_its_reset() {
    let l = landing();
    succeeded_pr_task(&l.api, "task-pr-2", &l.project, "moa/second");
    l.github.set_pull_request(&l.repo, view(8, "moa/second"));
    let first = now();
    l.tick(first);
    let reset = first + 60 * 60 * 1_000;
    let limit = FeedbackFault::RateLimited {
        reset_at_ms: Some(i64::try_from(reset).unwrap()),
    };
    l.github.set_feedback(&l.repo, NUMBER, Err(limit));
    assert_eq!(
        l.api.feedback_tick(first),
        1,
        "one read answers for the whole account"
    );
    assert_eq!(l.github.feedback_calls().len(), 1);
    let limited = items(&l);
    assert_eq!(limited.len(), 2);
    for item in &limited {
        assert_eq!(
            item["fault"],
            json!({"kind": "rate_limited", "reset_at_ms": reset})
        );
        assert_eq!(item["next_poll_at_ms"], json!(reset));
    }
    assert_eq!(
        l.api.feedback_tick(first + FEEDBACK_TICK_MS),
        0,
        "the passes wait for the reset"
    );
    assert_eq!(l.github.feedback_calls().len(), 1);
}

#[test]
fn a_pull_request_not_read_yet_is_not_listed_and_an_empty_one_lists_complete_and_empty() {
    let l = landing();
    let first = now();
    l.tick(first);
    assert!(
        items(&l).is_empty(),
        "nothing is listed before the first read"
    );
    l.github.set_feedback(&l.repo, NUMBER, Ok(read(&[])));
    assert_eq!(l.api.feedback_tick(first), 1);
    let empty = only_item(&l);
    assert_eq!(empty["feedback"]["complete"], json!(true));
    assert_eq!(empty["feedback"]["threads"], json!([]));
    assert_eq!(empty["fault"], Value::Null);
}

#[test]
fn a_project_switched_to_local_only_is_neither_read_nor_listed() {
    let l = landing();
    let first = now();
    l.tick(first);
    l.github.set_feedback(&l.repo, NUMBER, Ok(read(&["IC_1"])));
    set_mode(&l.api, &l.project, "local-only");
    assert_eq!(l.api.feedback_tick(first), 0);
    assert!(items(&l).is_empty());
    assert!(l.github.feedback_calls().is_empty());
}

/// The poll through the real `GhCli`, against a stub `gh`. Unix only: the stub is a shell script.
#[cfg(unix)]
mod through_gh {
    use std::path::PathBuf;
    use std::sync::Arc;

    use orchestrator_core::pr_feedback::{BACKOFF_BASE_MS, POLL_INTERVAL_MS};
    use orchestrator_git::github::GhCli;
    use serde_json::{json, Value};

    use super::super::landing_feedback::FEEDBACK_TICK_MS;
    use super::super::landing_tests::{
        empty_repository, now, set_mode, store_pull_request, succeeded_pr_task, BRANCH, NUMBER,
    };
    use super::super::*;

    const TASK: &str = "task-pr-1";
    /// The shell's directory of the running script: the stub's own directory, as it runs by path.
    const SELF_DIR: &str = "${0%/*}";

    /// A stub `gh`: a shell script in its own temporary directory. Every run appends a line to
    /// `calls` there, then runs its tail.
    struct StubGh {
        dir: tempfile::TempDir,
        program: PathBuf,
    }

    impl StubGh {
        fn new(tail: &str) -> Self {
            use std::os::unix::fs::PermissionsExt;
            let dir = tempfile::tempdir().unwrap();
            let program = dir.path().join("gh");
            let script = format!("#!/bin/sh\necho call >> \"{SELF_DIR}/calls\"\n{tail}\n");
            std::fs::write(&program, script).unwrap();
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
            Self { dir, program }
        }

        /// A `gh` that prints the reply file on every run.
        fn answering() -> Self {
            Self::new(&format!("exec /bin/cat \"{SELF_DIR}/reply.json\""))
        }

        /// A `gh` that fails on every run with `stderr` as its message.
        fn failing(stderr: &str) -> Self {
            Self::new(&format!("echo '{stderr}' >&2\nexit 1"))
        }

        /// What a successful run prints; a test rewrites it between passes.
        fn reply_file(&self) -> PathBuf {
            self.dir.path().join("reply.json")
        }

        /// How many runs have started.
        fn runs(&self) -> usize {
            std::fs::read_to_string(self.dir.path().join("calls"))
                .map_or(0, |text| text.lines().count())
        }
    }

    /// Writes the reply of a successful run: a conversation comment per `(id, author)` on the
    /// pull request, written by `octocat`, and no reviews or review threads.
    fn reply_with(gh: &StubGh, comments: &[(&str, &str)]) {
        let nodes: Vec<Value> = comments
            .iter()
            .map(|(id, author)| {
                json!({
                    "id": id,
                    "body": "Please split this.",
                    "url": format!("https://github.com/acme/widgets/pull/{NUMBER}#issuecomment-{id}"),
                    "createdAt": "2026-11-25T09:00:00Z",
                    "author": {"login": author},
                })
            })
            .collect();
        let page = |nodes: Vec<Value>| json!({"nodes": nodes, "pageInfo": {"hasNextPage": false, "endCursor": null}});
        let reply = json!({"data": {"repository": {"pullRequest": {
            "author": {"login": "octocat"},
            "latestReviews": page(Vec::new()),
            "comments": page(nodes),
            "reviewThreads": page(Vec::new()),
        }}}});
        std::fs::write(gh.reply_file(), reply.to_string()).unwrap();
    }

    /// A delivered, open pull request of `acme/widgets` in a project whose origin is that
    /// repository. The poll reads it through the stub; the test stores it as the landing poll does.
    struct GhLanding {
        _data: tempfile::TempDir,
        _repo_dir: tempfile::TempDir,
        api: DaemonApi,
    }

    impl GhLanding {
        fn new(gh: &StubGh) -> Self {
            let data = tempfile::tempdir().unwrap();
            let repo_dir = empty_repository();
            let origin = std::process::Command::new("git")
                .args([
                    "remote",
                    "add",
                    "origin",
                    "https://github.com/acme/widgets.git",
                ])
                .current_dir(repo_dir.path())
                .status()
                .unwrap();
            assert!(origin.success());
            let github = Arc::new(GhCli::with_program(gh.program.clone()));
            let api = DaemonApi::with_github(data.path(), github).unwrap();
            let project = repo_dir.path().to_str().unwrap().to_owned();
            api.store
                .register_project(&Project {
                    id: project.clone(),
                    root_path: project.clone(),
                    settings: json!({}),
                })
                .unwrap();
            set_mode(&api, &project, "no-mistakes");
            succeeded_pr_task(&api, TASK, &project, BRANCH);
            store_pull_request(&api, TASK, &project, NUMBER);
            api.store
                .bind_pull_request_repo(TASK, "acme", "widgets")
                .unwrap();
            Self {
                _data: data,
                _repo_dir: repo_dir,
                api,
            }
        }

        /// The one item `pulls.feedback` lists.
        fn only_item(&self) -> Value {
            let listing = self.api.pulls_feedback(Value::Null).unwrap();
            let mut items = listing["items"].as_array().unwrap().clone();
            assert_eq!(items.len(), 1, "one pull request is listed: {items:?}");
            items.remove(0)
        }
    }

    #[test]
    fn a_read_through_gh_keeps_what_reviewers_wrote_and_alerts_each_new_item_once() {
        let gh = StubGh::answering();
        let mut comments = vec![
            ("IC_bob", "bob"),
            ("IC_bot", "codecov[bot]"),
            ("IC_own", "octocat"),
        ];
        reply_with(&gh, &comments);
        let l = GhLanding::new(&gh);
        let first = now();
        assert_eq!(l.api.feedback_tick(first), 1);
        let observed = l.only_item();
        assert_eq!(
            observed["new_keys"],
            json!([]),
            "the first read alerts on nothing"
        );
        let kept: Vec<&str> = observed["feedback"]["comments"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|comment| comment["id"].as_str())
            .collect();
        assert_eq!(
            kept,
            ["IC_bob", "IC_bot"],
            "the author's comment is dropped, a bot's kept"
        );

        comments.push(("IC_new", "bob"));
        reply_with(&gh, &comments);
        let later = first + POLL_INTERVAL_MS;
        assert_eq!(l.api.feedback_tick(later), 1);
        assert_eq!(l.only_item()["new_keys"], json!(["comment:IC_new"]));

        assert_eq!(l.api.feedback_tick(later + POLL_INTERVAL_MS), 1);
        assert_eq!(
            l.only_item()["new_keys"],
            json!([]),
            "a key already alerted is not alerted again"
        );
    }

    #[test]
    fn a_gh_that_is_not_signed_in_is_a_typed_fault_that_waits_out_its_backoff() {
        let gh = StubGh::failing("to get started with github cli, please run:  gh auth login");
        let l = GhLanding::new(&gh);
        let first = now();
        assert_eq!(l.api.feedback_tick(first), 1);
        let failed = l.only_item();
        assert_eq!(failed["fault"], json!({"kind": "not_authenticated"}));
        assert_eq!(failed["next_poll_at_ms"], json!(first + BACKOFF_BASE_MS));
        assert_eq!(gh.runs(), 1, "the read ends at its first failed call");

        assert_eq!(
            l.api.feedback_tick(first + FEEDBACK_TICK_MS),
            0,
            "not due before its backoff"
        );
        assert_eq!(gh.runs(), 1, "no call while it backs off");

        assert_eq!(
            l.api.feedback_tick(first + BACKOFF_BASE_MS),
            1,
            "due once its backoff has passed"
        );
        assert_eq!(gh.runs(), 2);
    }
}
