//! Workstream and objective domain model (board item M7-07).
//!
//! A [`Workstream`] is a cross-project initiative. It owns [`Objective`]s, and
//! each objective carries [`AcceptanceGate`]s. Tasks are *linked* to a
//! workstream (and optionally to one objective) by the store; the task
//! contract, `parent_id`, and `project_id` are unchanged, so existing task
//! submit contracts keep their semantics. A workstream's repository membership
//! is declared: it is a stored list of registered projects, changed only
//! through [`Workstream::apply_add_repository`] and
//! [`Workstream::apply_remove_repository`]. Linked tasks may still touch
//! projects outside the declared list, and the store never refuses a link for
//! that reason; readers derive the undeclared ones from the task links. See
//! `/Users/mckerracher.joshua/Code/agent-orch-worktrees/mckerracher-joshua-mclm-friendly-guide/docs/technical-implementation-plan.md`
//! and the UI gap analysis decision D-4 for the project-versus-workstream
//! rationale.
//!
//! # Contracts
//!
//! * Every record carries a `revision` that starts at [`INITIAL_REVISION`] and
//!   increases by exactly one per accepted change. Writers present the
//!   revision they read (`expected_revision`); a mismatch is a stale-revision
//!   rejection and nothing is written.
//! * [`WorkstreamState`] and [`GateState`] changes go through the central
//!   [`workstream_transition`] and [`gate_transition`] tables. Same-state
//!   changes are illegal so a retry never silently bumps a revision.
//! * Gates are append-only: a gate's description can not be edited and a gate
//!   can not be removed, so acceptance criteria can not be loosened after the
//!   fact. Only a gate's state and evidence task change.
//! * A task linked to a `Suspended` workstream does not start or resume: the scheduler holds it
//!   queued or waiting until the workstream is active again. A running task is not stopped.
//! * Declared repositories are a sorted list of unique project ids, at most
//!   [`MAX_REPOSITORIES`]. Adding one already declared and removing one that
//!   is not declared are rejected like any same-state change, so a retry never
//!   silently bumps a revision. Each accepted change snapshots the list.
//! * A sub-workstream is a workstream with a `parent_id`, set when it is made and never changed.
//!   Levels count Global as 1, a top-level workstream as 2 and a sub-workstream as 3, and
//!   [`MAX_WORKSTREAM_DEPTH`] stops the tree there. A workstream holds at most
//!   [`MAX_CHILD_WORKSTREAMS`] sub-workstreams that are not archived. A child declares only
//!   repositories its parent declares, and its parent cannot stop declaring one a child still
//!   declares. The store enforces the same rules again in SQL.
//!
//! Updated: 2026-11-10T19:30:00+00:00.

use std::collections::HashSet;

/// First revision of every workstream and objective.
pub const INITIAL_REVISION: i64 = 1;
/// Maximum characters in a workstream or objective title.
pub const MAX_TITLE_CHARS: usize = 200;
/// Maximum characters in a summary, description, or gate description.
pub const MAX_TEXT_CHARS: usize = 4000;
/// Maximum acceptance gates on one objective.
pub const MAX_GATES: usize = 50;
/// Maximum characters in an identifier.
pub const MAX_ID_CHARS: usize = 128;
/// Maximum repositories one workstream declares.
pub const MAX_REPOSITORIES: usize = 50;
/// Maximum characters in a repository (project) id, which is a folder path.
pub const MAX_REPOSITORY_ID_CHARS: usize = 4096;
/// Deepest workstream level. Global is level 1, a top-level workstream 2, a sub-workstream 3.
pub const MAX_WORKSTREAM_DEPTH: usize = 3;
/// Most sub-workstreams one workstream holds at once. Archived ones do not count.
pub const MAX_CHILD_WORKSTREAMS: usize = 8;

/// Lifecycle of a workstream.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum WorkstreamState {
    Active,
    Suspended,
    Archived,
}

impl WorkstreamState {
    /// Stable database tag.
    pub const fn tag(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Suspended => "suspended",
            Self::Archived => "archived",
        }
    }

    /// Parses a stored tag.
    pub fn from_tag(tag: &str) -> Option<Self> {
        match tag {
            "active" => Some(Self::Active),
            "suspended" => Some(Self::Suspended),
            "archived" => Some(Self::Archived),
            _ => None,
        }
    }
}

/// Verification state of one acceptance gate.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum GateState {
    Pending,
    Verified,
    Failed,
}

impl GateState {
    /// Stable database tag.
    pub const fn tag(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Verified => "verified",
            Self::Failed => "failed",
        }
    }

    /// Parses a stored tag.
    pub fn from_tag(tag: &str) -> Option<Self> {
        match tag {
            "pending" => Some(Self::Pending),
            "verified" => Some(Self::Verified),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

/// One acceptance criterion of an objective.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcceptanceGate {
    /// Identifier unique within the objective.
    pub id: String,
    /// What must hold. Immutable after creation.
    pub description: String,
    pub state: GateState,
    /// Linked task whose result evidences the gate, when known.
    #[serde(default)]
    pub evidence_task_id: Option<String>,
}

/// Which cap a refused sub-workstream ran into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapKind {
    Depth,
    Breadth,
}

