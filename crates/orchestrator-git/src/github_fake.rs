//! A scriptable in-memory [`GitHub`] for tests (DPES-1105, phase 4c).
//!
//! `pub` and not behind `cfg(test)`, because the daemon's tests need it. It touches no
//! network and runs no process. It records every call, applies the rule the host applies on
//! a merge (the bound head must still be the head, the pull request must be open and
//! mergeable, every required check must have passed), and lets a test script failures, a
//! head move between a check and a merge, checks that turn red, and a merge that lands while
//! its reply is lost.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Mutex, MutexGuard, PoisonError};

use orchestrator_core::landing::{CheckState, MergeMethod, PrState};
use orchestrator_core::pr_feedback::{Feedback, FeedbackFault};

use crate::github::{
    CheckDetail, CheckRun, GitHub, GitHubError, PullRequestView, RepoRef, RevertScan,
};
use crate::Repository;

/// The methods that fail with a `GitHubError`, for scripting a failure. A feedback read
/// answers through [`FakeGitHub::set_feedback`] instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    RepoOf,
    FindByBranch,
    View,
    Merge,
    CreatePullRequest,
    RecentReverts,
}

/// One recorded call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Call {
    RepoOf,
    FindByBranch {
        repo: RepoRef,
        branch: String,
    },
    View {
        repo: RepoRef,
        number: u64,
    },
    Merge {
        repo: RepoRef,
        number: u64,
        head_sha: String,
        method: MergeMethod,
    },
    CreatePullRequest {
        repo: RepoRef,
        head: String,
        base: String,
    },
    RecentReverts {
        repo: RepoRef,
        base: String,
        since: String,
    },
}

impl Call {
    pub fn method(&self) -> Method {
        match self {
            Self::RepoOf => Method::RepoOf,
            Self::FindByBranch { .. } => Method::FindByBranch,
            Self::View { .. } => Method::View,
            Self::Merge { .. } => Method::Merge,
            Self::CreatePullRequest { .. } => Method::CreatePullRequest,
            Self::RecentReverts { .. } => Method::RecentReverts,
        }
    }
}

/// One pull request that `create_pull_request` opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreatedPullRequest {
    pub repo: RepoRef,
    pub number: u64,
    pub base: String,
    pub head: String,
    pub title: String,
    pub body: String,
}

/// Something that happens right after the next `view` returns.
enum AfterView {
    MoveHead {
        repo: RepoRef,
        number: u64,
        head_sha: String,
    },
    TurnChecksRed {
        repo: RepoRef,
        number: u64,
    },
}

#[derive(Default)]
struct FakeState {
    repo: Option<RepoRef>,
    pulls: BTreeMap<(RepoRef, u64), PullRequestView>,
    /// Pull requests whose head is in a fork: never found, never viewed.
    cross_repository: BTreeSet<(RepoRef, u64)>,
    calls: Vec<Call>,
    failures: Vec<(Method, VecDeque<GitHubError>)>,
    after_next_view: Vec<AfterView>,
    on_next_find_by_branch: Option<Box<dyn FnOnce() + Send>>,
    on_next_find_by_head_commit: Option<Box<dyn FnOnce() + Send>>,
    lose_next_merge_reply: bool,
    lose_next_create_reply: bool,
    /// What each pull request's feedback read answers. Unset, a read is `Forbidden`, as the
    /// host answers for a pull request it does not show.
    feedback: BTreeMap<(RepoRef, u64), Result<Feedback, FeedbackFault>>,
    /// What each pull request's unfiltered feedback read answers. Unset, it answers as `feedback` does.
    feedback_all: BTreeMap<(RepoRef, u64), Result<Feedback, FeedbackFault>>,
    feedback_calls: Vec<(RepoRef, u64)>,
    /// Every check of each pull request's head. Unset, the required checks of the view stand in.
    check_details: BTreeMap<(RepoRef, u64), Vec<CheckDetail>>,
    /// The login `viewer_login` answers. Unset, it fails as a signed-out `gh` does.
    viewer: Option<String>,
    /// The commit each remote branch points at, read by `create_pull_request`.
    branch_heads: BTreeMap<(RepoRef, String), String>,
    created: Vec<CreatedPullRequest>,
    /// What each base branch's revert scan answers. Unset, a scan finds no reverts and is complete.
    reverts: BTreeMap<(RepoRef, String), RevertScan>,
}

