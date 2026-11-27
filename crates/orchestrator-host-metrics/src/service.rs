//! Sampled cache. One worker thread samples a [`Probe`]; readers copy the
//! last result and never wait for it.

use crate::model::{rfc3339_utc, shape, Meter, MeterState, Snapshot, ALL_METERS};
use crate::SCHEMA_VERSION;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, SystemTime};

pub const DEFAULT_INTERVAL: Duration = Duration::from_secs(2);
/// Shortest allowed interval. CPU utilization is a difference between two
/// reads and the operating systems need about 200 ms between them.
pub const MIN_INTERVAL: Duration = Duration::from_millis(500);
/// A cached sample older than this many intervals is reported `unavailable`
/// instead of being served as current (a wedged or dead sampler).
pub const STALE_AFTER_INTERVALS: u32 = 5;

/// A source of readings. It runs only on the sampler thread, so it may block
/// and may keep state between samples (CPU utilization needs the previous
/// read). It returns the meters it could attempt; the cache fills in any
/// meter it omits as `unavailable`.
pub trait Probe: Send + 'static {
    fn sample(&mut self) -> Vec<Meter>;
}

struct Cached {
    observed: SystemTime,
    meters: Vec<Meter>,
}

struct State {
    stop: bool,
    cached: Option<Cached>,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    /// Signalled when a sample is cached, for `wait_for_first_sample`.
    sampled: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }
}

/// Handle to the sampler. Dropping it asks the worker to stop but does not
/// wait for it, so a probe blocked in the operating system cannot delay
/// shutdown; the thread ends when its sample returns or the process exits.
pub struct HostMetrics {
    shared: Arc<Shared>,
    interval: Duration,
}

impl HostMetrics {
    /// Starts sampling `probe` immediately and then every `interval`
    /// (raised to [`MIN_INTERVAL`] when shorter).
    pub fn start(probe: impl Probe, interval: Duration) -> Self {
        Self::start_observed(probe, interval, |_| {})
    }

