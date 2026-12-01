//! The review feedback of one pull request, read through the operator's own `gh` (DPES-852).
//!
//! Three GraphQL connections are read page by page: the latest review of each reviewer, the
//! conversation comments, and the review threads. The pull request author's own items are
//! dropped; bots are kept. A resolved thread is dropped, and so is a thread left with no comment
//! once the author's are removed. Remote text loses its control characters and is capped before
//! it becomes a value. `gh` runs with argv only, through [`GhCli::run_gh`]; its stdout and stderr
//! are parsed here and never returned or logged.

use orchestrator_core::pr_feedback::{
    Comment, Feedback, FeedbackFault, Review, ReviewState, Thread, MAX_BODY_CHARS, MAX_ITEMS,
};
use serde_json::Value;

use super::wire;
use super::{GhCli, GitHubError, RepoRef};

/// Pages read of one connection before the read stops and is marked incomplete.
const MAX_PAGES: usize = 10;

const UNREADABLE: &str = "GitHub returned a response this version cannot read";

/// A connection of `pullRequest`: its field name, and the selection that reads one page.
const REVIEWS: (&str, &str) = (
    "latestReviews",
    "latestReviews(first: 100, after: $after) { nodes { id state body url submittedAt author { login } } pageInfo { hasNextPage endCursor } }",
);
/// All submitted reviews for the watch feed, so earlier reviews by the same reviewer and approval
/// bodies are never lost between polls.
const ALL_REVIEWS: (&str, &str) = (
    "reviews",
    "reviews(first: 100, after: $after) { nodes { id state body url submittedAt author { login } } pageInfo { hasNextPage endCursor } }",
);
const COMMENTS: (&str, &str) = (
    "comments",
    "comments(first: 100, after: $after) { nodes { id body url createdAt author { login } } pageInfo { hasNextPage endCursor } }",
);
/// The first 20 comments of each thread. More than that marks the read incomplete.
const THREADS: (&str, &str) = (
    "reviewThreads",
    "reviewThreads(first: 100, after: $after) { nodes { id isResolved isOutdated path line comments(first: 20) { nodes { id body url createdAt author { login } } pageInfo { hasNextPage } } } pageInfo { hasNextPage endCursor } }",
);

/// Reads the review feedback of `number` in `repo` through `gh`. A rate limit carries the time
/// its quota resets, read from `gh api rate_limit`.
/// Reads the review feedback of `number` in `repo` through `gh`, without the author's own items.
/// A rate limit carries the time its quota resets, read from `gh api rate_limit`.
pub(super) fn read(gh: &GhCli, repo: &RepoRef, number: u64) -> Result<Feedback, FeedbackFault> {
    read_as(gh, repo, number, feedback_from)
}

/// As [`read`], but keeps the author's own items (see `GitHub::feedback_all`).
pub(super) fn read_all(gh: &GhCli, repo: &RepoRef, number: u64) -> Result<Feedback, FeedbackFault> {
    read_as(gh, repo, number, feedback_all_from)
}

fn read_as(
    gh: &GhCli,
    repo: &RepoRef,
    number: u64,
    parse: fn(&mut PageCall<'_>) -> Result<Feedback, FeedbackFault>,
) -> Result<Feedback, FeedbackFault> {
    parse(
        &mut |query: &str, after: Option<&str>| -> Result<Value, FeedbackFault> {
            let done = gh
                .run_gh(&graphql_args(repo, number, query, after), gh.view_timeout)
                .map_err(fault_of_error)?;
            if !done.success {
                return Err(fault_of_stderr(&done.stderr));
            }
            let body = serde_json::from_slice(&done.stdout).map_err(|_| unreadable())?;
            pull_request_of(body)
        },
    )
    .map_err(|fault| match fault {
        FeedbackFault::RateLimited { reset_at_ms: None } => FeedbackFault::RateLimited {
            reset_at_ms: rate_limit_reset_ms(gh),
        },
        fault => fault,
    })
}

/// One page call: the query text and the cursor, `None` for the first page. Returns the
/// `pullRequest` object of the response.
type PageCall<'a> = dyn FnMut(&str, Option<&str>) -> Result<Value, FeedbackFault> + 'a;

/// Which items of the pull request author a read keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Authors {
    Dropped,
    Kept,
}

