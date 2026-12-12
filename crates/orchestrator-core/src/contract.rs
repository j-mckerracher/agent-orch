//! Task contracts and contract validation (plan section 5.2).
//!
//! A contract is the persisted unit of requested work. It is validated
//! *before* execution and is immutable once admitted: an agent or
//! coordinator may propose a different contract, but the proposal is a new
//! object that must itself pass [`validate`] and receive fresh authorization
//! (see [`crate::authorization`]). An LLM proposal can never mutate an
//! admitted contract in place, and it can never widen its own autonomy or
//! delivery policy: proposals arrive as [`TaskProposal`] checked against the
//! caller's [`Authorization`] envelope.

use crate::authorization::Authorization;
use crate::permission::PermissionLevel;
use crate::work_item::WorkItem;

/// Kind of work a contract requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum TaskKind {
    /// Writes code in the task worktree.
    Implement,
    /// Read-only research producing a report; no worktree writes are granted
    /// by the kind alone, but the autonomy policy still bounds what the
    /// agent process can touch.
    Investigate,
}

/// How a finished candidate is delivered.
///
/// `Ord` here is container ordering only (for the authorization envelope's
/// delivery set); it confers no rank or "more permissive" relationship
/// between policies.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Ord, PartialOrd, serde::Serialize, serde::Deserialize,
)]
pub enum DeliveryPolicy {
    /// Produce a report artifact only. Never merges code.
    ReportOnly,
    /// Prepare a candidate diff and require explicit authorization before
    /// integration.
    LocalReview,
    /// Push an authorized branch and open a pull request. The PR is a
    /// proposal; creation of the PR is not a merge and never merges.
    PullRequest,
}

/// How much the agent may act without further approval.
///
/// # No total ordering
/// These policies are *not* totally ordered, and none is "more" than the
/// others in general: [`AutonomyPolicy::ApprovalRequired`] is not a stronger
/// form of workspace access — it *requires approval* for consequential
/// actions. Proposal validation compares autonomy by *equality* against the
/// caller's envelope (an agent may not change its own policy); the only
/// structural predicate the engine derives is
/// [`AutonomyPolicy::grants_workspace_writes`], used to decide what the
/// admitted policy permits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum AutonomyPolicy {
    /// The agent may read; any write requires approval.
    ReadOnly,
    /// The agent may write inside its task-owned worktree only.
    WorkspaceWrites,
    /// Every consequential action (delivery, external calls) requires
    /// approval even within the worktree. This does *not* by itself grant
    /// workspace writes or any delivery.
    ApprovalRequired,
}

impl AutonomyPolicy {
    /// The only structural fact the authorization layer relies on: only
    /// `WorkspaceWrites` grants filesystem writes inside the worktree.
    /// `ReadOnly` and `ApprovalRequired` both deny them. This keeps
    /// `ApprovalRequired` from silently granting what `WorkspaceWrites`
    /// grants.
    pub fn grants_workspace_writes(self) -> bool {
        matches!(self, Self::WorkspaceWrites)
    }
}

/// How the engine independently verifies a finished candidate (plan section
/// 12). Verification commands are themselves executable code; they run under
/// a trust policy with resource limits that the store/runtime supplies, not
/// here.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum VerificationPolicy {
    /// No automated verification gate; the candidate is reported as-is. The
    /// engine still records that no gate ran, so an absence of verification
    /// is auditable rather than accidental.
    None,
    /// Run an explicit, argument-array command list (no shell interpolation)
    /// against the candidate worktree. A worker editing the project's own
    /// verification config cannot weaken this gate, because the commands
    /// here are the contract's, not the repository's.
    Commands {
        /// Executable plus argument arrays, one entry per gate.
        commands: Vec<Vec<String>>,
    },
}

impl VerificationPolicy {
    /// Whether this policy enforces at least one automated gate.
    pub fn has_gate(self) -> bool {
        matches!(self, Self::Commands { .. })
    }
}

/// An explicit model and/or reasoning-effort choice for one task (M7-09).
///
/// This is only the *requested* selection. Whether the chosen adapter
/// actually offers it is decided against the live adapter catalog by the
/// daemon; [`validate`] checks structure only. `None` fields mean "adapter
/// default", which the engine reports as unknown rather than inventing a value.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelSelection {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

const MAX_MODEL_ID_LEN: usize = 128;
const MAX_EFFORT_LEN: usize = 32;

/// A model id is passed to an adapter command line, so its first character
/// must not be able to read as an option.
fn is_valid_model_id(model: &str) -> bool {
    let mut chars = model.chars();
    model.len() <= MAX_MODEL_ID_LEN
        && chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && chars.all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '/' | '@' | '+' | '-')
        })
}

fn is_valid_effort(effort: &str) -> bool {
    let mut chars = effort.chars();
    effort.len() <= MAX_EFFORT_LEN
        && chars
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_'))
}

/// Where a task runs (DPES-882). `Local` is the daemon's own worker; `Cloud` is a motif-mcao-cloud
/// run, admitted through `tasks.submit` only when the envelope grants it.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum ExecutionTarget {
    Local,
    Cloud,
}

/// The refusal text for a submission or proposal that names no execution target.
pub const EXECUTION_TARGET_REQUIRED: &str = "execution_target is required: \"local\" or \"cloud\"";

/// The harnesses, models and thinking levels the cloud protocol accepts (DPES-1296). The cloud
/// client submits only these, and a cloud-overflow consent may name only these.
pub const CLOUD_HARNESSES: [&str; 1] = ["deepagents"];
pub const CLOUD_MODELS: [&str; 11] = [
    "gemini-3.8-flash",
    "gemini-4-neon",
    "gemini-4-hydrogen",
    "gemini-4-carbon",
    "gemini-4-carbon-cyber-permissive",
    "gemini-4-argon",
    "gemini-3.7-flash",
    "gemini-3.6-flash",
    "gemini-3.5-flash-lite",
    "gemini-3.5-flash",
    "gemini-3.1-flash-lite",
];
pub const CLOUD_THINKING_LEVELS: [&str; 3] = ["low", "medium", "high"];

/// Standing consent that a local task may move to the cloud when this machine is over its limits
/// (DPES-1296). It names the one harness, model and thinking level the cloud runs, so the approved
/// contract records what may run. It carries no source: the cloud clones the repository itself.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloudOverflowConsent {
    /// A harness from [`CLOUD_HARNESSES`].
    pub agent: String,
    /// A model from [`CLOUD_MODELS`].
    pub model: String,
    /// A thinking level from [`CLOUD_THINKING_LEVELS`].
    pub thinking: String,
}

impl CloudOverflowConsent {
    /// The consent a project gets when overflow is on: the one harness and model the cloud runs,
    /// at medium thinking.
    pub fn standing() -> Self {
        Self {
            agent: CLOUD_HARNESSES[0].to_owned(),
            model: CLOUD_MODELS[0].to_owned(),
            thinking: "medium".to_owned(),
        }
    }
}

