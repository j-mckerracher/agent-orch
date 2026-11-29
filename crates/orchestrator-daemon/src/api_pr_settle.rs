//! Settles the pull request receipts an earlier attempt left in flight (DPES-880 S4).
//!
//! A receipt in `pr_pending` is committed before the push and the create (see `api_pr_create.rs`),
//! so a crash or a lost reply can leave it there with the remote branch pushed, the pull request
//! open, or neither. This pass runs on the landing thread before the executor: on startup, and on
//! each tick. It reads the host and the remote. It never pushes and never creates. It moves a
//! receipt only to `pr_opened` (the pull request is on the host at the candidate), to `failed` (with
//! a reason), or back to `adopted` when nothing reached the host as a pull request (migration
//! 0100). It mirrors `settle_attempt` in `api_landing.rs`.
//!
//! For each receipt, in order:
//!
//! 1. The pull request on the receipt's branch is found by branch. `find_by_branch` answers in any
//!    state, so a closed pull request on the branch is found too.
//! 2. A pull request found is viewed. At the candidate head, on the receipt's branch, into the
//!    project's base branch, at its own page, its facts are recorded (`pr_opened`). At another head
//!    the receipt fails with `pr_head_mismatch`. Any other difference fails it with
//!    `readback_mismatch`.
//! 3. No pull request found: the remote branch is read. At another commit the receipt fails with
//!    `branch_exists`, the refusal the executor gives the same state. Absent, or at the candidate,
//!    the receipt returns to `adopted`. The executor then claims it again, and its push is a no-op
//!    when the branch is already at the candidate.
//! 4. A failed host or remote read leaves the receipt as it is and stops the pass. The next tick
//!    retries. Receipts are read a page at a time (`HANDOFF_PAGE_SIZE`), in rowid order.

use std::path::Path;

use orchestrator_git::branch_push;
use orchestrator_git::github::RepoRef;
use orchestrator_git::Repository;
use orchestrator_store::{
    HandoffPullRequest, HandoffReceipt, HandoffState, Store, HANDOFF_PAGE_SIZE,
};

use super::DaemonApi;

const LOG: &str = "pr_settle";

/// Whether the pass goes on to the next receipt, or stops until the next tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Next,
    Stop,
}

impl DaemonApi {
    /// One settle pass over the `pr_pending` receipts. See the module documentation.
    pub(super) fn settle_pull_request_receipts(&self) {
        let mut after = 0;
        loop {
            let page = match self
                .store
                .handoff_receipt_page(HandoffState::PrPending, after)
            {
                Ok(page) => page,
                Err(_) => {
                    self.config
                        .diagnostics
                        .warn(LOG, "pr_settle_list_failed", &[]);
                    return;
                }
            };
            for (_, receipt) in &page {
                if self.settle_receipt(receipt) == Step::Stop {
                    return;
                }
            }
            match page.last() {
                Some((rowid, _)) if page.len() == HANDOFF_PAGE_SIZE => after = *rowid,
                _ => return,
            }
        }
    }

    /// Settles one receipt by reading the host and the remote. Never pushes or creates.
    fn settle_receipt(&self, receipt: &HandoffReceipt) -> Step {
        let binding = &receipt.binding;
        let Ok(task) = self.store.get(&binding.task_id) else {
            return Step::Stop;
        };
        let project = task.contract.project_id.as_str();
        let Ok(remote) = self.repo_for_project(project) else {
            return Step::Stop;
        };
        let Ok(target) = self.base_branch(project) else {
            return Step::Stop;
        };
        let Ok(repository) = Repository::new(Path::new(project)) else {
            return Step::Stop;
        };
        match self.github.find_by_branch(&remote, &binding.branch) {
            Ok(Some(number)) => self.settle_found(receipt, &remote, &target, number),
            Ok(None) => self.settle_absent(receipt, &repository),
            Err(_) => Step::Stop,
        }
    }

    /// A pull request is on the branch: the receipt settles by its head, branch, base and page.
    fn settle_found(
        &self,
        receipt: &HandoffReceipt,
        remote: &RepoRef,
        target: &str,
        number: u64,
    ) -> Step {
        let binding = &receipt.binding;
        let Ok(view) = self.github.view(remote, number) else {
            return Step::Stop;
        };
        if view.head_sha != binding.candidate_sha {
            return self.fail_receipt(receipt, "pr_head_mismatch");
        }
        let page = format!("https://github.com/{remote}/pull/{}", view.number);
        let Ok(pr_number) = u32::try_from(view.number) else {
            return self.fail_receipt(receipt, "readback_mismatch");
        };
        if view.head_branch != binding.branch
            || view.base_branch != target
            || !view.url.eq_ignore_ascii_case(&page)
        {
            return self.fail_receipt(receipt, "readback_mismatch");
        }
        let facts = HandoffPullRequest {
            number: pr_number,
            url: view.url,
            repository: remote.to_string(),
            base_branch: target.to_owned(),
            pushed_sha: binding.candidate_sha.clone(),
        };
        match self.store.settle_handoff_pr_opened(
            &binding.task_id,
            &binding.run_id,
            binding.attempt,
            &facts,
        ) {
            Ok(_) => Step::Next,
            Err(_) => Step::Stop,
        }
    }

    /// No pull request is on the branch: the remote branch decides. At another commit it is
    /// refused. Absent, or at the candidate, nothing reached the host as a pull request, so the
    /// receipt goes back to `adopted` for the executor to claim again.
    fn settle_absent(&self, receipt: &HandoffReceipt, repository: &Repository) -> Step {
        let binding = &receipt.binding;
        match branch_push::remote_head(repository, "origin", &binding.branch) {
            Err(_) => Step::Stop,
            Ok(Some(head)) if head != binding.candidate_sha => {
                self.fail_receipt(receipt, "branch_exists")
            }
            Ok(_) => self.return_to_adopted(receipt),
        }
    }

    /// Moves a receipt from `pr_pending` back to `adopted` (migration 0100). A failed write stops
    /// the pass; the next tick retries.
    fn return_to_adopted(&self, receipt: &HandoffReceipt) -> Step {
        let binding = &receipt.binding;
        match self.store.advance_handoff_receipt(
            &binding.task_id,
            &binding.run_id,
            binding.attempt,
            HandoffState::Adopted,
            None,
        ) {
            Ok(_) => Step::Next,
            Err(_) => Step::Stop,
        }
    }

    /// Ends the receipt `failed` with `reason`. A failed write stops the pass; the next tick retries.
    fn fail_receipt(&self, receipt: &HandoffReceipt, reason: &'static str) -> Step {
        let binding = &receipt.binding;
        self.config.diagnostics.warn(
            LOG,
            "pr_receipt_failed",
            &[("task_id", &binding.task_id), ("reason", reason)],
        );
        match self.store.advance_handoff_receipt(
            &binding.task_id,
            &binding.run_id,
            binding.attempt,
            HandoffState::Failed,
            Some(reason),
        ) {
            Ok(_) => Step::Next,
            Err(_) => Step::Stop,
        }
    }
}
