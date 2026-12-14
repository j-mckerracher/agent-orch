//! Domain contracts for the agent orchestrator: the task contract, the
//! centrally validated task and session state machines, the session/attempt
//! separation, the authorization invariants, and the canonical agent event
//! vocabulary.
//!
//! This crate is the root of the workspace dependency graph (see the root
//! Cargo.toml header): downstream crates depend on it, never the reverse. It
//! has no I/O dependencies: no tokio, no Tauri, no SQLite, no Git
//! implementation, no agent provider. Everything here is pure.
//!
//! Authority rule: the UI, the coordinator, and agents all *propose* state
//! changes. Only the central [`task::transition`] decides what a task state
//! change means; [`task::Attempt`] and [`task::Session`] are value types whose
//! terminal states are checked, not mutated by agents. See `docs/security.md`
//! for the threat model these contracts implement.

pub mod agent_migration;
pub mod approval;
pub mod assignment_profile;
pub mod assignment_reassessment;
pub mod authorization;
pub mod battery;
pub mod brief;
pub mod charter;
pub mod cli_permission;
pub mod contract;
pub mod decomposition;
pub mod execution_guard;
pub mod force_stop;
pub mod identity;
pub mod interval;
pub mod knowledge;
pub mod landing;
pub mod load_gate;
pub mod mcp_server;
pub mod memory;
pub mod orchestrator_action;
pub mod overflow;
pub mod permission;
pub mod policy_layers;
pub mod pr_feedback;
pub mod project_mode;
pub mod question;
pub mod records;
pub mod retention;
pub mod retry;
pub mod return_brief;
pub mod rules;
pub mod scheduler;
pub mod standing_grant;
pub mod supervision;
pub mod task;
pub mod task_envelope;
pub mod verification_selection;
pub mod work_item;
pub mod worker_status;
pub mod workstream;

pub use identity::ProcessIdentity;
pub use project_mode::{DefaultsError, MergeMethod, ProjectDefaults, ProjectMode};
pub use records::{Artifact, Project, VerificationRun, Workspace};

pub use contract::{
    AutonomyPolicy, DeliveryPolicy, TaskContract, TaskKind, TaskProposal, Validation,
    VerificationPolicy,
};