/// The persisted, validated contract for one unit of work.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TaskContract {
    /// Stable task identifier assigned by the engine (not by the proposer).
    pub id: String,
    /// Project (registered repository) the task belongs to.
    pub project_id: String,
    /// Optional parent task; dependency edges must form a DAG (enforced at
    /// submission, not here).
    pub parent_id: Option<String>,
    /// What the work is. Free text; treated as untrusted input anywhere it
    /// is later rendered to an agent prompt.
    pub objective: String,
    pub kind: TaskKind,
    /// Which adapter runs the task. Resolved against detected capabilities
    /// before admission; recorded verbatim for audit.
    pub agent: String,
    /// Ids of tasks that must reach a terminal success before this one may
    /// start. Must be acyclic.
    pub dependencies: Vec<String>,
    /// How the engine independently verifies a finished candidate.
    pub verification: VerificationPolicy,
    pub delivery: DeliveryPolicy,
    pub autonomy: AutonomyPolicy,
    /// Bounded retries for execution failures (plan section 7).
    pub max_retries: u32,
    /// Bounded verification-repair attempts (plan section 5.3).
    pub max_repairs: u32,
    /// Optional model/effort request. Absent on every pre-M7-09 contract.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_selection: Option<ModelSelection>,
    /// The permission level the task launches with (DPES-1105). Absent on every
    /// contract written before the field, and read as Restricted.
    #[serde(default, skip_serializing_if = "PermissionLevel::is_restricted")]
    pub permission: PermissionLevel,
    /// The confirmed intake record behind the task (DPES-673): source, ask and
    /// acceptance criteria. Absent on every task submitted without one, and then
    /// omitted from the contract JSON so existing digests are unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_item: Option<WorkItem>,
    /// Where the task runs (DPES-882). Absent only on a legacy record read from before the field;
    /// `validate` refuses an absent target on create.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_target: Option<ExecutionTarget>,
    /// Optional short summary title (1 to 5 words) for lists and headers.
    /// Absent on legacy contracts, and omitted from JSON when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Standing consent to overflow this task to the cloud (DPES-1296). Absent on every contract
    /// written before the feature, and then omitted from the JSON, so their digests are unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_overflow: Option<CloudOverflowConsent>,
}

impl TaskContract {
    /// Short title when present and non-blank, otherwise the full objective.
    pub fn display_title(&self) -> &str {
        self.title
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .unwrap_or(&self.objective)
    }
}

