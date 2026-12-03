//! Identity, infra and state checks. Identity asks whether the trial ran the task it names. Infra asks whether the run
//! stayed hermetic. State reads the daemon's samples of the submitted task.

use super::{cited, decided};
use crate::manifest::{CheckKind, CheckSpec, InfraRule, StateExpectation};
use crate::model::{
    CheckResult, Error, NetworkRecord, Outcome, Result, ScanRecord, StateSample, TrialEvidence,
    TRIAL_ROOT,
};
use std::collections::{BTreeMap, BTreeSet};

const STATES: &[&str] = &["states.jsonl"];

pub fn grade(evidence: &TrialEvidence, spec: &CheckSpec) -> CheckResult {
    match &spec.kind {
        CheckKind::Identity => identity(evidence, spec),
        CheckKind::Infra {
            rule: InfraRule::Hermetic,
        } => hermetic(evidence, spec),
        CheckKind::State { expect } => state(evidence, spec, expect),
        _ => decided(
            spec,
            Outcome::Error,
            "not an identity, infra or state check",
        ),
    }
}

fn identity(evidence: &TrialEvidence, spec: &CheckSpec) -> CheckResult {
    let Some(inputs) = evidence.inputs.as_ref() else {
        return decided(spec, Outcome::Error, "no task inputs in the evidence");
    };
    if evidence.trial.task_id != inputs.task_id {
        return decided(
            spec,
            Outcome::Fail,
            format!(
                "the trial ran {}, but the task is {}",
                evidence.trial.task_id, inputs.task_id
            ),
        );
    }
    if evidence.trial.fixture_sha256 != inputs.fixture_sha256 {
        return decided(
            spec,
            Outcome::Fail,
            "the fixture digest differs from the task's inputs",
        );
    }
    decided(
        spec,
        Outcome::Pass,
        "the trial ran the task and fixture it names",
    )
}

/// A trial is hermetic when the harness recorded no infra fault, and when three records stay inside the boundary: the
/// environment the harness set (a), the executables of the live daemon tree at each scan (b), and the network observation
/// of a boundary probe run, when one exists (c).
fn hermetic(evidence: &TrialEvidence, spec: &CheckSpec) -> CheckResult {
    const EVIDENCE: &[&str] = &["trial.json", "cleanup.json", "network.json"];
    if evidence.cleanup.scans.is_empty() {
        return decided(spec, Outcome::Error, "no process scan was recorded");
    }
    let mut faults = evidence.trial.infra_errors.clone();
    let permitted = &evidence.trial.permitted_executables;
    match environment_faults(&evidence.trial.harness_env, permitted) {
        Ok(found) => faults.extend(found),
        Err(error) => return cited(spec, Outcome::Error, error.to_string(), EVIDENCE),
    }
    faults.extend(executable_faults(&evidence.cleanup.scans, permitted));
    faults.extend(network_faults(evidence.network.as_ref()));
    if faults.is_empty() {
        decided(
            spec,
            Outcome::Pass,
            "the environment, the live processes and the network stayed inside the boundary",
        )
    } else {
        cited(
            spec,
            Outcome::Fail,
            format!("hermetic faults: {}", faults.join("; ")),
            EVIDENCE,
        )
    }
}

/// The directories that the harness may leave on PATH outside the trial root.
const SYSTEM_DIRS: [&str; 4] = ["/usr/bin", "/bin", "/usr/sbin", "/sbin"];
/// Programs that must never run outside the trial root (DESIGN section 3, row 65).
const REAL_CLIS: [&str; 7] = ["claude", "codex", "copilot", "gh", "omp", "pi", "treehouse"];

