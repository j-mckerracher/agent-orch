//! Host-resource admission for agent starts.
//!
//! The executor asks [`AdmissionGate::check`] before it launches each task the
//! core scheduler approved. The decision itself is the pure
//! `orchestrator_host_metrics::evaluate`; this module only supplies its inputs
//! (thresholds, a metrics snapshot, the running count) and remembers the last
//! outcome for `host.metrics`.
//!
//! Defaults preserve current behavior: every threshold is off unless set, and
//! with none set no metrics are read. A deferred task stays `Queued` and is
//! reconsidered on the next pass; running agents are never touched.
//!
//! Configuration (daemon environment, percentages 0 to 100, counts >= 0; an
//! unset name leaves that limit off; any other value refuses the daemon start):
//! `AGENT_ORCH_ADMISSION_MAX_CPU_PERCENT`,
//! `AGENT_ORCH_ADMISSION_MAX_MEMORY_PERCENT`,
//! `AGENT_ORCH_ADMISSION_MAX_DISK_PERCENT`,
//! `AGENT_ORCH_ADMISSION_MAX_RUNNING_AGENTS`.

use std::env::VarError;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use orchestrator_diagnostics::Diagnostics;
use orchestrator_host_metrics::{
    evaluate, Decision, HostMetrics, Probe, Snapshot, SysinfoProbe, Thresholds, DEFAULT_INTERVAL,
};
use serde_json::{json, Value};

/// Supplies the host snapshot used for a decision.
pub(crate) type SnapshotSource = Arc<dyn Fn() -> Snapshot + Send + Sync>;

const LOG: &str = "admission";
/// The first start waits this many sample intervals for the sampler's first reading.
const FIRST_SAMPLE_INTERVALS: u32 = 2;

#[derive(Clone, Default)]
pub(crate) struct AdmissionConfig {
    pub(crate) thresholds: Thresholds,
    /// Replaces the real host sampler (tests).
    pub(crate) source: Option<SnapshotSource>,
}

impl AdmissionConfig {
    /// Reads the four limits from the daemon environment. An unset name leaves its limit off;
    /// any other value must be valid, or the daemon refuses to start.
    pub(crate) fn from_env() -> Result<Self, String> {
        Self::from_vars(|name| std::env::var(name))
    }

    /// [`Self::from_env`] over any variable reader, so validation needs no process environment.
    fn from_vars(read: impl Fn(&str) -> Result<String, VarError>) -> Result<Self, String> {
        Ok(Self {
            thresholds: Thresholds {
                max_cpu_percent: percent(&read, "AGENT_ORCH_ADMISSION_MAX_CPU_PERCENT")?,
                max_memory_percent: percent(&read, "AGENT_ORCH_ADMISSION_MAX_MEMORY_PERCENT")?,
                max_disk_percent: percent(&read, "AGENT_ORCH_ADMISSION_MAX_DISK_PERCENT")?,
                max_running_agents: count(&read, "AGENT_ORCH_ADMISSION_MAX_RUNNING_AGENTS")?,
            },
            source: None,
        })
    }
}

fn percent(
    read: &impl Fn(&str) -> Result<String, VarError>,
    name: &str,
) -> Result<Option<f64>, String> {
    limit(read, name, "expected a percentage from 0 to 100", |text| {
        text.parse::<f64>()
            .ok()
            .filter(|value| (0.0..=100.0).contains(value))
    })
}

fn count(
    read: &impl Fn(&str) -> Result<String, VarError>,
    name: &str,
) -> Result<Option<u32>, String> {
    limit(read, name, "expected a whole number, 0 or more", |text| {
        text.parse().ok()
    })
}

/// Reads one limit: `None` when unset, otherwise the parsed value or an error naming `name`.
fn limit<T>(
    read: &impl Fn(&str) -> Result<String, VarError>,
    name: &str,
    expected: &str,
    parse: impl Fn(&str) -> Option<T>,
) -> Result<Option<T>, String> {
    match read(name) {
        Ok(text) => parse(text.trim()).map(Some).ok_or_else(|| {
            format!("{name}={text:?} is invalid: {expected}; unset it to turn this limit off")
        }),
        Err(VarError::NotPresent) => Ok(None),
        Err(VarError::NotUnicode(_)) => Err(format!(
            "{name} is invalid: {expected}; the value is not valid Unicode"
        )),
    }
}

#[derive(Default)]
struct Status {
    last: Option<Decision>,
    deferred_decision: Option<Decision>,
    deferred_task_ids: Vec<String>,
}

