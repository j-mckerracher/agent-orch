//! The `tasks.list` slimming trigger (DPES-1106).
//!
//! `tasks.list` sends every non-archived task in one reply, so the reply grows with the store. The
//! first read that finds the trigger's count writes one warning to `daemon.log`; `docs/tasks.md`
//! (Task list limits) says what it means.

use orchestrator_diagnostics::Diagnostics;
use std::sync::atomic::{AtomicBool, Ordering};

/// Non-archived tasks at which `tasks.list` is due for slimming.
const TASK_LIST_SLIMMING_TRIGGER: usize = 1_000;

/// Remembers whether the slimming warning was written in this daemon start.
#[derive(Default)]
pub(crate) struct SlimmingTrigger {
    written: AtomicBool,
}

impl SlimmingTrigger {
    /// Writes the warning the first time `count` reaches the trigger; later reads stay quiet.
    pub(crate) fn note(&self, diagnostics: &Diagnostics, count: usize) {
        if count >= TASK_LIST_SLIMMING_TRIGGER && !self.written.swap(true, Ordering::Relaxed) {
            diagnostics.warn(
                "tasks",
                "slimming_trigger_reached",
                &[
                    ("count", &count.to_string()),
                    ("threshold", &TASK_LIST_SLIMMING_TRIGGER.to_string()),
                    ("constant", "TASK_LIST_SLIMMING_TRIGGER"),
                    ("doc", "docs/tasks.md#task-list-limits"),
                ],
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The diagnostic lines written so far, parsed as JSON.
    fn written(diagnostics: &Diagnostics) -> Vec<serde_json::Value> {
        diagnostics
            .lines()
            .iter()
            .map(|line| serde_json::from_str(line).expect("a diagnostic line is JSON"))
            .collect()
    }

    #[test]
    fn stays_quiet_below_the_trigger() {
        let diagnostics = Diagnostics::memory();
        SlimmingTrigger::default().note(&diagnostics, TASK_LIST_SLIMMING_TRIGGER - 1);
        assert!(written(&diagnostics).is_empty());
    }

    #[test]
    fn writes_one_warning_when_the_count_crosses_the_trigger() {
        let diagnostics = Diagnostics::memory();
        let trigger = SlimmingTrigger::default();
        trigger.note(&diagnostics, TASK_LIST_SLIMMING_TRIGGER - 1);
        trigger.note(&diagnostics, TASK_LIST_SLIMMING_TRIGGER);
        trigger.note(&diagnostics, TASK_LIST_SLIMMING_TRIGGER + 25);
        let lines = written(&diagnostics);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0]["level"], "warn");
        assert_eq!(lines[0]["event"], "slimming_trigger_reached");
        assert_eq!(lines[0]["count"], "1000");
    }
}
