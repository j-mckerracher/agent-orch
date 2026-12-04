//! The split nudge's quiet state (DPES-1108, step I4).
//!
//! A top-level workstream whose open tasks outgrow its task view gets one line in its snapshot that
//! suggests a sub-workstream. The line is text, never a wake, so it starts no turn. A turn that was
//! shown the line and completes without splitting holds it quiet until its open tasks grow by
//! [`REOPEN_AFTER_OPEN_TASKS`] or an hour passes. The state is daemon memory, so a restart shows the
//! line again.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

use orchestrator_core::orchestrator_action::ActionKind;
use orchestrator_store::TurnBlock;

/// Open tasks past the count a quiet turn saw that bring the line back.
const REOPEN_AFTER_OPEN_TASKS: usize = 5;
/// How long a held line stays quiet when its open tasks do not grow, in milliseconds.
const QUIET_MS: u64 = 60 * 60 * 1000;

/// What the line last did for one top-level workstream.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Nudge {
    /// The newest snapshot taken for turn `turn` showed the line at `open` open tasks. Only that turn
    /// settles it: a turn that completes after a newer snapshot was shown the line must not change the
    /// newer state.
    Shown { turn: String, open: usize },
    /// A turn that was shown the line completed without a split. The line stays back until the open
    /// tasks reach `open` plus [`REOPEN_AFTER_OPEN_TASKS`], or [`QUIET_MS`] passes after `since_ms`.
    Quiet { open: usize, since_ms: u64 },
}

/// Each top-level workstream's split nudge state.
#[derive(Debug, Default)]
pub(crate) struct SplitNudges {
    by_workstream: Mutex<HashMap<String, Nudge>>,
}

impl SplitNudges {
    /// Whether the line is held back for `workstream` with `open` open tasks at `now_ms`.
    pub(crate) fn is_quiet(&self, workstream: &str, open: usize, now_ms: u64) -> bool {
        matches!(
            self.entries().get(workstream),
            Some(&Nudge::Quiet { open: quiet_open, since_ms })
                if open < quiet_open + REOPEN_AFTER_OPEN_TASKS
                    && now_ms.saturating_sub(since_ms) < QUIET_MS
        )
    }

    /// Records what the snapshot taken for `turn` showed of `workstream`: the line at `shown` open
    /// tasks, or none. A snapshot that shows none drops a line an earlier turn was shown, and leaves a
    /// held one as it was.
    pub(crate) fn record_snapshot(&self, workstream: &str, turn: &str, shown: Option<usize>) {
        let mut entries = self.entries();
        match shown {
            Some(open) => {
                entries.insert(
                    workstream.to_owned(),
                    Nudge::Shown {
                        turn: turn.to_owned(),
                        open,
                    },
                );
            }
            None if matches!(entries.get(workstream), Some(Nudge::Shown { .. })) => {
                entries.remove(workstream);
            }
            None => {}
        }
    }

    /// Settles the completed `turn` of `workstream`, if the line was last shown to that turn. A turn
    /// that proposed a sub-workstream drops the line. One that did not holds it quiet from the open
    /// count it was shown at.
    pub(crate) fn settle(&self, workstream: &str, turn: &str, proposed_split: bool, now_ms: u64) {
        let mut entries = self.entries();
        let open = match entries.get(workstream) {
            Some(Nudge::Shown {
                turn: shown_to,
                open,
            }) if shown_to == turn => *open,
            _ => return,
        };
        if proposed_split {
            entries.remove(workstream);
        } else {
            entries.insert(
                workstream.to_owned(),
                Nudge::Quiet {
                    open,
                    since_ms: now_ms,
                },
            );
        }
    }

    fn entries(&self) -> MutexGuard<'_, HashMap<String, Nudge>> {
        self.by_workstream
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }
}

/// Whether a completed turn's block proposed a sub-workstream: a `workstream.create` action.
pub(crate) fn proposes_split(block: &TurnBlock) -> bool {
    matches!(
        block,
        TurnBlock::Accepted(parsed)
            if parsed
                .actions()
                .iter()
                .any(|action| action.kind() == ActionKind::WorkstreamCreate)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const START_MS: u64 = 1_000_000;
    const TURN: &str = "turn-1";

    #[test]
    fn a_turn_that_completes_without_a_split_holds_the_line_until_five_more_open_tasks() {
        let nudges = SplitNudges::default();
        nudges.record_snapshot("ws", TURN, Some(11));
        nudges.settle("ws", TURN, false, START_MS);
        assert!(nudges.is_quiet("ws", 11, START_MS));
        assert!(nudges.is_quiet("ws", 15, START_MS));
        assert!(!nudges.is_quiet("ws", 16, START_MS));
    }

    #[test]
    fn a_held_line_comes_back_an_hour_after_the_turn_that_declined_it() {
        let nudges = SplitNudges::default();
        nudges.record_snapshot("ws", TURN, Some(11));
        nudges.settle("ws", TURN, false, START_MS);
        assert!(nudges.is_quiet("ws", 11, START_MS + QUIET_MS - 1));
        assert!(!nudges.is_quiet("ws", 11, START_MS + QUIET_MS));
    }

    #[test]
    fn a_turn_that_proposed_a_split_does_not_hold_the_line() {
        let nudges = SplitNudges::default();
        nudges.record_snapshot("ws", TURN, Some(11));
        nudges.settle("ws", TURN, true, START_MS);
        assert!(!nudges.is_quiet("ws", 11, START_MS));
    }

    #[test]
    fn a_turn_that_was_never_shown_the_line_does_not_hold_it() {
        let nudges = SplitNudges::default();
        nudges.record_snapshot("ws", TURN, None);
        nudges.settle("ws", TURN, false, START_MS);
        assert!(!nudges.is_quiet("ws", 11, START_MS));
    }

    #[test]
    fn a_snapshot_that_shows_no_line_forgets_a_turn_that_was_shown_one() {
        let nudges = SplitNudges::default();
        nudges.record_snapshot("ws", TURN, Some(11));
        nudges.record_snapshot("ws", TURN, None);
        nudges.settle("ws", TURN, false, START_MS);
        assert!(!nudges.is_quiet("ws", 11, START_MS));
    }

    #[test]
    fn a_turn_that_completes_after_a_newer_turn_was_shown_the_line_leaves_the_newer_turn_alone() {
        let nudges = SplitNudges::default();
        nudges.record_snapshot("ws", "older", Some(11));
        nudges.record_snapshot("ws", "newer", Some(11));
        nudges.settle("ws", "older", false, START_MS);
        assert!(!nudges.is_quiet("ws", 11, START_MS));
        nudges.settle("ws", "newer", false, START_MS);
        assert!(nudges.is_quiet("ws", 11, START_MS));
    }

    #[test]
    fn a_held_line_for_one_workstream_leaves_another_unheld() {
        let nudges = SplitNudges::default();
        nudges.record_snapshot("ws-a", TURN, Some(11));
        nudges.settle("ws-a", TURN, false, START_MS);
        assert!(!nudges.is_quiet("ws-b", 11, START_MS));
    }
}