pub(crate) struct AdmissionGate {
    config: AdmissionConfig,
    data_dir: PathBuf,
    diagnostics: Diagnostics,
    metrics: OnceLock<HostMetrics>,
    status: Mutex<Status>,
}

impl AdmissionGate {
    pub(crate) fn new(
        config: AdmissionConfig,
        data_dir: PathBuf,
        diagnostics: Diagnostics,
    ) -> Self {
        Self {
            config,
            data_dir,
            diagnostics,
            metrics: OnceLock::new(),
            status: Mutex::default(),
        }
    }

    /// Decides whether one more agent may start while `running_agents` run.
    /// Blocks once, on the first check that needs metrics, until the sampler has a reading
    /// (see `start_sampler`); later checks read its cache and never wait.
    pub(crate) fn check(&self, running_agents: usize) -> Decision {
        let thresholds = &self.config.thresholds;
        let snapshot = thresholds
            .needs_metrics()
            .then(|| match &self.config.source {
                Some(source) => source(),
                None => self
                    .metrics
                    .get_or_init(|| {
                        start_sampler(
                            SysinfoProbe::new(self.data_dir.clone()),
                            DEFAULT_INTERVAL,
                            &self.diagnostics,
                        )
                    })
                    .snapshot(),
            });
        evaluate(thresholds, snapshot.as_ref(), running_agents)
    }

    /// Records the outcome of a pass; returns true when the reason code
    /// changed (callers log only changes). `deferred_decision` is the pass's last
    /// deferring check, kept even when a later start in the pass was admitted.
    /// A pass with no candidates keeps the last decision and clears the deferred
    /// list and its decision.
    pub(crate) fn record(
        &self,
        decision: Option<&Decision>,
        deferred_decision: Option<&Decision>,
        deferred: Vec<String>,
    ) -> bool {
        let mut status = self.status.lock().unwrap_or_else(|e| e.into_inner());
        let previous = status.last.as_ref().map(|d| d.reason_code);
        status.deferred_task_ids = deferred;
        status.deferred_decision = deferred_decision.cloned();
        match decision {
            Some(decision) => {
                status.last = Some(decision.clone());
                previous != Some(decision.reason_code)
            }
            None => false,
        }
    }

    /// The `admission` object of `host.metrics`: `enabled`, the thresholds,
    /// the last decision (`null` before any start was considered), the task ids
    /// currently deferred and the decision that deferred them (`null` if none).
    pub(crate) fn to_json(&self) -> Value {
        let status = self.status.lock().unwrap_or_else(|e| e.into_inner());
        json!({
            "enabled": self.config.thresholds.any(),
            "thresholds": self.config.thresholds,
            "decision": status.last,
            "deferred_task_ids": status.deferred_task_ids,
            "deferred_decision": status.deferred_decision,
        })
    }
}

/// Starts the gate's sampler and waits up to two sample intervals for its first reading.
/// Without the wait the first start fails open on an empty cache, so a restart with a
/// backlog could admit it all at once. A reading still missing after the wait is logged,
/// and the check fails open as before.
fn start_sampler(probe: impl Probe, interval: Duration, diagnostics: &Diagnostics) -> HostMetrics {
    let metrics = HostMetrics::start(probe, interval);
    let wait = interval * FIRST_SAMPLE_INTERVALS;
    if !metrics.wait_for_first_sample(wait) {
        diagnostics.warn(
            LOG,
            "first_sample_missing",
            &[("waited_ms", &wait.as_millis().to_string())],
        );
    }
    metrics
}

#[cfg(test)]
mod tests {
    use super::*;
    use orchestrator_host_metrics::{
        Meter, MeterId, MeterKind, MeterState, ReasonCode, Unit, MIN_INTERVAL,
    };
    use std::ffi::OsString;
    use std::sync::mpsc;
    use std::thread;

    const CPU: &str = "AGENT_ORCH_ADMISSION_MAX_CPU_PERCENT";
    const MEMORY: &str = "AGENT_ORCH_ADMISSION_MAX_MEMORY_PERCENT";
    const DISK: &str = "AGENT_ORCH_ADMISSION_MAX_DISK_PERCENT";
    const RUNNING: &str = "AGENT_ORCH_ADMISSION_MAX_RUNNING_AGENTS";

