//! System-Git validation, task worktree creation, and delivery.
//! (docs/technical-implementation-plan.md section 8).
//!
//! Each implementation task runs in its own worktree from a resolved base
//! commit. Delivery never checks out, merges, or deletes a branch or worktree. The one deletion
//! is `branch_push::delete_merged_branch`, which removes a worker's own branch once its pull
//! request has merged and the branch still points at the merged head.
//! Report-only delivery leaves no lasting repository changes. Local-review
//! delivery creates only refs under `refs/heads/orchestrator/review/`.
//! Destination locks remove only lock files created by this process.
//! Caller callbacks revalidate approval and verification state and persist
//! delivery outcomes. A task worktree is source isolation, not a security
//! sandbox.
//!
//! Updated: 2026-11-25T21:12:03Z.

pub mod branch_prefix;
pub mod branch_push;
pub mod commit_trailers;
pub mod delivery;
pub mod delivery_reconcile;
pub mod env_policy;
mod error;
pub mod fleet_forge;
mod git;
mod git_path;
pub mod github;
pub mod github_fake;
pub mod maintenance;
pub mod pr_evidence;
pub mod process;
pub mod reconcile;
mod repository;
mod review;
#[cfg(test)]
mod test_support;
mod treehouse;
pub mod verification;
mod worktree;

pub use branch_prefix::{
    is_safe_branch_name, BranchPrefix, BRANCH_PREFIX_FILE, DEFAULT_BRANCH_PREFIX,
    MAX_BRANCH_NAME_LEN, MAX_BRANCH_PREFIX_LEN,
};
pub use error::Error;
pub use git::{
    slot_git_command, GitGuard, AGENT_EMAIL, AGENT_NAME, TASK_GIT_GUARD_ENV,
    TASK_GIT_PUSH_GUARD_ENV,
};
pub use repository::Repository;
pub use review::ReviewGuard;
pub use treehouse::{Released, SlotStatus, Treehouse, TreehouseSlotStatus};
pub use worktree::{
    create_task_worktree, release_review_worktree, release_task_worktree, reopen_review_worktree,
    reopen_task_worktree, reset_slot_to, slot_attached_to, slot_git_dirs, SlotDirs, TaskWorktree,
};