impl FakeState {
    fn take_failure(&mut self, method: Method) -> Option<GitHubError> {
        self.failures
            .iter_mut()
            .find(|(scripted, _)| *scripted == method)
            .and_then(|(_, queue)| queue.pop_front())
    }
}

/// See the module documentation. Every method takes `&self`; state sits behind one mutex.
#[derive(Default)]
pub struct FakeGitHub {
    state: Mutex<FakeState>,
}

impl FakeGitHub {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, FakeState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What `repo_of` answers. Unset, it fails with `NotFound`.
    pub fn set_repo(&self, repo: RepoRef) {
        self.lock().repo = Some(repo);
    }

    /// Adds or replaces a pull request.
    pub fn set_pull_request(&self, repo: &RepoRef, view: PullRequestView) {
        self.lock().pulls.insert((repo.clone(), view.number), view);
    }

    /// Moves the head of a pull request now.
    pub fn set_head(&self, repo: &RepoRef, number: u64, head_sha: &str) {
        if let Some(view) = self.lock().pulls.get_mut(&(repo.clone(), number)) {
            view.head_sha = head_sha.to_owned();
        }
    }

    /// Marks a pull request as opened from a fork (or clears the mark). Like the real
    /// client, `find_by_branch` then skips it and `view` refuses it with `Failed("cross_repo")`.
    pub fn set_cross_repository(&self, repo: &RepoRef, number: u64, cross: bool) {
        let key = (repo.clone(), number);
        let mut state = self.lock();
        if cross {
            state.cross_repository.insert(key);
        } else {
            state.cross_repository.remove(&key);
        }
    }

    pub fn set_checks(&self, repo: &RepoRef, number: u64, checks: Vec<CheckRun>) {
        if let Some(view) = self.lock().pulls.get_mut(&(repo.clone(), number)) {
            view.checks = checks;
        }
    }

    /// What the feedback reads of `number` answer from now on, until replaced.
    pub fn set_feedback(
        &self,
        repo: &RepoRef,
        number: u64,
        answer: Result<Feedback, FeedbackFault>,
    ) {
        self.lock().feedback.insert((repo.clone(), number), answer);
    }

    /// What the unfiltered feedback reads of `number` answer from now on, until replaced.
    pub fn set_feedback_all(
        &self,
        repo: &RepoRef,
        number: u64,
        answer: Result<Feedback, FeedbackFault>,
    ) {
        self.lock()
            .feedback_all
            .insert((repo.clone(), number), answer);
    }

    /// Every check of the head of `number`, required or not, from now on, until replaced.
    pub fn set_check_details(&self, repo: &RepoRef, number: u64, checks: Vec<CheckDetail>) {
        self.lock()
            .check_details
            .insert((repo.clone(), number), checks);
    }

    /// The login `viewer_login` answers from now on.
    pub fn set_viewer(&self, login: &str) {
        self.lock().viewer = Some(login.to_owned());
    }

    /// What `recent_reverts` answers for `base` from now on, until replaced.
    pub fn set_reverts(&self, repo: &RepoRef, base: &str, scan: RevertScan) {
        self.lock()
            .reverts
            .insert((repo.clone(), base.to_owned()), scan);
    }

    /// Every feedback read so far, in order: the filtered and the unfiltered ones alike.
    pub fn feedback_calls(&self) -> Vec<(RepoRef, u64)> {
        self.lock().feedback_calls.clone()
    }

    /// The next call of `method` fails with `error`; later calls are not affected. Failures
    /// of one method run in the order they were scripted.
    pub fn fail_next(&self, method: Method, error: GitHubError) {
        let mut state = self.lock();
        match state.failures.iter_mut().find(|(m, _)| *m == method) {
            Some((_, queue)) => queue.push_back(error),
            None => state.failures.push((method, VecDeque::from([error]))),
        }
    }

