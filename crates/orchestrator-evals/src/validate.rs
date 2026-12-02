//! `validate` checks every task manifest and runs its controls on the daemon. A control that fails for a setup or compile
//! reason is rejected, never counted as a negative result.

use crate::model::Result;
use std::path::Path;

pub fn run(_evals_dir: &Path, _daemon_bin: &Path) -> Result<()> {
    unimplemented!("validate: run")
}