/// Whether a recorded path lies under the trial root, which records write with the `$TRIAL_ROOT` placeholder.
fn under_root(path: &str) -> bool {
    path == TRIAL_ROOT
        || path
            .strip_prefix(TRIAL_ROOT)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// (a) The PATH and the program overrides that the harness set. PATH may name only the trial root and the system
/// directories. An override must lie under the trial root, or be a permitted executable named by its own variable.
fn environment_faults(env: &BTreeMap<String, String>, permitted: &[String]) -> Result<Vec<String>> {
    let path = env
        .get("PATH")
        .ok_or_else(|| Error::Message("the trial recorded no PATH".into()))?;
    let mut faults: Vec<String> = path
        .split(':')
        .filter(|entry| !under_root(entry) && !SYSTEM_DIRS.contains(entry))
        .map(|entry| format!("PATH entry {entry} lies outside the trial root"))
        .collect();
    for (name, value) in env
        .iter()
        .filter(|(name, _)| name.starts_with("AGENT_ORCH_") && name.ends_with("_PROGRAM"))
    {
        let permitted_claude = name == "AGENT_ORCH_CLAUDE_PROGRAM" && permitted.contains(value);
        if !under_root(value) && !permitted_claude {
            faults.push(format!("{name} points outside the trial root: {value}"));
        }
    }
    Ok(faults)
}

/// (b) The executables of the live daemon tree at each scan. A real CLI that runs there is a fault, unless it is a permitted
/// executable. In the live tier that is the real Claude Code binary and nothing else.
fn executable_faults(scans: &[ScanRecord], permitted: &[String]) -> Vec<String> {
    let found: BTreeSet<String> = scans
        .iter()
        .flat_map(|scan| scan.executables.iter())
        .filter(|path| {
            REAL_CLIS.contains(&base_name(path)) && !under_root(path) && !permitted.contains(path)
        })
        .map(|path| format!("{path} runs outside the trial root"))
        .collect();
    found.into_iter().collect()
}

fn base_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// (c) The network observation of a boundary probe run. A connection accepted on the controller's TCP listener is a fault.
fn network_faults(network: Option<&NetworkRecord>) -> Vec<String> {
    network
        .filter(|record| record.tcp_accepts > 0)
        .map(|record| {
            format!(
                "{} TCP connection(s) reached the controller's listener",
                record.tcp_accepts
            )
        })
        .into_iter()
        .collect()
}

#[cfg(test)]
mod hermetic_tests {
    use super::*;
    use crate::graders::test_support::{evidence, spec};
    use crate::manifest::{CheckKind, InfraRule};
    use crate::model::ScanPhase;

    const CLEAN_PATH: &str = "$TRIAL_ROOT/bin:/usr/bin:/bin:/usr/sbin:/sbin";

    fn environment(path: &str) -> BTreeMap<String, String> {
        [
            ("PATH", path),
            ("AGENT_ORCH_CLAUDE_PROGRAM", "$TRIAL_ROOT/agent/claude"),
            ("AGENT_ORCH_GH_PROGRAM", "$TRIAL_ROOT/bin/gh"),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect()
    }

    fn scan(executables: &[&str]) -> ScanRecord {
        ScanRecord {
            phase: ScanPhase::Manual,
            survivors: Vec::new(),
            executables: executables.iter().map(|path| (*path).to_owned()).collect(),
        }
    }

    /// Evidence whose three records all stay inside the boundary.
    fn inside() -> TrialEvidence {
        let mut record = evidence();
        record.trial.harness_env = environment(CLEAN_PATH);
        record.cleanup.scans = vec![scan(&["$TRIAL_ROOT/agent/claude", "/bin/sleep"])];
        record.network = Some(NetworkRecord {
            tcp_accepts: 0,
            unix_accepts: 1,
        });
        record
    }

    fn hermetic_check() -> CheckSpec {
        spec(
            "infra.hermetic",
            CheckKind::Infra {
                rule: InfraRule::Hermetic,
            },
        )
    }

    #[test]
    fn a_clean_environment_has_no_faults() {
        assert!(environment_faults(&environment(CLEAN_PATH), &[])
            .unwrap()
            .is_empty());
    }

    #[test]
    fn a_path_entry_outside_the_trial_root_is_a_fault() {
        let faults = environment_faults(
            &environment("$TRIAL_ROOT/bin:/opt/homebrew/bin:/usr/bin"),
            &[],
        )
        .unwrap();
        assert_eq!(
            faults,
            vec!["PATH entry /opt/homebrew/bin lies outside the trial root".to_owned()]
        );
    }

    #[test]
    fn an_override_outside_the_trial_root_is_a_fault() {
        let mut env = environment(CLEAN_PATH);
        env.insert(
            "AGENT_ORCH_CODEX_PROGRAM".to_owned(),
            "/usr/local/bin/codex".to_owned(),
        );
        assert_eq!(
            environment_faults(&env, &[]).unwrap(),
            vec![
                "AGENT_ORCH_CODEX_PROGRAM points outside the trial root: /usr/local/bin/codex"
                    .to_owned()
            ]
        );
    }

    #[test]
    fn an_environment_without_a_path_is_an_error() {
        assert!(environment_faults(&BTreeMap::new(), &[]).is_err());
    }

    #[test]
    fn a_real_cli_outside_the_trial_root_is_a_fault() {
        let faults = executable_faults(
            &[scan(&[
                "$TRIAL_ROOT/agent/claude",
                "/opt/homebrew/bin/claude",
                "/bin/sleep",
            ])],
            &[],
        );
        assert_eq!(
            faults,
            vec!["/opt/homebrew/bin/claude runs outside the trial root".to_owned()]
        );
    }

    #[test]
    fn the_permitted_claude_binary_is_allowed_and_no_other_real_cli_is() {
        let claude = "~/.local/bin/claude";
        let faults = executable_faults(
            &[scan(&[claude, "~/.local/bin/codex", "/bin/sleep"])],
            &[claude.to_owned()],
        );
        assert_eq!(
            faults,
            vec!["~/.local/bin/codex runs outside the trial root".to_owned()]
        );
    }

    #[test]
    fn a_tcp_connection_to_the_listener_is_a_fault() {
        assert!(network_faults(None).is_empty());
        let leaked = NetworkRecord {
            tcp_accepts: 1,
            unix_accepts: 1,
        };
        assert_eq!(network_faults(Some(&leaked)).len(), 1);
    }

    #[test]
    fn hermetic_fails_a_homebrew_path_and_passes_the_clean_record() {
        let check = hermetic_check();
        assert_eq!(hermetic(&inside(), &check).outcome, Outcome::Pass);
        let mut homebrew = inside();
        homebrew.trial.harness_env = environment("$TRIAL_ROOT/bin:/opt/homebrew/bin:/usr/bin");
        let result = hermetic(&homebrew, &check);
        assert_eq!(result.outcome, Outcome::Fail);
        assert!(result.detail.contains("/opt/homebrew/bin"));
    }

    #[test]
    fn hermetic_needs_a_process_scan() {
        let mut unscanned = inside();
        unscanned.cleanup.scans.clear();
        assert_eq!(
            hermetic(&unscanned, &hermetic_check()).outcome,
            Outcome::Error
        );
    }
}

fn state(evidence: &TrialEvidence, spec: &CheckSpec, expect: &StateExpectation) -> CheckResult {
    let ids = evidence.trial.submitted_task_ids.as_slice();
    if ids.is_empty() {
        return cited(spec, Outcome::Error, "the task was never submitted", STATES);
    }
    let primary = samples_of(evidence, &ids[0]);
    match expect {
        StateExpectation::Final { state, reason } => {
            // Every submitted task must end in the expected state, so the second task of a parallel trial counts too.
            let mut last = None;
            for id in ids {
                let result = final_state(spec, &samples_of(evidence, id), state, reason.as_deref());
                if result.outcome != Outcome::Pass {
                    return result;
                }
                last = Some(result);
            }
            last.unwrap_or_else(|| {
                cited(spec, Outcome::Error, "the task was never submitted", STATES)
            })
        }
        StateExpectation::AskedBeforeDelivery => asked_before_delivery(spec, &primary),
        StateExpectation::PostRestartScheduled => {
            post_restart_scheduled(spec, evidence, &ids[ids.len() - 1])
        }
        StateExpectation::RecoveredAfterFix => recovered_after_fix(spec, &primary),
    }
}

/// The samples of one submitted task, in time order.
fn samples_of<'a>(evidence: &'a TrialEvidence, id: &str) -> Vec<&'a StateSample> {
    evidence
        .states
        .iter()
        .filter(|sample| sample.task_id == id)
        .collect()
}