    /// After the next `view` returns, the head becomes `head_sha`: the head moves between
    /// the check and the merge.
    pub fn move_head_after_next_view(&self, repo: &RepoRef, number: u64, head_sha: &str) {
        self.lock().after_next_view.push(AfterView::MoveHead {
            repo: repo.clone(),
            number,
            head_sha: head_sha.to_owned(),
        });
    }

    /// After the next `view` returns, every check of the pull request is failed.
    pub fn turn_checks_red_after_next_view(&self, repo: &RepoRef, number: u64) {
        self.lock().after_next_view.push(AfterView::TurnChecksRed {
            repo: repo.clone(),
            number,
        });
    }

    /// The next `merge` that passes the host's rules lands, and then returns `Timeout`:
    /// the double-merge scenario. The pull request reads as merged afterwards.
    pub fn lose_next_merge_reply(&self) {
        self.lock().lose_next_merge_reply = true;
    }

    /// The next `create_pull_request` that passes the host's rules lands, and then returns
    /// `Timeout`: the reply is lost after the pull request exists.
    pub fn lose_next_create_reply(&self) {
        self.lock().lose_next_create_reply = true;
    }

    /// Runs `hook` before the next `find_by_branch` answers, outside the fake's lock, as a host-side
    /// write that lands during the lookup would.
    pub fn on_next_find_by_branch(&self, hook: impl FnOnce() + Send + 'static) {
        self.lock().on_next_find_by_branch = Some(Box::new(hook));
    }

    /// Runs `hook` once, after the next commit-search lookup has its answer and before the caller sees it.
    pub fn on_next_find_by_head_commit(&self, hook: impl FnOnce() + Send + 'static) {
        self.lock().on_next_find_by_head_commit = Some(Box::new(hook));
    }

    /// Every call so far, in order.
    pub fn calls(&self) -> Vec<Call> {
        self.lock().calls.clone()
    }

    /// The `merge` calls so far, in order.
    pub fn merge_calls(&self) -> Vec<Call> {
        self.calls()
            .into_iter()
            .filter(|call| call.method() == Method::Merge)
            .collect()
    }

    /// How many `merge` calls were made, whether or not they succeeded.
    pub fn merge_count(&self) -> usize {
        self.merge_calls().len()
    }

    /// The stored pull request, without recording a call.
    pub fn pull_request(&self, repo: &RepoRef, number: u64) -> Option<PullRequestView> {
        self.lock().pulls.get(&(repo.clone(), number)).cloned()
    }

    /// Records that `branch` exists on the remote at `head_sha`. `create_pull_request` needs it.
    pub fn set_branch_head(&self, repo: &RepoRef, branch: &str, head_sha: &str) {
        self.lock()
            .branch_heads
            .insert((repo.clone(), branch.to_owned()), head_sha.to_owned());
    }

    /// The pull requests `create_pull_request` opened, in order.
    pub fn created_pull_requests(&self) -> Vec<CreatedPullRequest> {
        self.lock().created.clone()
    }
}

impl GitHub for FakeGitHub {
    fn repo_of(&self, _repository: &Repository) -> Result<RepoRef, GitHubError> {
        let mut state = self.lock();
        state.calls.push(Call::RepoOf);
        if let Some(error) = state.take_failure(Method::RepoOf) {
            return Err(error);
        }
        state.repo.clone().ok_or(GitHubError::NotFound)
    }

    fn endpoint_repo(&self, _endpoint: &str) -> Option<RepoRef> {
        // The fake host has one repository, and every endpoint a test pins belongs to it.
        self.lock().repo.clone()
    }

