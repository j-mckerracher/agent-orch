//! Grades a saved run again from its committed evidence, into `regrades/<timestamp>/`. Originals are never rewritten.

use crate::model::Result;
use std::path::Path;

pub fn run(_run_dir: &Path) -> Result<()> {
    unimplemented!("regrade: run")
}
