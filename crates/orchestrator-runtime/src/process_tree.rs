//! Stops processes linked to one launch, including descendants that moved
//! to their own process group or session and kept their run marker.
//!
//! Each launch exports [`RUN_MARKER_ENV`] set to a fresh [`RunMarker`]. A child
//! inherits the variable through fork and exec, so the marker finds descendants
//! that left the leader's group. Matching is exact: a prefix or a bare PID never
//! selects a process. Windows agents stop through their Job Objects, so the
//! Windows build does nothing here. A descendant that loses both the marker
//! and its links to known processes may escape a sweep.

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod sweep;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;

#[cfg(test)]
mod marker_tests;
#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod sweep_tests;

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::reconcile::ProcessIdentity;

/// Environment variable that carries a launch's [`RunMarker`] into its processes.
pub const RUN_MARKER_ENV: &str = "MCAO_RUN";

const RUN_MARKER_PREFIX: &str = "mcao-";
const RUN_MARKER_MAX_LEN: usize = 96;

/// Proof that a process descends from one launch. Unique per launch, so a
/// reused PID never matches an earlier launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunMarker(String);

impl RunMarker {
    /// Builds a marker unique to this daemon process, this instant and this call.
    pub fn new_unique() -> Self {
        static NEXT_SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let sequence = NEXT_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        Self(format!(
            "{RUN_MARKER_PREFIX}{}-{nanos}-{sequence}",
            std::process::id()
        ))
    }

    /// Accepts only the shape [`RunMarker::new_unique`] produces. A marker is
    /// proof of ownership, so an empty or hand-edited stored value must never
    /// pass as one.
    pub fn parse(value: &str) -> Option<Self> {
        let suffix = value.strip_prefix(RUN_MARKER_PREFIX)?;
        let well_formed = !suffix.is_empty()
            && value.len() <= RUN_MARKER_MAX_LEN
            && suffix
                .bytes()
                .all(|byte| byte.is_ascii_digit() || byte == b'-');
        well_formed.then(|| Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// What one kill pass did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct KillReport {
    /// Processes that received SIGTERM in the first pass.
    pub signalled: usize,
    /// Selected processes still alive after the SIGKILL pass.
    pub survivors: Vec<u32>,
    /// True when the process listing failed, so survivors cannot be ruled out. A
    /// caller must keep whatever record it would otherwise clear.
    pub unverified: bool,
}

/// Attempts to stop processes found by `marker` or linked to `leader`.
///
/// `leader` is followed only while its exact identity still verifies, so a
/// reused leader PID does not select a new process or its descendants. Without
/// `marker`, the sweep relies on the leader and its process links. It sends
/// SIGTERM, waits up to `grace`, then sends SIGKILL to the remaining targets.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn kill_tree(
    marker: Option<&RunMarker>,
    leader: Option<ProcessIdentity>,
    grace: Duration,
) -> KillReport {
    sweep::kill_tree(marker, leader, grace)
}

/// Windows agents die with their Job Objects. Other platforms have no process
/// listing to sweep.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn kill_tree(
    _marker: Option<&RunMarker>,
    _leader: Option<ProcessIdentity>,
    _grace: Duration,
) -> KillReport {
    KillReport::default()
}

/// Drops a marker this process inherited, so its own children do not carry an
/// enclosing agent's marker. Call it before any thread starts.
pub fn remove_inherited_run_marker() {
    std::env::remove_var(RUN_MARKER_ENV);
}
