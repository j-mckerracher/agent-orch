//! Process-level proofs that `host.metrics` exposes the start-admission state
//! of the real `orchestrator-daemon` binary. Runs on Unix and Windows.

#[macro_use]
mod support;

use std::ffi::OsString;
use std::fs;
use std::path::Path;

use support::process::{connect, refused_start, Daemon, Layout};

#[test]
fn admission_is_off_by_default() {
    let layout = Layout::new();
    let _daemon = Daemon::start(&layout);
    let mut client = connect(&layout.data);

    let result = timed!(client.host_metrics()).unwrap();
    let admission = &result["admission"];
    assert_eq!(admission["enabled"], false, "{admission}");
    assert!(admission["decision"].is_null(), "{admission}");
    assert_eq!(admission["deferred_task_ids"], serde_json::json!([]));
}

#[test]
fn configured_thresholds_are_reported() {
    let layout = Layout::new();
    let _daemon = Daemon::start_with_env(
        &layout,
        &[
            ("AGENT_ORCH_ADMISSION_MAX_MEMORY_PERCENT", "85"),
            ("AGENT_ORCH_ADMISSION_MAX_RUNNING_AGENTS", "3"),
        ],
    );
    let mut client = connect(&layout.data);

    let result = timed!(client.host_metrics()).unwrap();
    let admission = &result["admission"];
    assert_eq!(admission["enabled"], true, "{admission}");
    assert_eq!(admission["thresholds"]["max_memory_percent"], 85.0);
    assert_eq!(admission["thresholds"]["max_running_agents"], 3);
    assert!(admission["thresholds"]["max_cpu_percent"].is_null());
}

#[test]
fn an_invalid_limit_refuses_to_start_and_names_the_variable() {
    let layout = Layout::new();
    let before = snapshot(&layout.data);
    let status = refused_start(&layout, &[("AGENT_ORCH_ADMISSION_MAX_CPU_PERCENT", "150")]);
    assert_eq!(status.code(), Some(1), "{status}");
    let log = fs::read_to_string(&layout.log).unwrap();
    assert!(
        log.contains("AGENT_ORCH_ADMISSION_MAX_CPU_PERCENT"),
        "{log}"
    );
    assert!(log.contains("daemon_failed"), "{log}");
    assert_eq!(
        snapshot(&layout.data),
        before,
        "a refused start must create nothing in the data directory"
    );
}

/// Names and sizes of the entries in `dir`, sorted.
fn snapshot(dir: &Path) -> Vec<(OsString, u64)> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            (entry.file_name(), entry.metadata().unwrap().len())
        })
        .collect();
    entries.sort();
    entries
}