    /// Like [`HostMetrics::start`], and also calls `observer` once per sample, on
    /// the sampler thread, with the same normalized readings the cache holds: the
    /// fixed order cpu, memory, disk, gpu, and a meter that is `unavailable` or
    /// `unsupported` carries its state and reason and no `value` or `total`. The
    /// readings have no `observed_at` and a zero `sample_interval_ms` (those are
    /// filled in when a snapshot is served), so an observer that needs a time takes
    /// its own. Nothing is delivered before the first sample completes, and a sample
    /// that finishes after the handle is dropped is not delivered (a delivery that
    /// has already started is not recalled).
    ///
    /// The observer runs after the cache holds the sample and with no lock held, so
    /// a slow observer never makes [`HostMetrics::snapshot`] wait or delays dropping
    /// the handle. It does run on the sampler thread, so the next sample waits for
    /// it. A cache not refreshed within [`STALE_AFTER_INTERVALS`] intervals goes
    /// stale: `snapshot` then reports every meter that was `ok` as `unavailable`
    /// until the sampler completes another sample. An observer that blocks that
    /// long therefore blinds `host.metrics`, and the observer must do a short,
    /// non-blocking hand-off only (push the readings to a queue or channel and
    /// return) and never wait on a lock, a file, the network or another thread. A
    /// panic inside it is caught and the sampler goes on; the observer is called
    /// again with the next sample.
    pub fn start_observed(
        mut probe: impl Probe,
        interval: Duration,
        mut observer: impl FnMut(&[Meter]) + Send + 'static,
    ) -> Self {
        let interval = interval.max(MIN_INTERVAL);
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                stop: false,
                cached: None,
            }),
            wake: Condvar::new(),
            sampled: Condvar::new(),
        });
        let worker = shared.clone();
        thread::Builder::new()
            .name("host-metrics".to_owned())
            .spawn(move || loop {
                let meters = normalize(probe.sample());
                let observed = SystemTime::now();
                {
                    let mut state = worker.lock();
                    state.cached = Some(Cached {
                        observed,
                        meters: meters.clone(),
                    });
                    worker.sampled.notify_all();
                    // Read last, just before the delivery: a handle dropped while the probe
                    // ran gets none. A drop after this read does not recall the call.
                    if state.stop {
                        return;
                    }
                }
                // No lock is held here, and a panicking observer must not end the sampler.
                let _ = catch_unwind(AssertUnwindSafe(|| observer(&meters)));
                let (state, _) = worker
                    .wake
                    .wait_timeout_while(worker.lock(), interval, |state| !state.stop)
                    .unwrap_or_else(|error| error.into_inner());
                if state.stop {
                    return;
                }
            })
            .expect("host metrics sampler thread starts");
        Self { shared, interval }
    }

    pub fn interval(&self) -> Duration {
        self.interval
    }

    /// Waits up to `timeout` for the first sample to complete and reports whether one
    /// is cached. It blocks the caller for at most `timeout`, so only call it where a
    /// bounded stall is acceptable.
    pub fn wait_for_first_sample(&self, timeout: Duration) -> bool {
        let (state, _) = self
            .shared
            .sampled
            .wait_timeout_while(self.shared.lock(), timeout, |state| state.cached.is_none())
            .unwrap_or_else(|error| error.into_inner());
        state.cached.is_some()
    }

    /// The last sample, without sampling. Holds the cache lock only to copy.
    pub fn snapshot(&self) -> Snapshot {
        self.snapshot_at(SystemTime::now())
    }

    pub(crate) fn snapshot_at(&self, now: SystemTime) -> Snapshot {
        let interval_ms = u64::try_from(self.interval.as_millis()).unwrap_or(u64::MAX);
        let cached = self
            .shared
            .lock()
            .cached
            .as_ref()
            .map(|cached| (cached.observed, cached.meters.clone()));
        let meters = match cached {
            None => ALL_METERS
                .iter()
                .map(|&id| {
                    let (kind, unit) = shape(id);
                    let mut meter =
                        Meter::unavailable(id, kind, unit, "no sample has completed yet");
                    meter.sample_interval_ms = interval_ms;
                    meter
                })
                .collect(),
            Some((observed, mut meters)) => {
                let observed_at = rfc3339_utc(observed);
                // A clock that stepped back makes the age zero, not stale.
                let age = now.duration_since(observed).unwrap_or(Duration::ZERO);
                let stale = age > self.interval * STALE_AFTER_INTERVALS;
                for meter in &mut meters {
                    meter.observed_at = Some(observed_at.clone());
                    meter.sample_interval_ms = interval_ms;
                    if stale && meter.state == MeterState::Ok {
                        *meter = Meter {
                            observed_at: meter.observed_at.take(),
                            sample_interval_ms: interval_ms,
                            ..Meter::missing(
                                meter.meter,
                                MeterState::Unavailable,
                                meter.kind,
                                meter.unit,
                                meter.scope.take(),
                                "the last sample is stale; the sampler is not running",
                            )
                        };
                    }
                }
                meters
            }
        };
        Snapshot {
            schema_version: SCHEMA_VERSION,
            sample_interval_ms: interval_ms,
            meters,
        }
    }
}

impl Drop for HostMetrics {
    fn drop(&mut self) {
        self.shared.lock().stop = true;
        self.shared.wake.notify_all();
    }
}

/// Enforces the wire invariants on whatever a probe returned: `ok` needs a
/// finite, non-negative value (a total, for capacity); every resource appears
/// at least once; order is fixed.
fn normalize(mut meters: Vec<Meter>) -> Vec<Meter> {
    for meter in &mut meters {
        if meter.state != MeterState::Ok {
            meter.value = None;
            meter.total = None;
            continue;
        }
        let usable = |number: Option<f64>| number.is_some_and(|n| n.is_finite() && n >= 0.0);
        let valid = usable(meter.value)
            && (meter.total.is_none() || usable(meter.total))
            && (meter.unit != crate::Unit::Percent || meter.value.is_some_and(|v| v <= 100.0));
        if !valid {
            *meter = Meter::missing(
                meter.meter,
                MeterState::Unavailable,
                meter.kind,
                meter.unit,
                meter.scope.take(),
                "the source returned an invalid reading",
            );
        }
    }
    let mut ordered = Vec::with_capacity(meters.len().max(ALL_METERS.len()));
    for id in ALL_METERS {
        let before = ordered.len();
        ordered.extend(meters.iter().filter(|meter| meter.meter == id).cloned());
        if ordered.len() == before {
            let (kind, unit) = shape(id);
            ordered.push(Meter::unavailable(
                id,
                kind,
                unit,
                "the source returned no reading",
            ));
        }
    }
    ordered
}

#[cfg(test)]
mod tests;
