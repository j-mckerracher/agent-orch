use super::*;
use orchestrator_core::task::WaitReason;
use orchestrator_core::worker_status::{StatusLine, StatusVerb};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operation {
    Block,
    Resume,
    Cancel,
    Candidate,
    Verify,
    Observe,
    Restart,
    Deliver,
}

const OPERATIONS: [Operation; 8] = [
    Operation::Block,
    Operation::Resume,
    Operation::Cancel,
    Operation::Candidate,
    Operation::Verify,
    Operation::Observe,
    Operation::Restart,
    Operation::Deliver,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Working,
    Waiting,
    Candidate,
    Verified,
    Cancelled,
}

fn replay(steps: &[Operation]) -> Result<(), &'static str> {
    let f = fixture();
    active_w1(&f);
    f.probe.replying(Some("Read the record."));
    let mut objective = contract("trace", "Qualify the reader independently of release");
    objective.kind = TaskKind::Investigate;
    objective.delivery = DeliveryPolicy::ReportOnly;
    run_contract(&f, objective);
    f.api.store.link_task("w1", "trace", None).unwrap();
    let store = &f.api.store;
    let mut phase = Phase::Working;
    let mut session = 1;
    let mut current_wait_delivered = false;
    let mut expected_wakes = 0;
    let mut recovered = None;
    for step in steps {
        let wake = recovered.as_ref().unwrap_or(&*f.wake);
        match (step, phase) {
            (Operation::Block, Phase::Working) => {
                phase = Phase::Waiting;
                current_wait_delivered = false;
                let session_id = format!("trace-s{session}");
                store
                    .record_status_events(
                        "trace",
                        "trace-a1",
                        &session_id,
                        &[(
                            1,
                            StatusLine {
                                verb: StatusVerb::Blocked,
                                key: None,
                                note: Some("Waiting for release approval".into()),
                            },
                        )],
                    )
                    .unwrap();
                store
                    .enter_waiting("trace", "trace-a1", &session_id, WaitReason::Blocker, &[])
                    .unwrap();
            }
            (Operation::Resume, Phase::Waiting) => {
                phase = Phase::Working;
                store.transition("trace", TaskEvent::ResumeStarted).unwrap();
                store
                    .update_attempt_state("trace", "trace-a1", AttemptState::Running)
                    .unwrap();
                session += 1;
                store
                    .add_session(
                        "trace",
                        &Session {
                            id: format!("trace-s{session}"),
                            attempt_id: "trace-a1".into(),
                            adapter: "codex".into(),
                            state: SessionState::Spawning,
                        },
                    )
                    .unwrap();
            }
            (Operation::Cancel, Phase::Waiting) => {
                phase = Phase::Cancelled;
                store
                    .transition("trace", TaskEvent::CancelRequested)
                    .unwrap();
            }
            (Operation::Candidate, Phase::Working) => {
                phase = Phase::Candidate;
                store
                    .update_attempt_state("trace", "trace-a1", AttemptState::CandidateReady)
                    .unwrap();
                store
                    .transition("trace", TaskEvent::CandidateReady)
                    .unwrap();
            }
            (Operation::Verify, Phase::Candidate) => {
                phase = Phase::Verified;
                store
                    .transition("trace", TaskEvent::VerificationOutcome { passed: true })
                    .unwrap();
            }
            (Operation::Observe, _) => {
                wake.tick().unwrap();
            }
            (Operation::Restart, _) => {
                recovered = Some(restarted(&f));
            }
            (Operation::Deliver, _) => {
                if phase == Phase::Waiting && !current_wait_delivered {
                    expected_wakes += 1;
                    current_wait_delivered = true;
                }
                wake.tick().unwrap();
                // Allow a second window if the first contained a superseded record.
                for _ in 0..2 {
                    advance(&f, DEBOUNCE_MS);
                    wake.tick().unwrap();
                }
            }
            _ => {}
        }
        let expected_state = match phase {
            Phase::Working => TaskState::Running,
            Phase::Waiting => TaskState::Waiting,
            Phase::Candidate => TaskState::Verifying,
            Phase::Verified => TaskState::Succeeded,
            Phase::Cancelled => TaskState::Cancelled,
        };
        if store.get("trace").unwrap().state != expected_state {
            return Err("task state differs from the reference");
        }
        let actual = store
            .wake_usage("conversation:workstream:w1", f.clock.now_ms())
            .unwrap();
        if actual.day_count > expected_wakes {
            return Err("spent a wake for an obsolete or already delivered wait");
        }
        if actual.day_count < expected_wakes {
            return Err("failed to deliver a current wait with capacity available");
        }
    }
    Ok(())
}

