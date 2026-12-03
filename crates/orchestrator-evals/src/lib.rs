//! Local eval harness for the MCAO coding workflow (DPES-1249). The design is in `evals/DESIGN.md`.
//!
//! The harness runs the real `orchestrator-daemon` binary over IPC on fixed tasks, grades the evidence it saves, and
//! reports pass rates with uncertainty. Graders read only saved evidence, so `regrade` needs no agent. The harness
//! writes files and never commits or pushes; a normal pull request lands them.
//!
//! The runner (`boundary`, `cleanup`, `daemon`, `driver` and `materialize`) needs macOS. It wraps the daemon in `sandbox-exec` and
//! scans processes through `sysctl` and libproc. The other modules build on every platform.

pub mod archive;
#[cfg(target_os = "macos")]
pub mod boundary;
pub mod budget;
pub mod claude;
#[cfg(target_os = "macos")]
pub mod cleanup;
pub mod cli;
pub mod compare;
#[cfg(target_os = "macos")]
pub mod daemon;
#[cfg(target_os = "macos")]
pub mod driver;
pub mod evidence;
pub mod graders;
pub mod judge;
pub mod manifest;
#[cfg(target_os = "macos")]
pub mod materialize;
pub mod model;
pub mod netproxy;
pub mod regrade;
pub mod report;
pub mod rpc;
pub mod sandbox;
pub mod shim;
pub mod stats;
pub mod validate;
pub mod verdict;
