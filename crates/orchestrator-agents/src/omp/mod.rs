//! Bundled OMP (`omp --mode rpc` / `--mode rpc-ui`) adapter contract types.
//!
//! PR0 defines the shared launch, provenance, and sign-in shapes so the
//! adapter (PR1), packaging (PR-P), daemon wiring (PR2), and desktop UI (PR3)
//! build against one contract.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::modes::ResolvedMode;

/// Canonical agent identifier for the bundled OMP harness.
pub const OMP_AGENT: &str = "omp";

/// Minimum supported OMP CLI version (semver major, minor, patch).
pub const MIN_OMP_VERSION: (u64, u64, u64) = (19, 3, 0);

/// Required OMP RPC protocol version (v2 supports chunked responses).
pub const REQUIRED_PROTOCOL_VERSION: u32 = 2;

/// Where the resolved OMP executable came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OmpSource {
    Bundled,
    Override,
    Path,
}

/// Resolved OMP executable path together with its provenance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedOmp {
    pub program: PathBuf,
    pub source: OmpSource,
}

/// RPC transport mode for an OMP child process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OmpMode {
    /// Headless worker mode; dialogs auto-cancel and fail closed.
    Rpc,
    /// Interactive chat mode; `confirm` dialogs map to approvals/plans.
    RpcUi,
}

/// Session persistence and resume parameters for an OMP run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OmpSession {
    pub session_dir: PathBuf,
    pub resume_session_id: Option<String>,
}

/// Full launch specification for one OMP subprocess.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OmpLaunch {
    pub program: PathBuf,
    pub source: OmpSource,
    pub model: Option<String>,
    pub thinking: Option<String>,
    pub mode: OmpMode,
    pub resolved_mode: ResolvedMode,
    pub session: Option<OmpSession>,
    pub auto_config_path: Option<PathBuf>,
    pub append_system_prompt: Option<PathBuf>,
}

/// Provider authentication status reported by OMP `get_login_providers`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginProviderStatus {
    pub id: String,
    pub name: String,
    pub available: bool,
    pub authenticated: bool,
}

/// Response shape for `agents.check_sign_in`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckSignInResponse {
    pub providers: Vec<LoginProviderStatus>,
}

/// State of an interactive provider login flow (`agents.login`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoginFlowState {
    Authenticated,
    Pending,
    Failed,
}

/// Response shape for `agents.login`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginResponse {
    pub provider: String,
    pub state: LoginFlowState,
    pub verification_url: Option<String>,
    pub user_code: Option<String>,
    pub detail: Option<String>,
}
