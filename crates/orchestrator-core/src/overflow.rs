//! Pure overflow decision: which tasks the admission gate deferred may run on
//! cloud capacity instead of waiting for this machine.
//!
//! Rules a caller can rely on:
//!
//! * Only the four causes in [`OverflowCause`] can overflow. The caller passes
//!   every plan rejection in `rejections`, whatever its reason: scheduler global
//!   and project caps, load gate closures, dependencies, approval and others. A
//!   task with a plan rejection never overflows, and the pass counts as clear for
//!   its clock. Load gate closures are plan rejections, so they never overflow.
//! * A task the admission gate did not defer is never a candidate. That covers
//!   admitted tasks and unknown metrics. Unknown never overflows.
//! * A task overflows once its hold has lasted at least [`OverflowAfter`],
//!   inclusive. The clock starts on the first pass of a hold.
//! * A clock resets only after [`CLEAR_PASSES_TO_RESET`] consecutive passes
//!   without a hold. One pass is a flap.
//! * Candidates never exceed `room` and follow the scheduler's plan order. The
//!   function has no I/O and reads no clock. It mutates only the [`HeldClocks`]
//!   it is given.
//! * Call it once per scheduling pass, including passes with no deferrals. Resets
//!   count passes, not elapsed time.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use crate::scheduler::TaskRejection;

/// Wait used when the user has not set one.
pub const DEFAULT_OVERFLOW_AFTER: Duration = Duration::from_secs(120);
/// Shortest wait a user may set.
pub const MIN_OVERFLOW_AFTER: Duration = Duration::from_secs(30);
/// Consecutive passes without a hold that reset a dwell clock.
pub const CLEAR_PASSES_TO_RESET: u8 = 2;

/// Why the admission gate held a task. The wire names match the host metrics
/// reason codes, which this crate cannot depend on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverflowCause {
    CpuOverThreshold,
    MemoryOverThreshold,
    DiskOverThreshold,
    RunningAgentsAtLimit,
}

impl OverflowCause {
    /// Stable wire name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CpuOverThreshold => "cpu_over_threshold",
            Self::MemoryOverThreshold => "memory_over_threshold",
            Self::DiskOverThreshold => "disk_over_threshold",
            Self::RunningAgentsAtLimit => "running_agents_at_limit",
        }
    }
}

/// The reading behind a hold. `observed` and `limit` are percents for CPU,
/// memory and disk, and counts for running agents.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MachineHold {
    pub cause: OverflowCause,
    pub observed: f64,
    pub limit: f64,
}

/// Facts that keep a task on this machine whatever its hold.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TaskFacts {
    pub forced_local: bool,
    pub overflow_ineligible: bool,
    pub waiting: bool,
    pub investigate: bool,
    pub local_only: bool,
}

impl TaskFacts {
    /// True only when no fact keeps the task local.
    pub fn may_overflow(self) -> bool {
        !self.forced_local
            && !self.overflow_ineligible
            && !self.waiting
            && !self.investigate
            && !self.local_only
    }
}

/// A task the admission gate deferred this pass, with the hold that deferred it.
#[derive(Clone, Copy, Debug)]
pub struct Deferral<'a> {
    pub task_id: &'a str,
    pub hold: MachineHold,
    pub facts: TaskFacts,
}

/// How long a hold must last before its task may overflow. Never below
/// [`MIN_OVERFLOW_AFTER`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OverflowAfter(Duration);

impl OverflowAfter {
    pub fn new(after: Duration) -> Result<Self, OverflowAfterTooShort> {
        if after < MIN_OVERFLOW_AFTER {
            return Err(OverflowAfterTooShort {
                minimum: MIN_OVERFLOW_AFTER,
            });
        }
        Ok(Self(after))
    }

    pub const fn get(self) -> Duration {
        self.0
    }
}

impl Default for OverflowAfter {
    fn default() -> Self {
        Self(DEFAULT_OVERFLOW_AFTER)
    }
}

/// The requested wait was below [`MIN_OVERFLOW_AFTER`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OverflowAfterTooShort {
    pub minimum: Duration,
}

impl std::fmt::Display for OverflowAfterTooShort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "overflow wait must be at least {} seconds",
            self.minimum.as_secs()
        )
    }
}

