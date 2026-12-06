//! The reverts a base branch received (DPES-748). A read asks the operator's own `gh` for two
//! lists: the merged pull requests of the base whose title or first body line says they revert
//! another pull request, and the commits of the base whose message says they revert a commit
//! (`This reverts commit <sha>`, as git writes it). The read returns the facts it found and writes
//! nothing to the forge.
//!
//! Each list is bounded: at most `PULLS_LIMIT` pull requests, and at most `MAX_PAGES` pages of
//! `PAGE_SIZE` commits. A bound that stops a list early makes the read incomplete. The facts read
//! so far are still returned, and the caller reports the read as incomplete.
//!
//! A reference names a pull request of the scanned repository when it has no qualifier, or when its
//! `owner/name` qualifier is that repository. A reference qualified with another repository names a
//! pull request there, so it names nothing here.

use orchestrator_core::landing::{ChangeRef, RevertFact};
use serde_json::Value;

use crate::branch_prefix::is_safe_branch_name;

use super::{
    is_head_sha, is_utc_timestamp, parse_json, repo_arg, text_field, wire, GhCli, GitHubError,
    RepoRef,
};

/// Merged pull requests one read lists: the matches of its search, at most this many.
const PULLS_LIMIT: usize = 100;
/// Commits per page of a read: the most GitHub returns for one page.
const PAGE_SIZE: usize = 100;
/// Pages of commits one read lists. A read that would need more is incomplete.
const MAX_PAGES: usize = 10;
/// Characters of a pull request body that a read keeps. A revert names its target in its first line.
const BODY_HEAD_CHARS: usize = 512;
/// `gh pr list` fields of a read.
const PULL_FIELDS: &str = "number,title,body";
/// `gh api --jq` of one commit page: how many commits the page holds, and the sha and message of each
/// commit whose message names a revert. Other messages never leave `gh`, so a page of long squash
/// messages stays small.
const COMMIT_JQ: &str = r#"{listed: length, commits: [.[] | select(.commit.message | test("this reverts commit"; "i")) | {sha, message: .commit.message}]}"#;

/// What one read of a base branch found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RevertScan {
    /// The reverts found: pull requests first, then commits, each in the order GitHub listed them.
    pub facts: Vec<RevertFact>,
    /// False when a bound stopped a list before its end, so some reverts may be missing.
    pub complete: bool,
}

/// Whether a read ran every list to its end. A pull list that filled its limit may have stopped
/// early, so the read is incomplete.
fn complete_read(pulls_listed: usize, commits_complete: bool) -> bool {
    pulls_listed < PULLS_LIMIT && commits_complete
}

/// The reverts of `base` merged or committed on or after `since` (RFC 3339 UTC, to the second).
pub(super) fn read(
    gh: &GhCli,
    repo: &RepoRef,
    base: &str,
    since: &str,
) -> Result<RevertScan, GitHubError> {
    let done = gh.run_gh(&pulls_args(repo, base, since)?, gh.view_timeout)?;
    if !done.success {
        return Err(wire::classify(&done.stderr));
    }
    let (pulls_listed, mut facts) = parse_pulls(repo, &done.stdout)?;
    let (commit_facts, commits_complete) = read_commits(gh, repo, base, since)?;
    facts.extend(commit_facts);
    Ok(RevertScan {
        facts,
        complete: complete_read(pulls_listed, commits_complete),
    })
}

/// The commit reverts of `base` since `since`, page by page.
fn read_commits(
    gh: &GhCli,
    repo: &RepoRef,
    base: &str,
    since: &str,
) -> Result<(Vec<RevertFact>, bool), GitHubError> {
    collect_commit_pages(|page| {
        let done = gh.run_gh(&commits_args(repo, base, since, page)?, gh.view_timeout)?;
        if done.success {
            Ok(done.stdout)
        } else {
            Err(wire::classify(&done.stderr))
        }
    })
}

/// Folds the commit pages that `fetch` returns, numbered from 1, into their reverts. A page shorter
/// than `PAGE_SIZE` is the last one. The flag is false when `MAX_PAGES` full pages were read, so more
/// commits may follow.
fn collect_commit_pages<F>(mut fetch: F) -> Result<(Vec<RevertFact>, bool), GitHubError>
where
    F: FnMut(usize) -> Result<Vec<u8>, GitHubError>,
{
    let mut facts = Vec::new();
    for page in 1..=MAX_PAGES {
        let (listed, found) = parse_commits(&fetch(page)?)?;
        facts.extend(found);
        if listed < PAGE_SIZE {
            return Ok((facts, true));
        }
    }
    Ok((facts, false))
}