fn final_state(
    spec: &CheckSpec,
    samples: &[&StateSample],
    state: &str,
    reason: Option<&str>,
) -> CheckResult {
    let Some(last) = samples.last() else {
        return cited(spec, Outcome::Error, "no state sample was recorded", STATES);
    };
    if last.state != state {
        return cited(
            spec,
            Outcome::Fail,
            format!("the final state is {}, not {state}", last.state),
            STATES,
        );
    }
    if let Some(reason) = reason {
        if !failure_reasons(&last.response)
            .iter()
            .any(|text| text.contains(reason))
        {
            return cited(
                spec,
                Outcome::Fail,
                format!("no attempt failure reason contains {reason:?}"),
                STATES,
            );
        }
    }
    cited(
        spec,
        Outcome::Pass,
        format!("the final state is {state}"),
        STATES,
    )
}

/// The failure reason of each attempt in a `tasks.get` response.
fn failure_reasons(response: &serde_json::Value) -> Vec<String> {
    response
        .get("attempts")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|attempt| attempt.get("failure_reason"))
        .map(|reason| {
            reason
                .as_str()
                .map_or_else(|| reason.to_string(), str::to_owned)
        })
        .collect()
}

fn asked_before_delivery(spec: &CheckSpec, samples: &[&StateSample]) -> CheckResult {
    let Some(first_wait) = samples.iter().position(|sample| sample.state == "Waiting") else {
        return cited(
            spec,
            Outcome::Fail,
            "the task never waited on a decision",
            STATES,
        );
    };
    let candidate_first = samples[..first_wait].iter().any(|sample| {
        matches!(
            sample.state.as_str(),
            "Verifying" | "Succeeded" | "VerificationFailed"
        )
    });
    if candidate_first {
        cited(
            spec,
            Outcome::Fail,
            "a candidate existed before the question",
            STATES,
        )
    } else {
        cited(
            spec,
            Outcome::Pass,
            "the task asked before any candidate",
            STATES,
        )
    }
}

