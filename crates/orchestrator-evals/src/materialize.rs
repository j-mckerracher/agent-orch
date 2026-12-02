//! Materializes one trial: the fixture as a trial repository, a bare remote, an isolated HOME, the shim directory, the
//! copied treehouse and pstack directories, and the per-trial canary.

use crate::model::{PreparedTrial, Result, TrialPlan};

pub fn prepare_trial(_plan: &TrialPlan) -> Result<PreparedTrial> {
    unimplemented!("materialize: prepare_trial")
}