impl CapKind {
    /// Stable database tag.
    pub const fn tag(self) -> &'static str {
        match self {
            Self::Depth => "depth",
            Self::Breadth => "breadth",
        }
    }
}

/// A cross-project initiative.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Workstream {
    pub id: String,
    pub title: String,
    pub summary: String,
    pub state: WorkstreamState,
    pub revision: i64,
    /// Declared repositories (project ids), sorted and unique. Revision snapshots written before
    /// this field existed read as empty.
    #[serde(default)]
    pub repositories: Vec<String>,
    /// The workstream this is a sub-workstream of. Set when it is made and never changed.
    /// Revision snapshots written before this field existed read as top-level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
}

/// An outcome a workstream is working toward, with its acceptance gates.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Objective {
    pub id: String,
    pub workstream_id: String,
    pub title: String,
    pub description: String,
    pub gates: Vec<AcceptanceGate>,
    pub revision: i64,
}

/// Violated workstream or objective rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkstreamRuleError {
    EmptyField(&'static str),
    FieldTooLong {
        field: &'static str,
        max: usize,
    },
    InvalidId(&'static str),
    TooManyGates {
        max: usize,
    },
    DuplicateGateId(String),
    UnknownGate(String),
    /// Evidence is only meaningful for a gate that is not pending.
    EvidenceOnPendingGate,
    IllegalWorkstreamTransition {
        from: WorkstreamState,
        to: WorkstreamState,
    },
    IllegalGateTransition {
        from: GateState,
        to: GateState,
    },
    /// Archived workstreams accept no further changes.
    WorkstreamArchived,
    TooManyRepositories {
        max: usize,
    },
    DuplicateRepository(String),
    /// The repository is already declared on the workstream.
    RepositoryAlreadyDeclared(String),
    /// The repository is not declared on the workstream.
    RepositoryNotDeclared(String),
    /// A workstream is not its own parent.
    SelfParent,
    /// The parent does not exist or is archived.
    ParentUnavailable(String),
    /// The new workstream would sit deeper than [`MAX_WORKSTREAM_DEPTH`].
    DepthCapReached {
        attempted: usize,
        max: usize,
    },
    /// The parent already holds [`MAX_CHILD_WORKSTREAMS`] sub-workstreams that are not archived.
    ChildCapReached {
        observed: usize,
        max: usize,
    },
    /// A child may declare only repositories its parent declares.
    RepositoryNotInParent(String),
    /// A sub-workstream that is not archived still declares the repository.
    RepositoryInUseByChild {
        repository: String,
        children: Vec<String>,
    },
}

impl WorkstreamRuleError {
    /// Stable code of a sub-workstream refusal. The older field rules have none.
    pub const fn code(&self) -> Option<&'static str> {
        match self {
            Self::SelfParent => Some("self_parent"),
            Self::ParentUnavailable(_) => Some("parent_archived_or_missing"),
            Self::DepthCapReached { .. } => Some("depth_cap_reached"),
            Self::ChildCapReached { .. } => Some("breadth_cap_reached"),
            Self::RepositoryNotInParent(_) => Some("repository_not_in_parent"),
            Self::RepositoryInUseByChild { .. } => Some("repository_in_use_by_child"),
            _ => None,
        }
    }

    /// The cap a refusal ran into, with the value it reached and the limit, for the cap-hit record.
    pub const fn cap_hit(&self) -> Option<(CapKind, usize, usize)> {
        match self {
            Self::DepthCapReached { attempted, max } => Some((CapKind::Depth, *attempted, *max)),
            Self::ChildCapReached { observed, max } => Some((CapKind::Breadth, *observed, *max)),
            _ => None,
        }
    }
}

