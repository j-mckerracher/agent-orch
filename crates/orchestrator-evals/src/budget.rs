//! Budget admission. It is best effort: a trial runs only if the spent, reserved and per-trial amounts fit under the limit.

use crate::model::Budget;

impl Budget {
    pub fn new(limit_usd: f64) -> Self {
        Self {
            limit_usd,
            spent_usd: 0.0,
            reserved_usd: 0.0,
        }
    }

    /// Whether one more trial with this per-trial cap fits.
    pub fn admits(&self, _cap_usd: f64) -> bool {
        unimplemented!("budget: admits")
    }

    pub fn reserve(&mut self, _cap_usd: f64) {
        unimplemented!("budget: reserve")
    }

    /// Releases the reservation and records the estimated cost, or `None` when usage was missing.
    pub fn settle(&mut self, _cap_usd: f64, _estimated_usd: Option<f64>) {
        unimplemented!("budget: settle")
    }
}