    /// Builds the config from the daemon environment `pairs`; names not listed are unset.
    fn from_pairs(pairs: &[(&str, &str)]) -> Result<AdmissionConfig, String> {
        AdmissionConfig::from_vars(|name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.to_string())
                .ok_or(VarError::NotPresent)
        })
    }

    /// A refusal names the variable and says the value is invalid; the wording is not pinned.
    fn assert_refused(pairs: &[(&str, &str)], name: &str) {
        let error = from_pairs(pairs).err().expect("the config must be refused");
        assert!(
            error.starts_with(name) && error.contains("is invalid"),
            "{error}"
        );
    }

    #[test]
    fn unset_limits_stay_off() {
        let config = from_pairs(&[]).unwrap();
        assert_eq!(config.thresholds, Thresholds::default());
        assert!(!config.thresholds.any());
    }

    #[test]
    fn valid_limits_are_parsed_at_their_boundaries() {
        let config = from_pairs(&[
            (CPU, "0"),
            (MEMORY, "100"),
            (DISK, " 85.5 "),
            (RUNNING, "0"),
        ])
        .unwrap();
        assert_eq!(
            config.thresholds,
            Thresholds {
                max_cpu_percent: Some(0.0),
                max_memory_percent: Some(100.0),
                max_disk_percent: Some(85.5),
                max_running_agents: Some(0),
            }
        );
    }

    #[test]
    fn a_percentage_outside_0_to_100_is_refused_naming_the_variable() {
        for value in ["150", "-1", "NaN", "inf", ""] {
            assert_refused(&[(CPU, value)], CPU);
        }
    }

    #[test]
    fn a_count_must_be_a_whole_number_of_zero_or_more() {
        for value in ["-1", "2.5", "three", "4294967296", ""] {
            assert_refused(&[(RUNNING, value)], RUNNING);
        }
    }

    #[test]
    fn one_invalid_limit_refuses_the_whole_config() {
        assert_refused(&[(CPU, "50"), (RUNNING, "x")], RUNNING);
    }

    #[test]
    fn a_value_that_is_not_unicode_is_refused_naming_the_variable() {
        let error = AdmissionConfig::from_vars(|name| {
            if name == MEMORY {
                Err(VarError::NotUnicode(OsString::new()))
            } else {
                Err(VarError::NotPresent)
            }
        })
        .err()
        .expect("the config must be refused");
        assert!(
            error.starts_with(MEMORY) && error.contains("not valid Unicode"),
            "{error}"
        );
    }

    fn cpu_meter(percent: f64) -> Meter {
        Meter {
            meter: MeterId::Cpu,
            state: MeterState::Ok,
            kind: MeterKind::Utilization,
            unit: Unit::Percent,
            scope: None,
            value: Some(percent),
            total: None,
            observed_at: None,
            sample_interval_ms: 0,
            reason: None,
        }
    }

    fn cpu_limit(percent: f64) -> Thresholds {
        Thresholds {
            max_cpu_percent: Some(percent),
            ..Thresholds::default()
        }
    }

    /// Completes its first sample after `delay`, with CPU at 99 percent.
    struct Busy {
        delay: Duration,
    }

    impl Probe for Busy {
        fn sample(&mut self) -> Vec<Meter> {
            thread::sleep(self.delay);
            vec![cpu_meter(99.0)]
        }
    }

    /// Completes no sample until the test drops its sender.
    struct Wedged {
        release: mpsc::Receiver<()>,
    }

    impl Probe for Wedged {
        fn sample(&mut self) -> Vec<Meter> {
            let _ = self.release.recv();
            Vec::new()
        }
    }

    fn first_sample_warnings(diagnostics: &Diagnostics) -> Vec<Value> {
        diagnostics
            .lines()
            .iter()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|line| line["event"] == "first_sample_missing")
            .collect()
    }

    #[test]
    fn the_first_start_is_judged_on_the_first_sample_not_an_empty_cache() {
        let diagnostics = Diagnostics::memory();
        let sampler = start_sampler(
            Busy {
                delay: Duration::from_millis(100),
            },
            MIN_INTERVAL,
            &diagnostics,
        );
        let decision = evaluate(&cpu_limit(50.0), Some(&sampler.snapshot()), 0);
        assert_eq!(decision.reason_code, ReasonCode::CpuOverThreshold);
        assert!(first_sample_warnings(&diagnostics).is_empty());
    }

    #[test]
    fn a_sample_still_missing_after_two_intervals_fails_open_and_is_logged() {
        let (release, wedged) = mpsc::channel::<()>();
        let diagnostics = Diagnostics::memory();
        let sampler = start_sampler(Wedged { release: wedged }, MIN_INTERVAL, &diagnostics);
        let decision = evaluate(&cpu_limit(50.0), Some(&sampler.snapshot()), 0);
        assert_eq!(decision.reason_code, ReasonCode::AdmittedMetricUnknown);
        assert!(decision.admitted);
        let logged = first_sample_warnings(&diagnostics);
        assert_eq!(logged.len(), 1);
        assert_eq!(logged[0]["level"], "warn");
        drop(release);
    }
}