impl std::fmt::Display for WorkstreamRuleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyField(field) => write!(f, "{field} must not be blank"),
            Self::FieldTooLong { field, max } => {
                write!(f, "{field} must be at most {max} characters")
            }
            Self::InvalidId(field) => write!(f, "{field} is not a valid identifier"),
            Self::TooManyGates { max } => write!(f, "an objective holds at most {max} gates"),
            Self::DuplicateGateId(id) => write!(f, "duplicate gate id {id}"),
            Self::UnknownGate(id) => write!(f, "unknown gate id {id}"),
            Self::EvidenceOnPendingGate => {
                write!(f, "a pending gate cannot carry an evidence task")
            }
            Self::IllegalWorkstreamTransition { from, to } => write!(
                f,
                "workstream cannot move from {} to {}",
                from.tag(),
                to.tag()
            ),
            Self::IllegalGateTransition { from, to } => {
                write!(f, "gate cannot move from {} to {}", from.tag(), to.tag())
            }
            Self::WorkstreamArchived => write!(f, "workstream is archived"),
            Self::TooManyRepositories { max } => {
                write!(f, "a workstream declares at most {max} repositories")
            }
            Self::DuplicateRepository(id) => write!(f, "duplicate repository {id}"),
            Self::RepositoryAlreadyDeclared(id) => {
                write!(f, "repository {id} is already declared")
            }
            Self::RepositoryNotDeclared(id) => write!(f, "repository {id} is not declared"),
            Self::SelfParent => write!(f, "a workstream cannot be its own parent"),
            Self::ParentUnavailable(id) => {
                write!(f, "parent workstream {id} is archived or does not exist")
            }
            Self::DepthCapReached { attempted, max } => write!(
                f,
                "a sub-workstream at level {attempted} would pass the cap of {max} levels"
            ),
            Self::ChildCapReached { observed, max } => write!(
                f,
                "the parent already holds {observed} sub-workstreams, the cap is {max}"
            ),
            Self::RepositoryNotInParent(id) => {
                write!(
                    f,
                    "repository {id} is not declared on the parent workstream"
                )
            }
            Self::RepositoryInUseByChild {
                repository,
                children,
            } => write!(
                f,
                "repository {repository} is declared by sub-workstream {}",
                children.join(", ")
            ),
        }
    }
}

impl std::error::Error for WorkstreamRuleError {}

/// Central workstream state transition table.
///
/// Active and Suspended swap freely; either may archive; Archived is terminal.
pub fn workstream_transition(
    from: WorkstreamState,
    to: WorkstreamState,
) -> Result<WorkstreamState, WorkstreamRuleError> {
    use WorkstreamState::{Active, Archived, Suspended};
    match (from, to) {
        (Active, Suspended) | (Suspended, Active) | (Active, Archived) | (Suspended, Archived) => {
            Ok(to)
        }
        _ => Err(WorkstreamRuleError::IllegalWorkstreamTransition { from, to }),
    }
}

/// Central gate state transition table.
///
/// Pending resolves to Verified or Failed; Failed may be retried (Pending) or
/// later verified; Verified may be reopened (Pending) but never marked Failed
/// directly.
pub fn gate_transition(from: GateState, to: GateState) -> Result<GateState, WorkstreamRuleError> {
    use GateState::{Failed, Pending, Verified};
    match (from, to) {
        (Pending, Verified)
        | (Pending, Failed)
        | (Failed, Pending)
        | (Failed, Verified)
        | (Verified, Pending) => Ok(to),
        _ => Err(WorkstreamRuleError::IllegalGateTransition { from, to }),
    }
}

/// Validates an identifier: non-empty, bounded, printable ASCII without
/// whitespace.
pub fn validate_id(field: &'static str, value: &str) -> Result<(), WorkstreamRuleError> {
    if value.is_empty() {
        return Err(WorkstreamRuleError::EmptyField(field));
    }
    if value.chars().count() > MAX_ID_CHARS || !value.chars().all(|c| c.is_ascii_graphic()) {
        return Err(WorkstreamRuleError::InvalidId(field));
    }
    Ok(())
}

/// Validates a title: non-blank and bounded.
pub fn validate_title(field: &'static str, value: &str) -> Result<(), WorkstreamRuleError> {
    if value.trim().is_empty() {
        return Err(WorkstreamRuleError::EmptyField(field));
    }
    if value.chars().count() > MAX_TITLE_CHARS {
        return Err(WorkstreamRuleError::FieldTooLong {
            field,
            max: MAX_TITLE_CHARS,
        });
    }
    Ok(())
}

/// Validates free text. Blank is rejected when `required`.
pub fn validate_text(
    field: &'static str,
    value: &str,
    required: bool,
) -> Result<(), WorkstreamRuleError> {
    if required && value.trim().is_empty() {
        return Err(WorkstreamRuleError::EmptyField(field));
    }
    if value.chars().count() > MAX_TEXT_CHARS {
        return Err(WorkstreamRuleError::FieldTooLong {
            field,
            max: MAX_TEXT_CHARS,
        });
    }
    Ok(())
}

/// Validates a repository id, which is a folder path: non-empty, bounded, no control characters.
/// Whether it names a registered project is the store's check.
pub fn validate_repository_id(value: &str) -> Result<(), WorkstreamRuleError> {
    if value.is_empty() {
        return Err(WorkstreamRuleError::EmptyField("repository id"));
    }
    if value.chars().count() > MAX_REPOSITORY_ID_CHARS || value.chars().any(char::is_control) {
        return Err(WorkstreamRuleError::InvalidId("repository id"));
    }
    Ok(())
}

