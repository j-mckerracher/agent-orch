//! Trial and run orchestration. `run_trial` runs one trial end to end: materialize, start the daemon, submit the task,
//! sample it, collect evidence before any stop, stop, scan for survivors and grade. `run_schedule` runs every requested
//! trial under the budget and writes the run record.

use crate::model::{Result, RunRequest, TrialDir, TrialPlan};

pub fn run_trial(_plan: &TrialPlan) -> Result<TrialDir> {
    unimplemented!("driver: run_trial")
}

pub fn run_schedule(_request: &RunRequest) -> Result<()> {
    unimplemented!("driver: run_schedule")
}