/// The feedback of one pull request, from the page calls, without the author's own items. Production
/// calls `gh`; tests replay recorded responses through the same parsing.
fn feedback_from(call: &mut PageCall<'_>) -> Result<Feedback, FeedbackFault> {
    feedback_with(call, Authors::Dropped)
}

fn feedback_all_from(call: &mut PageCall<'_>) -> Result<Feedback, FeedbackFault> {
    feedback_with(call, Authors::Kept)
}

fn feedback_with(call: &mut PageCall<'_>, authors: Authors) -> Result<Feedback, FeedbackFault> {
    let reviews_conn = match authors {
        Authors::Dropped => REVIEWS,
        Authors::Kept => ALL_REVIEWS,
    };
    let reviews = walk(call, reviews_conn)?;
    let comments = walk(call, COMMENTS)?;
    let threads = walk(call, THREADS)?;
    // With no author to name, `is_author` matches nothing, so every item is kept.
    let author = match authors {
        Authors::Dropped => reviews.author.as_deref(),
        Authors::Kept => None,
    };
    let mut complete = reviews.complete && comments.complete && threads.complete;
    let mut kept = Feedback::default();
    for node in &reviews.nodes {
        let parsed = match authors {
            Authors::Dropped => review_of(node, author)?,
            Authors::Kept => watch_review_of(node)?,
        };
        kept.reviews.extend(parsed);
    }
    for node in &comments.nodes {
        kept.comments.extend(comment_of(node, author)?);
    }
    for node in &threads.nodes {
        kept.threads.extend(thread_of(node, author, &mut complete)?);
    }
    if authors == Authors::Dropped {
        kept.reviews = cap(kept.reviews, &mut complete);
        kept.comments = cap(kept.comments, &mut complete);
        kept.threads = cap(kept.threads, &mut complete);
    }
    kept.complete = complete;
    Ok(kept)
}

/// Every node of one connection, page by page.
struct Connection {
    /// The pull request author's login, from the first page.
    author: Option<String>,
    nodes: Vec<Value>,
    complete: bool,
}

