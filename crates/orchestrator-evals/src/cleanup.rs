//! Survivor scan. The controller runs it, because `ps` cannot run under the trial's sandbox profile. A process is a
//! survivor when its environment, argv, process group or open files carry the trial's marker or root.

use crate::model::{PreparedTrial, Result, Survivor};

pub fn scan(_trial: &PreparedTrial) -> Result<Vec<Survivor>> {
    unimplemented!("cleanup: scan")
}