impl std::error::Error for OverflowAfterTooShort {}

/// Overflow switches and the wait before a held task may overflow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OverflowSettings {
    pub daemon_enabled: bool,
    /// The project's overflow setting and its cloud execution grant, both on.
    pub project_enabled: bool,
    pub overflow_after: OverflowAfter,
}

impl OverflowSettings {
    fn enabled(self) -> bool {
        self.daemon_enabled && self.project_enabled
    }
}

/// Dwell clocks for held tasks, owned by the daemon across passes. A new value
/// is empty, so a restart starts every dwell again: the conservative outcome.
#[derive(Debug, Default)]
pub struct HeldClocks(BTreeMap<String, Dwell>);

/// A hold's clock. `Clearing` is a dwell that has missed passes but has not
/// reset yet, so one flap keeps its original start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dwell {
    Held { since: Instant },
    Clearing { since: Instant, passes: u8 },
}

impl Dwell {
    /// Returns false when the clock has reset and must be dropped.
    fn pass_without_hold(&mut self) -> bool {
        let (since, passes) = match *self {
            Self::Held { since } => (since, 0),
            Self::Clearing { since, passes } => (since, passes),
        };
        let passes = passes + 1;
        if passes >= CLEAR_PASSES_TO_RESET {
            return false;
        }
        *self = Self::Clearing { since, passes };
        true
    }

    /// Resumes the clock on a hold and returns its original start.
    fn resume(&mut self) -> Instant {
        let since = match *self {
            Self::Held { since } | Self::Clearing { since, .. } => since,
        };
        *self = Self::Held { since };
        since
    }
}

/// One scheduling pass.
#[derive(Clone, Copy, Debug)]
pub struct OverflowPass<'a> {
    pub now: Instant,
    /// Admission-deferred tasks this pass, in scheduler plan order. Each task id
    /// appears at most once.
    pub deferred: &'a [Deferral<'a>],
    /// The scheduler's plan rejections this pass, whatever their reason.
    pub rejections: &'a [TaskRejection],
    pub settings: OverflowSettings,
    /// Free cloud run slots: the most candidates this pass may return.
    pub room: usize,
}

/// A held task whose hold has lasted long enough to overflow.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OverflowCandidate<'a> {
    pub task_id: &'a str,
    pub hold: MachineHold,
    pub held_for: Duration,
}