/// Errors from [`validate`]. Each variant names the invariant that failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContractError {
    /// Objective is blank or whitespace-only.
    EmptyObjective,
    /// Dependencies include the task itself (self-loop).
    SelfDependency,
    /// Dependencies contain a duplicate entry.
    DuplicateDependency,
    /// An agent was not resolved.
    EmptyAgent,
    /// No execution target is named; a contract on create must say local or cloud.
    ExecutionTargetRequired,
    /// A `Commands` verification gate carries no commands.
    EmptyVerificationCommands,
    /// A field exceeds its documented size bound; the payload names it.
    FieldTooLarge(&'static str),
    /// A text field contains a NUL byte, which no process argument, path, or
    /// identifier can carry; the payload names the field.
    ContainsNul(&'static str),
    /// A free-text field contains a control character other than newline,
    /// carriage return or tab, or a bidirectional formatting character that
    /// can reorder displayed text; the payload names the field.
    DisallowedCharacter(&'static str),
    /// A model selection names neither a model nor an effort.
    EmptyModelSelection,
    /// The model id is empty, too long, or has characters an adapter
    /// command line must not receive.
    InvalidModelId,
    /// The effort level is empty, too long, or not a lowercase token.
    InvalidEffort,
    /// A work item has no acceptance criteria.
    WorkItemWithoutCriteria,
    /// A work item has a criterion nobody has confirmed (DPES-673).
    UnconfirmedCriterion,
    /// A work item title, ask or criterion is blank; the payload names it.
    EmptyWorkItemField(&'static str),
    /// Task title is blank or exceeds [`limits::MAX_TASK_TITLE_WORDS`] words.
    InvalidTitle,
    /// A cloud-overflow consent names a harness, model or thinking level the cloud does not run;
    /// the payload names the field.
    CloudOverflowUnsupported(&'static str),
    /// A cloud-overflow consent sits on an `Investigate` task, which has no candidate to import.
    CloudOverflowOnInvestigate,
    /// A cloud-overflow consent sits on a task that already targets the cloud: only a local task
    /// overflows.
    CloudOverflowOnCloudTask,
}

/// Size bounds for untrusted contract fields. The 1 MiB IPC frame is the
/// only other limit; these keep one contract from filling the store or the
/// UI. They do not guarantee that an argument vector fits the operating
/// system: Windows `CreateProcess` caps a whole command line at 32,767
/// characters, so a prompt near `MAX_OBJECTIVE_BYTES` (passed as one
/// argument to Codex and Claude Code) or many large verification arguments
/// cannot be launched. `orchestrator_runtime::check_command_line` measures the
/// real command line and refuses one that does not fit, before the spawn and
/// without truncating. Unix limits are far larger.
pub mod limits {
    /// Objective text, in bytes.
    pub const MAX_OBJECTIVE_BYTES: usize = 64 * 1024;
    /// Task title, in whitespace-separated words.
    pub const MAX_TASK_TITLE_WORDS: usize = 5;
    /// Task title, in bytes.
    pub const MAX_TASK_TITLE_BYTES: usize = 120;
    /// Agent name, in bytes.
    pub const MAX_AGENT_BYTES: usize = 64;
    /// Project and parent identifiers, in bytes. Project ids are repository
    /// paths.
    pub const MAX_ID_BYTES: usize = 4096;
    /// Dependency count.
    pub const MAX_DEPENDENCIES: usize = 256;
    /// Verification commands per contract.
    pub const MAX_VERIFICATION_COMMANDS: usize = 32;
    /// Arguments per verification command, program included.
    pub const MAX_COMMAND_ARGS: usize = 64;
    /// One verification argument, in bytes.
    pub const MAX_COMMAND_ARG_BYTES: usize = 4096;
    /// Retries after a failed run. Each retry launches a billed agent.
    pub const MAX_RETRIES: u32 = 10;
    /// Repair attempts after failed verification.
    pub const MAX_REPAIRS: u32 = 10;
}

impl std::fmt::Display for ContractError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ContractError::EmptyObjective => write!(f, "objective must be non-empty"),
            ContractError::SelfDependency => write!(f, "task cannot depend on itself"),
            ContractError::DuplicateDependency => write!(f, "duplicate dependency"),
            ContractError::EmptyAgent => write!(f, "agent must be resolved"),
            ContractError::ExecutionTargetRequired => write!(f, "{EXECUTION_TARGET_REQUIRED}"),
            ContractError::EmptyVerificationCommands => {
                write!(
                    f,
                    "Commands verification policy must carry at least one command"
                )
            }
            ContractError::FieldTooLarge(field) => write!(f, "{field} exceeds its limit"),
            ContractError::ContainsNul(field) => write!(f, "{field} contains a NUL byte"),
            ContractError::DisallowedCharacter(field) => write!(
                f,
                "{field} contains a control or bidirectional formatting character"
            ),
            ContractError::EmptyModelSelection => {
                write!(f, "model selection must name a model or an effort")
            }
            ContractError::InvalidModelId => write!(
                f,
                "model id must be 1-128 characters, start with a letter or digit, and use only letters, digits and . _ : / @ + -"
            ),
            ContractError::InvalidEffort => write!(
                f,
                "effort must be 1-32 characters of lowercase letters, digits, - or _"
            ),
            ContractError::WorkItemWithoutCriteria => {
                write!(f, "work item must have at least one acceptance criterion")
            }
            ContractError::UnconfirmedCriterion => {
                write!(f, "every acceptance criterion must be confirmed")
            }
            ContractError::EmptyWorkItemField(field) => write!(f, "{field} must be non-empty"),
            ContractError::InvalidTitle => {
                write!(f, "task title must be 1 to 5 words")
            }
            ContractError::CloudOverflowUnsupported(field) => {
                write!(f, "cloud overflow {field} is not one the cloud runs")
            }
            ContractError::CloudOverflowOnInvestigate => {
                write!(f, "an investigate task cannot overflow to the cloud")
            }
            ContractError::CloudOverflowOnCloudTask => {
                write!(f, "only a local task can overflow to the cloud")
            }
        }
    }
}

impl std::error::Error for ContractError {}

/// Validate an incoming contract. Cycle detection across a *set* of
/// contracts belongs at submission (the scheduler owns the DAG); this
/// function validates one contract's invariants.
pub fn validate(contract: &TaskContract) -> Result<(), ContractError> {
    if contract.objective.trim().is_empty() {
        return Err(ContractError::EmptyObjective);
    }
    if contract.execution_target.is_none() {
        return Err(ContractError::ExecutionTargetRequired);
    }
    if let Some(title) = &contract.title {
        validate_task_title(title)?;
    }
    if contract.agent.trim().is_empty() {
        return Err(ContractError::EmptyAgent);
    }
    validate_bounds(contract)?;
    if contract.dependencies.iter().any(|d| d == &contract.id) {
        return Err(ContractError::SelfDependency);
    }
    let mut seen = std::collections::BTreeSet::new();
    for d in &contract.dependencies {
        if !seen.insert(d) {
            return Err(ContractError::DuplicateDependency);
        }
    }
    match &contract.verification {
        VerificationPolicy::Commands { commands }
            if commands.is_empty()
                || commands
                    .iter()
                    .any(|cmd| cmd.is_empty() || cmd.iter().any(|s| s.is_empty())) =>
        {
            return Err(ContractError::EmptyVerificationCommands);
        }
        _ => {}
    }
    if let Some(selection) = &contract.model_selection {
        selection.validate()?;
    }
    if let Some(item) = &contract.work_item {
        validate_work_item(item)?;
    }
    if let Some(consent) = &contract.cloud_overflow {
        validate_cloud_overflow(consent, contract.kind, contract.execution_target)?;
    }
    Ok(())
}

/// A consent names only what the cloud runs, and sits on a local `Implement` task: an
/// investigation has no candidate to import, and a cloud task has nothing to overflow.
fn validate_cloud_overflow(
    consent: &CloudOverflowConsent,
    kind: TaskKind,
    target: Option<ExecutionTarget>,
) -> Result<(), ContractError> {
    if kind == TaskKind::Investigate {
        return Err(ContractError::CloudOverflowOnInvestigate);
    }
    if target == Some(ExecutionTarget::Cloud) {
        return Err(ContractError::CloudOverflowOnCloudTask);
    }
    if !CLOUD_HARNESSES.contains(&consent.agent.as_str()) {
        return Err(ContractError::CloudOverflowUnsupported("agent"));
    }
    if !CLOUD_MODELS.contains(&consent.model.as_str()) {
        return Err(ContractError::CloudOverflowUnsupported("model"));
    }
    if !CLOUD_THINKING_LEVELS.contains(&consent.thinking.as_str()) {
        return Err(ContractError::CloudOverflowUnsupported("thinking"));
    }
    Ok(())
}

fn check_text(field: &'static str, value: &str, max_bytes: usize) -> Result<(), ContractError> {
    if value.len() > max_bytes {
        return Err(ContractError::FieldTooLarge(field));
    }
    if value.contains('\0') {
        return Err(ContractError::ContainsNul(field));
    }
    Ok(())
}

/// Characters that can reorder or disguise displayed text: the Arabic letter
/// mark, left-to-right and right-to-left marks, the embedding and override
/// controls, and the isolate controls.
pub(crate) fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

/// Free text may span lines and use tabs; every other control character
/// (ESC, DEL, C1) and every bidi control is refused. NUL is reported first by
/// [`check_text`].
fn check_free_text(field: &'static str, value: &str) -> Result<(), ContractError> {
    let disallowed =
        |c: char| (c.is_control() && !matches!(c, '\n' | '\r' | '\t')) || is_bidi_control(c);
    if value.chars().any(disallowed) {
        return Err(ContractError::DisallowedCharacter(field));
    }
    Ok(())
}

/// Validate an optional task title: 1 to [`limits::MAX_TASK_TITLE_WORDS`] words,
/// single-line, at most [`limits::MAX_TASK_TITLE_BYTES`] bytes, no control or bidi chars.
pub fn validate_task_title(title: &str) -> Result<(), ContractError> {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return Err(ContractError::InvalidTitle);
    }
    check_text("title", title, limits::MAX_TASK_TITLE_BYTES)?;
    if title.chars().any(|c| c.is_control() || is_bidi_control(c)) {
        return Err(ContractError::DisallowedCharacter("title"));
    }
    if trimmed.split_whitespace().count() > limits::MAX_TASK_TITLE_WORDS {
        return Err(ContractError::InvalidTitle);
    }
    Ok(())
}

fn validate_bounds(contract: &TaskContract) -> Result<(), ContractError> {
    use limits::*;
    check_text("objective", &contract.objective, MAX_OBJECTIVE_BYTES)?;
    check_free_text("objective", &contract.objective)?;
    check_text("agent", &contract.agent, MAX_AGENT_BYTES)?;
    check_text("project_id", &contract.project_id, MAX_ID_BYTES)?;
    if contract.max_retries > MAX_RETRIES {
        return Err(ContractError::FieldTooLarge("max_retries"));
    }
    if contract.max_repairs > MAX_REPAIRS {
        return Err(ContractError::FieldTooLarge("max_repairs"));
    }
    if let Some(parent) = &contract.parent_id {
        check_text("parent_id", parent, MAX_ID_BYTES)?;
    }
    if contract.dependencies.len() > MAX_DEPENDENCIES {
        return Err(ContractError::FieldTooLarge("dependencies"));
    }
    for dependency in &contract.dependencies {
        check_text("dependency", dependency, MAX_ID_BYTES)?;
    }
    if let VerificationPolicy::Commands { commands } = &contract.verification {
        if commands.len() > MAX_VERIFICATION_COMMANDS {
            return Err(ContractError::FieldTooLarge("verification commands"));
        }
        for command in commands {
            if command.len() > MAX_COMMAND_ARGS {
                return Err(ContractError::FieldTooLarge("verification command"));
            }
            for argument in command {
                check_text("verification argument", argument, MAX_COMMAND_ARG_BYTES)?;
            }
        }
    }
    Ok(())
}