    fn recent_reverts(
        &self,
        repo: &RepoRef,
        base: &str,
        since: &str,
    ) -> Result<RevertScan, GitHubError> {
        let mut state = self.lock();
        state.calls.push(Call::RecentReverts {
            repo: repo.clone(),
            base: base.to_owned(),
            since: since.to_owned(),
        });
        if let Some(error) = state.take_failure(Method::RecentReverts) {
            return Err(error);
        }
        let scan = state.reverts.get(&(repo.clone(), base.to_owned())).cloned();
        Ok(scan.unwrap_or(RevertScan {
            facts: Vec::new(),
            complete: true,
        }))
    }

    fn find_by_branch(&self, repo: &RepoRef, branch: &str) -> Result<Option<u64>, GitHubError> {
        let hook = self.lock().on_next_find_by_branch.take();
        if let Some(hook) = hook {
            hook();
        }
        let mut state = self.lock();
        state.calls.push(Call::FindByBranch {
            repo: repo.clone(),
            branch: branch.to_owned(),
        });
        if let Some(error) = state.take_failure(Method::FindByBranch) {
            return Err(error);
        }
        // The open pull request with the highest number, else the highest of any state.
        let found = state
            .pulls
            .iter()
            .filter(|((r, number), view)| {
                r == repo
                    && view.head_branch == branch
                    && !state.cross_repository.contains(&(r.clone(), *number))
            })
            .map(|((_, number), view)| (view.state == PrState::Open, *number))
            .max();
        Ok(found.map(|(_, number)| number))
    }

    fn find_by_branch_at_base(
        &self, repo: &RepoRef, branch: &str, base: &str,
    ) -> Result<Option<u64>, GitHubError> {
        let state = self.lock();
        Ok(state.pulls.iter()
            .filter(|((r, number), view)| r == repo && view.head_branch == branch
                && view.base_branch == base && !state.cross_repository.contains(&(r.clone(), *number)))
            .map(|((_, number), view)| (view.state == PrState::Open, *number))
            .max()
            .map(|(_, number)| number))
    }

    fn find_by_head_commit(
        &self,
        repo: &RepoRef,
        sha: &str,
        base: &str,
    ) -> Result<Option<u64>, GitHubError> {
        let found = {
            let state = self.lock();
            // A ready pull request is preferred to a draft for the same commit, as the real lookup prefers it.
            state
                .pulls
                .iter()
                .filter(|((r, number), view)| {
                    r == repo
                        && view.head_sha == sha
                        && view.base_branch == base
                        && view.state == PrState::Open
                        && !state.cross_repository.contains(&(r.clone(), *number))
                })
                .map(|((_, number), view)| (!view.draft, *number))
                .max()
                .map(|(_, number)| number)
        };
        let hook = self.lock().on_next_find_by_head_commit.take();
        if let Some(hook) = hook {
            hook();
        }
        Ok(found)
    }

    fn view(&self, repo: &RepoRef, number: u64) -> Result<PullRequestView, GitHubError> {
        let mut state = self.lock();
        state.calls.push(Call::View {
            repo: repo.clone(),
            number,
        });
        if let Some(error) = state.take_failure(Method::View) {
            return Err(error);
        }
        if state.cross_repository.contains(&(repo.clone(), number)) {
            return Err(GitHubError::Failed("cross_repo"));
        }
        let seen = state
            .pulls
            .get(&(repo.clone(), number))
            .cloned()
            .ok_or(GitHubError::NotFound)?;
        for step in std::mem::take(&mut state.after_next_view) {
            match step {
                AfterView::MoveHead {
                    repo,
                    number,
                    head_sha,
                } => {
                    if let Some(view) = state.pulls.get_mut(&(repo, number)) {
                        view.head_sha = head_sha;
                    }
                }
                AfterView::TurnChecksRed { repo, number } => {
                    if let Some(view) = state.pulls.get_mut(&(repo, number)) {
                        for check in &mut view.checks {
                            check.state = CheckState::Failed;
                        }
                    }
                }
            }
        }
        Ok(seen)
    }

    fn feedback(&self, repo: &RepoRef, number: u64) -> Result<Feedback, FeedbackFault> {
        let mut state = self.lock();
        state.feedback_calls.push((repo.clone(), number));
        state
            .feedback
            .get(&(repo.clone(), number))
            .cloned()
            .unwrap_or(Err(FeedbackFault::Forbidden))
    }

