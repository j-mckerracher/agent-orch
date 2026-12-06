//! The revert scan (DPES-748): passes over a real store and `FakeGitHub` read the reverts of each
//! base branch, and the outcome counts read them back. As in production, the poller stores the
//! merged pull request and its merge commit before the reverts are scanned.

use orchestrator_core::landing::{ChangeRef, PrState, RevertFact};
use orchestrator_git::github::{GitHubError, PullRequestView, RepoRef, RevertScan};
use orchestrator_git::github_fake::{Call, Method};
use orchestrator_store::{OutcomeCounts, PeriodOutcomes, RevertCoverage, RevertCoverageState};

use super::landing::BACKOFF_CAP_MS;
use super::landing_reverts::{REVERT_RETRY_MS, REVERT_SCAN_INTERVAL_MS, REVERT_TICK_MS};
use super::landing_tests::{landing, set_mode, view, Landing, BRANCH, NUMBER};

/// 2027-01-15T08:00:00Z.
const AT: u64 = 1_800_000_000_000;
/// The lookback starts 14 days before `AT`.
const SINCE: &str = "2027-01-01T08:00:00Z";
const MERGED_AT: &str = "2026-11-27T10:00:00Z";
const MERGE_SHA: &str = "1111111111111111111111111111111111111111";
const REVERT_SHA: &str = "2222222222222222222222222222222222222222";
const OTHER_SHA: &str = "3333333333333333333333333333333333333333";

fn merged_view() -> PullRequestView {
    PullRequestView {
        state: PrState::Merged,
        merged_at: Some(MERGED_AT.to_owned()),
        merge_sha: Some(MERGE_SHA.to_owned()),
        ..view(NUMBER, BRANCH)
    }
}

/// The poller reads the merged pull request, as it does once GitHub reports the merge.
fn merge(l: &Landing) {
    l.github.set_pull_request(&l.repo, merged_view());
    l.tick(AT);
}

/// What the next revert scan of `main` reads, and whether that read was complete.
fn set_reverts(l: &Landing, facts: Vec<RevertFact>, complete: bool) {
    l.github
        .set_reverts(&l.repo, "main", RevertScan { facts, complete });
}

/// A revert pull request, `number`, of the merged pull request.
fn revert_of_pull_request(number: u64) -> RevertFact {
    RevertFact {
        reverting: ChangeRef::PullRequest(number),
        reverted: ChangeRef::PullRequest(NUMBER),
    }
}

fn reverted_total(l: &Landing) -> u64 {
    l.api
        .store
        .pull_request_outcomes(None)
        .unwrap()
        .days
        .iter()
        .map(|day| day.counts.reverted)
        .sum()
}

fn coverage(l: &Landing) -> Vec<RevertCoverage> {
    l.api
        .store
        .pull_request_outcomes(None)
        .unwrap()
        .revert_coverage
}

#[test]
fn a_revert_that_names_a_merged_pull_request_counts_it_as_reverted_in_its_merge_period() {
    let l = landing();
    merge(&l);
    set_reverts(&l, vec![revert_of_pull_request(90)], true);

    l.api.revert_tick(AT);

    let outcomes = l.api.store.pull_request_outcomes(None).unwrap();
    assert_eq!(
        outcomes.days,
        [PeriodOutcomes {
            period: "2026-11-27".to_owned(),
            counts: OutcomeCounts {
                merged: 1,
                closed_unmerged: 0,
                reverted: 1,
            },
        }]
    );
}

#[test]
fn a_commit_that_names_the_merge_commit_counts_the_pull_request_as_reverted() {
    let l = landing();
    merge(&l);
    set_reverts(
        &l,
        vec![RevertFact {
            reverting: ChangeRef::Commit(REVERT_SHA.to_owned()),
            reverted: ChangeRef::Commit(MERGE_SHA.to_owned()),
        }],
        true,
    );

    l.api.revert_tick(AT);

    assert_eq!(reverted_total(&l), 1);
}

#[test]
fn a_commit_that_names_another_commit_reverts_nothing() {
    let l = landing();
    merge(&l);
    set_reverts(
        &l,
        vec![RevertFact {
            reverting: ChangeRef::Commit(REVERT_SHA.to_owned()),
            reverted: ChangeRef::Commit(OTHER_SHA.to_owned()),
        }],
        true,
    );

    l.api.revert_tick(AT);

    assert_eq!(reverted_total(&l), 0);
}

#[test]
fn an_incomplete_scan_still_stores_the_reverts_it_read() {
    let l = landing();
    merge(&l);
    set_reverts(&l, vec![revert_of_pull_request(90)], false);

    l.api.revert_tick(AT);

    assert_eq!(reverted_total(&l), 1);
}

