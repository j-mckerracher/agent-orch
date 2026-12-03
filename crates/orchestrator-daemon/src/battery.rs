//! The low-battery dispatch pause (DPES-1273): the platform battery read, cached for a
//! short time, and the automatic pause it drives.
//!
//! Nothing samples between requests. While a threshold is set, the scheduler reads the
//! battery when it decides, cached for `SAMPLE_TTL`. Reporting reads the same cache and
//! predicts the decision without moving the pause, so it never waits on a launch. The
//! decision is `orchestrator_core::battery::next_paused`; this module supplies the reading,
//! keeps the pause state, and journals each start and end. A read and the decision it feeds
//! happen under one lock, so a reading is never paired with a pause state from another moment.

#[cfg(target_os = "macos")]
use std::process::Command;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::{Duration, Instant};

use orchestrator_core::battery::{next_paused, BatteryReading, LowBatteryThreshold};
use orchestrator_diagnostics::Diagnostics;
use serde_json::{json, Value};

const LOG: &str = "low_battery";
/// How long one read serves the decisions that follow it while a threshold is set.
pub(crate) const SAMPLE_TTL: Duration = Duration::from_secs(10);
/// How long one read serves reports while no threshold is set.
const PRESENCE_TTL: Duration = Duration::from_secs(600);
/// The longest the macOS battery report may take. A report that runs longer reads as unknown.
#[cfg(target_os = "macos")]
const READ_TIMEOUT: Duration = Duration::from_secs(2);
/// The most output kept from the macOS battery report. The report is a few lines.
#[cfg(target_os = "macos")]
const MAX_REPORT_BYTES: usize = 16 * 1024;

/// Supplies one battery reading: the platform read in production, a fixed one in tests.
pub(crate) type BatterySource = Arc<dyn Fn() -> BatteryReading + Send + Sync>;

/// The battery source for this machine.
pub(crate) fn platform_source() -> BatterySource {
    Arc::new(platform_reading)
}

#[derive(Default)]
struct State {
    /// The last platform read and when it was taken.
    sample: Option<(Instant, BatteryReading)>,
    /// Whether the automatic pause holds as of the last observation.
    paused: bool,
}

/// Holds the automatic pause for one daemon. The scheduler's decisions observe it; reports read it.
pub(crate) struct LowBatteryMonitor {
    source: BatterySource,
    diagnostics: Diagnostics,
    /// How long a read serves the decisions taken while a threshold is set.
    ttl: Duration,
    state: Mutex<State>,
}

impl LowBatteryMonitor {
    pub(crate) fn new(source: BatterySource, diagnostics: Diagnostics, ttl: Duration) -> Self {
        Self {
            source,
            diagnostics,
            ttl,
            state: Mutex::default(),
        }
    }

    /// Applies `threshold` to the battery at `now`: starts, holds or ends the automatic pause, and journals each start
    /// and end. With no threshold nothing is read and any pause ends. Returns whether the pause holds. Only the
    /// scheduler's decisions call this, under the work-pause gate.
    pub(crate) fn observe(&self, threshold: Option<LowBatteryThreshold>, now: Instant) -> bool {
        let mut state = lock(&self.state);
        self.decide(&mut state, threshold, now).1
    }

    /// The reading and whether the pause would hold for it, for reporting. It moves nothing: only `observe` changes the
    /// pause. The prediction applies the same rule to the same reading, so it agrees with the next decision, and one
    /// lock covers both.
    pub(crate) fn readout(
        &self,
        threshold: Option<LowBatteryThreshold>,
        now: Instant,
    ) -> (BatteryReading, bool) {
        let mut state = lock(&self.state);
        let ttl = if threshold.is_some() {
            self.ttl
        } else {
            PRESENCE_TTL
        };
        let reading = read(&mut state, &self.source, now, ttl);
        (reading, next_paused(state.paused, reading, threshold))
    }

    /// Whether the automatic pause holds as of the last observation. Tests read the pause through this.
    #[cfg(test)]
    pub(crate) fn holding(&self) -> bool {
        lock(&self.state).paused
    }

