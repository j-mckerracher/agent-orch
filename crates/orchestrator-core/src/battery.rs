//! Low-battery dispatch pause (DPES-1273): the threshold a user sets and the decision that
//! follows from each battery reading. No I/O here; the daemon reads the platform battery
//! and passes the reading in.

/// The lowest threshold a user may set, in percent of full charge.
pub const LOW_BATTERY_MIN_PERCENT: u8 = 5;
/// The highest threshold a user may set. Dispatch resumes at this plus the margin, which is 100.
pub const LOW_BATTERY_MAX_PERCENT: u8 = 95;
/// Once paused, dispatch resumes only when the charge reaches the threshold plus this margin.
pub const LOW_BATTERY_RESUME_MARGIN_PERCENT: u8 = 5;

/// A low-battery threshold: a whole percent from [`LOW_BATTERY_MIN_PERCENT`] to [`LOW_BATTERY_MAX_PERCENT`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LowBatteryThreshold(u8);

impl LowBatteryThreshold {
    /// The threshold for `percent`, or `None` outside the allowed range.
    pub fn new(percent: u8) -> Option<Self> {
        (LOW_BATTERY_MIN_PERCENT..=LOW_BATTERY_MAX_PERCENT)
            .contains(&percent)
            .then_some(Self(percent))
    }

    pub fn percent(self) -> u8 {
        self.0
    }
}

/// What the platform reports about the battery at one read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BatteryReading {
    /// No battery on this machine, or no battery read on this platform.
    Unavailable,
    /// A battery exists but this read could not be trusted: neither its charge nor its power source is known.
    Unknown,
    /// The machine runs on mains power, but the charge is not reported. Mains power never holds the pause.
    AcPowerUnknownCharge,
    /// The charge in percent of full, and whether the machine runs on mains power.
    Known { percent: u8, on_ac_power: bool },
}

/// Whether the automatic pause holds after `reading`, given whether it held before.
///
/// - No threshold: never paused.
/// - On mains power (charging or full), with or without a readable charge: never paused, and a pause lifts at once.
/// - On battery: paused below the threshold; once paused, held until the charge reaches the threshold plus
///   [`LOW_BATTERY_RESUME_MARGIN_PERCENT`].
/// - No battery: never paused.
/// - Unknown reading: the previous decision holds, so a failed read neither starts nor ends a pause.
pub fn next_paused(
    paused: bool,
    reading: BatteryReading,
    threshold: Option<LowBatteryThreshold>,
) -> bool {
    let Some(threshold) = threshold else {
        return false;
    };
    match reading {
        BatteryReading::Unavailable => false,
        BatteryReading::Unknown => paused,
        BatteryReading::AcPowerUnknownCharge
        | BatteryReading::Known {
            on_ac_power: true, ..
        } => false,
        BatteryReading::Known {
            percent,
            on_ac_power: false,
        } => {
            let limit = if paused {
                threshold.percent() + LOW_BATTERY_RESUME_MARGIN_PERCENT
            } else {
                threshold.percent()
            };
            percent < limit
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn threshold(percent: u8) -> Option<LowBatteryThreshold> {
        LowBatteryThreshold::new(percent)
    }

    fn battery(percent: u8) -> BatteryReading {
        BatteryReading::Known {
            percent,
            on_ac_power: false,
        }
    }

    fn mains(percent: u8) -> BatteryReading {
        BatteryReading::Known {
            percent,
            on_ac_power: true,
        }
    }

    #[test]
    fn threshold_accepts_only_the_five_to_ninety_five_range() {
        assert_eq!(LowBatteryThreshold::new(4), None);
        assert_eq!(
            LowBatteryThreshold::new(5).map(LowBatteryThreshold::percent),
            Some(5)
        );
        assert_eq!(
            LowBatteryThreshold::new(95).map(LowBatteryThreshold::percent),
            Some(95)
        );
        assert_eq!(LowBatteryThreshold::new(96), None);
    }

    #[test]
    fn no_threshold_never_pauses_even_when_already_paused() {
        assert!(!next_paused(false, battery(1), None));
        assert!(!next_paused(true, battery(1), None));
    }

    #[test]
    fn pauses_only_strictly_below_the_threshold_on_battery() {
        assert!(next_paused(false, battery(19), threshold(20)));
        assert!(!next_paused(false, battery(20), threshold(20)));
    }

    #[test]
    fn a_pause_holds_until_the_charge_reaches_threshold_plus_the_margin() {
        assert!(next_paused(true, battery(20), threshold(20)));
        assert!(next_paused(true, battery(24), threshold(20)));
        assert!(!next_paused(true, battery(25), threshold(20)));
    }

    #[test]
    fn mains_power_never_pauses_and_lifts_a_pause_at_once() {
        assert!(!next_paused(false, mains(1), threshold(20)));
        assert!(!next_paused(true, mains(10), threshold(20)));
    }

    #[test]
    fn mains_power_lifts_a_pause_even_when_the_charge_is_unknown() {
        assert!(!next_paused(
            true,
            BatteryReading::AcPowerUnknownCharge,
            threshold(20)
        ));
        assert!(!next_paused(
            false,
            BatteryReading::AcPowerUnknownCharge,
            threshold(20)
        ));
    }

    #[test]
    fn an_unknown_reading_keeps_the_previous_decision() {
        assert!(!next_paused(false, BatteryReading::Unknown, threshold(20)));
        assert!(next_paused(true, BatteryReading::Unknown, threshold(20)));
    }

    #[test]
    fn no_battery_never_pauses() {
        assert!(!next_paused(
            false,
            BatteryReading::Unavailable,
            threshold(20)
        ));
        assert!(!next_paused(
            true,
            BatteryReading::Unavailable,
            threshold(20)
        ));
    }

    #[test]
    fn a_threshold_of_ninety_five_resumes_only_at_full_charge() {
        assert!(next_paused(true, battery(99), threshold(95)));
        assert!(!next_paused(true, battery(100), threshold(95)));
    }
}
