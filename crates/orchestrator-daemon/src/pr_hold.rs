//! Holds a pull request handoff at the point it would mutate (DPES-880, AC4 and AC9).
//!
//! A guard that stops a push or a create keeps the receipt where it is and records one short code on
//! it (`HandoffReceipt::hold_reason`, migration 0144): the reason it waits. The codes are fixed here,
//! so no token, URL, path or returned text can reach a receipt or an audit row. A held receipt is
//! retried on a later pass, and its hold clears once the guard passes.
//!
//! The lease of a worktree is the task whose workspace record is the newest one stored for its path:
//! a slot that another task leases gets a newer record. An in-place checkout is the user's own, so the
//! daemon never writes there. The host admission gate is the one a launch takes.

use orchestrator_core::records::Workspace;

/// The host gate did not admit this delivery, or the work it counts could not be read.
pub(super) const ADMISSION_DEFERRED: &str = "admission_deferred";
/// The worktree's newest workspace record belongs to another task, so the slot was leased again.
pub(super) const WORKTREE_REASSIGNED: &str = "worktree_reassigned";
/// No workspace record names the worktree, so nothing shows that it is this task's.
pub(super) const WORKTREE_UNKNOWN: &str = "worktree_unknown";
/// The checkout is the user's in-place checkout, which the daemon never writes to.
pub(super) const ATTENDED_CHECKOUT: &str = "attended_checkout";

/// The hold for a host gate verdict. `None` means the verdict could not be read, which holds too.
pub(super) fn admission(admitted: Option<bool>) -> Option<&'static str> {
    match admitted {
        Some(true) => None,
        Some(false) | None => Some(ADMISSION_DEFERRED),
    }
}

/// The hold for a worktree, given the newest workspace record stored for its path.
pub(super) fn lease(newest: Option<&Workspace>, task_id: &str) -> Option<&'static str> {
    match newest {
        Some(workspace) if workspace.task_id == task_id => None,
        Some(_) => Some(WORKTREE_REASSIGNED),
        None => Some(WORKTREE_UNKNOWN),
    }
}

/// The refusal for a checkout the user attends. An in-place checkout has no branch or base of its own.
pub(super) fn attended(workspace: &Workspace) -> Option<&'static str> {
    workspace.is_in_place().then_some(ATTENDED_CHECKOUT)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot_workspace(task_id: &str) -> Workspace {
        Workspace {
            id: format!("{task_id}-workspace-1"),
            task_id: task_id.to_owned(),
            path: "/slots/1".to_owned(),
            branch: format!("feat/{task_id}"),
            base_commit: "a".repeat(40),
        }
    }

    #[test]
    fn a_delivery_the_host_gate_admits_is_not_held() {
        assert_eq!(admission(Some(true)), None);
    }

    #[test]
    fn a_delivery_the_host_gate_defers_or_cannot_count_is_held_as_admission_deferred() {
        assert_eq!(admission(Some(false)), Some(ADMISSION_DEFERRED));
        assert_eq!(admission(None), Some(ADMISSION_DEFERRED));
    }

    #[test]
    fn a_worktree_whose_newest_record_is_this_tasks_is_not_held() {
        assert_eq!(lease(Some(&slot_workspace("cloud-1")), "cloud-1"), None);
    }

    #[test]
    fn a_worktree_leased_to_another_task_after_this_one_is_held_as_reassigned() {
        assert_eq!(
            lease(Some(&slot_workspace("cloud-2")), "cloud-1"),
            Some(WORKTREE_REASSIGNED)
        );
    }

    #[test]
    fn a_worktree_that_no_record_names_is_held_as_unknown() {
        assert_eq!(lease(None, "cloud-1"), Some(WORKTREE_UNKNOWN));
    }

    #[test]
    fn an_in_place_checkout_is_refused_as_attended_and_a_slot_checkout_is_not() {
        let in_place = Workspace::in_place(
            "cloud-1-workspace-1".to_owned(),
            "cloud-1".to_owned(),
            "/home/project".to_owned(),
        );
        assert_eq!(attended(&in_place), Some(ATTENDED_CHECKOUT));
        assert_eq!(attended(&slot_workspace("cloud-1")), None);
    }
}
