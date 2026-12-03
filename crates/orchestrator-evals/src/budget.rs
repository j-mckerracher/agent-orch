//! The live tier's money limit. Dollar figures are price-table estimates, never bills. A trial starts only when its cap fits
//! beside the spend so far and the judge reserve that is still unspent. Missing usage is charged at the cap, because the
//! trial may have spent up to it.

use crate::model::{Error, Result};

/// A run's budget and its totals, in USD. Judge calls draw on the reserve first.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Budget {
    total: f64,
    per_trial_cap: f64,
    judge_reserve: f64,
    /// Every settled charge: trial spend and judge spend.
    spent: f64,
    /// The caps of the trials that are running.
    reserved: f64,
    /// The part of `spent` that judge calls took.
    judge_spent: f64,
}

/// A dollar figure that is finite and above zero. `what` names it in the error.
pub fn positive_usd(what: &str, value: f64) -> Result<f64> {
    if value.is_finite() && value > 0.0 {
        Ok(value)
    } else {
        Err(Error::Message(format!(
            "{what} must be a finite amount above zero, got {value}"
        )))
    }
}

/// A dollar figure that is finite and not below zero. `what` names it in the error.
pub fn non_negative_usd(what: &str, value: f64) -> Result<f64> {
    if value.is_finite() && value >= 0.0 {
        Ok(value)
    } else {
        Err(Error::Message(format!(
            "{what} must be a finite amount of zero or more, got {value}"
        )))
    }
}

impl Budget {
    /// A budget of `total`, with `per_trial_cap` for each trial and `judge_reserve` held back for judge calls. The total and the
    /// cap must be finite and above zero, and the reserve must be finite and not negative. An invalid figure is never stored.
    pub fn new(total: f64, per_trial_cap: f64, judge_reserve: f64) -> Result<Self> {
        Ok(Self {
            total: positive_usd("the budget", total)?,
            per_trial_cap: positive_usd("the per-trial cap", per_trial_cap)?,
            judge_reserve: non_negative_usd("the judge reserve", judge_reserve)?,
            spent: 0.0,
            reserved: 0.0,
            judge_spent: 0.0,
        })
    }

    pub fn total(&self) -> f64 {
        self.total
    }

    pub fn per_trial_cap(&self) -> f64 {
        self.per_trial_cap
    }

    pub fn spent(&self) -> f64 {
        self.spent
    }

    /// Reserves one trial's cap when it fits beside the spend, the running trials and the unspent judge reserve.
    pub fn admit_trial(&mut self) -> bool {
        if self.committed() + self.per_trial_cap > self.total {
            return false;
        }
        self.reserved += self.per_trial_cap;
        true
    }

    /// Ends a trial's reservation and charges its spend. `None` means usage was missing, so the cap is charged.
    pub fn settle_trial(&mut self, estimated_usd: Option<f64>) {
        self.reserved = (self.reserved - self.per_trial_cap).max(0.0);
        self.spent += estimated_usd.unwrap_or(self.per_trial_cap);
    }

    /// Whether a trial's estimated spend so far has reached its cap.
    pub fn cap_reached(&self, estimated_usd: f64) -> bool {
        estimated_usd >= self.per_trial_cap
    }

    /// Whether a judge call with `call_cap` fits. Judge calls may use the reserve, so only the total limits them.
    pub fn admit_judge(&self, call_cap: f64) -> bool {
        self.spent + self.reserved + call_cap <= self.total
    }

    /// Charges a judge call's spend. `None` means the call reported no tokens, so its cap is charged.
    pub fn settle_judge(&mut self, estimated_usd: Option<f64>, call_cap: f64) {
        let charge = estimated_usd.unwrap_or(call_cap);
        self.spent += charge;
        self.judge_spent += charge;
    }

    fn committed(&self) -> f64 {
        self.spent + self.reserved + (self.judge_reserve - self.judge_spent).max(0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_trial_waits_for_room_under_the_total() {
        let mut budget = Budget::new(1.0, 0.6, 0.0).expect("valid budget");
        assert!(budget.admit_trial());
        budget.settle_trial(Some(0.5));
        assert!(
            !budget.admit_trial(),
            "0.5 spent plus a 0.6 cap is over 1.0"
        );
    }

    #[test]
    fn the_judge_reserve_holds_back_room_until_judge_calls_spend_it() {
        let mut budget = Budget::new(2.0, 0.6, 1.5).expect("valid budget");
        assert!(
            !budget.admit_trial(),
            "a 1.5 reserve plus a 0.6 cap is over 2.0"
        );
        assert!(budget.admit_judge(0.25));
        budget.settle_judge(Some(0.25), 0.25);
        assert_eq!(budget.spent(), 0.25);
    }

    #[test]
    fn missing_usage_is_charged_at_the_cap() {
        let mut budget = Budget::new(10.0, 0.6, 0.0).expect("valid budget");
        assert!(budget.admit_trial());
        budget.settle_trial(None);
        assert_eq!(budget.spent(), 0.6);
    }

    #[test]
    fn non_finite_or_out_of_range_money_is_never_stored() {
        assert!(
            Budget::new(f64::NAN, 0.6, 0.0).is_err(),
            "NaN admits every trial"
        );
        assert!(Budget::new(f64::INFINITY, 0.6, 0.0).is_err());
        assert!(
            Budget::new(1.0, 0.0, 0.0).is_err(),
            "a zero cap admits nothing"
        );
        assert!(Budget::new(1.0, f64::NAN, 0.0).is_err());
        assert!(Budget::new(1.0, 0.6, -0.5).is_err(), "a negative reserve");
        assert!(Budget::new(1.0, 0.6, f64::NAN).is_err());
        assert!(Budget::new(1.0, 0.6, 0.0).is_ok());
    }
}
