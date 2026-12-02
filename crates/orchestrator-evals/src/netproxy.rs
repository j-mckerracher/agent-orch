//! CONNECT-only proxy on 127.0.0.1 for live trials. It allows only the listed host:port pairs and logs every attempt.

use crate::model::{ProxyHandle, Result};
use std::path::Path;

pub fn start(_allowlist: &[String], _log: &Path) -> Result<ProxyHandle> {
    unimplemented!("netproxy: start")
}

pub fn stop(_handle: ProxyHandle) -> Result<()> {
    unimplemented!("netproxy: stop")
}