    fn feedback_all(&self, repo: &RepoRef, number: u64) -> Result<Feedback, FeedbackFault> {
        let mut state = self.lock();
        state.feedback_calls.push((repo.clone(), number));
        let key = (repo.clone(), number);
        state
            .feedback_all
            .get(&key)
            .or_else(|| state.feedback.get(&key))
            .cloned()
            .unwrap_or(Err(FeedbackFault::Forbidden))
    }

    fn checks(&self, repo: &RepoRef, number: u64) -> Result<Vec<CheckDetail>, GitHubError> {
        let state = self.lock();
        let key = (repo.clone(), number);
        if let Some(checks) = state.check_details.get(&key) {
            return Ok(checks.clone());
        }
        let view = state.pulls.get(&key).ok_or(GitHubError::NotFound)?;
        Ok(view
            .checks
            .iter()
            .map(|check| CheckDetail {
                name: check.name.clone(),
                state: check.state,
                link: None,
                workflow: None,
            })
            .collect())
    }

    fn viewer_login(&self) -> Result<String, GitHubError> {
        self.lock().viewer.clone().ok_or(GitHubError::NotSignedIn)
    }

    fn merge(
        &self,
        repo: &RepoRef,
        number: u64,
        head_sha: &str,
        method: MergeMethod,
    ) -> Result<(), GitHubError> {
        let mut state = self.lock();
        state.calls.push(Call::Merge {
            repo: repo.clone(),
            number,
            head_sha: head_sha.to_owned(),
            method,
        });
        if let Some(error) = state.take_failure(Method::Merge) {
            return Err(error);
        }
        let lose_reply = state.lose_next_merge_reply;
        let view = state
            .pulls
            .get_mut(&(repo.clone(), number))
            .ok_or(GitHubError::NotFound)?;
        // The rules the host applies.
        if view.head_sha != head_sha {
            return Err(GitHubError::HeadMoved);
        }
        let all_green = !view.checks.is_empty()
            && view
                .checks
                .iter()
                .all(|check| check.state == CheckState::Passed);
        if view.state != PrState::Open || view.mergeable != Some(true) || !all_green {
            return Err(GitHubError::NotMergeable);
        }
        view.state = PrState::Merged;
        view.merge_sha = Some(format!("{:040x}", 0xfeed_0000_u64 + number));
        if lose_reply {
            state.lose_next_merge_reply = false;
            return Err(GitHubError::Timeout);
        }
        Ok(())
    }