impl Workstream {
    /// Builds a new active workstream at the initial revision.
    pub fn new(
        id: impl Into<String>,
        title: impl Into<String>,
        summary: impl Into<String>,
    ) -> Result<Self, WorkstreamRuleError> {
        let workstream = Self {
            id: id.into(),
            title: title.into(),
            summary: summary.into(),
            state: WorkstreamState::Active,
            revision: INITIAL_REVISION,
            repositories: Vec::new(),
            parent_id: None,
        };
        workstream.validate()?;
        Ok(workstream)
    }

    /// Declares `repositories` on a new workstream. The list is sorted. Whether each id is a
    /// registered project is the store's check.
    pub fn with_repositories(
        mut self,
        mut repositories: Vec<String>,
    ) -> Result<Self, WorkstreamRuleError> {
        repositories.sort_unstable();
        self.repositories = repositories;
        self.validate()?;
        Ok(self)
    }

    /// Makes the new workstream a sub-workstream of `parent_id`. Whether that workstream exists
    /// and may take another child is [`Self::require_can_parent`], which the store runs with the
    /// parent in hand.
    pub fn with_parent(
        mut self,
        parent_id: impl Into<String>,
    ) -> Result<Self, WorkstreamRuleError> {
        self.parent_id = Some(parent_id.into());
        self.validate()?;
        Ok(self)
    }

    /// This workstream's level in the tree. Global is level 1. A parent is a top-level workstream
    /// or deeper; [`MAX_WORKSTREAM_DEPTH`] is the deepest level that exists.
    pub fn level(&self) -> usize {
        2 + usize::from(self.parent_id.is_some())
    }

    /// Whether this workstream may take one more sub-workstream while `active_children` of its
    /// sub-workstreams are not archived. The checks run in the order of the SQL trigger.
    pub fn require_can_parent(&self, active_children: usize) -> Result<(), WorkstreamRuleError> {
        if self.state == WorkstreamState::Archived {
            return Err(WorkstreamRuleError::ParentUnavailable(self.id.clone()));
        }
        if self.level() >= MAX_WORKSTREAM_DEPTH {
            return Err(WorkstreamRuleError::DepthCapReached {
                attempted: self.level() + 1,
                max: MAX_WORKSTREAM_DEPTH,
            });
        }
        if active_children >= MAX_CHILD_WORKSTREAMS {
            return Err(WorkstreamRuleError::ChildCapReached {
                observed: active_children,
                max: MAX_CHILD_WORKSTREAMS,
            });
        }
        Ok(())
    }

    /// Whether a child of this workstream may declare `project_id`.
    pub fn require_declares(&self, project_id: &str) -> Result<(), WorkstreamRuleError> {
        if self
            .repositories
            .iter()
            .any(|declared| declared == project_id)
        {
            Ok(())
        } else {
            Err(WorkstreamRuleError::RepositoryNotInParent(
                project_id.to_owned(),
            ))
        }
    }

    /// Checks every field rule.
    pub fn validate(&self) -> Result<(), WorkstreamRuleError> {
        validate_id("workstream id", &self.id)?;
        if let Some(parent_id) = &self.parent_id {
            validate_id("parent id", parent_id)?;
            if *parent_id == self.id {
                return Err(WorkstreamRuleError::SelfParent);
            }
        }
        validate_title("title", &self.title)?;
        validate_text("summary", &self.summary, false)?;
        if self.repositories.len() > MAX_REPOSITORIES {
            return Err(WorkstreamRuleError::TooManyRepositories {
                max: MAX_REPOSITORIES,
            });
        }
        let mut seen = HashSet::new();
        for repository in &self.repositories {
            validate_repository_id(repository)?;
            if !seen.insert(repository.as_str()) {
                return Err(WorkstreamRuleError::DuplicateRepository(repository.clone()));
            }
        }
        Ok(())
    }

    /// Applies an update and returns the next revision. The caller has already
    /// matched `expected_revision` against the stored value.
    pub fn apply_update(
        &self,
        title: Option<&str>,
        summary: Option<&str>,
        state: Option<WorkstreamState>,
    ) -> Result<Self, WorkstreamRuleError> {
        if self.state == WorkstreamState::Archived {
            return Err(WorkstreamRuleError::WorkstreamArchived);
        }
        let mut next = self.clone();
        if let Some(title) = title {
            next.title = title.to_owned();
        }
        if let Some(summary) = summary {
            next.summary = summary.to_owned();
        }
        if let Some(state) = state {
            next.state = workstream_transition(self.state, state)?;
        }
        next.validate()?;
        next.revision = self.revision + 1;
        Ok(next)
    }

