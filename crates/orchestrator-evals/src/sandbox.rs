//! The `sandbox-exec` profile that wraps the daemon, so every descendant inherits it. The workflow tier denies all network.
//! The live tier allows loopback to the proxy port and nothing else. Reads and writes stay inside the trial root and the
//! declared scratch paths.

use crate::manifest::Tier;
use crate::model::PreparedTrial;

pub fn render(_tier: Tier, _trial: &PreparedTrial, _proxy_port: Option<u16>) -> String {
    unimplemented!("sandbox: render")
}