fn walk(call: &mut PageCall<'_>, connection: (&str, &str)) -> Result<Connection, FeedbackFault> {
    let text = query(connection);
    let field = connection.0;
    let mut nodes = Vec::new();
    let mut author = None;
    let mut cursor: Option<String> = None;
    for page in 0..MAX_PAGES {
        let pull_request = call(&text, cursor.as_deref())?;
        if page == 0 {
            author = login_of(&pull_request["author"]);
        }
        let list = &pull_request[field];
        if list.is_null() {
            return Err(unreadable());
        }
        nodes.extend(
            list["nodes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|node| !node.is_null())
                .cloned(),
        );
        let info = &list["pageInfo"];
        if !flag(info, "hasNextPage")? {
            return Ok(Connection {
                author,
                nodes,
                complete: true,
            });
        }
        cursor = Some(text_of(info, "endCursor")?.to_owned());
    }
    Ok(Connection {
        author,
        nodes,
        complete: false,
    })
}

/// The query that reads one connection, with the pull request author.
fn query((_, selection): (&str, &str)) -> String {
    format!(
        "query($owner: String!, $name: String!, $number: Int!, $after: String) {{ \
         repository(owner: $owner, name: $name) {{ pullRequest(number: $number) {{ \
         author {{ login }} {selection} }} }} }}"
    )
}

/// A reviewer's latest review that asks for a change, or a comment with a body. Approvals,
/// dismissed and pending reviews are not feedback.
fn review_of(node: &Value, pr_author: Option<&str>) -> Result<Option<Review>, FeedbackFault> {
    let state = match text_of(node, "state")? {
        "CHANGES_REQUESTED" => ReviewState::ChangesRequested,
        "COMMENTED" => ReviewState::Commented,
        _ => return Ok(None),
    };
    let reviewer = login_of(&node["author"]);
    let body = capped(text_of(node, "body")?);
    if is_author(reviewer.as_deref(), pr_author)
        || (state == ReviewState::Commented && body.is_empty())
    {
        return Ok(None);
    }
    Ok(Some(Review {
        id: text_of(node, "id")?.to_owned(),
        reviewer,
        state,
        body,
        url: text_of(node, "url")?.to_owned(),
        submitted_at: node["submittedAt"].as_str().map(str::to_owned),
    }))
}

/// Any submitted review for the watch feed: change requests (with or without body) and any
/// commented or approved review that carries a body. Pending and dismissed reviews are ignored.
fn watch_review_of(node: &Value) -> Result<Option<Review>, FeedbackFault> {
    let raw_state = text_of(node, "state")?;
    let state = match raw_state {
        "CHANGES_REQUESTED" => ReviewState::ChangesRequested,
        "COMMENTED" | "APPROVED" => ReviewState::Commented,
        _ => return Ok(None),
    };
    let body = capped(text_of(node, "body")?);
    if raw_state != "CHANGES_REQUESTED" && body.is_empty() {
        return Ok(None);
    }
    Ok(Some(Review {
        id: text_of(node, "id")?.to_owned(),
        reviewer: login_of(&node["author"]),
        state,
        body,
        url: text_of(node, "url")?.to_owned(),
        submitted_at: node["submittedAt"].as_str().map(str::to_owned),
    }))
}

fn comment_of(node: &Value, pr_author: Option<&str>) -> Result<Option<Comment>, FeedbackFault> {
    let author = login_of(&node["author"]);
    if is_author(author.as_deref(), pr_author) {
        return Ok(None);
    }
    Ok(Some(Comment {
        id: text_of(node, "id")?.to_owned(),
        author,
        body: capped(text_of(node, "body")?),
        url: text_of(node, "url")?.to_owned(),
        created_at: text_of(node, "createdAt")?.to_owned(),
    }))
}

/// An unresolved thread with the author's own comments removed. Marks the read incomplete when
/// the thread has more comments than its first page holds.
fn thread_of(
    node: &Value,
    pr_author: Option<&str>,
    complete: &mut bool,
) -> Result<Option<Thread>, FeedbackFault> {
    if flag(node, "isResolved")? {
        return Ok(None);
    }
    let thread_comments = &node["comments"];
    if thread_comments.is_null() {
        return Err(unreadable());
    }
    if flag(&thread_comments["pageInfo"], "hasNextPage")? {
        *complete = false;
    }
    let mut comments = Vec::new();
    for item in thread_comments["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| !item.is_null())
    {
        comments.extend(comment_of(item, pr_author)?);
    }
    let Some(first) = comments.first() else {
        return Ok(None);
    };
    let url = first.url.clone();
    Ok(Some(Thread {
        id: text_of(node, "id")?.to_owned(),
        path: text_of(node, "path")?.to_owned(),
        line: node["line"]
            .as_u64()
            .and_then(|line| u32::try_from(line).ok()),
        is_outdated: flag(node, "isOutdated")?,
        url,
        comments,
    }))
}

/// Keeps the first [`MAX_ITEMS`] of a list. A longer list is marked incomplete, never cut silently.
fn cap<T>(mut items: Vec<T>, complete: &mut bool) -> Vec<T> {
    if items.len() > MAX_ITEMS {
        *complete = false;
        items.truncate(MAX_ITEMS);
    }
    items
}

/// Strips control characters but keeps line breaks and tabs, then caps the length.
fn capped(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .take(MAX_BODY_CHARS)
        .collect::<String>()
        .trim_end()
        .to_owned()
}

/// True when both logins are present and equal: the item is the pull request author's own.
fn is_author(login: Option<&str>, pr_author: Option<&str>) -> bool {
    matches!((login, pr_author), (Some(login), Some(author)) if login == author)
}

fn login_of(actor: &Value) -> Option<String> {
    actor["login"].as_str().map(str::to_owned)
}

fn text_of<'a>(node: &'a Value, key: &str) -> Result<&'a str, FeedbackFault> {
    node[key].as_str().ok_or_else(unreadable)
}