/// Validate a work item before a task may be admitted for it (DPES-673): it has
/// at least one criterion, every text is within the intake bounds, and *every*
/// criterion is confirmed. This is the gate behind "Admit is blocked until the
/// user confirms all criteria". A client-supplied work item is untrusted, so the
/// bounds [`crate::work_item::normalize`] enforces are checked again here.
pub fn validate_work_item(item: &WorkItem) -> Result<(), ContractError> {
    use crate::work_item::{MAX_CRITERIA, MAX_CRITERION_CHARS, MAX_INPUT_BYTES, MAX_TITLE_CHARS};
    if item.acceptance_criteria.is_empty() {
        return Err(ContractError::WorkItemWithoutCriteria);
    }
    if item.acceptance_criteria.len() > MAX_CRITERIA {
        return Err(ContractError::FieldTooLarge("acceptance criteria"));
    }
    if item.title.trim().is_empty() {
        return Err(ContractError::EmptyWorkItemField("work item title"));
    }
    if item.ask.trim().is_empty() {
        return Err(ContractError::EmptyWorkItemField("work item ask"));
    }
    if item.title.chars().count() > MAX_TITLE_CHARS {
        return Err(ContractError::FieldTooLarge("work item title"));
    }
    check_text("work item title", &item.title, MAX_INPUT_BYTES)?;
    check_free_text("work item title", &item.title)?;
    check_text("work item ask", &item.ask, MAX_INPUT_BYTES)?;
    check_free_text("work item ask", &item.ask)?;
    if let Some(reference) = &item.source.reference {
        check_text("work item reference", reference, 256)?;
        check_free_text("work item reference", reference)?;
    }
    for criterion in &item.acceptance_criteria {
        if criterion.text.trim().is_empty() {
            return Err(ContractError::EmptyWorkItemField("acceptance criterion"));
        }
        if criterion.text.chars().count() > MAX_CRITERION_CHARS {
            return Err(ContractError::FieldTooLarge("acceptance criterion"));
        }
        check_text("acceptance criterion", &criterion.text, MAX_INPUT_BYTES)?;
        check_free_text("acceptance criterion", &criterion.text)?;
    }
    if item.acceptance_criteria.iter().any(|c| !c.confirmed) {
        return Err(ContractError::UnconfirmedCriterion);
    }
    Ok(())
}

impl ModelSelection {
    /// Structural check only; see the type documentation.
    pub fn validate(&self) -> Result<(), ContractError> {
        if self.model.is_none() && self.effort.is_none() {
            return Err(ContractError::EmptyModelSelection);
        }
        if self.model.as_deref().is_some_and(|m| !is_valid_model_id(m)) {
            return Err(ContractError::InvalidModelId);
        }
        if self.effort.as_deref().is_some_and(|e| !is_valid_effort(e)) {
            return Err(ContractError::InvalidEffort);
        }
        Ok(())
    }
}

/// A proposed contract arriving from a coordinator or agent. The engine
/// rewrites the engine-owned fields (id) before validation; the proposer
/// never supplies its own id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskProposal {
    pub objective: String,
    pub kind: TaskKind,
    pub agent: String,
    pub dependencies: Vec<String>,
    pub verification: VerificationPolicy,
    pub delivery: DeliveryPolicy,
    pub autonomy: AutonomyPolicy,
    pub max_retries: u32,
    pub max_repairs: u32,
    /// The execution target the proposal names. An absent target is denied by `validate_proposal`.
    pub execution_target: Option<ExecutionTarget>,
    /// The standing cloud-overflow consent (DPES-1296), carried from the action the daemon proposed.
    /// It needs the envelope's cloud grant, and a cloud-target proposal cannot carry one.
    pub cloud_overflow: Option<CloudOverflowConsent>,
}

/// The result of validating a proposal against a caller's authorization
/// envelope, before the engine assigns an id and persists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Validation {
    /// The proposal is legal to admit as-is.
    Accept,
    /// The proposal requests authority the envelope does not grant. This is
    /// a policy violation, not a retryable error: the caller must be
    /// re-authorized by the user.
    Denied { reason: String },
    /// The proposal is structurally invalid (see [`ContractError`]).
    Invalid(ContractError),
}

