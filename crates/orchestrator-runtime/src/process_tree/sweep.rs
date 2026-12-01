//! Selects and signals the processes one kill pass owns. The platform modules
//! only list processes; every decision about what to signal is made here.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use orchestrator_core::identity::ProcessObservation;

use super::{KillReport, RunMarker, RUN_MARKER_ENV};
use crate::reconcile::{observe_process, ProcessIdentity};

#[cfg(target_os = "linux")]
use super::linux as platform;
#[cfg(target_os = "macos")]
use super::macos as platform;

const POLL_INTERVAL: Duration = Duration::from_millis(50);
/// Covers the kernel's delay in tearing down a SIGKILLed process. Anything still
/// alive after it is reported as a survivor.
const KILL_WAIT: Duration = Duration::from_secs(2);

/// One process as a platform listing sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ProcessEntry {
    pub(super) pid: u32,
    pub(super) ppid: u32,
    pub(super) pgid: u32,
    /// The `MCAO_RUN` value from the process environment, when it is readable.
    pub(super) marker: Option<String>,
}

pub(super) fn kill_tree(
    marker: Option<&RunMarker>,
    leader: Option<ProcessIdentity>,
    grace: Duration,
) -> KillReport {
    if marker.is_none() && leader.is_none() {
        return KillReport::default();
    }
    let daemon_pid = std::process::id();
    let daemon_group = daemon_process_group();
    let first = targets(marker, leader, daemon_pid, daemon_group);
    if first.is_empty() {
        return KillReport::default();
    }
    for pid in &first {
        signal(*pid, libc::SIGTERM);
    }
    survivors_after(&first, grace);

    // A fresh scan keeps a reused PID out of the kill set and catches
    // processes forked during the grace period.
    let second = targets(marker, leader, daemon_pid, daemon_group);
    for pid in &second {
        signal(*pid, libc::SIGKILL);
    }
    KillReport {
        signalled: first.len(),
        survivors: survivors_after(&second, KILL_WAIT),
    }
}

fn targets(
    marker: Option<&RunMarker>,
    leader: Option<ProcessIdentity>,
    daemon_pid: u32,
    daemon_group: u32,
) -> Vec<u32> {
    let entries = platform::scan_processes();
    let verified_leader = leader
        .filter(|expected| observe_process(*expected) == ProcessObservation::Alive(*expected))
        .map(|expected| expected.pid);
    select_targets(&entries, marker, verified_leader, daemon_pid, daemon_group)
}

/// Pure selection. A marker selects exact value matches. A verified leader
/// selects itself and its parent-child descendants. The daemon, PIDs 0 and 1,
/// and the daemon's own process group are never selected.
pub(super) fn select_targets(
    entries: &[ProcessEntry],
    marker: Option<&RunMarker>,
    verified_leader: Option<u32>,
    daemon_pid: u32,
    daemon_group: u32,
) -> Vec<u32> {
    let mut selected = HashSet::new();
    if let Some(marker) = marker {
        selected.extend(
            entries
                .iter()
                .filter(|entry| entry.marker.as_deref() == Some(marker.as_str()))
                .map(|entry| entry.pid),
        );
    }
    if let Some(leader) = verified_leader {
        selected.insert(leader);
        selected.extend(descendants(entries, leader));
    }
    entries
        .iter()
        .filter(|entry| selected.contains(&entry.pid))
        .filter(|entry| entry.pid > 1 && entry.pid != daemon_pid && entry.pgid != daemon_group)
        .map(|entry| entry.pid)
        .collect()
}

/// Walks parent-to-child links iteratively, so a deep chain cannot overflow the
/// stack, and the visited set stops a cycle.
fn descendants(entries: &[ProcessEntry], root: u32) -> HashSet<u32> {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for entry in entries {
        children.entry(entry.ppid).or_default().push(entry.pid);
    }
    let mut found = HashSet::new();
    let mut pending = vec![root];
    while let Some(parent) = pending.pop() {
        for &child in children.get(&parent).into_iter().flatten() {
            if found.insert(child) {
                pending.push(child);
            }
        }
    }
    found
}

/// Reads the `MCAO_RUN` value from a NUL-separated environment block.
pub(super) fn run_marker_in_environment(block: &[u8]) -> Option<String> {
    let prefix = format!("{RUN_MARKER_ENV}=");
    block
        .split(|byte| *byte == 0)
        .find_map(|entry| entry.strip_prefix(prefix.as_bytes()))
        .and_then(|value| String::from_utf8(value.to_vec()).ok())
}

/// Sends one signal to one process. Only a positive PID is accepted, so a
/// value that does not fit `pid_t` can never address a process group.
fn signal(pid: u32, signal: libc::c_int) {
    let Ok(os_pid) = libc::pid_t::try_from(pid) else {
        return;
    };
    if os_pid <= 1 {
        return;
    }
    // SAFETY: os_pid is a single positive process ID, so kill cannot address a
    // process group. The result is ignored because the caller's liveness poll
    // decides whether the process survived.
    let _ = unsafe { libc::kill(os_pid, signal) };
}

/// Polls until every PID is gone or the grace period ends. Returns the PIDs still alive.
fn survivors_after(pids: &[u32], grace: Duration) -> Vec<u32> {
    let deadline = Instant::now() + grace;
    loop {
        let alive: Vec<u32> = pids
            .iter()
            .copied()
            .filter(|pid| platform::is_live(*pid))
            .collect();
        if alive.is_empty() || Instant::now() >= deadline {
            return alive;
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

fn daemon_process_group() -> u32 {
    // SAFETY: getpgrp reads the calling process's group ID and cannot fail.
    unsafe { libc::getpgrp() as u32 }
}