fn flag(node: &Value, key: &str) -> Result<bool, FeedbackFault> {
    node[key].as_bool().ok_or_else(unreadable)
}

fn unreadable() -> FeedbackFault {
    other(UNREADABLE)
}

fn other(message: &str) -> FeedbackFault {
    FeedbackFault::Other {
        message: message.to_owned(),
    }
}

/// The `pullRequest` object of one response body. A GraphQL error, or no repository or pull
/// request, is a fault.
fn pull_request_of(body: Value) -> Result<Value, FeedbackFault> {
    if let Some(errors) = body["errors"]
        .as_array()
        .filter(|errors| !errors.is_empty())
    {
        return Err(fault_of_graphql(errors));
    }
    let pull_request = &body["data"]["repository"]["pullRequest"];
    if pull_request.is_null() {
        return Err(FeedbackFault::Forbidden);
    }
    Ok(pull_request.clone())
}

fn fault_of_graphql(errors: &[Value]) -> FeedbackFault {
    match errors.first().and_then(|error| error["type"].as_str()) {
        Some("RATE_LIMITED") => FeedbackFault::RateLimited { reset_at_ms: None },
        Some("FORBIDDEN" | "NOT_FOUND") => FeedbackFault::Forbidden,
        _ => other("GitHub returned an error"),
    }
}

fn fault_of_error(error: GitHubError) -> FeedbackFault {
    match error {
        GitHubError::NotAvailable => FeedbackFault::NotInstalled,
        GitHubError::NotSignedIn => FeedbackFault::NotAuthenticated,
        GitHubError::NotFound => FeedbackFault::Forbidden,
        GitHubError::RateLimited => FeedbackFault::RateLimited { reset_at_ms: None },
        GitHubError::Timeout => other("GitHub did not answer in time"),
        GitHubError::Failed("network") => other("could not reach GitHub"),
        GitHubError::Failed(_) | GitHubError::HeadMoved | GitHubError::NotMergeable => {
            other("GitHub call failed")
        }
    }
}

/// `stderr` is lower case, as `gh` runs return it. A 403 that is not a rate limit is forbidden.
fn fault_of_stderr(stderr: &str) -> FeedbackFault {
    match wire::classify(stderr) {
        GitHubError::Failed("gh_failed")
            if stderr.contains("http 403") || stderr.contains("resource not accessible") =>
        {
            FeedbackFault::Forbidden
        }
        error => fault_of_error(error),
    }
}

fn graphql_args(repo: &RepoRef, number: u64, query: &str, after: Option<&str>) -> Vec<String> {
    let mut args = vec![
        "api".to_owned(),
        "graphql".to_owned(),
        "-f".to_owned(),
        format!("query={query}"),
        "-f".to_owned(),
        format!("owner={}", repo.owner),
        "-f".to_owned(),
        format!("name={}", repo.name),
        "-F".to_owned(),
        format!("number={number}"),
    ];
    match after {
        Some(cursor) => args.extend(["-f".to_owned(), format!("after={cursor}")]),
        None => args.extend(["-F".to_owned(), "after=null".to_owned()]),
    }
    args
}

/// The GraphQL quota's reset in unix ms. `gh api rate_limit` is not counted against the quota.
fn rate_limit_reset_ms(gh: &GhCli) -> Option<i64> {
    let done = gh
        .run_gh(
            &["api".to_owned(), "rate_limit".to_owned()],
            gh.view_timeout,
        )
        .ok()?;
    if !done.success {
        return None;
    }
    reset_ms_of(&serde_json::from_slice::<Value>(&done.stdout).ok()?)
}

