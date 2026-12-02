//! Evidence. `collect` gathers the controller-owned records before any daemon stop. `sanitize` writes the compact,
//! size-capped copy that a run record commits. `load` reads a saved trial back for grading, so `regrade` needs no daemon.

use crate::model::{LiveSamples, PreparedTrial, Result, TrialEvidence, TrialMeta};
use std::path::Path;

pub fn collect(
    _trial: &PreparedTrial,
    _meta: TrialMeta,
    _live: LiveSamples,
) -> Result<TrialEvidence> {
    unimplemented!("evidence: collect")
}

pub fn sanitize(_raw: &TrialEvidence, _out_dir: &Path) -> Result<()> {
    unimplemented!("evidence: sanitize")
}

pub fn load(_dir: &Path) -> Result<TrialEvidence> {
    unimplemented!("evidence: load")
}