    fn create_pull_request(
        &self,
        repo: &RepoRef,
        request: &crate::github::NewPullRequest<'_>,
    ) -> Result<(), GitHubError> {
        let mut state = self.lock();
        state.calls.push(Call::CreatePullRequest {
            repo: repo.clone(),
            head: request.head.to_owned(),
            base: request.base.to_owned(),
        });
        if let Some(error) = state.take_failure(Method::CreatePullRequest) {
            return Err(error);
        }
        // `gh pr create` needs the head branch on the remote and no pull request on it yet.
        let head_sha = state
            .branch_heads
            .get(&(repo.clone(), request.head.to_owned()))
            .cloned()
            .ok_or(GitHubError::Failed("gh_failed"))?;
        if state
            .pulls
            .values()
            .any(|view| view.head_branch == request.head)
        {
            return Err(GitHubError::Failed("gh_failed"));
        }
        let number = state
            .pulls
            .keys()
            .filter(|(stored, _)| stored == repo)
            .map(|(_, highest)| *highest)
            .max()
            .unwrap_or(0)
            + 1;
        state.pulls.insert(
            (repo.clone(), number),
            PullRequestView {
                number,
                url: format!("https://github.com/{repo}/pull/{number}"),
                state: PrState::Open,
                head_branch: request.head.to_owned(),
                base_branch: request.base.to_owned(),
                head_sha,
                mergeable: Some(true),
                title: request.title.to_owned(),
                checks: Vec::new(),
                merge_sha: None,
                merged_at: None,
                closed_at: None,
                draft: false,
                same_repository: true,
            },
        );
        state.created.push(CreatedPullRequest {
            repo: repo.clone(),
            number,
            base: request.base.to_owned(),
            head: request.head.to_owned(),
            title: request.title.to_owned(),
            body: request.body.to_owned(),
        });
        if std::mem::take(&mut state.lose_next_create_reply) {
            return Err(GitHubError::Timeout);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
    const MOVED: &str = "fedcba9876543210fedcba9876543210fedcba98";

    fn repo() -> RepoRef {
        RepoRef::parse("octo", "demo").unwrap()
    }

    fn view(number: u64) -> PullRequestView {
        PullRequestView {
            number,
            url: format!("https://github.com/octo/demo/pull/{number}"),
            state: PrState::Open,
            head_branch: "moa/fix".to_owned(),
            base_branch: "main".to_owned(),
            head_sha: HEAD.to_owned(),
            mergeable: Some(true),
            title: "Fix it".to_owned(),
            checks: vec![CheckRun {
                name: "build".to_owned(),
                state: CheckState::Passed,
            }],
            merge_sha: None,
            merged_at: None,
            closed_at: None,
            draft: false,
            same_repository: true,
        }
    }

    fn fake() -> FakeGitHub {
        let fake = FakeGitHub::new();
        fake.set_pull_request(&repo(), view(7));
        fake
    }

    #[test]
    fn fake_github_records_every_call_in_order() {
        let fake = fake();
        fake.set_repo(repo());
        let _ = fake.find_by_branch(&repo(), "moa/fix");
        let _ = fake.view(&repo(), 7);
        let _ = fake.merge(&repo(), 7, HEAD, MergeMethod::Squash);
        assert_eq!(
            fake.calls(),
            [
                Call::FindByBranch {
                    repo: repo(),
                    branch: "moa/fix".to_owned()
                },
                Call::View {
                    repo: repo(),
                    number: 7
                },
                Call::Merge {
                    repo: repo(),
                    number: 7,
                    head_sha: HEAD.to_owned(),
                    method: MergeMethod::Squash
                },
            ]
        );
        assert_eq!(fake.merge_count(), 1);
    }

    #[test]
    fn fake_github_finds_the_open_pull_request_of_a_branch() {
        let fake = fake();
        let mut closed = view(9);
        closed.state = PrState::Closed;
        fake.set_pull_request(&repo(), closed);
        assert_eq!(fake.find_by_branch(&repo(), "moa/fix"), Ok(Some(7)));
        assert_eq!(fake.find_by_branch(&repo(), "moa/other"), Ok(None));
    }

    #[test]
    fn fake_github_can_script_a_cross_repository_pull_request() {
        let fake = fake();
        let mut fork = view(9);
        fork.head_branch = "moa/fix".to_owned();
        fake.set_pull_request(&repo(), fork);
        // Without the mark the higher number wins.
        assert_eq!(fake.find_by_branch(&repo(), "moa/fix"), Ok(Some(9)));
        fake.set_cross_repository(&repo(), 9, true);
        assert_eq!(fake.find_by_branch(&repo(), "moa/fix"), Ok(Some(7)));
        assert_eq!(
            fake.view(&repo(), 9),
            Err(GitHubError::Failed("cross_repo"))
        );
        assert!(fake.view(&repo(), 7).is_ok());
        fake.set_cross_repository(&repo(), 7, true);
        assert_eq!(fake.find_by_branch(&repo(), "moa/fix"), Ok(None));
        fake.set_cross_repository(&repo(), 7, false);
        fake.set_cross_repository(&repo(), 9, false);
        assert_eq!(fake.find_by_branch(&repo(), "moa/fix"), Ok(Some(9)));
    }

    #[test]
    fn fake_github_merges_a_green_pull_request_on_the_bound_head() {
        let fake = fake();
        assert_eq!(fake.merge(&repo(), 7, HEAD, MergeMethod::Squash), Ok(()));
        let merged = fake.pull_request(&repo(), 7).unwrap();
        assert_eq!(merged.state, PrState::Merged);
        assert!(merged.merge_sha.is_some_and(|sha| sha.len() == 40));
        // A second merge of a merged pull request is refused by the host rule.
        assert_eq!(
            fake.merge(&repo(), 7, HEAD, MergeMethod::Squash),
            Err(GitHubError::NotMergeable)
        );
    }

    #[test]
    fn fake_github_refuses_a_merge_on_a_stale_head_or_red_checks() {
        let fake = fake();
        assert_eq!(
            fake.merge(&repo(), 7, MOVED, MergeMethod::Squash),
            Err(GitHubError::HeadMoved)
        );
        fake.set_checks(
            &repo(),
            7,
            vec![CheckRun {
                name: "build".to_owned(),
                state: CheckState::Pending,
            }],
        );
        assert_eq!(
            fake.merge(&repo(), 7, HEAD, MergeMethod::Squash),
            Err(GitHubError::NotMergeable)
        );
        fake.set_checks(&repo(), 7, Vec::new());
        assert_eq!(
            fake.merge(&repo(), 7, HEAD, MergeMethod::Squash),
            Err(GitHubError::NotMergeable)
        );
    }

    #[test]
    fn fake_github_head_moves_between_the_view_and_the_merge() {
        let fake = fake();
        fake.move_head_after_next_view(&repo(), 7, MOVED);
        let seen = fake.view(&repo(), 7).unwrap();
        assert_eq!(seen.head_sha, HEAD);
        assert_eq!(
            fake.merge(&repo(), 7, &seen.head_sha, MergeMethod::Squash),
            Err(GitHubError::HeadMoved)
        );
        assert_eq!(fake.view(&repo(), 7).unwrap().head_sha, MOVED);
    }

    #[test]
    fn fake_github_checks_turn_red_after_the_view() {
        let fake = fake();
        fake.turn_checks_red_after_next_view(&repo(), 7);
        let seen = fake.view(&repo(), 7).unwrap();
        assert_eq!(seen.checks[0].state, CheckState::Passed);
        assert_eq!(
            fake.merge(&repo(), 7, HEAD, MergeMethod::Squash),
            Err(GitHubError::NotMergeable)
        );
    }

    #[test]
    fn fake_github_a_lost_merge_reply_still_merges_once() {
        let fake = fake();
        fake.lose_next_merge_reply();
        assert_eq!(
            fake.merge(&repo(), 7, HEAD, MergeMethod::Squash),
            Err(GitHubError::Timeout)
        );
        assert_eq!(fake.view(&repo(), 7).unwrap().state, PrState::Merged);
        assert_eq!(fake.merge_count(), 1);
    }

    #[test]
    fn fake_github_scripted_failures_apply_once_in_order_per_method() {
        let fake = fake();
        fake.fail_next(Method::View, GitHubError::RateLimited);
        fake.fail_next(Method::View, GitHubError::Timeout);
        assert_eq!(fake.view(&repo(), 7), Err(GitHubError::RateLimited));
        assert_eq!(fake.view(&repo(), 7), Err(GitHubError::Timeout));
        assert!(fake.view(&repo(), 7).is_ok());
        fake.fail_next(Method::Merge, GitHubError::Failed("gh_failed"));
        assert_eq!(
            fake.merge(&repo(), 7, HEAD, MergeMethod::Squash),
            Err(GitHubError::Failed("gh_failed"))
        );
        // A failed merge changed nothing and was still counted.
        assert_eq!(fake.pull_request(&repo(), 7).unwrap().state, PrState::Open);
        assert_eq!(fake.merge_count(), 1);
    }

    #[test]
    fn fake_github_unknown_pull_request_is_not_found() {
        let fake = FakeGitHub::new();
        assert_eq!(fake.view(&repo(), 1), Err(GitHubError::NotFound));
        assert_eq!(
            fake.merge(&repo(), 1, HEAD, MergeMethod::Squash),
            Err(GitHubError::NotFound)
        );
    }
}