    /// Declares one more repository and returns the next revision. The caller has already
    /// matched `expected_revision` against the stored value.
    pub fn apply_add_repository(&self, project_id: &str) -> Result<Self, WorkstreamRuleError> {
        if self.state == WorkstreamState::Archived {
            return Err(WorkstreamRuleError::WorkstreamArchived);
        }
        if self
            .repositories
            .iter()
            .any(|declared| declared == project_id)
        {
            return Err(WorkstreamRuleError::RepositoryAlreadyDeclared(
                project_id.to_owned(),
            ));
        }
        let mut next = self.clone();
        next.repositories.push(project_id.to_owned());
        next.repositories.sort_unstable();
        next.validate()?;
        next.revision = self.revision + 1;
        Ok(next)
    }

    /// Stops declaring one repository and returns the next revision. The caller has already
    /// matched `expected_revision` against the stored value.
    pub fn apply_remove_repository(&self, project_id: &str) -> Result<Self, WorkstreamRuleError> {
        if self.state == WorkstreamState::Archived {
            return Err(WorkstreamRuleError::WorkstreamArchived);
        }
        if !self
            .repositories
            .iter()
            .any(|declared| declared == project_id)
        {
            return Err(WorkstreamRuleError::RepositoryNotDeclared(
                project_id.to_owned(),
            ));
        }
        let mut next = self.clone();
        next.repositories.retain(|declared| declared != project_id);
        next.revision = self.revision + 1;
        Ok(next)
    }
}

impl Objective {
    /// Builds a new objective at the initial revision. Gates start pending.
    pub fn new(
        id: impl Into<String>,
        workstream_id: impl Into<String>,
        title: impl Into<String>,
        description: impl Into<String>,
        gates: Vec<AcceptanceGate>,
    ) -> Result<Self, WorkstreamRuleError> {
        let objective = Self {
            id: id.into(),
            workstream_id: workstream_id.into(),
            title: title.into(),
            description: description.into(),
            gates,
            revision: INITIAL_REVISION,
        };
        objective.validate()?;
        Ok(objective)
    }

    /// Checks every field rule.
    pub fn validate(&self) -> Result<(), WorkstreamRuleError> {
        validate_id("objective id", &self.id)?;
        validate_id("workstream id", &self.workstream_id)?;
        validate_title("title", &self.title)?;
        validate_text("description", &self.description, false)?;
        if self.gates.len() > MAX_GATES {
            return Err(WorkstreamRuleError::TooManyGates { max: MAX_GATES });
        }
        let mut seen = HashSet::new();
        for gate in &self.gates {
            validate_id("gate id", &gate.id)?;
            validate_text("gate description", &gate.description, true)?;
            if !seen.insert(gate.id.as_str()) {
                return Err(WorkstreamRuleError::DuplicateGateId(gate.id.clone()));
            }
            if let Some(task_id) = &gate.evidence_task_id {
                validate_id("evidence task id", task_id)?;
                if gate.state == GateState::Pending {
                    return Err(WorkstreamRuleError::EvidenceOnPendingGate);
                }
            }
        }
        Ok(())
    }

    /// Applies a revision (retitle, redescribe, append gates) and returns the
    /// next revision. Existing gates are never edited or removed here.
    pub fn apply_revision(
        &self,
        title: Option<&str>,
        description: Option<&str>,
        new_gates: &[AcceptanceGate],
    ) -> Result<Self, WorkstreamRuleError> {
        let mut next = self.clone();
        if let Some(title) = title {
            next.title = title.to_owned();
        }
        if let Some(description) = description {
            next.description = description.to_owned();
        }
        next.gates.extend(new_gates.iter().cloned());
        next.validate()?;
        next.revision = self.revision + 1;
        Ok(next)
    }