/// `gh pr list` for the merged pull requests of `base` that a revert search matches from the day of
/// `since`. The search only narrows the list: [`reverted_pull_request`] decides what counts.
fn pulls_args(repo: &RepoRef, base: &str, since: &str) -> Result<Vec<String>, GitHubError> {
    if !is_safe_branch_name(base) || !is_utc_timestamp(since) {
        return Err(GitHubError::Failed("bad_argument"));
    }
    Ok(vec![
        "pr".into(),
        "list".into(),
        "--repo".into(),
        repo_arg(repo),
        "--state".into(),
        "merged".into(),
        "--base".into(),
        base.to_owned(),
        "--search".into(),
        format!("revert in:title,body merged:>={}", &since[..10]),
        "--limit".into(),
        PULLS_LIMIT.to_string(),
        "--json".into(),
        PULL_FIELDS.into(),
        "--jq".into(),
        pull_jq(),
    ])
}

/// The `gh pr list --jq` filter: each pull request's number, title and cut body, as one array.
fn pull_jq() -> String {
    format!(r#"[.[] | {{number, title, body: ((.body // "")[0:{BODY_HEAD_CHARS}])}}]"#)
}

/// `gh api` for one page of the commits of `base` committed on or after `since`.
fn commits_args(
    repo: &RepoRef,
    base: &str,
    since: &str,
    page: usize,
) -> Result<Vec<String>, GitHubError> {
    if !is_safe_branch_name(base) || !is_utc_timestamp(since) {
        return Err(GitHubError::Failed("bad_argument"));
    }
    Ok(vec![
        "api".into(),
        "--hostname".into(),
        "github.com".into(),
        format!(
            "repos/{}/{}/commits?sha={base}&since={since}&per_page={PAGE_SIZE}&page={page}",
            repo.owner(),
            repo.name()
        ),
        "--jq".into(),
        COMMIT_JQ.into(),
    ])
}

/// Reads the `gh pr list` output of [`pulls_args`]: how many pull requests it listed, and the
/// pull request of `repo` that each one reverts.
fn parse_pulls(repo: &RepoRef, stdout: &[u8]) -> Result<(usize, Vec<RevertFact>), GitHubError> {
    let value = parse_json(stdout)?;
    let items = value.as_array().ok_or(GitHubError::Failed("bad_json"))?;
    let mut facts = Vec::new();
    for item in items {
        let number = item
            .get("number")
            .and_then(Value::as_u64)
            .ok_or(GitHubError::Failed("bad_json"))?;
        let title = text_field(item, "title")?;
        let body = item.get("body").and_then(Value::as_str).unwrap_or("");
        if let Some(reverted) = reverted_pull_request(repo, title, body) {
            facts.push(RevertFact {
                reverting: ChangeRef::PullRequest(number),
                reverted: ChangeRef::PullRequest(reverted),
            });
        }
    }
    Ok((items.len(), facts))
}

/// Reads one page of the `gh api` commit listing of [`commits_args`]: how many commits the page
/// held, and one fact for each full commit id that a listed commit names as reverted.
fn parse_commits(stdout: &[u8]) -> Result<(usize, Vec<RevertFact>), GitHubError> {
    let value = parse_json(stdout)?;
    let listed = value
        .get("listed")
        .and_then(Value::as_u64)
        .ok_or(GitHubError::Failed("bad_json"))?;
    let commits = value
        .get("commits")
        .and_then(Value::as_array)
        .ok_or(GitHubError::Failed("bad_json"))?;
    let mut facts = Vec::new();
    for item in commits {
        let sha = text_field(item, "sha")?;
        if !is_head_sha(sha) {
            return Err(GitHubError::Failed("bad_json"));
        }
        for reverted in reverted_commits(text_field(item, "message")?) {
            facts.push(RevertFact {
                reverting: ChangeRef::Commit(sha.to_owned()),
                reverted: ChangeRef::Commit(reverted),
            });
        }
    }
    let listed = usize::try_from(listed).map_err(|_| GitHubError::Failed("bad_json"))?;
    Ok((listed, facts))
}

/// The pull request of `repo` that a revert names, or `None`. A first body line that begins with a
/// revert word and carries a reference is GitHub's own form (`Reverts owner/repo#N`), and it decides
/// alone: a reference to another repository names nothing here, and the title is not consulted. A
/// title that begins with a revert word is the fallback, for free-form bodies.
pub(super) fn reverted_pull_request(repo: &RepoRef, title: &str, body: &str) -> Option<u64> {
    let first_line = body
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    if starts_with_revert_word(first_line) && first_line.contains('#') {
        return named_pull_request(repo, first_line, false);
    }
    let title = title.trim();
    if starts_with_revert_word(title) {
        return named_pull_request(repo, title, true);
    }
    None
}

/// Whether the first word of `text` is a form of "revert".
fn starts_with_revert_word(text: &str) -> bool {
    let word = text
        .split(|c: char| !c.is_ascii_alphabetic())
        .next()
        .unwrap_or("");
    ["revert", "reverts", "reverted"]
        .iter()
        .any(|form| word.eq_ignore_ascii_case(form))
}

/// The pull request of `repo` that `text` names. With `prefer_trailing`, a closing `(#N)` wins: the
/// form a squash merge gives a title. Otherwise the first `#N` that is unqualified, or qualified with
/// `repo`, wins; a `#N` qualified with another repository is skipped.
fn named_pull_request(repo: &RepoRef, text: &str, prefer_trailing: bool) -> Option<u64> {
    if prefer_trailing {
        if let Some(number) = trailing_pull_number(text) {
            return Some(number);
        }
    }
    text.match_indices('#').find_map(|(index, _)| {
        let number = digits_after(text, index)?;
        names_this_repo(repo, qualifier_before(text, index)).then_some(number)
    })
}

/// The number in a closing `(#N)`, read past the trailing quote that a quoted revert title ends with.
fn trailing_pull_number(text: &str) -> Option<u64> {
    let inner = text
        .trim_end()
        .trim_end_matches('"')
        .trim_end()
        .strip_suffix(')')?;
    let open = inner.rfind("(#")?;
    let digits = &inner[open + 2..];
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u64>().ok().filter(|number| *number > 0)
}

/// The positive number whose digits follow the `#` at `index`, when there is one.
fn digits_after(text: &str, index: usize) -> Option<u64> {
    let digits: String = text[index + 1..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse::<u64>().ok().filter(|number| *number > 0)
}

/// The run of name characters that ends just before the `#` at `index`: the `owner/name` of a
/// qualified reference, or nothing.
fn qualifier_before(text: &str, index: usize) -> &str {
    let head = &text[..index];
    let start = head
        .char_indices()
        .rev()
        .find(|(_, c)| !(c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-')))
        .map_or(0, |(at, c)| at + c.len_utf8());
    &head[start..]
}

/// Whether a qualifier names `repo`, or there is none. A qualifier with a slash is `owner/name`.
fn names_this_repo(repo: &RepoRef, qualifier: &str) -> bool {
    match qualifier.split_once('/') {
        None => true,
        Some((owner, name)) => {
            owner.eq_ignore_ascii_case(repo.owner()) && name.eq_ignore_ascii_case(repo.name())
        }
    }
}

/// Every full commit id that a message names as reverted: each `This reverts commit <sha>`. A squash
/// commit can revert several commits, so each id is returned once, in message order.
pub(super) fn reverted_commits(message: &str) -> Vec<String> {
    const MARK: &str = "this reverts commit ";
    let lower = message.to_ascii_lowercase();
    let mut found: Vec<String> = Vec::new();
    let mut rest = lower.as_str();
    while let Some(index) = rest.find(MARK) {
        let after = &rest[index + MARK.len()..];
        if let Some(sha) = after.get(..40).filter(|sha| is_head_sha(sha)) {
            if !found.iter().any(|known| known == sha) {
                found.push(sha.to_owned());
            }
        }
        rest = after;
    }
    found
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const SHA: &str = "0123456789abcdef0123456789abcdef01234567";
    const OTHER: &str = "fedcba9876543210fedcba9876543210fedcba98";
    const THIRD: &str = "1111111111111111111111111111111111111111";

    fn repo() -> RepoRef {
        RepoRef::parse("acme", "widgets").unwrap()
    }

    fn has_pair(args: &[String], flag: &str, value: &str) -> bool {
        args.windows(2)
            .any(|pair| pair[0] == flag && pair[1] == value)
    }

    /// One commit page: `listed` commits were read, and `messages` are the listed commits that name a
    /// revert (the jq filter keeps no other).
    fn page(listed: usize, messages: &[&str]) -> Vec<u8> {
        let commits: Vec<Value> = messages
            .iter()
            .map(|message| json!({"sha": SHA, "message": message}))
            .collect();
        serde_json::to_vec(&json!({"listed": listed, "commits": commits})).unwrap()
    }

    #[test]
    fn a_title_or_first_body_line_that_begins_with_a_revert_word_names_its_pull_request() {
        assert_eq!(
            reverted_pull_request(&repo(), r#"Revert "feat: add tests (#1234)""#, ""),
            Some(1234)
        );
        assert_eq!(
            reverted_pull_request(
                &repo(),
                "Some other title",
                "Reverts acme/widgets#99\n\nWhy."
            ),
            Some(99)
        );
    }

    #[test]
    fn a_look_alike_word_or_a_line_that_is_not_a_revert_names_no_pull_request() {
        assert_eq!(
            reverted_pull_request(&repo(), "Revertible flags (#5)", ""),
            None
        );
        assert_eq!(
            reverted_pull_request(&repo(), "Reverting is hard (#5)", ""),
            None
        );
        assert_eq!(
            reverted_pull_request(&repo(), "feat: thing", "Summary\nReverts #77"),
            None
        );
        assert_eq!(
            reverted_pull_request(&repo(), r#"Revert "thing""#, "This does not revert #77"),
            None
        );
    }

    #[test]
    fn the_structured_body_line_decides_before_a_title_that_names_another_number() {
        assert_eq!(
            reverted_pull_request(
                &repo(),
                r#"Revert "Fix #12 crash""#,
                "Reverts acme/widgets#50"
            ),
            Some(50)
        );
    }

    #[test]
    fn a_closing_number_in_the_title_names_the_pull_request_when_the_body_is_free_form() {
        assert_eq!(
            reverted_pull_request(&repo(), r#"Revert "Fix #12 crash (#50)""#, "Put it back."),
            Some(50)
        );
        assert_eq!(
            reverted_pull_request(&repo(), r#"Revert "Fix #12 crash (#50)""#, ""),
            Some(50)
        );
    }

    #[test]
    fn a_reference_qualified_with_another_repository_names_nothing_here() {
        assert_eq!(
            reverted_pull_request(&repo(), "Revert upstream/lib#12", ""),
            None
        );
        assert_eq!(
            reverted_pull_request(&repo(), "Revert upstream/lib#12 and fix #13", ""),
            Some(13)
        );
        assert_eq!(
            reverted_pull_request(&repo(), "Some title", "Reverts upstream/lib#12"),
            None
        );
    }

    #[test]
    fn a_qualifier_naming_this_repository_matches_in_any_case() {
        assert_eq!(
            reverted_pull_request(&repo(), "Some title", "Reverts ACME/Widgets#50"),
            Some(50)
        );
    }

    #[test]
    fn the_number_is_read_after_the_first_hash_that_has_digits_after_it() {
        assert_eq!(
            reverted_pull_request(&repo(), r#"Revert "fix #abc, see #42""#, ""),
            Some(42)
        );
    }

    #[test]
    fn a_revert_commit_names_the_full_id_that_git_writes_whatever_its_case() {
        let message =
            "Revert \"feat: x\"\n\nThis reverts commit 0123456789ABCDEF0123456789ABCDEF01234567.\n";

        assert_eq!(reverted_commits(message), [SHA.to_owned()]);
    }

    #[test]
    fn a_squash_commit_that_reverts_several_commits_names_each_of_them_once() {
        let message = format!(
            "Revert \"a\" and \"b\"\n\nThis reverts commit {SHA}.\n\nThis reverts commit {OTHER}.\n\nThis reverts commit {SHA}."
        );

        assert_eq!(
            reverted_commits(&message),
            [SHA.to_owned(), OTHER.to_owned()]
        );
    }

    #[test]
    fn a_commit_message_that_names_no_full_id_names_no_commit() {
        assert!(reverted_commits("This reverts commit 0123abc.").is_empty());
        assert!(reverted_commits("Fix the thing (#5)").is_empty());
    }

    #[test]
    fn the_pull_request_search_names_the_base_the_merged_state_and_the_lookback_day() {
        let args = pulls_args(&repo(), "main", "2026-11-20T08:00:00Z").unwrap();

        assert_eq!(
            args[..4],
            ["pr", "list", "--repo", "github.com/acme/widgets"]
        );
        assert!(has_pair(&args, "--base", "main"));
        assert!(has_pair(&args, "--state", "merged"));
        assert!(has_pair(
            &args,
            "--search",
            "revert in:title,body merged:>=2026-11-20"
        ));
    }

    #[test]
    fn a_read_refuses_an_option_like_base_or_a_malformed_lookback() {
        assert!(pulls_args(&repo(), "--evil", "2026-11-20T08:00:00Z").is_err());
        assert!(pulls_args(&repo(), "main", "2026-11-20").is_err());
        assert!(commits_args(&repo(), "main", "2026-11-20 08:00:00", 1).is_err());
    }

    #[test]
    fn a_commit_page_asks_for_one_page_of_the_base_since_the_lookback() {
        let args = commits_args(&repo(), "main", "2026-11-20T08:00:00Z", 2).unwrap();

        assert_eq!(args[..3], ["api", "--hostname", "github.com"]);
        assert_eq!(
            args[3],
            "repos/acme/widgets/commits?sha=main&since=2026-11-20T08:00:00Z&per_page=100&page=2"
        );
    }

    #[test]
    fn a_pull_request_listing_keeps_each_revert_of_this_repository_and_counts_every_listed_one() {
        let stdout = json!([
            {"number": 90, "title": "Revert \"feat: x (#12)\"", "body": "Reverts acme/widgets#12"},
            {"number": 91, "title": "feat: y", "body": null},
            {"number": 92, "title": "Revert \"feat: z (#13)\"", "body": "Reverts upstream/lib#13"},
        ])
        .to_string();

        let (listed, facts) = parse_pulls(&repo(), stdout.as_bytes()).unwrap();

        assert_eq!(listed, 3);
        assert_eq!(
            facts,
            [RevertFact {
                reverting: ChangeRef::PullRequest(90),
                reverted: ChangeRef::PullRequest(12),
            }]
        );
    }

    #[test]
    fn a_commit_page_keeps_each_commit_that_names_the_commit_it_reverts() {
        let stdout = json!({
            "listed": 2,
            "commits": [{"sha": SHA, "message": format!("Revert \"x\"\n\nThis reverts commit {OTHER}.\n")}],
        })
        .to_string();

        let (listed, facts) = parse_commits(stdout.as_bytes()).unwrap();

        assert_eq!(listed, 2);
        assert_eq!(
            facts,
            [RevertFact {
                reverting: ChangeRef::Commit(SHA.to_owned()),
                reverted: ChangeRef::Commit(OTHER.to_owned()),
            }]
        );
    }

    #[test]
    fn a_squash_commit_yields_one_fact_for_each_commit_it_names() {
        let message =
            format!("Revert \"a\"\n\nThis reverts commit {OTHER}.\nThis reverts commit {THIRD}.\n");
        let stdout =
            json!({"listed": 1, "commits": [{"sha": SHA, "message": message}]}).to_string();

        let (_, facts) = parse_commits(stdout.as_bytes()).unwrap();

        assert_eq!(
            facts,
            [
                RevertFact {
                    reverting: ChangeRef::Commit(SHA.to_owned()),
                    reverted: ChangeRef::Commit(OTHER.to_owned()),
                },
                RevertFact {
                    reverting: ChangeRef::Commit(SHA.to_owned()),
                    reverted: ChangeRef::Commit(THIRD.to_owned()),
                },
            ]
        );
    }

    #[test]
    fn a_commit_page_refuses_a_commit_id_that_is_not_full_hex() {
        let stdout = json!({
            "listed": 1,
            "commits": [{"sha": "xyz", "message": format!("This reverts commit {OTHER}.")}],
        })
        .to_string();

        assert_eq!(
            parse_commits(stdout.as_bytes()),
            Err(GitHubError::Failed("bad_json"))
        );
    }

    #[test]
    fn commit_pages_stop_at_the_first_short_page_and_report_the_read_complete() {
        let mut fetched: Vec<usize> = Vec::new();
        let revert = format!("Revert \"x\"\n\nThis reverts commit {OTHER}.");

        let (facts, complete) = collect_commit_pages(|index| {
            fetched.push(index);
            Ok(match index {
                1 => page(PAGE_SIZE, &[]),
                _ => page(3, &[revert.as_str(), revert.as_str(), revert.as_str()]),
            })
        })
        .unwrap();

        assert_eq!(fetched, [1, 2]);
        assert_eq!(facts.len(), 3);
        assert!(complete);
    }

    #[test]
    fn commit_pages_that_are_all_full_stop_at_the_page_bound_and_report_the_read_incomplete() {
        let mut fetched = 0;

        let (facts, complete) = collect_commit_pages(|_| {
            fetched += 1;
            Ok(page(PAGE_SIZE, &[]))
        })
        .unwrap();

        assert_eq!(fetched, MAX_PAGES);
        assert!(facts.is_empty());
        assert!(!complete);
    }

    #[test]
    fn a_failed_commit_page_fails_the_whole_read() {
        let result = collect_commit_pages(|_| Err(GitHubError::RateLimited));

        assert_eq!(result, Err(GitHubError::RateLimited));
    }

    #[test]
    fn a_pull_list_at_its_limit_or_an_unfinished_commit_read_is_incomplete() {
        assert!(complete_read(PULLS_LIMIT - 1, true));
        assert!(!complete_read(PULLS_LIMIT, true));
        assert!(!complete_read(PULLS_LIMIT - 1, false));
    }
}