/// Advances every held clock by one pass and returns the candidates in plan
/// order, at most `pass.room` of them. Clocks advance whether or not overflow
/// is on, so enabling it never restarts a dwell that already ran.
pub fn overflow_candidates<'a>(
    clocks: &mut HeldClocks,
    pass: OverflowPass<'a>,
) -> Vec<OverflowCandidate<'a>> {
    let dwells = &mut clocks.0;
    let rejected: BTreeSet<&str> = pass
        .rejections
        .iter()
        .map(|rejection| rejection.task_id.as_str())
        .collect();
    let held: Vec<&Deferral<'a>> = pass
        .deferred
        .iter()
        .filter(|entry| !rejected.contains(entry.task_id))
        .collect();
    let held_ids: BTreeSet<&str> = held.iter().map(|entry| entry.task_id).collect();
    dwells.retain(|task, dwell| held_ids.contains(task.as_str()) || dwell.pass_without_hold());

    let mut starts = Vec::with_capacity(held.len());
    for entry in held {
        let since = match dwells.get_mut(entry.task_id) {
            Some(dwell) => dwell.resume(),
            None => {
                dwells.insert(entry.task_id.to_owned(), Dwell::Held { since: pass.now });
                pass.now
            }
        };
        starts.push((entry, since));
    }

    if !pass.settings.enabled() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(pass.room.min(starts.len()));
    for (entry, since) in starts {
        if out.len() == pass.room {
            break;
        }
        if !entry.facts.may_overflow() {
            continue;
        }
        let held_for = pass.now.saturating_duration_since(since);
        if held_for < pass.settings.overflow_after.get() {
            continue;
        }
        out.push(OverflowCandidate {
            task_id: entry.task_id,
            hold: entry.hold,
            held_for,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::load_gate::{LoadHold, LoadMeter};
    use crate::scheduler::RejectionReason;

    fn settings() -> OverflowSettings {
        OverflowSettings {
            daemon_enabled: true,
            project_enabled: true,
            overflow_after: OverflowAfter::default(),
        }
    }

    fn held(task_id: &str, cause: OverflowCause) -> Deferral<'_> {
        let (observed, limit) = match cause {
            OverflowCause::CpuOverThreshold => (96.0, 90.0),
            OverflowCause::MemoryOverThreshold => (91.0, 85.0),
            OverflowCause::DiskOverThreshold => (95.0, 90.0),
            OverflowCause::RunningAgentsAtLimit => (4.0, 4.0),
        };
        Deferral {
            task_id,
            hold: MachineHold {
                cause,
                observed,
                limit,
            },
            facts: TaskFacts::default(),
        }
    }

    fn pass<'a>(
        now: Instant,
        deferred: &'a [Deferral<'a>],
        rejections: &'a [TaskRejection],
    ) -> OverflowPass<'a> {
        OverflowPass {
            now,
            deferred,
            rejections,
            settings: settings(),
            room: usize::MAX,
        }
    }

    fn ids<'a>(candidates: &[OverflowCandidate<'a>]) -> Vec<&'a str> {
        candidates
            .iter()
            .map(|candidate| candidate.task_id)
            .collect()
    }

    #[test]
    fn cpu_hold_overflows_once_the_dwell_has_elapsed() {
        let t0 = Instant::now();
        let t120 = t0 + Duration::from_secs(120);
        let deferred = [held("task-a", OverflowCause::CpuOverThreshold)];
        let mut clocks = HeldClocks::default();
        overflow_candidates(&mut clocks, pass(t0, &deferred, &[]));
        let out = overflow_candidates(&mut clocks, pass(t120, &deferred, &[]));
        let expected = OverflowCandidate {
            task_id: "task-a",
            hold: MachineHold {
                cause: OverflowCause::CpuOverThreshold,
                observed: 96.0,
                limit: 90.0,
            },
            held_for: Duration::from_secs(120),
        };
        assert_eq!(out, [expected]);
    }

    #[test]
    fn memory_hold_overflows_once_the_dwell_has_elapsed() {
        let t0 = Instant::now();
        let t120 = t0 + Duration::from_secs(120);
        let deferred = [held("task-a", OverflowCause::MemoryOverThreshold)];
        let mut clocks = HeldClocks::default();
        overflow_candidates(&mut clocks, pass(t0, &deferred, &[]));
        let out = overflow_candidates(&mut clocks, pass(t120, &deferred, &[]));
        let expected = OverflowCandidate {
            task_id: "task-a",
            hold: MachineHold {
                cause: OverflowCause::MemoryOverThreshold,
                observed: 91.0,
                limit: 85.0,
            },
            held_for: Duration::from_secs(120),
        };
        assert_eq!(out, [expected]);
    }

    #[test]
    fn disk_hold_overflows_once_the_dwell_has_elapsed() {
        let t0 = Instant::now();
        let t120 = t0 + Duration::from_secs(120);
        let deferred = [held("task-a", OverflowCause::DiskOverThreshold)];
        let mut clocks = HeldClocks::default();
        overflow_candidates(&mut clocks, pass(t0, &deferred, &[]));
        let out = overflow_candidates(&mut clocks, pass(t120, &deferred, &[]));
        let expected = OverflowCandidate {
            task_id: "task-a",
            hold: MachineHold {
                cause: OverflowCause::DiskOverThreshold,
                observed: 95.0,
                limit: 90.0,
            },
            held_for: Duration::from_secs(120),
        };
        assert_eq!(out, [expected]);
    }

    #[test]
    fn running_agents_hold_overflows_once_the_dwell_has_elapsed() {
        let t0 = Instant::now();
        let t120 = t0 + Duration::from_secs(120);
        let deferred = [held("task-a", OverflowCause::RunningAgentsAtLimit)];
        let mut clocks = HeldClocks::default();
        overflow_candidates(&mut clocks, pass(t0, &deferred, &[]));
        let out = overflow_candidates(&mut clocks, pass(t120, &deferred, &[]));
        let expected = OverflowCandidate {
            task_id: "task-a",
            hold: MachineHold {
                cause: OverflowCause::RunningAgentsAtLimit,
                observed: 4.0,
                limit: 4.0,
            },
            held_for: Duration::from_secs(120),
        };
        assert_eq!(out, [expected]);
    }

    #[test]
    fn daemon_switch_off_keeps_every_held_task_local() {
        let t0 = Instant::now();
        let t120 = t0 + Duration::from_secs(120);
        let off = OverflowSettings {
            daemon_enabled: false,
            ..settings()
        };
        for cause in [
            OverflowCause::CpuOverThreshold,
            OverflowCause::MemoryOverThreshold,
            OverflowCause::DiskOverThreshold,
            OverflowCause::RunningAgentsAtLimit,
        ] {
            let deferred = [held("task-a", cause)];
            let mut clocks = HeldClocks::default();
            overflow_candidates(&mut clocks, pass(t0, &deferred, &[]));
            let switched_off = OverflowPass {
                settings: off,
                ..pass(t120, &deferred, &[])
            };
            assert!(overflow_candidates(&mut clocks, switched_off).is_empty());
            let out = overflow_candidates(&mut clocks, pass(t120, &deferred, &[]));
            assert_eq!(ids(&out), ["task-a"]);
        }
    }

    #[test]
    fn project_switch_off_keeps_every_held_task_local() {
        let t0 = Instant::now();
        let t120 = t0 + Duration::from_secs(120);
        let off = OverflowSettings {
            project_enabled: false,
            ..settings()
        };
        for cause in [
            OverflowCause::CpuOverThreshold,
            OverflowCause::MemoryOverThreshold,
            OverflowCause::DiskOverThreshold,
            OverflowCause::RunningAgentsAtLimit,
        ] {
            let deferred = [held("task-a", cause)];
            let mut clocks = HeldClocks::default();
            overflow_candidates(&mut clocks, pass(t0, &deferred, &[]));
            let switched_off = OverflowPass {
                settings: off,
                ..pass(t120, &deferred, &[])
            };
            assert!(overflow_candidates(&mut clocks, switched_off).is_empty());
            let out = overflow_candidates(&mut clocks, pass(t120, &deferred, &[]));
            assert_eq!(ids(&out), ["task-a"]);
        }
    }

    #[test]
    fn a_task_the_admission_gate_did_not_defer_never_overflows() {
        let t0 = Instant::now();
        let t130 = t0 + Duration::from_secs(130);
        let both = [
            held("task-a", OverflowCause::CpuOverThreshold),
            held("task-b", OverflowCause::CpuOverThreshold),
        ];
        let only_b = [held("task-b", OverflowCause::CpuOverThreshold)];
        let mut clocks = HeldClocks::default();
        overflow_candidates(&mut clocks, pass(t0, &both, &[]));
        let out = overflow_candidates(&mut clocks, pass(t130, &only_b, &[]));
        assert_eq!(ids(&out), ["task-b"]);
    }

    #[test]
    fn dwell_boundary_is_inclusive_at_overflow_after() {
        let t0 = Instant::now();
        let just_before = t0 + Duration::from_millis(119_999);
        let t120 = t0 + Duration::from_secs(120);
        let deferred = [held("task-a", OverflowCause::CpuOverThreshold)];
        let mut clocks = HeldClocks::default();
        overflow_candidates(&mut clocks, pass(t0, &deferred, &[]));
        let early = overflow_candidates(&mut clocks, pass(just_before, &deferred, &[]));
        assert!(early.is_empty());
        let out = overflow_candidates(&mut clocks, pass(t120, &deferred, &[]));
        assert_eq!(ids(&out), ["task-a"]);
        assert_eq!(out[0].held_for, Duration::from_secs(120));
    }

    #[test]
    fn one_pass_without_a_hold_does_not_reset_the_dwell() {
        let t0 = Instant::now();
        let t60 = t0 + Duration::from_secs(60);
        let t120 = t0 + Duration::from_secs(120);
        let deferred = [held("task-a", OverflowCause::CpuOverThreshold)];
        let mut clocks = HeldClocks::default();
        overflow_candidates(&mut clocks, pass(t0, &deferred, &[]));
        overflow_candidates(&mut clocks, pass(t60, &[], &[]));
        let out = overflow_candidates(&mut clocks, pass(t120, &deferred, &[]));
        assert_eq!(ids(&out), ["task-a"]);
        assert_eq!(out[0].held_for, Duration::from_secs(120));
    }

    #[test]
    fn two_passes_without_a_hold_reset_the_dwell() {
        let t0 = Instant::now();
        let t10 = t0 + Duration::from_secs(10);
        let t20 = t0 + Duration::from_secs(20);
        let t130 = t0 + Duration::from_secs(130);
        let t250 = t0 + Duration::from_secs(250);
        let deferred = [held("task-a", OverflowCause::CpuOverThreshold)];
        let mut clocks = HeldClocks::default();
        overflow_candidates(&mut clocks, pass(t0, &deferred, &[]));
        overflow_candidates(&mut clocks, pass(t10, &[], &[]));
        overflow_candidates(&mut clocks, pass(t20, &[], &[]));
        let restarted = overflow_candidates(&mut clocks, pass(t130, &deferred, &[]));
        assert!(restarted.is_empty());
        let out = overflow_candidates(&mut clocks, pass(t250, &deferred, &[]));
        assert_eq!(ids(&out), ["task-a"]);
        assert_eq!(out[0].held_for, Duration::from_secs(120));
    }

    #[test]
    fn clear_passes_must_be_consecutive_to_reset_the_dwell() {
        let t0 = Instant::now();
        let t10 = t0 + Duration::from_secs(10);
        let t20 = t0 + Duration::from_secs(20);
        let t30 = t0 + Duration::from_secs(30);
        let t130 = t0 + Duration::from_secs(130);
        let deferred = [held("task-a", OverflowCause::CpuOverThreshold)];
        let mut clocks = HeldClocks::default();
        overflow_candidates(&mut clocks, pass(t0, &deferred, &[]));
        overflow_candidates(&mut clocks, pass(t10, &[], &[]));
        overflow_candidates(&mut clocks, pass(t20, &deferred, &[]));
        overflow_candidates(&mut clocks, pass(t30, &[], &[]));
        let out = overflow_candidates(&mut clocks, pass(t130, &deferred, &[]));
        assert_eq!(ids(&out), ["task-a"]);
        assert_eq!(out[0].held_for, Duration::from_secs(130));
    }

    #[test]
    fn tasks_marked_local_by_their_facts_never_overflow() {
        let t0 = Instant::now();
        let t120 = t0 + Duration::from_secs(120);
        for facts in [
            TaskFacts {
                forced_local: true,
                ..TaskFacts::default()
            },
            TaskFacts {
                overflow_ineligible: true,
                ..TaskFacts::default()
            },
            TaskFacts {
                waiting: true,
                ..TaskFacts::default()
            },
            TaskFacts {
                investigate: true,
                ..TaskFacts::default()
            },
            TaskFacts {
                local_only: true,
                ..TaskFacts::default()
            },
        ] {
            let deferred = [Deferral {
                facts,
                ..held("task-a", OverflowCause::CpuOverThreshold)
            }];
            let mut clocks = HeldClocks::default();
            overflow_candidates(&mut clocks, pass(t0, &deferred, &[]));
            let out = overflow_candidates(&mut clocks, pass(t120, &deferred, &[]));
            assert!(out.is_empty());
        }
        let deferred = [held("task-a", OverflowCause::CpuOverThreshold)];
        let mut clocks = HeldClocks::default();
        overflow_candidates(&mut clocks, pass(t0, &deferred, &[]));
        let out = overflow_candidates(&mut clocks, pass(t120, &deferred, &[]));
        assert_eq!(ids(&out), ["task-a"]);
    }

    #[test]
    fn every_plan_rejection_keeps_a_task_local() {
        let t0 = Instant::now();
        let t120 = t0 + Duration::from_secs(120);
        let deferred = [held("task-a", OverflowCause::CpuOverThreshold)];
        for reason in [
            RejectionReason::GlobalLimitReached,
            RejectionReason::ProjectLimitReached,
            RejectionReason::Unauthorized,
            RejectionReason::AwaitingDecision,
            RejectionReason::WorkstreamSuspended,
            RejectionReason::DependencyNotSucceeded {
                dependency_id: "task-dep".to_owned(),
            },
        ] {
            let rejections = [TaskRejection {
                task_id: "task-a".to_owned(),
                reason,
            }];
            let mut clocks = HeldClocks::default();
            overflow_candidates(&mut clocks, pass(t0, &deferred, &[]));
            let out = overflow_candidates(&mut clocks, pass(t120, &deferred, &rejections));
            assert!(out.is_empty());
        }
        let mut clocks = HeldClocks::default();
        overflow_candidates(&mut clocks, pass(t0, &deferred, &[]));
        let out = overflow_candidates(&mut clocks, pass(t120, &deferred, &[]));
        assert_eq!(ids(&out), ["task-a"]);
    }

    #[test]
    fn load_gate_closure_never_overflows() {
        let t0 = Instant::now();
        let t120 = t0 + Duration::from_secs(120);
        let deferred = [held("task-a", OverflowCause::CpuOverThreshold)];
        let closed = [TaskRejection {
            task_id: "task-a".to_owned(),
            reason: RejectionReason::LoadGateClosed(LoadHold {
                meter: LoadMeter::Cpu,
                mean_percent: 96,
                limit_percent: 80,
            }),
        }];
        let mut clocks = HeldClocks::default();
        overflow_candidates(&mut clocks, pass(t0, &deferred, &[]));
        let out = overflow_candidates(&mut clocks, pass(t120, &deferred, &closed));
        assert!(out.is_empty());
        let mut clocks = HeldClocks::default();
        overflow_candidates(&mut clocks, pass(t0, &deferred, &[]));
        let out = overflow_candidates(&mut clocks, pass(t120, &deferred, &[]));
        assert_eq!(ids(&out), ["task-a"]);
    }

    #[test]
    fn per_pass_bound_keeps_the_first_candidates_in_plan_order() {
        let t0 = Instant::now();
        let t120 = t0 + Duration::from_secs(120);
        let t125 = t0 + Duration::from_secs(125);
        let deferred = [
            held("task-c", OverflowCause::CpuOverThreshold),
            held("task-a", OverflowCause::CpuOverThreshold),
            held("task-b", OverflowCause::CpuOverThreshold),
        ];
        let only_b = [held("task-b", OverflowCause::CpuOverThreshold)];
        let mut clocks = HeldClocks::default();
        overflow_candidates(&mut clocks, pass(t0, &deferred, &[]));
        let bounded = OverflowPass {
            room: 2,
            ..pass(t120, &deferred, &[])
        };
        let out = overflow_candidates(&mut clocks, bounded);
        assert_eq!(ids(&out), ["task-c", "task-a"]);
        let later = OverflowPass {
            room: 5,
            ..pass(t125, &only_b, &[])
        };
        let out = overflow_candidates(&mut clocks, later);
        assert_eq!(ids(&out), ["task-b"]);
        assert_eq!(out[0].held_for, Duration::from_secs(125));
    }

    #[test]
    fn zero_room_keeps_the_clocks_running() {
        let t0 = Instant::now();
        let t120 = t0 + Duration::from_secs(120);
        let t121 = t0 + Duration::from_secs(121);
        let deferred = [held("task-a", OverflowCause::CpuOverThreshold)];
        let mut clocks = HeldClocks::default();
        overflow_candidates(&mut clocks, pass(t0, &deferred, &[]));
        let no_room = OverflowPass {
            room: 0,
            ..pass(t120, &deferred, &[])
        };
        assert!(overflow_candidates(&mut clocks, no_room).is_empty());
        let one_room = OverflowPass {
            room: 1,
            ..pass(t121, &deferred, &[])
        };
        let out = overflow_candidates(&mut clocks, one_room);
        assert_eq!(ids(&out), ["task-a"]);
        assert_eq!(out[0].held_for, Duration::from_secs(121));
    }

    #[test]
    fn same_pass_on_fresh_clocks_gives_the_same_order() {
        let t0 = Instant::now();
        let t120 = t0 + Duration::from_secs(120);
        let deferred = [
            held("task-b", OverflowCause::CpuOverThreshold),
            held("task-a", OverflowCause::CpuOverThreshold),
        ];
        let mut first = HeldClocks::default();
        let mut second = HeldClocks::default();
        overflow_candidates(&mut first, pass(t0, &deferred, &[]));
        overflow_candidates(&mut second, pass(t0, &deferred, &[]));
        let out_first = overflow_candidates(&mut first, pass(t120, &deferred, &[]));
        let out_second = overflow_candidates(&mut second, pass(t120, &deferred, &[]));
        assert_eq!(ids(&out_first), ["task-b", "task-a"]);
        assert_eq!(ids(&out_second), ["task-b", "task-a"]);
    }

    #[test]
    fn overflow_after_below_the_minimum_is_refused() {
        assert_eq!(
            OverflowAfter::new(Duration::from_secs(29)),
            Err(OverflowAfterTooShort {
                minimum: Duration::from_secs(30),
            })
        );
        assert_eq!(
            OverflowAfter::new(Duration::from_secs(30)).map(OverflowAfter::get),
            Ok(Duration::from_secs(30))
        );
    }

    #[test]
    fn overflow_after_defaults_to_120_seconds() {
        assert_eq!(OverflowAfter::default().get(), Duration::from_secs(120));
    }

    #[test]
    fn a_rejected_pass_counts_as_a_clear_pass() {
        let t0 = Instant::now();
        let t10 = t0 + Duration::from_secs(10);
        let t20 = t0 + Duration::from_secs(20);
        let t130 = t0 + Duration::from_secs(130);
        let deferred = [held("task-a", OverflowCause::CpuOverThreshold)];
        let rejected = [TaskRejection {
            task_id: "task-a".to_owned(),
            reason: RejectionReason::ProjectLimitReached,
        }];
        let mut clocks = HeldClocks::default();
        overflow_candidates(&mut clocks, pass(t0, &deferred, &[]));
        overflow_candidates(&mut clocks, pass(t10, &deferred, &rejected));
        overflow_candidates(&mut clocks, pass(t20, &deferred, &rejected));
        let restarted = overflow_candidates(&mut clocks, pass(t130, &deferred, &[]));
        assert!(restarted.is_empty());
        let mut held_clocks = HeldClocks::default();
        overflow_candidates(&mut held_clocks, pass(t0, &deferred, &[]));
        overflow_candidates(&mut held_clocks, pass(t10, &deferred, &[]));
        overflow_candidates(&mut held_clocks, pass(t20, &deferred, &[]));
        let out = overflow_candidates(&mut held_clocks, pass(t130, &deferred, &[]));
        assert_eq!(ids(&out), ["task-a"]);
    }

    #[test]
    fn clocks_start_while_overflow_is_off_so_enabling_keeps_the_dwell() {
        let t0 = Instant::now();
        let t120 = t0 + Duration::from_secs(120);
        let off = OverflowSettings {
            project_enabled: false,
            ..settings()
        };
        let deferred = [held("task-a", OverflowCause::CpuOverThreshold)];
        let mut clocks = HeldClocks::default();
        let switched_off = OverflowPass {
            settings: off,
            ..pass(t0, &deferred, &[])
        };
        assert!(overflow_candidates(&mut clocks, switched_off).is_empty());
        let out = overflow_candidates(&mut clocks, pass(t120, &deferred, &[]));
        assert_eq!(ids(&out), ["task-a"]);
        assert_eq!(out[0].held_for, Duration::from_secs(120));
    }

    #[test]
    fn wire_names_match_the_admission_reason_codes() {
        assert_eq!(
            OverflowCause::CpuOverThreshold.as_str(),
            "cpu_over_threshold"
        );
        assert_eq!(
            OverflowCause::MemoryOverThreshold.as_str(),
            "memory_over_threshold"
        );
        assert_eq!(
            OverflowCause::DiskOverThreshold.as_str(),
            "disk_over_threshold"
        );
        assert_eq!(
            OverflowCause::RunningAgentsAtLimit.as_str(),
            "running_agents_at_limit"
        );
    }
}