    /// Moves one gate through [`gate_transition`] and returns the next
    /// revision. Evidence is replaced by `evidence_task_id` on every call, so
    /// a reopened gate drops stale evidence.
    pub fn apply_gate_state(
        &self,
        gate_id: &str,
        state: GateState,
        evidence_task_id: Option<&str>,
    ) -> Result<Self, WorkstreamRuleError> {
        let mut next = self.clone();
        let gate = next
            .gates
            .iter_mut()
            .find(|gate| gate.id == gate_id)
            .ok_or_else(|| WorkstreamRuleError::UnknownGate(gate_id.to_owned()))?;
        gate.state = gate_transition(gate.state, state)?;
        gate.evidence_task_id = evidence_task_id.map(str::to_owned);
        next.validate()?;
        next.revision = self.revision + 1;
        Ok(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gate(id: &str) -> AcceptanceGate {
        AcceptanceGate {
            id: id.into(),
            description: format!("gate {id}"),
            state: GateState::Pending,
            evidence_task_id: None,
        }
    }

    fn objective() -> Objective {
        Objective::new("o1", "w1", "Ship it", "", vec![gate("g1")]).unwrap()
    }

    #[test]
    fn new_workstream_is_active_at_initial_revision() {
        let w = Workstream::new("w1", "Title", "").unwrap();
        assert_eq!(w.state, WorkstreamState::Active);
        assert_eq!(w.revision, INITIAL_REVISION);
    }

    #[test]
    fn blank_and_oversized_fields_are_rejected() {
        assert_eq!(
            Workstream::new("w1", "  ", ""),
            Err(WorkstreamRuleError::EmptyField("title"))
        );
        assert!(matches!(
            Workstream::new("w1", "x".repeat(MAX_TITLE_CHARS + 1), ""),
            Err(WorkstreamRuleError::FieldTooLong { field: "title", .. })
        ));
        assert!(matches!(
            Workstream::new("w1", "t", "x".repeat(MAX_TEXT_CHARS + 1)),
            Err(WorkstreamRuleError::FieldTooLong {
                field: "summary",
                ..
            })
        ));
        assert_eq!(
            Workstream::new("", "t", ""),
            Err(WorkstreamRuleError::EmptyField("workstream id"))
        );
        assert_eq!(
            Workstream::new("has space", "t", ""),
            Err(WorkstreamRuleError::InvalidId("workstream id"))
        );
    }

    #[test]
    fn update_bumps_revision_by_one_and_applies_fields() {
        let w = Workstream::new("w1", "Title", "").unwrap();
        let next = w
            .apply_update(Some("New"), Some("Sum"), Some(WorkstreamState::Suspended))
            .unwrap();
        assert_eq!(next.revision, 2);
        assert_eq!(next.title, "New");
        assert_eq!(next.summary, "Sum");
        assert_eq!(next.state, WorkstreamState::Suspended);
    }

    #[test]
    fn workstream_transition_table_is_exhaustive() {
        use WorkstreamState::{Active, Archived, Suspended};
        let all = [Active, Suspended, Archived];
        let legal = [
            (Active, Suspended),
            (Suspended, Active),
            (Active, Archived),
            (Suspended, Archived),
        ];
        for from in all {
            for to in all {
                assert_eq!(
                    workstream_transition(from, to).is_ok(),
                    legal.contains(&(from, to)),
                    "{from:?} -> {to:?}"
                );
            }
        }
    }

    #[test]
    fn archived_workstream_rejects_every_update() {
        let mut w = Workstream::new("w1", "Title", "").unwrap();
        w.state = WorkstreamState::Archived;
        assert_eq!(
            w.apply_update(Some("x"), None, None),
            Err(WorkstreamRuleError::WorkstreamArchived)
        );
    }

    #[test]
    fn failed_update_leaves_original_unchanged() {
        let w = Workstream::new("w1", "Title", "").unwrap();
        assert!(w.apply_update(Some(" "), None, None).is_err());
        assert_eq!(w.revision, INITIAL_REVISION);
    }

    #[test]
    fn gate_transition_table_is_exhaustive() {
        use GateState::{Failed, Pending, Verified};
        let all = [Pending, Verified, Failed];
        let legal = [
            (Pending, Verified),
            (Pending, Failed),
            (Failed, Pending),
            (Failed, Verified),
            (Verified, Pending),
        ];
        for from in all {
            for to in all {
                assert_eq!(
                    gate_transition(from, to).is_ok(),
                    legal.contains(&(from, to)),
                    "{from:?} -> {to:?}"
                );
            }
        }
    }

    #[test]
    fn objective_rejects_duplicate_gate_ids_and_overflow() {
        let dup = Objective::new("o1", "w1", "t", "", vec![gate("g"), gate("g")]);
        assert_eq!(dup, Err(WorkstreamRuleError::DuplicateGateId("g".into())));
        let many = (0..=MAX_GATES).map(|i| gate(&format!("g{i}"))).collect();
        assert_eq!(
            Objective::new("o1", "w1", "t", "", many),
            Err(WorkstreamRuleError::TooManyGates { max: MAX_GATES })
        );
    }

    #[test]
    fn revision_appends_gates_and_cannot_duplicate_existing() {
        let o = objective();
        let next = o
            .apply_revision(Some("Renamed"), None, &[gate("g2")])
            .unwrap();
        assert_eq!(next.revision, 2);
        assert_eq!(next.gates.len(), 2);
        assert_eq!(next.gates[0], o.gates[0]);
        assert_eq!(
            o.apply_revision(None, None, &[gate("g1")]),
            Err(WorkstreamRuleError::DuplicateGateId("g1".into()))
        );
    }

    #[test]
    fn gate_state_change_records_and_clears_evidence() {
        let o = objective();
        let verified = o
            .apply_gate_state("g1", GateState::Verified, Some("task-1"))
            .unwrap();
        assert_eq!(verified.revision, 2);
        assert_eq!(
            verified.gates[0].evidence_task_id.as_deref(),
            Some("task-1")
        );
        let reopened = verified
            .apply_gate_state("g1", GateState::Pending, None)
            .unwrap();
        assert_eq!(reopened.gates[0].evidence_task_id, None);
    }

    #[test]
    fn gate_state_rejects_unknown_same_state_and_pending_evidence() {
        let o = objective();
        assert_eq!(
            o.apply_gate_state("nope", GateState::Verified, None),
            Err(WorkstreamRuleError::UnknownGate("nope".into()))
        );
        assert!(matches!(
            o.apply_gate_state("g1", GateState::Pending, None),
            Err(WorkstreamRuleError::IllegalGateTransition { .. })
        ));
        let verified = o.apply_gate_state("g1", GateState::Verified, None).unwrap();
        assert_eq!(
            verified.apply_gate_state("g1", GateState::Pending, Some("t")),
            Err(WorkstreamRuleError::EvidenceOnPendingGate)
        );
        assert!(matches!(
            verified.apply_gate_state("g1", GateState::Failed, None),
            Err(WorkstreamRuleError::IllegalGateTransition { .. })
        ));
    }

    #[test]
    fn tags_round_trip() {
        for s in [
            WorkstreamState::Active,
            WorkstreamState::Suspended,
            WorkstreamState::Archived,
        ] {
            assert_eq!(WorkstreamState::from_tag(s.tag()), Some(s));
        }
        for s in [GateState::Pending, GateState::Verified, GateState::Failed] {
            assert_eq!(GateState::from_tag(s.tag()), Some(s));
        }
        assert_eq!(WorkstreamState::from_tag("x"), None);
        assert_eq!(GateState::from_tag("x"), None);
    }

    #[test]
    fn gate_json_rejects_unknown_fields() {
        let bad = r#"{"id":"g","description":"d","state":"pending","extra":1}"#;
        assert!(serde_json::from_str::<AcceptanceGate>(bad).is_err());
        let ok = r#"{"id":"g","description":"d","state":"pending"}"#;
        assert_eq!(
            serde_json::from_str::<AcceptanceGate>(ok)
                .unwrap()
                .evidence_task_id,
            None
        );
    }

    #[test]
    fn add_repository_keeps_the_list_sorted_and_bumps_the_revision() {
        let w = Workstream::new("w1", "Title", "").unwrap();
        let w = w.apply_add_repository("/repos/zeta").unwrap();
        let w = w.apply_add_repository("/repos/alpha").unwrap();
        assert_eq!(w.repositories, ["/repos/alpha", "/repos/zeta"]);
        assert_eq!(w.revision, 3);
    }

    #[test]
    fn repeat_add_and_missing_remove_are_rejected_not_absorbed() {
        let w = Workstream::new("w1", "Title", "")
            .unwrap()
            .apply_add_repository("/repos/a")
            .unwrap();
        assert_eq!(
            w.apply_add_repository("/repos/a"),
            Err(WorkstreamRuleError::RepositoryAlreadyDeclared(
                "/repos/a".into()
            ))
        );
        assert_eq!(
            w.apply_remove_repository("/repos/b"),
            Err(WorkstreamRuleError::RepositoryNotDeclared(
                "/repos/b".into()
            ))
        );
        let emptied = w.apply_remove_repository("/repos/a").unwrap();
        assert!(emptied.repositories.is_empty());
        assert_eq!(emptied.revision, 3);
    }

    #[test]
    fn archived_workstream_refuses_repository_changes() {
        let mut w = Workstream::new("w1", "Title", "")
            .unwrap()
            .apply_add_repository("/repos/a")
            .unwrap();
        w.state = WorkstreamState::Archived;
        assert_eq!(
            w.apply_add_repository("/repos/b"),
            Err(WorkstreamRuleError::WorkstreamArchived)
        );
        assert_eq!(
            w.apply_remove_repository("/repos/a"),
            Err(WorkstreamRuleError::WorkstreamArchived)
        );
    }

    #[test]
    fn repository_list_is_bounded_and_unique() {
        let ids: Vec<String> = (0..=MAX_REPOSITORIES)
            .map(|i| format!("/repos/{i}"))
            .collect();
        assert_eq!(
            Workstream::new("w1", "t", "")
                .unwrap()
                .with_repositories(ids.clone()),
            Err(WorkstreamRuleError::TooManyRepositories {
                max: MAX_REPOSITORIES
            })
        );
        let full = Workstream::new("w1", "t", "")
            .unwrap()
            .with_repositories(ids[..MAX_REPOSITORIES].to_vec())
            .unwrap();
        assert_eq!(
            full.apply_add_repository("/repos/extra"),
            Err(WorkstreamRuleError::TooManyRepositories {
                max: MAX_REPOSITORIES
            })
        );
        assert_eq!(
            Workstream::new("w1", "t", "")
                .unwrap()
                .with_repositories(vec!["/a".into(), "/a".into()]),
            Err(WorkstreamRuleError::DuplicateRepository("/a".into()))
        );
    }

    #[test]
    fn repository_ids_are_checked_as_paths_not_identifiers() {
        let with_space = Workstream::new("w1", "t", "")
            .unwrap()
            .with_repositories(vec!["/Users/me/My Repo".into()]);
        assert!(with_space.is_ok());
        let blank = Workstream::new("w1", "t", "")
            .unwrap()
            .with_repositories(vec![String::new()]);
        assert_eq!(blank, Err(WorkstreamRuleError::EmptyField("repository id")));
        let control = Workstream::new("w1", "t", "")
            .unwrap()
            .with_repositories(vec!["/a\nb".into()]);
        assert_eq!(
            control,
            Err(WorkstreamRuleError::InvalidId("repository id"))
        );
    }

    #[test]
    fn snapshot_without_repositories_reads_as_empty() {
        let old = r#"{"id":"w1","title":"t","summary":"","state":"active","revision":1}"#;
        assert!(serde_json::from_str::<Workstream>(old)
            .unwrap()
            .repositories
            .is_empty());
    }

    #[test]
    fn snapshot_without_parent_id_reads_as_top_level_and_top_level_writes_no_key() {
        let old = r#"{"id":"w1","title":"t","summary":"","state":"active","revision":1,"repositories":[]}"#;
        let read = serde_json::from_str::<Workstream>(old).unwrap();
        assert_eq!(read.parent_id, None);
        assert_eq!(serde_json::to_string(&read).unwrap(), old);

        let child = Workstream::new("c1", "t", "")
            .unwrap()
            .with_parent("w1")
            .unwrap();
        let written = serde_json::to_string(&child).unwrap();
        assert!(written.contains(r#""parent_id":"w1""#));
        assert_eq!(serde_json::from_str::<Workstream>(&written).unwrap(), child);
    }

    #[test]
    fn a_workstream_cannot_be_its_own_parent_or_take_a_bad_parent_id() {
        let new = || Workstream::new("w1", "t", "").unwrap();
        assert_eq!(
            new().with_parent("w1"),
            Err(WorkstreamRuleError::SelfParent)
        );
        assert_eq!(
            new().with_parent("has space"),
            Err(WorkstreamRuleError::InvalidId("parent id"))
        );
    }

    #[test]
    fn a_parent_takes_a_child_only_while_active_inside_the_depth_and_breadth_caps() {
        let top = Workstream::new("w1", "t", "").unwrap();
        let sub = Workstream::new("c1", "t", "")
            .unwrap()
            .with_parent("w1")
            .unwrap();
        let mut archived = top.clone();
        archived.state = WorkstreamState::Archived;
        let mut suspended = top.clone();
        suspended.state = WorkstreamState::Suspended;

        assert_eq!(top.require_can_parent(0), Ok(()));
        assert_eq!(top.require_can_parent(MAX_CHILD_WORKSTREAMS - 1), Ok(()));
        assert_eq!(suspended.require_can_parent(0), Ok(()));
        assert_eq!(
            top.require_can_parent(MAX_CHILD_WORKSTREAMS),
            Err(WorkstreamRuleError::ChildCapReached {
                observed: MAX_CHILD_WORKSTREAMS,
                max: MAX_CHILD_WORKSTREAMS
            })
        );
        assert_eq!(
            sub.require_can_parent(0),
            Err(WorkstreamRuleError::DepthCapReached {
                attempted: MAX_WORKSTREAM_DEPTH + 1,
                max: MAX_WORKSTREAM_DEPTH
            })
        );
        assert_eq!(
            archived.require_can_parent(0),
            Err(WorkstreamRuleError::ParentUnavailable("w1".into()))
        );
    }

    #[test]
    fn only_cap_refusals_make_a_cap_hit_and_a_child_may_declare_only_the_parents_repositories() {
        let depth = WorkstreamRuleError::DepthCapReached {
            attempted: 4,
            max: 3,
        };
        let breadth = WorkstreamRuleError::ChildCapReached {
            observed: 8,
            max: 8,
        };
        assert_eq!(depth.cap_hit(), Some((CapKind::Depth, 4, 3)));
        assert_eq!(breadth.cap_hit(), Some((CapKind::Breadth, 8, 8)));
        assert_eq!(WorkstreamRuleError::SelfParent.cap_hit(), None);
        assert_eq!(WorkstreamRuleError::WorkstreamArchived.code(), None);

        let parent = Workstream::new("w1", "t", "")
            .unwrap()
            .with_repositories(vec!["/a".into()])
            .unwrap();
        assert_eq!(parent.require_declares("/a"), Ok(()));
        assert_eq!(
            parent.require_declares("/b"),
            Err(WorkstreamRuleError::RepositoryNotInParent("/b".into()))
        );
    }
}