#[test]
fn a_finished_scan_records_whether_it_read_every_list_to_its_end() {
    let l = landing();
    merge(&l);
    set_reverts(&l, Vec::new(), false);

    l.api.revert_tick(AT);
    assert_eq!(
        coverage(&l),
        [RevertCoverage {
            project_id: l.project.clone(),
            base_branch: "main".to_owned(),
            state: RevertCoverageState::Incomplete,
            scanned_at: Some("2027-01-15T08:00:00Z".to_owned()),
        }]
    );

    set_reverts(&l, Vec::new(), true);
    l.api.revert_tick(AT + REVERT_SCAN_INTERVAL_MS);
    assert_eq!(
        coverage(&l),
        [RevertCoverage {
            project_id: l.project.clone(),
            base_branch: "main".to_owned(),
            state: RevertCoverageState::Complete,
            scanned_at: Some("2027-01-15T14:00:00Z".to_owned()),
        }]
    );
}

#[test]
fn a_failed_scan_stores_nothing_and_is_tried_again_after_the_retry_interval() {
    let l = landing();
    merge(&l);
    set_reverts(&l, vec![revert_of_pull_request(90)], true);
    l.github
        .fail_next(Method::RecentReverts, GitHubError::Failed("gh_failed"));

    l.api.revert_tick(AT);
    assert_eq!(reverted_total(&l), 0);
    assert_eq!(l.count(Method::RecentReverts), 1);

    // Not due yet: the retry waits the whole retry interval.
    l.api.revert_tick(AT + REVERT_RETRY_MS - REVERT_TICK_MS);
    assert_eq!(l.count(Method::RecentReverts), 1);

    l.api.revert_tick(AT + REVERT_RETRY_MS);
    assert_eq!(l.count(Method::RecentReverts), 2);
    assert_eq!(reverted_total(&l), 1);
}

#[test]
fn a_finished_scan_waits_the_scan_interval_before_it_reads_again() {
    let l = landing();
    merge(&l);

    l.api.revert_tick(AT);
    l.api
        .revert_tick(AT + REVERT_SCAN_INTERVAL_MS - REVERT_TICK_MS);
    assert_eq!(l.count(Method::RecentReverts), 1);

    l.api.revert_tick(AT + REVERT_SCAN_INTERVAL_MS);
    assert_eq!(l.count(Method::RecentReverts), 2);
}

#[test]
fn a_rate_limit_pauses_the_revert_scan_as_it_pauses_the_poller() {
    let l = landing();
    merge(&l);
    l.github
        .fail_next(Method::RecentReverts, GitHubError::RateLimited);

    l.api.revert_tick(AT);
    l.api.revert_tick(AT + REVERT_TICK_MS);
    assert_eq!(l.count(Method::RecentReverts), 1);

    l.api.revert_tick(AT + BACKOFF_CAP_MS);
    assert_eq!(l.count(Method::RecentReverts), 2);
}

#[test]
fn a_project_with_no_stored_pull_request_is_never_scanned() {
    let l = landing();

    l.api.revert_tick(AT);

    assert_eq!(l.count(Method::RecentReverts), 0);
}

#[test]
fn a_project_that_is_local_only_is_never_scanned() {
    let l = landing();
    merge(&l);
    set_mode(&l.api, &l.project, "local-only");
    set_reverts(&l, vec![revert_of_pull_request(90)], true);

    l.api.revert_tick(AT);

    assert_eq!(l.count(Method::RecentReverts), 0);
    assert_eq!(reverted_total(&l), 0);
}

#[test]
fn a_project_whose_stored_pull_requests_belong_to_another_repository_is_not_scanned() {
    let l = landing();
    merge(&l);
    let other = RepoRef::parse("acme", "gadgets").unwrap();
    l.github.set_repo(other.clone());
    l.github.set_reverts(
        &other,
        "main",
        RevertScan {
            facts: vec![revert_of_pull_request(90)],
            complete: true,
        },
    );

    l.api.revert_tick(AT);

    assert_eq!(l.count(Method::RecentReverts), 0);
    assert_eq!(reverted_total(&l), 0);
}

#[test]
fn a_scan_reads_the_base_branch_since_the_start_of_the_lookback() {
    let l = landing();
    merge(&l);

    l.api.revert_tick(AT);

    assert_eq!(
        l.calls().last(),
        Some(&Call::RecentReverts {
            repo: l.repo.clone(),
            base: "main".to_owned(),
            since: SINCE.to_owned(),
        })
    );
}

#[test]
fn a_scan_after_an_outage_reads_back_to_the_last_finished_scan() {
    let l = landing();
    merge(&l);
    l.api.revert_tick(AT);

    // The daemon was off for 30 days. The next read starts where the last finished one did,
    // less the lookback, so a revert that landed meanwhile is still listed.
    l.api.revert_tick(AT + 30 * 24 * 60 * 60 * 1000);

    assert_eq!(
        l.calls().last(),
        Some(&Call::RecentReverts {
            repo: l.repo.clone(),
            base: "main".to_owned(),
            since: SINCE.to_owned(),
        })
    );
}
