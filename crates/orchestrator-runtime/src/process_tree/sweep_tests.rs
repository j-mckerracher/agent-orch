use std::time::Duration;

use super::sweep::{run_marker_in_environment, select_targets, ProcessEntry};
use super::{kill_tree, KillReport, RunMarker};

const DAEMON_PID: u32 = 4_000_000;
const DAEMON_GROUP: u32 = 4_000_001;
const LARGE_LISTING: u32 = 10_000;

fn entry(pid: u32, ppid: u32, pgid: u32, marker: Option<&str>) -> ProcessEntry {
    ProcessEntry {
        pid,
        ppid,
        pgid,
        start: 0,
        marker: marker.map(str::to_owned),
    }
}

#[test]
fn verified_leader_selects_its_group_members_after_they_are_reparented() {
    let entries = [
        entry(200, 1, 200, None),
        entry(300, 1, 200, None),
        entry(400, 1, 400, None),
    ];

    assert_eq!(select(&entries, None, Some(200)), vec![200, 300]);
}

fn marker(value: &str) -> RunMarker {
    RunMarker::parse(value).expect("valid marker")
}

fn select(entries: &[ProcessEntry], run: Option<&RunMarker>, leader: Option<u32>) -> Vec<u32> {
    let mut targets = select_targets(entries, run, leader, DAEMON_PID, DAEMON_GROUP);
    targets.sort_unstable();
    targets
}

#[test]
fn marker_selects_only_processes_with_the_exact_value() {
    let entries = [
        entry(100, 1, 100, Some("mcao-1-2-3")),
        entry(101, 1, 101, Some("mcao-1-2-30")),
        entry(102, 1, 102, Some("mcao-1-2")),
        entry(103, 1, 103, Some("")),
        entry(104, 1, 104, None),
    ];

    assert_eq!(
        select(&entries, Some(&marker("mcao-1-2-3")), None),
        vec![100]
    );
}

#[test]
fn marked_process_in_its_own_session_is_selected_without_its_leader() {
    let entries = [
        entry(200, 1, 200, None),
        entry(201, 200, 999, Some("mcao-1-2-3")),
    ];

    assert_eq!(
        select(&entries, Some(&marker("mcao-1-2-3")), None),
        vec![201]
    );
}

#[test]
fn pid_one_the_daemon_and_its_process_group_are_never_selected() {
    let run = marker("mcao-1-2-3");
    let entries = [
        entry(1, 0, 1, Some("mcao-1-2-3")),
        entry(DAEMON_PID, 1, DAEMON_PID, Some("mcao-1-2-3")),
        entry(5, 1, DAEMON_GROUP, Some("mcao-1-2-3")),
        entry(6, 1, 6, Some("mcao-1-2-3")),
    ];

    assert_eq!(select(&entries, Some(&run), None), vec![6]);
}

#[test]
fn unmarked_processes_are_not_selected_without_a_verified_leader() {
    let entries = [entry(200, 1, 200, None), entry(300, 200, 200, None)];

    assert_eq!(
        select(&entries, Some(&marker("mcao-1-2-3")), None),
        Vec::<u32>::new()
    );
}

#[test]
fn verified_leader_selects_its_descendants() {
    let entries = [
        entry(200, 1, 200, None),
        entry(201, 200, 201, None),
        entry(202, 201, 202, None),
        entry(203, 1, 203, None),
    ];

    assert_eq!(select(&entries, None, Some(200)), vec![200, 201, 202]);
}

#[test]
fn leader_is_not_followed_when_its_identity_is_unverified() {
    let entries = [entry(200, 1, 200, None), entry(201, 200, 201, None)];

    assert_eq!(select(&entries, None, None), Vec::<u32>::new());
}

#[test]
fn descendant_walk_terminates_on_a_parent_cycle() {
    let entries = [entry(500, 501, 500, None), entry(501, 500, 501, None)];

    assert_eq!(select(&entries, None, Some(500)), vec![500, 501]);
}

#[test]
fn ten_thousand_process_chain_is_fully_selected() {
    let entries: Vec<ProcessEntry> = (2..=LARGE_LISTING + 1)
        .map(|pid| entry(pid, pid - 1, pid, None))
        .collect();

    assert_eq!(
        select(&entries, None, Some(2)),
        (2..=LARGE_LISTING + 1).collect::<Vec<u32>>()
    );
}

#[test]
fn large_listing_selects_only_the_marked_half() {
    let run = marker("mcao-1-2-3");
    let entries: Vec<ProcessEntry> = (2..=LARGE_LISTING + 1)
        .map(|pid| entry(pid, 1, pid, (pid % 2 == 0).then_some("mcao-1-2-3")))
        .collect();

    assert_eq!(
        select(&entries, Some(&run), None).len(),
        (LARGE_LISTING / 2) as usize
    );
}

#[test]
fn kill_tree_without_a_marker_or_leader_signals_nothing() {
    assert_eq!(kill_tree(None, None, Duration::ZERO), KillReport::default());
}

#[test]
fn run_marker_is_found_in_a_nul_separated_environment() {
    let environment = b"PATH=/bin\0MCAO_RUN=mcao-1-2-3\0HOME=/\0";

    assert_eq!(
        run_marker_in_environment(environment).as_deref(),
        Some("mcao-1-2-3")
    );
}

#[test]
fn run_marker_lookup_requires_the_exact_variable_name() {
    let environment = b"XMCAO_RUN=mcao-1-2-3\0MCAO_RUN_EXTRA=mcao-9\0";

    assert_eq!(run_marker_in_environment(environment), None);
}