fn reset_ms_of(rate_limit: &Value) -> Option<i64> {
    rate_limit["resources"]["graphql"]["reset"]
        .as_i64()?
        .checked_mul(1_000)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const PAGE: &str = include_str!("../../tests/fixtures/pr_feedback/pull_request_page.json");
    const THREADS_SECOND: &str =
        include_str!("../../tests/fixtures/pr_feedback/threads_second_page.json");
    const EMPTY: &str = include_str!("../../tests/fixtures/pr_feedback/empty_pull_request.json");
    const RATE_LIMIT: &str = include_str!("../../tests/fixtures/pr_feedback/rate_limit.json");
    const BAD_CREDENTIALS: &str =
        include_str!("../../tests/fixtures/pr_feedback/bad_credentials.txt");
    const NOT_FOUND: &str = include_str!("../../tests/fixtures/pr_feedback/not_found.json");
    const NO_PULL_REQUEST: &str =
        include_str!("../../tests/fixtures/pr_feedback/no_pull_request.json");
    const RESOLVED: &str =
        include_str!("../../tests/fixtures/pr_feedback/pull_request_resolved.json");

    fn recorded(text: &str) -> Value {
        serde_json::from_str(text).expect("recorded fixture is JSON")
    }

    /// The pages of a read: the first response answers every connection, the second answers the
    /// threads after their first cursor.
    fn pages(first: Value, threads_second: Value) -> Vec<(&'static str, &'static str, Value)> {
        vec![
            ("latestReviews", "", first.clone()),
            ("comments", "", first.clone()),
            ("reviewThreads", "", first),
            ("reviewThreads", "CURSOR_THREADS_1", threads_second),
        ]
    }

    /// A page call that answers from recorded responses by connection and cursor.
    fn replay(
        pages: Vec<(&'static str, &'static str, Value)>,
    ) -> impl FnMut(&str, Option<&str>) -> Result<Value, FeedbackFault> {
        move |query: &str, after: Option<&str>| {
            let cursor = after.unwrap_or("");
            pages
                .iter()
                .find(|(field, page_cursor, _)| {
                    query.contains(&format!("login }} {field}(")) && *page_cursor == cursor
                })
                .map(|(_, _, body)| pull_request_of(body.clone()))
                .unwrap_or_else(|| panic!("no recorded page for {query} after {cursor:?}"))
        }
    }

    fn has_arg(args: &[String], flag: &str, value: &str) -> bool {
        args.windows(2)
            .any(|pair| pair[0] == flag && pair[1] == value)
    }

    #[test]
    fn feedback_keeps_what_reviewers_wrote_and_drops_the_authors_own_items() {
        let feedback = feedback_from(&mut replay(pages(recorded(PAGE), recorded(THREADS_SECOND))))
            .expect("recorded read");
        let reviews: Vec<_> = feedback
            .reviews
            .iter()
            .map(|review| (review.reviewer.as_deref(), review.state))
            .collect();
        assert_eq!(
            reviews,
            [
                (
                    Some("copilot-pull-request-reviewer"),
                    ReviewState::Commented
                ),
                (Some("BagToad"), ReviewState::ChangesRequested),
            ]
        );
        let comments: Vec<_> = feedback.comments.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(
            comments,
            ["IC_kwDODKw3uc8AAAABL5Gpyg"],
            "the author's own comment is dropped"
        );
        let threads: Vec<_> = feedback.threads.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(
            threads,
            [
                "PRRT_kwDODKw3uc6UGuUx",
                "PRRT_kwDODKw3uc6UGuVW",
                "PRRT_kwDODKw3uc6UGuV2",
                "PRRT_kwDODKw3uc6US81G",
                "PRRT_kwDODKw3uc6US81K",
                "PRRT_kwDODKw3uc6US81N",
                "PRRT_kwDODKw3uc6US81Q",
                "PRRT_kwDODKw3uc6US81T",
                "PRRT_kwDODKw3uc6US81Y",
                "PRRT_kwDODKw3uc6US81b",
                "PRRT_kwDODKw3uc6US81d",
                "PRRT_kwDODKw3uc6US81f",
                "PRRT_kwDODKw3uc6US81i",
                "PRRT_kwDODKw3uc6US81m",
            ]
        );
        let answered = &feedback.threads[3];
        assert_eq!(
            answered.comments.len(),
            1,
            "the author's replies are removed"
        );
        assert_eq!(
            answered.url,
            "https://github.com/cli/cli/pull/13982#discussion_r3663075555"
        );
        assert!(feedback.threads[0].is_outdated);
        assert_eq!(feedback.threads[1].line, None);
        assert!(feedback.complete);
    }

    #[test]
    fn feedback_for_the_watch_keeps_the_authors_own_items() {
        let dropped = feedback_from(&mut replay(pages(recorded(PAGE), recorded(THREADS_SECOND))))
            .expect("recorded read");
        let mut watch_page = recorded(PAGE);
        let latest = watch_page["data"]["repository"]["pullRequest"]["latestReviews"].clone();
        watch_page["data"]["repository"]["pullRequest"]["reviews"] = latest;
        let mut watch_pages = pages(watch_page.clone(), recorded(THREADS_SECOND));
        watch_pages.push(("reviews", "", watch_page));
        let kept = feedback_all_from(&mut replay(watch_pages)).expect("recorded read");
        let comments: Vec<_> = kept.comments.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(
            comments,
            ["IC_kwDODKw3uc8AAAABL5Gpyg", "IC_kwDODKw3uc8AAAABM0KrfA"],
            "the author's own comment is kept"
        );
        assert_eq!(kept.comments[1].author.as_deref(), Some("offbyone"));
        assert!(
            kept.reviews.len() >= dropped.reviews.len(),
            "watch feed keeps all submitted reviews including approval bodies"
        );
        assert!(
            kept.threads[3].comments.len() > dropped.threads[3].comments.len(),
            "the author's replies are kept"
        );
        assert_eq!(kept.threads.len(), dropped.threads.len());
        assert!(kept.complete);
    }

    #[test]
    fn resolved_threads_are_dropped_and_bot_items_are_kept() {
        let feedback = feedback_from(&mut replay(pages(recorded(RESOLVED), recorded(RESOLVED))))
            .expect("recorded read");
        let reviews: Vec<_> = feedback
            .reviews
            .iter()
            .map(|review| (review.reviewer.as_deref(), review.state))
            .collect();
        assert_eq!(
            reviews,
            [
                (
                    Some("copilot-pull-request-reviewer"),
                    ReviewState::Commented
                ),
                (Some("babakks"), ReviewState::ChangesRequested),
            ]
        );
        let comments: Vec<_> = feedback.comments.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(comments, ["IC_kwDODKw3uc8AAAABDeJseQ"]);
        let threads: Vec<_> = feedback.threads.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(
            threads,
            [
                "PRRT_kwDODKw3uc6EXf8r",
                "PRRT_kwDODKw3uc6EXf8u",
                "PRRT_kwDODKw3uc6EXiTZ",
                "PRRT_kwDODKw3uc6EXklZ",
            ]
        );
        assert!(feedback.complete);
    }

    #[test]
    fn a_thread_with_more_comments_than_its_first_page_marks_the_read_incomplete() {
        let mut first = recorded(PAGE);
        first["data"]["repository"]["pullRequest"]["reviewThreads"]["nodes"][0]["comments"]
            ["pageInfo"]["hasNextPage"] = Value::Bool(true);
        let baseline = feedback_from(&mut replay(pages(recorded(PAGE), recorded(THREADS_SECOND))))
            .expect("recorded read");
        let feedback = feedback_from(&mut replay(pages(first, recorded(THREADS_SECOND))))
            .expect("recorded read");
        assert!(!feedback.complete);
        assert_eq!(
            feedback.threads, baseline.threads,
            "the items read are still kept"
        );
    }

    #[test]
    fn an_empty_pull_request_reads_as_complete_and_empty() {
        let feedback = feedback_from(&mut replay(pages(recorded(EMPTY), recorded(EMPTY))))
            .expect("recorded read");
        assert_eq!(
            feedback,
            Feedback {
                complete: true,
                ..Feedback::default()
            }
        );
    }

    #[test]
    fn a_list_past_the_item_limit_keeps_the_limit_and_is_marked_incomplete() {
        let nodes: Vec<Value> = (0..=MAX_ITEMS)
            .map(|index| {
                json!({
                    "id": format!("IC_{index}"),
                    "body": "Please look again.",
                    "url": "https://github.com/mc-innersource/motif-mcao/pull/9001#issuecomment-1",
                    "createdAt": "2026-11-24T09:00:00Z",
                    "author": {"login": "bob"}
                })
            })
            .collect();
        let mut first = recorded(EMPTY);
        first["data"]["repository"]["pullRequest"]["comments"] =
            json!({"nodes": nodes, "pageInfo": {"hasNextPage": false, "endCursor": null}});
        let feedback =
            feedback_from(&mut replay(pages(first, recorded(EMPTY)))).expect("recorded read");
        assert_eq!(feedback.comments.len(), MAX_ITEMS);
        assert!(!feedback.complete);
    }

    #[test]
    fn a_response_without_a_connection_is_unreadable_not_empty() {
        let mut first = recorded(EMPTY);
        first["data"]["repository"]["pullRequest"]
            .as_object_mut()
            .expect("pull request object")
            .remove("comments");
        let error = feedback_from(&mut replay(pages(first, recorded(EMPTY)))).unwrap_err();
        assert_eq!(error, unreadable());
    }

    #[test]
    fn graphql_args_send_the_first_page_as_null_and_later_pages_with_their_cursor() {
        let repo = RepoRef::parse("mc-innersource", "motif-mcao").expect("valid repo");
        let first = graphql_args(&repo, 551, "query", None);
        assert!(has_arg(&first, "-F", "after=null"));
        assert!(has_arg(&first, "-F", "number=551"));
        assert!(has_arg(&first, "-f", "owner=mc-innersource"));
        let later = graphql_args(&repo, 551, "query", Some("CURSOR_THREADS_1"));
        assert!(has_arg(&later, "-f", "after=CURSOR_THREADS_1"));
    }

    #[test]
    fn gh_failures_become_typed_faults_and_never_carry_gh_text() {
        let cases = [
            (
                "to get started with github cli, please run:  gh auth login",
                FeedbackFault::NotAuthenticated,
            ),
            (BAD_CREDENTIALS, FeedbackFault::NotAuthenticated),
            (
                "gh: resource not accessible by integration (http 403)",
                FeedbackFault::Forbidden,
            ),
            (
                "gh: could not resolve to a repository with the name 'o/nope'. (http 404)",
                FeedbackFault::Forbidden,
            ),
            (
                "gh: api rate limit exceeded for user id 1. (http 403)",
                FeedbackFault::RateLimited { reset_at_ms: None },
            ),
            (
                "gh: could not resolve host: api.github.com",
                other("could not reach GitHub"),
            ),
            (
                "gh: something unexpected happened",
                other("GitHub call failed"),
            ),
        ];
        for (stderr, expected) in cases {
            // `run_gh` lower-cases stderr before it is classified.
            assert_eq!(
                fault_of_stderr(&stderr.to_lowercase()),
                expected,
                "{stderr}"
            );
        }
    }

    #[test]
    fn graphql_errors_and_a_missing_repository_are_typed() {
        // A rate-limit body is not recorded: capturing one would spend the quota.
        let rate = json!({
            "data": {"repository": null},
            "errors": [{"type": "RATE_LIMITED", "message": "API rate limit exceeded"}]
        });
        assert_eq!(
            pull_request_of(rate),
            Err(FeedbackFault::RateLimited { reset_at_ms: None })
        );
        assert_eq!(
            pull_request_of(recorded(NOT_FOUND)),
            Err(FeedbackFault::Forbidden)
        );
        assert_eq!(
            pull_request_of(recorded(NO_PULL_REQUEST)),
            Err(FeedbackFault::Forbidden)
        );
        let no_pull_request = json!({"data": {"repository": {"pullRequest": null}}});
        assert_eq!(
            pull_request_of(no_pull_request),
            Err(FeedbackFault::Forbidden)
        );
    }

    #[test]
    fn the_graphql_quota_reset_is_read_in_unix_milliseconds() {
        assert_eq!(reset_ms_of(&recorded(RATE_LIMIT)), Some(1_795_627_712_000));
    }
}