    /// Whether the pause holds, or would hold for `threshold`, without reading the battery and without waiting on a
    /// read in progress: the idle check calls this under the IPC activity lock. The scheduler's last decision holds
    /// first. Otherwise a fresh cached reading decides. Anything else counts as held, so the answer keeps the daemon
    /// up until a pass has read and decided, and a read in progress counts as held too.
    pub(crate) fn may_hold(&self, threshold: Option<LowBatteryThreshold>, now: Instant) -> bool {
        let state = match self.state.try_lock() {
            Ok(state) => state,
            Err(TryLockError::Poisoned(error)) => error.into_inner(),
            Err(TryLockError::WouldBlock) => return true,
        };
        if state.paused {
            return true;
        }
        let Some(threshold) = threshold else {
            return false;
        };
        match state.sample {
            Some((taken, reading)) if now.saturating_duration_since(taken) < self.ttl => {
                next_paused(false, reading, Some(threshold))
            }
            _ => true,
        }
    }

    /// Reads the battery (only while a threshold is set) and moves the pause to the decision it gives, under the
    /// caller's lock. Journals a change; returns the reading the decision used and whether the pause holds.
    fn decide(
        &self,
        state: &mut State,
        threshold: Option<LowBatteryThreshold>,
        now: Instant,
    ) -> (BatteryReading, bool) {
        // With no threshold the reading is not consulted: no threshold never holds.
        let reading = match threshold {
            Some(_) => read(state, &self.source, now, self.ttl),
            None => BatteryReading::Unavailable,
        };
        let next = next_paused(state.paused, reading, threshold);
        if next != state.paused {
            state.paused = next;
            journal(&self.diagnostics, next, reading, threshold);
        }
        (reading, next)
    }
}

/// The reading at `now`: the sample while it is younger than `ttl`, else a new platform read. It runs under the state
/// lock, so every decision and report applies the reading it was taken with, in order.
fn read(state: &mut State, source: &BatterySource, now: Instant, ttl: Duration) -> BatteryReading {
    if let Some((taken, reading)) = state.sample {
        if now.saturating_duration_since(taken) < ttl {
            return reading;
        }
    }
    let reading = source();
    state.sample = Some((now, reading));
    reading
}

/// One journal line per change, in the daemon's diagnostics log beside `settings_changed`.
fn journal(
    diagnostics: &Diagnostics,
    paused: bool,
    reading: BatteryReading,
    threshold: Option<LowBatteryThreshold>,
) {
    let threshold_text =
        threshold.map_or_else(|| "off".to_owned(), |value| value.percent().to_string());
    let percent_text = match reading {
        BatteryReading::Known { percent, .. } => percent.to_string(),
        BatteryReading::Unavailable
        | BatteryReading::Unknown
        | BatteryReading::AcPowerUnknownCharge => "unknown".to_owned(),
    };
    if paused {
        diagnostics.info(
            LOG,
            "pause_started",
            &[
                ("percent", &percent_text),
                ("threshold_percent", &threshold_text),
            ],
        );
        return;
    }
    let reason = match (threshold, reading) {
        (None, _) => "threshold_off",
        (
            Some(_),
            BatteryReading::Known {
                on_ac_power: true, ..
            }
            | BatteryReading::AcPowerUnknownCharge,
        ) => "on_ac_power",
        (Some(_), BatteryReading::Known { .. }) => "recovered",
        (Some(_), BatteryReading::Unavailable) => "no_battery",
        (Some(_), BatteryReading::Unknown) => "unreadable",
    };
    diagnostics.info(
        LOG,
        "pause_ended",
        &[
            ("reason", reason),
            ("percent", &percent_text),
            ("threshold_percent", &threshold_text),
        ],
    );
}

/// The `low_battery` object of `settings.get`: whether this machine has a battery the pause can read,
/// whether the automatic pause holds, and the reading behind it.
pub(crate) fn status_wire(reading: BatteryReading, paused: bool) -> Value {
    let (percent, on_ac_power) = match reading {
        BatteryReading::Known {
            percent,
            on_ac_power,
        } => (Some(percent), Some(on_ac_power)),
        BatteryReading::AcPowerUnknownCharge => (None, Some(true)),
        BatteryReading::Unavailable | BatteryReading::Unknown => (None, None),
    };
    json!({
        "supported": reading != BatteryReading::Unavailable,
        "paused": paused,
        "percent": percent,
        "on_ac_power": on_ac_power,
    })
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(target_os = "macos")]
fn platform_reading() -> BatteryReading {
    // `pmset -g batt` is the platform's own battery report. The shared bounded runner caps its time and output, so a
    // stalled report reads as unknown and the pause keeps its decision.
    let mut command = Command::new("/usr/bin/pmset");
    command.args(["-g", "batt"]);
    match orchestrator_git::process::run_bounded(&mut command, READ_TIMEOUT, MAX_REPORT_BYTES) {
        Ok(output) if output.status.success() => {
            parse_pmset_batt(&String::from_utf8_lossy(&output.stdout))
        }
        _ => BatteryReading::Unknown,
    }
}