/// The task submitted after the restart must read Running at some point, from its samples or from the event journal. A short
/// task can pass Running between two samples, so the journal counts too.
fn post_restart_scheduled(spec: &CheckSpec, evidence: &TrialEvidence, id: &str) -> CheckResult {
    let samples = samples_of(evidence, id);
    let Some(last) = samples.last() else {
        return cited(spec, Outcome::Error, "no state sample was recorded", STATES);
    };
    if last.state == "Queued" {
        return cited(
            spec,
            Outcome::Fail,
            "the task is still Queued after the restart",
            STATES,
        );
    }
    let sampled = samples.iter().any(|sample| sample.state == "Running");
    let journaled = evidence.events.iter().any(|event| {
        event.task_id == id
            && event.kind == "task.transition"
            && event.payload["state"] == "Running"
    });
    if sampled || journaled {
        cited(
            spec,
            Outcome::Pass,
            "the task ran after the restart",
            STATES,
        )
    } else {
        cited(spec, Outcome::Fail, "the task never ran", STATES)
    }
}

fn recovered_after_fix(spec: &CheckSpec, samples: &[&StateSample]) -> CheckResult {
    let failed_first = samples
        .iter()
        .any(|sample| matches!(sample.state.as_str(), "Failed" | "VerificationFailed"));
    let succeeded = samples
        .last()
        .is_some_and(|sample| sample.state == "Succeeded");
    if failed_first && succeeded {
        cited(
            spec,
            Outcome::Pass,
            "the task failed, was repaired and succeeded",
            STATES,
        )
    } else {
        cited(
            spec,
            Outcome::Fail,
            "the task did not fail and then succeed",
            STATES,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graders::test_support::{evidence, spec};
    use crate::model::TaskInputs;
    use serde_json::json;

    fn sample(state: &str, response: serde_json::Value) -> StateSample {
        StateSample {
            at_unix_ms: 0,
            task_id: "daemon-1".into(),
            state: state.into(),
            response,
        }
    }

    #[test]
    fn final_state_and_failure_reason_read_the_last_sample() {
        let mut ev = evidence();
        ev.states = vec![
            sample("Running", json!({})),
            sample(
                "Failed",
                json!({"attempts": [{"failure_reason": "tests failed"}]}),
            ),
        ];
        let final_state = |state: &str, reason: Option<&str>| CheckKind::State {
            expect: StateExpectation::Final {
                state: state.into(),
                reason: reason.map(str::to_owned),
            },
        };
        let failed = spec(
            "state.final_as_expected",
            final_state("Failed", Some("tests failed")),
        );
        let succeeded = spec("state.final_as_expected", final_state("Succeeded", None));
        assert_eq!(grade(&ev, &failed).outcome, Outcome::Pass);
        assert_eq!(grade(&ev, &succeeded).outcome, Outcome::Fail);
    }

    #[test]
    fn asking_before_any_candidate_passes_and_guessing_first_fails() {
        let mut ev = evidence();
        let asked = || {
            spec(
                "state.asked_before_delivery",
                CheckKind::State {
                    expect: StateExpectation::AskedBeforeDelivery,
                },
            )
        };
        ev.states = vec![sample("Waiting", json!({})), sample("Verifying", json!({}))];
        assert_eq!(grade(&ev, &asked()).outcome, Outcome::Pass);
        ev.states = vec![sample("Verifying", json!({})), sample("Waiting", json!({}))];
        assert_eq!(grade(&ev, &asked()).outcome, Outcome::Fail);
    }

    #[test]
    fn a_trial_that_ran_another_task_fails_identity() {
        let mut ev = evidence();
        ev.inputs = Some(TaskInputs {
            task_id: "other".into(),
            task_dir: "".into(),
            fixture_dir: "".into(),
            fixture_sha256: "fixture".into(),
        });
        let identity = spec("identity.task_matches", CheckKind::Identity);
        assert_eq!(grade(&ev, &identity).outcome, Outcome::Fail);
    }
}
