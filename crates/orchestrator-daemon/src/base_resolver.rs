//! The base commit a task is admitted on (DPES-763). Admission resolves it once and pins it in
//! the task's assignment. A launch branches from the pinned commit and never reads the branch
//! again, so a retry or relaunch keeps the base its decision was made on.

use std::path::Path;

use orchestrator_git::{is_safe_branch_name, Error as GitError, Repository};

/// Refusal for a task whose base commit cannot be selected at admission. It names no branch,
/// path or Git output: the caller reads it.
pub(crate) const BASE_UNSELECTABLE: &str = "The task's base commit cannot be selected. The project must be a git repository whose base branch, or HEAD when none is set, names a commit. Fix the repository or the base branch in the project defaults, then resubmit.";

/// Selects the commit a task branches from.
pub(crate) trait BaseResolver: Send + Sync {
    /// The full commit id that `base_branch` names in the project's repository, or that HEAD
    /// names when no base branch is set.
    fn resolve(&self, project_id: &str, base_branch: Option<&str>) -> Result<String, GitError>;
}

/// The refspec a project's base branch names: the branch under `refs/heads/`, so a tag of the
/// same name cannot decide the base, or HEAD when no base branch is set.
pub(crate) fn base_refspec(base_branch: Option<&str>) -> Result<String, GitError> {
    match base_branch {
        Some(branch) if is_safe_branch_name(branch) => Ok(format!("refs/heads/{branch}")),
        Some(branch) => Err(GitError::InvalidBaseRef {
            refspec: branch.to_owned(),
            detail: "not a safe branch name".to_owned(),
        }),
        None => Ok("HEAD".to_owned()),
    }
}

/// Reads the base from the project's own repository.
pub(crate) struct GitBaseResolver;

impl BaseResolver for GitBaseResolver {
    fn resolve(&self, project_id: &str, base_branch: Option<&str>) -> Result<String, GitError> {
        let repository = Repository::new(Path::new(project_id))?;
        repository.resolve_base_ref(&base_refspec(base_branch)?)
    }
}

#[cfg(test)]
use orchestrator_core::assignment_profile::{AssignmentProfile, TaskAssignment};
#[cfg(test)]
use orchestrator_core::contract::TaskContract;

/// The commit every test admission pins. It is a full id, so the assignment validates.
#[cfg(test)]
pub(crate) const FAKE_BASE_COMMIT: &str = "1111111111111111111111111111111111111111";

/// Every base resolves to [`FAKE_BASE_COMMIT`], so tests that admit tasks need no repository.
#[cfg(test)]
pub(crate) struct FakeBaseResolver;

#[cfg(test)]
impl FakeBaseResolver {
    pub(crate) fn new() -> Self {
        Self
    }
}

#[cfg(test)]
impl BaseResolver for FakeBaseResolver {
    fn resolve(&self, _project_id: &str, _base_branch: Option<&str>) -> Result<String, GitError> {
        Ok(FAKE_BASE_COMMIT.to_owned())
    }
}

/// The provisional Standard assignment a test admits `contract` under, on [`FAKE_BASE_COMMIT`].
#[cfg(test)]
pub(crate) fn test_assignment(contract: &TaskContract) -> TaskAssignment {
    TaskAssignment::provisional(AssignmentProfile::Standard, contract, FAKE_BASE_COMMIT)
        .expect("provisional standard assignment")
}