#[cfg(windows)]
fn platform_reading() -> BatteryReading {
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};

    let mut status = SYSTEM_POWER_STATUS {
        ACLineStatus: 0,
        BatteryFlag: 0,
        BatteryLifePercent: 0,
        SystemStatusFlag: 0,
        BatteryLifeTime: 0,
        BatteryFullLifeTime: 0,
    };
    // SAFETY: `status` is a live, writable SYSTEM_POWER_STATUS, and the call writes only into it.
    let read = unsafe { GetSystemPowerStatus(&mut status) };
    if read == 0 {
        return BatteryReading::Unknown;
    }
    power_status_reading(
        status.BatteryFlag,
        status.ACLineStatus,
        status.BatteryLifePercent,
    )
}

/// Elsewhere the pause has no battery to read, so it is never active and the setting is disabled.
#[cfg(not(any(target_os = "macos", windows)))]
fn platform_reading() -> BatteryReading {
    BatteryReading::Unavailable
}

/// The reading in `pmset -g batt` output. The report must name its power source. On AC power with no internal battery
/// line, the machine has no battery. On AC power with a battery line whose charge is unreadable, the power source is
/// still known. On battery power the charge must be readable; anything else is unknown.
#[cfg(any(target_os = "macos", test))]
fn parse_pmset_batt(text: &str) -> BatteryReading {
    let source = text
        .split_once("drawing from '")
        .and_then(|(_, rest)| rest.split_once('\''))
        .map(|(name, _)| name);
    let Some(source) = source else {
        return BatteryReading::Unknown;
    };
    let Some(battery) = text.lines().find(|line| line.contains("InternalBattery")) else {
        return match source {
            "AC Power" => BatteryReading::Unavailable,
            _ => BatteryReading::Unknown,
        };
    };
    let percent = battery
        .split_once('%')
        .and_then(|(before, _)| before.rsplit(|c: char| !c.is_ascii_digit()).next())
        .and_then(|digits| digits.parse::<u8>().ok())
        .filter(|percent| *percent <= 100);
    match (percent, source) {
        (Some(percent), "AC Power") => BatteryReading::Known {
            percent,
            on_ac_power: true,
        },
        (None, "AC Power") => BatteryReading::AcPowerUnknownCharge,
        (Some(percent), "Battery Power") => BatteryReading::Known {
            percent,
            on_ac_power: false,
        },
        _ => BatteryReading::Unknown,
    }
}

