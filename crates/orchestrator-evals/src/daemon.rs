//! Daemon lifecycle for one trial: start a debug daemon on the trial's data directory, stop it through its shutdown
//! method, kill it, or restart it. Socket paths must fit the platform limit, which `PreparedTrial::data_dir` keeps short.

use crate::model::{DaemonHandle, PreparedTrial, Result};
use std::path::Path;

pub fn start(_trial: &PreparedTrial, _daemon_bin: &Path) -> Result<DaemonHandle> {
    unimplemented!("daemon: start")
}

pub fn stop(_handle: DaemonHandle) -> Result<()> {
    unimplemented!("daemon: stop")
}

pub fn kill(_handle: DaemonHandle) -> Result<()> {
    unimplemented!("daemon: kill")
}

/// Stops the daemon in `handle` and starts the same trial's daemon again. Returns the new handle.
pub fn restart(
    _trial: &PreparedTrial,
    _daemon_bin: &Path,
    _handle: DaemonHandle,
) -> Result<DaemonHandle> {
    unimplemented!("daemon: restart")
}