/// Validate a proposal against `envelope`.
///
/// Three independent authorization checks, matching plan section 5.2 ("An LLM
/// must not be able to silently change its own autonomy or delivery policy")
/// and section 13 ("schema validation and immutable policy enforcement"):
///
/// 1. **Autonomy.** A proposal may only *request* work the envelope's
///    autonomy actually grants. In particular it may not request
///    `WorkspaceWrites` unless the envelope grants workspace writes.
///    `ApprovalRequired` neither implies nor prevents this: it is a separate
///    policy dimension, not a rank.
/// 2. **Delivery.** The proposed delivery must be one of the delivery
///    choices the envelope explicitly authorizes. `PullRequest` is never
///    implied by any autonomy or by `LocalReview`; it is granted only if the
///    envelope lists it.
///
/// 3. **Verification.** The proposal must retain the authorized gate.
///
/// 4. **Execution.** The proposal must name a target, and the envelope must grant it.
///
/// A cloud-overflow consent also needs the cloud grant, so a local-only project never gets one.
///
/// Delivery and autonomy are orthogonal; neither implies the other.
pub fn validate_proposal(proposal: &TaskProposal, envelope: &Authorization) -> Validation {
    // Autonomy: the proposal must request exactly the autonomy the envelope
    // authorizes. This is equality, not a rank: there is no "stronger" or
    // "weaker" autonomy to compare against. An LLM proposing a different
    // autonomy than the one it was granted is changing its own policy, which
    // plan section 5.2 forbids.
    if proposal.autonomy != envelope.autonomy {
        return Validation::Denied {
            reason: format!(
                "autonomy {:?} differs from the envelope's {:?}; an agent may not change its own autonomy policy",
                proposal.autonomy, envelope.autonomy
            ),
        };
    }
    if proposal.verification != envelope.verification {
        return Validation::Denied {
            reason: "verification policy differs from the authorized gate".into(),
        };
    }
    // Delivery: the proposed delivery must be explicitly authorized.
    if !envelope.delivery_grants(proposal.delivery) {
        return Validation::Denied {
            reason: format!(
                "delivery {:?} is not among the envelope's authorized choices; re-authorization required",
                proposal.delivery
            ),
        };
    }
    // Execution: the proposal must name a target, and the envelope must grant it.
    let Some(target) = proposal.execution_target else {
        return Validation::Denied {
            reason: EXECUTION_TARGET_REQUIRED.into(),
        };
    };
    if !envelope.execution_grants(target) {
        return Validation::Denied {
            reason: format!("execution {target:?} is not among the envelope's authorized targets"),
        };
    }
    // A cloud-overflow consent is a grant to run in the cloud, so the envelope must grant it.
    if proposal.cloud_overflow.is_some() && !envelope.execution_grants(ExecutionTarget::Cloud) {
        return Validation::Denied {
            reason: "cloud overflow needs the cloud grant".into(),
        };
    }
    let probe = TaskContract {
        id: String::new(),
        project_id: String::new(),
        parent_id: None,
        objective: proposal.objective.clone(),
        kind: proposal.kind,
        agent: proposal.agent.clone(),
        dependencies: proposal.dependencies.clone(),
        verification: proposal.verification.clone(),
        delivery: proposal.delivery,
        autonomy: proposal.autonomy,
        max_retries: proposal.max_retries,
        max_repairs: proposal.max_repairs,
        model_selection: None,
        permission: Default::default(),
        work_item: None,
        execution_target: proposal.execution_target,
        title: None,
        cloud_overflow: proposal.cloud_overflow.clone(),
    };
    match validate(&probe) {
        Ok(()) => Validation::Accept,
        Err(e) => Validation::Invalid(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Mutation = Box<dyn Fn(&mut TaskContract)>;

    fn contract() -> TaskContract {
        TaskContract {
            cloud_overflow: None,
            id: "t1".into(),
            project_id: "p1".into(),
            parent_id: None,
            objective: "Add unit tests".into(),
            kind: TaskKind::Implement,
            agent: "codex".into(),
            dependencies: vec![],
            verification: VerificationPolicy::Commands {
                commands: vec![vec!["cargo".into(), "test".into()]],
            },
            delivery: DeliveryPolicy::LocalReview,
            autonomy: AutonomyPolicy::WorkspaceWrites,
            max_retries: 1,
            max_repairs: 1,
            model_selection: None,
            permission: Default::default(),
            work_item: None,
            execution_target: Some(ExecutionTarget::Local),
            title: None,
        }
    }

    #[test]
    fn a_contract_serializes_exactly_as_before_the_work_item_intake() {
        // Pins the pre-DPES-673 wire shape so digests and idempotency keys
        // computed over a contract JSON stay valid.
        assert_eq!(
            serde_json::to_string(&TaskContract {
                execution_target: None,
                ..contract()
            })
            .unwrap(),
            r#"{"id":"t1","project_id":"p1","parent_id":null,"objective":"Add unit tests","kind":"Implement","agent":"codex","dependencies":[],"verification":{"Commands":{"commands":[["cargo","test"]]}},"delivery":"LocalReview","autonomy":"WorkspaceWrites","max_retries":1,"max_repairs":1}"#
        );
    }

    fn confirmed_item() -> WorkItem {
        let mut item =
            crate::work_item::normalize("Add intake\nAsk text\n1. First\n2. Second").unwrap();
        item.acceptance_criteria
            .iter_mut()
            .for_each(|c| c.confirmed = true);
        item
    }

    #[test]
    fn a_fully_confirmed_work_item_is_valid() {
        assert_eq!(validate_work_item(&confirmed_item()), Ok(()));
    }

    #[test]
    fn contract_validation_requires_every_criterion_of_a_present_work_item_to_be_confirmed() {
        let mut c = contract();
        assert_eq!(validate(&c), Ok(()));
        c.work_item = Some(crate::work_item::normalize("T\n1. a\n2. b").unwrap());
        assert_eq!(validate(&c), Err(ContractError::UnconfirmedCriterion));
        let item = c.work_item.as_mut().unwrap();
        item.acceptance_criteria[0].confirmed = true;
        assert_eq!(validate(&c), Err(ContractError::UnconfirmedCriterion));
        c.work_item = Some(confirmed_item());
        assert_eq!(validate(&c), Ok(()));
        c.work_item.as_mut().unwrap().acceptance_criteria.clear();
        assert_eq!(validate(&c), Err(ContractError::WorkItemWithoutCriteria));
    }

    #[test]
    fn work_item_is_absent_from_legacy_json_omitted_when_unset_and_round_trips() {
        let value = serde_json::to_value(contract()).unwrap();
        assert!(value.get("work_item").is_none());
        let legacy: TaskContract = serde_json::from_value(value).unwrap();
        assert_eq!(legacy.work_item, None);

        let mut with = contract();
        with.work_item = Some(confirmed_item());
        let written = serde_json::to_value(&with).unwrap();
        assert_eq!(written["work_item"]["source"]["kind"], "text");
        assert_eq!(
            written["work_item"]["acceptance_criteria"][0]["confirmed"],
            true
        );
        let read: TaskContract = serde_json::from_value(written).unwrap();
        assert_eq!(read, with);
    }

    #[test]
    fn a_work_item_is_refused_until_every_criterion_is_confirmed() {
        let fresh = crate::work_item::normalize("Add intake\n1. First\n2. Second").unwrap();
        assert_eq!(
            validate_work_item(&fresh),
            Err(ContractError::UnconfirmedCriterion)
        );
        let mut partial = confirmed_item();
        partial.acceptance_criteria[1].confirmed = false;
        assert_eq!(
            validate_work_item(&partial),
            Err(ContractError::UnconfirmedCriterion)
        );
        // A drafted criterion needs the same confirmation.
        let mut drafted = crate::work_item::normalize("Just a title").unwrap();
        assert!(drafted.acceptance_criteria[0].drafted);
        assert_eq!(
            validate_work_item(&drafted),
            Err(ContractError::UnconfirmedCriterion)
        );
        drafted.acceptance_criteria[0].confirmed = true;
        assert_eq!(validate_work_item(&drafted), Ok(()));
    }

    #[test]
    fn a_work_item_without_criteria_is_refused() {
        let mut item = confirmed_item();
        item.acceptance_criteria.clear();
        assert_eq!(
            validate_work_item(&item),
            Err(ContractError::WorkItemWithoutCriteria)
        );
    }

    #[test]
    fn a_client_supplied_work_item_is_bounds_checked_again() {
        use crate::work_item::{MAX_CRITERIA, MAX_CRITERION_CHARS, MAX_TITLE_CHARS};
        let check = |edit: &dyn Fn(&mut WorkItem)| {
            let mut item = confirmed_item();
            edit(&mut item);
            validate_work_item(&item)
        };
        assert_eq!(
            check(&|i| i.title = "t".repeat(MAX_TITLE_CHARS + 1)),
            Err(ContractError::FieldTooLarge("work item title"))
        );
        assert_eq!(
            check(&|i| i.acceptance_criteria[0].text = "c".repeat(MAX_CRITERION_CHARS + 1)),
            Err(ContractError::FieldTooLarge("acceptance criterion"))
        );
        assert_eq!(
            check(&|i| {
                let first = i.acceptance_criteria[0].clone();
                i.acceptance_criteria = vec![first; MAX_CRITERIA + 1];
            }),
            Err(ContractError::FieldTooLarge("acceptance criteria"))
        );
        assert_eq!(
            check(&|i| i.title = "  ".into()),
            Err(ContractError::EmptyWorkItemField("work item title"))
        );
        assert_eq!(
            check(&|i| i.ask.clear()),
            Err(ContractError::EmptyWorkItemField("work item ask"))
        );
        assert_eq!(
            check(&|i| i.acceptance_criteria[0].text = " ".into()),
            Err(ContractError::EmptyWorkItemField("acceptance criterion"))
        );
        assert_eq!(
            check(&|i| i.ask = "a\u{0}b".into()),
            Err(ContractError::ContainsNul("work item ask"))
        );
        assert_eq!(
            check(&|i| i.acceptance_criteria[0].text = "a\u{202e}b".into()),
            Err(ContractError::DisallowedCharacter("acceptance criterion"))
        );
        assert_eq!(
            check(&|i| i.source.reference = Some("x".repeat(257))),
            Err(ContractError::FieldTooLarge("work item reference"))
        );
    }

    #[test]
    fn model_selection_is_validated_structurally() {
        let select = |model: Option<&str>, effort: Option<&str>| {
            let mut c = contract();
            c.model_selection = Some(ModelSelection {
                model: model.map(str::to_owned),
                effort: effort.map(str::to_owned),
            });
            validate(&c)
        };
        assert_eq!(select(Some("gpt-6-luna"), Some("low")), Ok(()));
        assert_eq!(select(Some("claude-opus-4.8"), None), Ok(()));
        assert_eq!(select(None, Some("max")), Ok(()));
        assert_eq!(select(None, None), Err(ContractError::EmptyModelSelection));
        for bad in [
            "",
            "-m",
            "--model",
            " x",
            "a b",
            "a;b",
            "a\nb",
            &"m".repeat(129),
        ] {
            assert_eq!(
                select(Some(bad), None),
                Err(ContractError::InvalidModelId),
                "{bad:?}"
            );
        }
        for bad in ["", "High", "x y", "-low", &"e".repeat(33)] {
            assert_eq!(
                select(None, Some(bad)),
                Err(ContractError::InvalidEffort),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn model_selection_is_absent_from_legacy_json_and_omitted_when_unset() {
        let mut value = serde_json::to_value(contract()).unwrap();
        assert!(value.get("model_selection").is_none());
        let legacy: TaskContract = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(legacy.model_selection, None);
        value["model_selection"] = serde_json::json!({"model": "gpt-6-luna"});
        let selected: TaskContract = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(
            selected.model_selection.unwrap().model.as_deref(),
            Some("gpt-6-luna")
        );
        value["model_selection"] = serde_json::json!({"model": "x", "provider": "y"});
        assert!(serde_json::from_value::<TaskContract>(value).is_err());
    }

    #[test]
    fn permission_is_restricted_when_absent_and_omitted_when_restricted() {
        let mut value = serde_json::to_value(contract()).unwrap();
        assert!(value.get("permission").is_none());
        let legacy: TaskContract = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(legacy.permission, PermissionLevel::Restricted);
        for (level, name) in [
            (PermissionLevel::Extended, "extended"),
            (PermissionLevel::Auto, "auto"),
            (PermissionLevel::Full, "full"),
        ] {
            let mut selected = contract();
            selected.permission = level;
            let written = serde_json::to_value(&selected).unwrap();
            assert_eq!(written["permission"], serde_json::json!(name));
            value["permission"] = serde_json::json!(name);
            let read: TaskContract = serde_json::from_value(value.clone()).unwrap();
            assert_eq!(read.permission, level);
        }
        value["permission"] = serde_json::json!("sandboxed");
        assert!(serde_json::from_value::<TaskContract>(value).is_err());
    }

    #[test]
    fn cloud_overflow_consent_round_trips_and_is_absent_when_unset() {
        let consented = TaskContract {
            cloud_overflow: Some(CloudOverflowConsent::standing()),
            ..contract()
        };
        let value = serde_json::to_value(&consented).unwrap();
        assert_eq!(
            value["cloud_overflow"],
            serde_json::json!({"agent": "deepagents", "model": "gemini-3.8-flash", "thinking": "medium"})
        );
        assert_eq!(
            serde_json::from_value::<TaskContract>(value).unwrap(),
            consented
        );

        let plain = serde_json::to_value(contract()).unwrap();
        assert!(plain.get("cloud_overflow").is_none());
        assert_eq!(
            serde_json::from_value::<TaskContract>(plain)
                .unwrap()
                .cloud_overflow,
            None
        );
    }

    #[test]
    fn cloud_overflow_consent_rejects_any_field_beyond_harness_model_and_thinking() {
        let mut value = serde_json::to_value(TaskContract {
            cloud_overflow: Some(CloudOverflowConsent::standing()),
            ..contract()
        })
        .unwrap();
        value["cloud_overflow"]["max_runtime_seconds"] = serde_json::json!(60);
        assert!(serde_json::from_value::<TaskContract>(value).is_err());
    }

    fn proposal() -> TaskProposal {
        TaskProposal {
            cloud_overflow: None,
            execution_target: Some(ExecutionTarget::Local),
            objective: "Add unit tests".into(),
            kind: TaskKind::Implement,
            agent: "codex".into(),
            dependencies: vec![],
            verification: VerificationPolicy::None,
            delivery: DeliveryPolicy::LocalReview,
            autonomy: AutonomyPolicy::WorkspaceWrites,
            max_retries: 1,
            max_repairs: 1,
        }
    }

    fn env(
        autonomy: AutonomyPolicy,
        delivery: &std::collections::BTreeSet<DeliveryPolicy>,
    ) -> Authorization {
        Authorization {
            execution: [ExecutionTarget::Local].into_iter().collect(),
            autonomy,
            delivery: delivery.clone(),
            verification: VerificationPolicy::None,
        }
    }

    fn granting(proposal: &TaskProposal, target: ExecutionTarget) -> Authorization {
        Authorization {
            autonomy: proposal.autonomy,
            delivery: std::collections::BTreeSet::from([proposal.delivery]),
            verification: proposal.verification.clone(),
            execution: [target].into_iter().collect(),
        }
    }

    #[test]
    fn valid_contract_passes() {
        assert_eq!(validate(&contract()), Ok(()));
    }

    #[test]
    fn empty_objective_rejected() {
        let mut c = contract();
        c.objective = "   \n ".into();
        assert_eq!(validate(&c), Err(ContractError::EmptyObjective));
    }

    #[test]
    fn self_dependency_rejected() {
        let mut c = contract();
        c.dependencies = vec!["t1".into()];
        assert_eq!(validate(&c), Err(ContractError::SelfDependency));
    }

    #[test]
    fn duplicate_dependency_rejected() {
        let mut c = contract();
        c.dependencies = vec!["a".into(), "a".into()];
        assert_eq!(validate(&c), Err(ContractError::DuplicateDependency));
    }

    #[test]
    fn commands_verification_with_blank_command_rejected() {
        let mut c = contract();
        c.verification = VerificationPolicy::Commands {
            commands: vec![vec!["".into(), "test".into()]],
        };
        assert_eq!(validate(&c), Err(ContractError::EmptyVerificationCommands));
        c.verification = VerificationPolicy::Commands { commands: vec![] };
        assert_eq!(validate(&c), Err(ContractError::EmptyVerificationCommands));
    }

    #[test]
    fn only_workspace_writes_grants_workspace_writes() {
        assert!(AutonomyPolicy::WorkspaceWrites.grants_workspace_writes());
        assert!(!AutonomyPolicy::ReadOnly.grants_workspace_writes());
        // ApprovalRequired must not silently grant what WorkspaceWrites
        // grants; it is a separate policy dimension.
        assert!(!AutonomyPolicy::ApprovalRequired.grants_workspace_writes());
    }

    #[test]
    fn approval_required_does_not_imply_workspace_writes() {
        // A proposal for ApprovalRequired is *not* a workspace-write request,
        // so a ReadOnly envelope does not block it on that ground. It must be
        // authorized as a distinct policy by the envelope's autonomy choice.
        let mut p = proposal();
        p.autonomy = AutonomyPolicy::ApprovalRequired;
        // Envelope that authorizes ApprovalRequired but no writes.
        let e = Authorization {
            execution: [ExecutionTarget::Local].into_iter().collect(),
            autonomy: AutonomyPolicy::ApprovalRequired,
            delivery: std::collections::BTreeSet::from([DeliveryPolicy::LocalReview]),
            verification: VerificationPolicy::None,
        };
        assert_eq!(validate_proposal(&p, &e), Validation::Accept);
    }

    #[test]
    fn a_proposal_without_an_execution_target_is_denied() {
        let mut p = proposal();
        p.execution_target = None;
        assert!(matches!(
            validate_proposal(&p, &granting(&p, ExecutionTarget::Local)),
            Validation::Denied { .. }
        ));
    }

    #[test]
    fn a_cloud_proposal_is_accepted_only_when_the_envelope_grants_cloud() {
        let mut p = proposal();
        p.execution_target = Some(ExecutionTarget::Cloud);
        assert!(matches!(
            validate_proposal(&p, &granting(&p, ExecutionTarget::Local)),
            Validation::Denied { .. }
        ));
        assert_eq!(
            validate_proposal(&p, &granting(&p, ExecutionTarget::Cloud)),
            Validation::Accept
        );
    }

    #[test]
    fn cloud_overflow_consent_needs_the_cloud_grant() {
        let mut p = proposal();
        p.cloud_overflow = Some(CloudOverflowConsent::standing());
        let local_only = granting(&p, ExecutionTarget::Local);
        assert!(matches!(
            validate_proposal(&p, &local_only),
            Validation::Denied { .. }
        ));
        let with_cloud = Authorization {
            execution: [ExecutionTarget::Local, ExecutionTarget::Cloud]
                .into_iter()
                .collect(),
            ..local_only
        };
        assert_eq!(validate_proposal(&p, &with_cloud), Validation::Accept);
    }

    #[test]
    fn a_cloud_target_proposal_cannot_carry_an_overflow_consent() {
        let mut p = proposal();
        p.execution_target = Some(ExecutionTarget::Cloud);
        p.cloud_overflow = Some(CloudOverflowConsent::standing());
        assert_eq!(
            validate_proposal(&p, &granting(&p, ExecutionTarget::Cloud)),
            Validation::Invalid(ContractError::CloudOverflowOnCloudTask)
        );
    }

    #[test]
    fn a_contract_without_an_execution_target_is_refused() {
        let mut contract = contract();
        contract.execution_target = None;
        assert_eq!(
            validate(&contract),
            Err(ContractError::ExecutionTargetRequired)
        );
    }

    #[test]
    fn cloud_overflow_consent_names_only_what_the_cloud_runs() {
        let standing = CloudOverflowConsent::standing();
        for (field, consent) in [
            (
                "agent",
                CloudOverflowConsent {
                    agent: "claude".into(),
                    ..standing.clone()
                },
            ),
            (
                "model",
                CloudOverflowConsent {
                    model: "gpt-5".into(),
                    ..standing.clone()
                },
            ),
            (
                "thinking",
                CloudOverflowConsent {
                    thinking: "max".into(),
                    ..standing.clone()
                },
            ),
        ] {
            let mut contract = contract();
            contract.cloud_overflow = Some(consent);
            assert_eq!(
                validate(&contract),
                Err(ContractError::CloudOverflowUnsupported(field))
            );
        }
        let mut contract = contract();
        contract.cloud_overflow = Some(standing);
        assert_eq!(validate(&contract), Ok(()));
    }

    #[test]
    fn cloud_overflow_is_refused_on_an_investigation_and_on_a_cloud_task() {
        let mut investigate = contract();
        investigate.kind = TaskKind::Investigate;
        investigate.cloud_overflow = Some(CloudOverflowConsent::standing());
        assert_eq!(
            validate(&investigate),
            Err(ContractError::CloudOverflowOnInvestigate)
        );

        let mut cloud = contract();
        cloud.execution_target = Some(ExecutionTarget::Cloud);
        cloud.cloud_overflow = Some(CloudOverflowConsent::standing());
        assert_eq!(
            validate(&cloud),
            Err(ContractError::CloudOverflowOnCloudTask)
        );
    }

    #[test]
    fn proposal_cannot_change_autonomy() {
        // An agent proposing a different autonomy than the envelope it was
        // granted is changing its own policy. Denied, with the reason
        // naming the dimension.
        let mut p = proposal();
        p.autonomy = AutonomyPolicy::WorkspaceWrites;
        let e = env(
            AutonomyPolicy::ReadOnly,
            &std::collections::BTreeSet::from([DeliveryPolicy::LocalReview]),
        );
        match validate_proposal(&p, &e) {
            Validation::Denied { reason } => assert!(reason.contains("autonomy"), "{reason}"),
            other => panic!("expected Denied, got {other:?}"),
        }
    }

    #[test]
    fn proposal_within_envelope_accepted() {
        let p = proposal();
        let e = env(
            AutonomyPolicy::WorkspaceWrites,
            &std::collections::BTreeSet::from([DeliveryPolicy::LocalReview]),
        );
        assert_eq!(validate_proposal(&p, &e), Validation::Accept);
    }

    #[test]
    fn proposal_cannot_remove_authorized_verification_gate() {
        let p = proposal();
        let mut e = env(
            AutonomyPolicy::WorkspaceWrites,
            &std::collections::BTreeSet::from([DeliveryPolicy::LocalReview]),
        );
        e.verification = VerificationPolicy::Commands {
            commands: vec![vec!["cargo".into(), "test".into()]],
        };
        assert!(matches!(
            validate_proposal(&p, &e),
            Validation::Denied { .. }
        ));
    }

    #[test]
    fn pull_request_delivery_denied_without_explicit_authorization() {
        // LocalReview being authorized must not imply PullRequest.
        let mut p = proposal();
        p.delivery = DeliveryPolicy::PullRequest;
        let e = env(
            AutonomyPolicy::WorkspaceWrites,
            &std::collections::BTreeSet::from([DeliveryPolicy::LocalReview]),
        );
        match validate_proposal(&p, &e) {
            Validation::Denied { reason } => {
                assert!(reason.contains("delivery"), "{reason}")
            }
            other => panic!("expected Denied, got {other:?}"),
        }
        // And it is accepted when the envelope explicitly authorizes it.
        let e2 = env(
            AutonomyPolicy::WorkspaceWrites,
            &std::collections::BTreeSet::from([
                DeliveryPolicy::LocalReview,
                DeliveryPolicy::PullRequest,
            ]),
        );
        assert_eq!(validate_proposal(&p, &e2), Validation::Accept);
    }

    #[test]
    fn delivery_and_autonomy_are_orthogonal() {
        // A delivery a caller is *not* authorized is denied even when its
        // autonomy is fully authorized, and vice versa.
        let mut p = proposal();
        p.delivery = DeliveryPolicy::ReportOnly;
        let e = env(
            AutonomyPolicy::WorkspaceWrites, // autonomy is fine
            &std::collections::BTreeSet::from([DeliveryPolicy::LocalReview]), // delivery is not
        );
        assert!(matches!(
            validate_proposal(&p, &e),
            Validation::Denied { .. }
        ));
    }

    #[test]
    fn malformed_proposal_is_invalid_not_denied() {
        // Authorization passes (envelope matches the proposal's policies),
        // then structural validation fails: Invalid, not Denied.
        let mut p = proposal();
        p.objective = " ".into();
        let e = env(
            AutonomyPolicy::WorkspaceWrites,
            &std::collections::BTreeSet::from([DeliveryPolicy::LocalReview]),
        );
        assert_eq!(
            validate_proposal(&p, &e),
            Validation::Invalid(ContractError::EmptyObjective)
        );
    }

    #[test]
    fn contract_at_each_limit_is_accepted() {
        use limits::*;
        let mut c = contract();
        c.objective = "o".repeat(MAX_OBJECTIVE_BYTES);
        c.agent = "a".repeat(MAX_AGENT_BYTES);
        c.project_id = "p".repeat(MAX_ID_BYTES);
        c.parent_id = Some("q".repeat(MAX_ID_BYTES));
        c.max_retries = MAX_RETRIES;
        c.max_repairs = MAX_REPAIRS;
        c.dependencies = (0..MAX_DEPENDENCIES).map(|n| format!("dep-{n}")).collect();
        c.verification = VerificationPolicy::Commands {
            commands: vec![
                vec!["x".repeat(MAX_COMMAND_ARG_BYTES); MAX_COMMAND_ARGS];
                MAX_VERIFICATION_COMMANDS
            ],
        };
        assert_eq!(validate(&c), Ok(()));
    }

    #[test]
    fn contract_fields_over_their_limit_are_rejected() {
        use limits::*;
        let cases: Vec<(&str, Mutation)> = vec![
            (
                "objective",
                Box::new(|c| c.objective = "o".repeat(MAX_OBJECTIVE_BYTES + 1)),
            ),
            (
                "agent",
                Box::new(|c| c.agent = "a".repeat(MAX_AGENT_BYTES + 1)),
            ),
            (
                "project_id",
                Box::new(|c| c.project_id = "p".repeat(MAX_ID_BYTES + 1)),
            ),
            (
                "parent_id",
                Box::new(|c| c.parent_id = Some("q".repeat(MAX_ID_BYTES + 1))),
            ),
            (
                "dependencies",
                Box::new(|c| {
                    c.dependencies = (0..=MAX_DEPENDENCIES).map(|n| format!("dep-{n}")).collect()
                }),
            ),
            ("max_retries", Box::new(|c| c.max_retries = MAX_RETRIES + 1)),
            ("max_repairs", Box::new(|c| c.max_repairs = MAX_REPAIRS + 1)),
            ("max_retries", Box::new(|c| c.max_retries = u32::MAX)),
            (
                "dependency",
                Box::new(|c| c.dependencies = vec!["d".repeat(MAX_ID_BYTES + 1)]),
            ),
            (
                "verification commands",
                Box::new(|c| {
                    c.verification = VerificationPolicy::Commands {
                        commands: vec![vec!["cargo".into()]; MAX_VERIFICATION_COMMANDS + 1],
                    }
                }),
            ),
            (
                "verification command",
                Box::new(|c| {
                    c.verification = VerificationPolicy::Commands {
                        commands: vec![vec!["a".into(); MAX_COMMAND_ARGS + 1]],
                    }
                }),
            ),
            (
                "verification argument",
                Box::new(|c| {
                    c.verification = VerificationPolicy::Commands {
                        commands: vec![vec!["a".repeat(MAX_COMMAND_ARG_BYTES + 1)]],
                    }
                }),
            ),
        ];
        for (field, mutate) in cases {
            let mut c = contract();
            mutate(&mut c);
            assert_eq!(
                validate(&c),
                Err(ContractError::FieldTooLarge(field)),
                "{field}"
            );
        }
    }

    #[test]
    fn contract_text_with_a_nul_byte_is_rejected() {
        let cases: Vec<(&str, Mutation)> = vec![
            ("objective", Box::new(|c| c.objective = "fix\0it".into())),
            ("agent", Box::new(|c| c.agent = "co\0dex".into())),
            ("project_id", Box::new(|c| c.project_id = "/repo\0x".into())),
            ("parent_id", Box::new(|c| c.parent_id = Some("p\0".into()))),
            (
                "dependency",
                Box::new(|c| c.dependencies = vec!["d\0".into()]),
            ),
            (
                "verification argument",
                Box::new(|c| {
                    c.verification = VerificationPolicy::Commands {
                        commands: vec![vec!["cargo".into(), "te\0st".into()]],
                    }
                }),
            ),
        ];
        for (field, mutate) in cases {
            let mut c = contract();
            mutate(&mut c);
            assert_eq!(
                validate(&c),
                Err(ContractError::ContainsNul(field)),
                "{field}"
            );
        }
    }

    #[test]
    fn objective_control_and_bidi_characters_are_rejected_but_layout_is_kept() {
        for bad in [
            "fix\u{1b}[31m",
            "fix\u{7f}",
            "fix\u{85}",
            "a\u{202e}b",
            "a\u{2066}b\u{2069}",
            "a\u{200f}b",
            "a\u{061c}b",
            "a\u{0008}b",
        ] {
            let mut c = contract();
            c.objective = bad.into();
            assert_eq!(
                validate(&c),
                Err(ContractError::DisallowedCharacter("objective")),
                "{bad:?}"
            );
        }
        let mut c = contract();
        c.objective =
            "Line one\r\n\tindented line two, caf\u{e9} \u{1f600} \u{5e9}\u{5dc}\u{5d5}\u{5dd}"
                .into();
        assert_eq!(validate(&c), Ok(()));
    }

    #[test]
    fn validate_task_title_enforces_word_byte_and_character_limits() {
        assert_eq!(validate_task_title("Refactor"), Ok(()));
        assert_eq!(validate_task_title("Create Phase 3 board.json"), Ok(()));
        assert_eq!(validate_task_title("one two three four five"), Ok(()));
        assert_eq!(
            validate_task_title("one two three four five six"),
            Err(ContractError::InvalidTitle)
        );
        assert_eq!(validate_task_title(""), Err(ContractError::InvalidTitle));
        assert_eq!(validate_task_title("   "), Err(ContractError::InvalidTitle));
        assert_eq!(
            validate_task_title("line one\nline two"),
            Err(ContractError::DisallowedCharacter("title"))
        );
        assert_eq!(
            validate_task_title("line\ttwo"),
            Err(ContractError::DisallowedCharacter("title"))
        );
        assert_eq!(
            validate_task_title("a\u{202e}b"),
            Err(ContractError::DisallowedCharacter("title"))
        );
        assert_eq!(
            validate_task_title(&"a".repeat(limits::MAX_TASK_TITLE_BYTES + 1)),
            Err(ContractError::FieldTooLarge("title"))
        );
    }

    #[test]
    fn task_contract_display_title_prefers_title_and_falls_back_to_objective() {
        let mut c = contract();
        assert_eq!(c.display_title(), "Add unit tests");
        c.title = Some("Short task title".into());
        assert_eq!(c.display_title(), "Short task title");
        c.title = Some("   ".into());
        assert_eq!(c.display_title(), "Add unit tests");
    }
}