/// Maps `GetSystemPowerStatus` fields to a reading. A `BatteryFlag` of 255 means the flags are unknown: they are no
/// evidence of "no battery", and the AC line status still stands. A charge above 100 is unknown.
#[cfg(any(windows, test))]
fn power_status_reading(
    battery_flag: u8,
    ac_line_status: u8,
    battery_life_percent: u8,
) -> BatteryReading {
    const UNKNOWN: u8 = 0xFF;
    const NO_SYSTEM_BATTERY: u8 = 0x80;
    if battery_flag != UNKNOWN && battery_flag & NO_SYSTEM_BATTERY != 0 {
        return BatteryReading::Unavailable;
    }
    let charge = (battery_life_percent <= 100).then_some(battery_life_percent);
    match (ac_line_status, charge) {
        (1, Some(percent)) => BatteryReading::Known {
            percent,
            on_ac_power: true,
        },
        (1, None) => BatteryReading::AcPowerUnknownCharge,
        (0, Some(percent)) => BatteryReading::Known {
            percent,
            on_ac_power: false,
        },
        _ => BatteryReading::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    const ON_BATTERY: &str = "Now drawing from 'Battery Power'\n \
        -InternalBattery-0 (id=4653155)\t87%; discharging; 5:32 remaining present: true\n";
    const ON_AC_CHARGED: &str = "Now drawing from 'AC Power'\n \
        -InternalBattery-0 (id=4653155)\t100%; charged; 0:00 remaining present: true\n";

    #[test]
    fn pmset_reads_the_charge_and_power_source_on_battery() {
        assert_eq!(
            parse_pmset_batt(ON_BATTERY),
            BatteryReading::Known {
                percent: 87,
                on_ac_power: false
            }
        );
    }

    #[test]
    fn pmset_reads_a_charged_battery_on_mains_power() {
        assert_eq!(
            parse_pmset_batt(ON_AC_CHARGED),
            BatteryReading::Known {
                percent: 100,
                on_ac_power: true
            }
        );
    }

    #[test]
    fn pmset_on_mains_power_without_an_internal_battery_reads_as_no_battery() {
        assert_eq!(
            parse_pmset_batt("Now drawing from 'AC Power'\n"),
            BatteryReading::Unavailable
        );
    }

    #[test]
    fn pmset_on_mains_power_with_an_unreadable_charge_still_reads_the_power_source() {
        assert_eq!(
            parse_pmset_batt("Now drawing from 'AC Power'\n -InternalBattery-0 (id=1)\tcharging\n"),
            BatteryReading::AcPowerUnknownCharge
        );
    }

    #[test]
    fn pmset_output_without_a_recognized_power_source_is_unknown() {
        assert_eq!(parse_pmset_batt(""), BatteryReading::Unknown);
        assert_eq!(
            parse_pmset_batt("unexpected text\n"),
            BatteryReading::Unknown
        );
    }

    #[test]
    fn pmset_battery_line_without_a_charge_on_battery_power_is_unknown() {
        assert_eq!(
            parse_pmset_batt(
                "Now drawing from 'Battery Power'\n -InternalBattery-0 (id=1)\tdischarging\n"
            ),
            BatteryReading::Unknown
        );
    }

    #[test]
    fn pmset_from_an_unrecognized_power_source_is_unknown() {
        assert_eq!(
            parse_pmset_batt(
                "Now drawing from 'UPS Power'\n -InternalBattery-0 (id=1)\t55%; discharging\n"
            ),
            BatteryReading::Unknown
        );
        assert_eq!(
            parse_pmset_batt("Now drawing from 'UPS Power'\n"),
            BatteryReading::Unknown
        );
    }

    #[test]
    fn power_status_reads_the_charge_on_battery() {
        assert_eq!(
            power_status_reading(2, 0, 14),
            BatteryReading::Known {
                percent: 14,
                on_ac_power: false
            }
        );
    }

    #[test]
    fn power_status_reads_a_charging_battery_on_mains_power() {
        assert_eq!(
            power_status_reading(8, 1, 100),
            BatteryReading::Known {
                percent: 100,
                on_ac_power: true
            }
        );
    }

    #[test]
    fn power_status_on_mains_power_with_an_unknown_charge_reads_the_power_source() {
        assert_eq!(
            power_status_reading(1, 1, 255),
            BatteryReading::AcPowerUnknownCharge
        );
    }

    #[test]
    fn power_status_with_no_system_battery_reads_as_no_battery() {
        assert_eq!(
            power_status_reading(128, 1, 255),
            BatteryReading::Unavailable
        );
    }

    #[test]
    fn power_status_with_an_unknown_flag_is_unknown_not_no_battery() {
        assert_eq!(power_status_reading(255, 255, 255), BatteryReading::Unknown);
    }

    #[test]
    fn power_status_with_unknown_flags_still_reads_the_ac_line() {
        assert_eq!(
            power_status_reading(255, 1, 255),
            BatteryReading::AcPowerUnknownCharge
        );
        assert_eq!(
            power_status_reading(255, 1, 80),
            BatteryReading::Known {
                percent: 80,
                on_ac_power: true
            }
        );
        assert_eq!(
            power_status_reading(255, 0, 40),
            BatteryReading::Known {
                percent: 40,
                on_ac_power: false
            }
        );
        assert_eq!(power_status_reading(255, 0, 255), BatteryReading::Unknown);
    }

    #[test]
    fn power_status_with_an_unknown_ac_line_or_an_unknown_charge_on_battery_is_unknown() {
        assert_eq!(power_status_reading(1, 255, 50), BatteryReading::Unknown);
        assert_eq!(power_status_reading(1, 0, 255), BatteryReading::Unknown);
    }

    /// A source that counts its reads and always returns `reading`.
    fn counting(reading: BatteryReading) -> (BatterySource, Arc<AtomicUsize>) {
        let reads = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&reads);
        let source: BatterySource = Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            reading
        });
        (source, reads)
    }

    fn monitor(source: BatterySource) -> LowBatteryMonitor {
        LowBatteryMonitor::new(source, Diagnostics::memory(), SAMPLE_TTL)
    }

    fn threshold(percent: u8) -> Option<LowBatteryThreshold> {
        LowBatteryThreshold::new(percent)
    }

    #[test]
    fn a_sample_serves_decisions_until_the_ttl_passes() {
        let (source, reads) = counting(BatteryReading::Known {
            percent: 60,
            on_ac_power: false,
        });
        let monitor = monitor(source);
        let start = Instant::now();
        monitor.observe(threshold(20), start);
        monitor.observe(threshold(20), start + Duration::from_secs(1));
        assert_eq!(reads.load(Ordering::SeqCst), 1);
        monitor.observe(threshold(20), start + SAMPLE_TTL);
        assert_eq!(reads.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn no_threshold_reads_nothing_and_ends_a_running_pause() {
        let (source, reads) = counting(BatteryReading::Known {
            percent: 5,
            on_ac_power: false,
        });
        let monitor = monitor(source);
        let start = Instant::now();
        assert!(monitor.observe(threshold(20), start));
        assert!(!monitor.observe(None, start + SAMPLE_TTL * 2));
        assert_eq!(reads.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn the_automatic_pause_starts_below_the_threshold_holds_to_the_margin_and_lifts_on_mains() {
        let current = Arc::new(Mutex::new(BatteryReading::Known {
            percent: 60,
            on_ac_power: false,
        }));
        let source = Arc::clone(&current);
        let monitor = monitor(Arc::new(move || *lock_reading(&source)));
        let start = Instant::now();
        let at = |minutes: u64| start + Duration::from_secs(60 * minutes);
        let set = |reading: BatteryReading| *lock_reading(&current) = reading;
        let battery = |percent: u8| BatteryReading::Known {
            percent,
            on_ac_power: false,
        };

        assert!(!monitor.observe(threshold(20), at(0)));
        set(battery(19));
        assert!(monitor.observe(threshold(20), at(1)));
        set(battery(24));
        assert!(monitor.observe(threshold(20), at(2)));
        set(battery(25));
        assert!(!monitor.observe(threshold(20), at(3)));
        set(battery(10));
        assert!(monitor.observe(threshold(20), at(4)));
        set(BatteryReading::Known {
            percent: 10,
            on_ac_power: true,
        });
        assert!(!monitor.observe(threshold(20), at(5)));
    }

    #[test]
    fn mains_power_with_an_unknown_charge_lifts_a_running_pause_in_the_same_reading() {
        let current = Arc::new(Mutex::new(BatteryReading::Known {
            percent: 14,
            on_ac_power: false,
        }));
        let source = Arc::clone(&current);
        let monitor = monitor(Arc::new(move || *lock_reading(&source)));
        let start = Instant::now();
        assert!(monitor.observe(threshold(20), start));
        *lock_reading(&current) = BatteryReading::AcPowerUnknownCharge;
        assert_eq!(
            monitor.readout(threshold(20), start + SAMPLE_TTL),
            (BatteryReading::AcPowerUnknownCharge, false)
        );
        assert!(
            monitor.holding(),
            "a report leaves the pause to the scheduler"
        );
        assert!(!monitor.observe(threshold(20), start + SAMPLE_TTL));
        assert!(!monitor.holding());
    }

    #[test]
    fn turning_the_threshold_off_lifts_a_running_pause() {
        let (source, _) = counting(BatteryReading::Known {
            percent: 5,
            on_ac_power: false,
        });
        let monitor = monitor(source);
        let start = Instant::now();
        assert!(monitor.observe(threshold(20), start));
        assert!(!monitor.observe(None, start + SAMPLE_TTL));
    }

    #[test]
    fn readout_reports_the_reading_and_the_decision_for_that_reading() {
        let current = Arc::new(Mutex::new(BatteryReading::Known {
            percent: 19,
            on_ac_power: false,
        }));
        let source = Arc::clone(&current);
        let monitor = monitor(Arc::new(move || *lock_reading(&source)));
        let start = Instant::now();
        let at = |minutes: u64| start + Duration::from_secs(60 * minutes);

        assert!(monitor.observe(threshold(20), at(0)));
        assert_eq!(
            monitor.readout(threshold(20), at(0)),
            (
                BatteryReading::Known {
                    percent: 19,
                    on_ac_power: false
                },
                true
            )
        );
        *lock_reading(&current) = BatteryReading::Known {
            percent: 24,
            on_ac_power: false,
        };
        assert_eq!(
            monitor.readout(threshold(20), at(1)),
            (
                BatteryReading::Known {
                    percent: 24,
                    on_ac_power: false
                },
                true
            )
        );
        *lock_reading(&current) = BatteryReading::Known {
            percent: 14,
            on_ac_power: true,
        };
        assert_eq!(
            monitor.readout(threshold(20), at(2)),
            (
                BatteryReading::Known {
                    percent: 14,
                    on_ac_power: true
                },
                false
            )
        );
    }

    #[test]
    fn readout_predicts_the_decision_without_moving_the_pause() {
        let (source, _) = counting(BatteryReading::Known {
            percent: 19,
            on_ac_power: false,
        });
        let monitor = monitor(source);
        let start = Instant::now();
        assert_eq!(
            monitor.readout(threshold(20), start),
            (
                BatteryReading::Known {
                    percent: 19,
                    on_ac_power: false
                },
                true
            )
        );
        assert!(!monitor.holding(), "a report must not start the pause");
        assert!(
            monitor.observe(threshold(20), start),
            "the decision then agrees with the report"
        );
        assert!(monitor.holding());
    }

    #[test]
    fn readout_without_a_threshold_reads_the_battery_once_per_presence_interval() {
        let (source, reads) = counting(BatteryReading::Unavailable);
        let monitor = monitor(source);
        let start = Instant::now();
        assert_eq!(
            monitor.readout(None, start),
            (BatteryReading::Unavailable, false)
        );
        monitor.readout(None, start + Duration::from_secs(60));
        assert_eq!(reads.load(Ordering::SeqCst), 1);
        monitor.readout(None, start + PRESENCE_TTL);
        assert_eq!(reads.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn may_hold_answers_from_the_last_decision_even_after_the_reading_recovers() {
        let current = Arc::new(Mutex::new(BatteryReading::Known {
            percent: 14,
            on_ac_power: false,
        }));
        let source = Arc::clone(&current);
        let monitor = monitor(Arc::new(move || *lock_reading(&source)));
        let start = Instant::now();
        assert!(monitor.observe(threshold(20), start));
        *lock_reading(&current) = BatteryReading::AcPowerUnknownCharge;
        // The scheduler has not observed the recovery yet, so the idle answer still reports the hold.
        assert!(monitor.may_hold(threshold(20), start));
    }

    #[test]
    fn may_hold_trusts_only_a_fresh_reading_and_counts_the_rest_as_held() {
        let (source, _) = counting(BatteryReading::Known {
            percent: 90,
            on_ac_power: false,
        });
        let monitor = monitor(source);
        let start = Instant::now();
        assert!(
            monitor.may_hold(threshold(20), start),
            "no reading yet counts as held"
        );
        assert!(!monitor.observe(threshold(20), start));
        assert!(!monitor.may_hold(threshold(20), start + Duration::from_secs(1)));
        assert!(
            monitor.may_hold(threshold(20), start + SAMPLE_TTL),
            "a stale reading counts as held"
        );
    }

    #[test]
    fn may_hold_reads_nothing_and_counts_a_read_in_progress_as_held() {
        let (source, reads) = counting(BatteryReading::Known {
            percent: 90,
            on_ac_power: false,
        });
        let monitor = monitor(source);
        let start = Instant::now();
        assert!(!monitor.observe(threshold(20), start));
        let read_in_progress = lock(&monitor.state);
        assert!(monitor.may_hold(threshold(20), start + SAMPLE_TTL * 2));
        drop(read_in_progress);
        assert_eq!(
            reads.load(Ordering::SeqCst),
            1,
            "the idle answer reads no battery"
        );
    }

    #[test]
    fn may_hold_without_a_threshold_follows_only_the_last_decision() {
        let (source, _) = counting(BatteryReading::Known {
            percent: 5,
            on_ac_power: false,
        });
        let monitor = monitor(source);
        let start = Instant::now();
        assert!(!monitor.may_hold(None, start));
        assert!(monitor.observe(threshold(20), start));
        assert!(
            monitor.may_hold(None, start),
            "the pause ends only at the next observation"
        );
        assert!(!monitor.observe(None, start));
        assert!(!monitor.may_hold(None, start));
    }

    fn lock_reading(current: &Mutex<BatteryReading>) -> MutexGuard<'_, BatteryReading> {
        current.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