fn trial(seed: u64, length: usize) {
    let mut random = seed;
    let steps: Vec<_> = (0..length)
        .map(|_| {
            random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
            OPERATIONS[(random >> 32) as usize % OPERATIONS.len()]
        })
        .chain([Operation::Deliver])
        .collect();
    if let Err(failure) = replay(&steps) {
        let mut reduced = steps;
        let mut index = 0;
        while index < reduced.len() {
            let mut candidate = reduced.clone();
            candidate.remove(index);
            if replay(&candidate) == Err(failure) {
                reduced = candidate;
                index = 0;
            } else {
                index += 1;
            }
        }
        panic!("seed {seed}, length {length}: {failure}; minimized operations: {reduced:?}");
    }
}

#[test]
fn generated_transitions_match_the_reference() {
    for seed in 0..8 {
        trial(seed, 12);
    }
}

#[test]
#[ignore = "extended deterministic state sequences"]
fn extended_transitions_match_the_reference() {
    for seed in 8..64 {
        trial(seed, 24);
    }
}

#[test]
#[ignore = "extended deterministic backlog and restart simulation"]
fn extended_report_backlog_makes_progress_across_workstreams() {
    let f = fixture();
    let store = &f.api.store;
    for id in ["backlog", "independent"] {
        store
            .create_workstream(&Workstream::new(id, id, "").unwrap(), "test")
            .unwrap();
    }
    set_settings(&f, "cap", json!({"wake_limits": {"hourly_cap": 1}})).unwrap();
    f.probe.replying(Some("Findings received."));
    let windows = 12;
    let reports: Vec<_> = (0..windows)
        .map(|index| {
            let id = format!("backlog-{index}");
            finish_scout(&f, &id, &format!("Backlog evidence item {index}."));
            store.link_task("backlog", &id, None).unwrap();
            id
        })
        .collect();
    for index in 0..windows {
        let id = format!("independent-{index}");
        let finding = format!("Independent evidence item {index}.");
        finish_scout(&f, &id, &finding);
        store.link_task("independent", &id, None).unwrap();
        let wake = restarted(&f);
        for _ in 0..3 {
            advance(&f, DEBOUNCE_MS);
            wake.tick().unwrap();
        }
        assert!(store
            .task_report(&id)
            .unwrap()
            .unwrap()
            .relayed_at
            .is_some());
        assert_eq!(
            reports
                .iter()
                .filter(|id| store.task_report(id).unwrap().unwrap().relayed_at.is_some())
                .count(),
            index + 1,
            "exactly one backlog item advances each window"
        );
        for scope in [
            "conversation:workstream:backlog",
            "conversation:workstream:independent",
        ] {
            assert_eq!(
                store
                    .wake_usage(scope, f.clock.now_ms())
                    .unwrap()
                    .hour_count,
                1
            );
        }
        advance(&f, HOUR_MS);
    }
    let seen = f.probe.seen.lock().unwrap();
    for id in reports
        .iter()
        .cloned()
        .chain((0..windows).map(|i| format!("independent-{i}")))
    {
        let header = format!("Task id: {id}\n");
        assert_eq!(
            seen.iter()
                .filter(|turn| turn.context.contains(&header))
                .count(),
            1
        );
    }
    assert!(store.pending_wake_records().unwrap().is_empty());
}
