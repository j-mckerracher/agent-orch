//! Action proposals parsed from an orchestrator reply (DPES-1105).
//!
//! A completed reply may end with one `mcao-actions` fenced block. This module
//! holds the pure parts: [`ReplyFilter`] keeps the block out of the streamed
//! reply, [`parse_block`] validates it strictly, and [`Action::canonical`]
//! gives the form, digest, and supersede subject the store deduplicates on.
//! A parsed block carries no authority. The store records pending proposals,
//! and only an approval can act on them: the user's, a standing grant's, or, for a kind
//! [`ActionAuthority::Autonomous`] inside the daemon's bounds, the orchestrator's own
//! (DPES-1108 phase 5).
//!
//! Design: `docs/design/orchestrator-actions.md`.

use crate::approval::ParameterDigest;
use crate::assignment_profile::AssignmentProfile;
use crate::authorization::Authorization;
use crate::contract::{
    limits, CloudOverflowConsent, ContractError, DeliveryPolicy, ExecutionTarget, ModelSelection,
    TaskKind, CLOUD_HARNESSES,
};
use crate::knowledge::{DocumentKind, KnowledgeField, KnowledgeOwnerKind, KnowledgeRefusal};
use crate::permission::{PermissionLevel, TASK_DEFAULT_PERMISSION};
use crate::project_mode::MergeMethod;
use crate::task_envelope::{check_task, Denial};
use crate::work_item::{Criterion, SourceKind, WorkItem, WorkSource};
use crate::workstream::{
    validate_id, validate_text, validate_title, WorkstreamRuleError, WorkstreamState,
    INITIAL_REVISION, MAX_GATES, MAX_REPOSITORIES,
};
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;

/// Info string of the fence that wraps an action block.
pub const ACTION_FENCE: &str = "```mcao-actions";
/// Largest block body, between the fences.
pub const MAX_ACTION_BLOCK_BYTES: usize = 16 * 1024;
/// Most actions one block may hold.
pub const MAX_ACTIONS_PER_BLOCK: usize = 10;
/// Longest `ref` name, in characters.
pub const MAX_REF_CHARS: usize = 32;
/// Longest proposed task objective, in bytes. The contract allows 64 KiB; the
/// card shows the whole text and the canonical JSON must fit the store's
/// `params_json` limit (20 KiB), so chat proposals stop at 8 KiB.
pub const MAX_TASK_OBJECTIVE_BYTES: usize = 8 * 1024;
/// Longest instruction a `task.revise` adds, in bytes.
pub const MAX_ADDED_INTENT_BYTES: usize = 2 * 1024;
/// Largest pull request number the merge ledger holds.
pub const MAX_PULL_REQUEST_NUMBER: u64 = 999_999;
/// Agents a chat proposal may name. Mirrors `canonicalAgentId` in
/// `apps/desktop/src/ui/submission.ts`.
pub const TASK_AGENTS: [&str; 4] = ["omp", "codex", "claude-code", "github-copilot"];
/// Longest path a `project.register` may name.
const MAX_REGISTER_PATH_BYTES: usize = 4096;

/// Wire names of the kinds no grant may ever cover. Names, not [`ActionKind`]
/// values, so a kind that is planned but not parsed yet is already refused.
/// `delivery.merge` is not here: only a merge grant covers it (see `standing_grant`), and
/// that grant may name no other kind. The queue operations that stop or drop work are here,
/// as `task.cancel` is.
pub const NEVER_GRANTABLE: [&str; 7] = [
    "project.remove",
    "task.cancel",
    "task.revise",
    "task.discard",
    "task.cancel_open",
    "task.interrupt",
    "workstream.remove_task",
];
/// Most actions one turn may run on its own. The rest of its block stays cards for the user.
pub const MAX_AUTONOMOUS_PER_TURN: usize = 5;
/// Most tasks a coordinator may start on its own for one routed request (DPES-1108
/// integration). A request stays open until it is answered, and every coordinator wake may
/// propose tasks for it, so without this a wake loop could keep making work. Past it, a task for
/// the request is a card for the user.
pub const MAX_AUTONOMOUS_TASKS_PER_REQUEST: usize = 5;

/// Who may make an action happen (DPES-1108 phase 5, plan 5.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionAuthority {
    /// The orchestrator runs it at once, inside the daemon's bounds. The audit trail records
    /// the turn that issued it.
    Autonomous,
    /// Needs the user's word: a card the user approves. Only `delivery.merge` may instead be
    /// covered by a merge grant, and [`NEVER_GRANTABLE`] is unchanged.
    UserWord,
}

/// Why the daemon does not run an action on its own and leaves it a card for the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutonomyRefusal {
    /// The action needs the user's word ([`ActionAuthority::UserWord`]).
    UserWord,
    /// The turn has no user words to cite: a wake turn, or a turn that read an agent's report.
    /// Such a turn may only retry, message or ask about existing work.
    NoUserOrigin,
    /// A task that would end in a pull request, which publishes to a remote.
    PullRequest,
    /// A task at Extended or Full. Its permission is above Auto, so the user sees it first.
    ElevatedPermission,
    /// A task with a work item. The user's approval confirms its criteria, so it is a card.
    WorkItem,
    /// The turn already ran [`MAX_AUTONOMOUS_PER_TURN`] actions.
    TurnCap,
    /// The turn started a web fetch or search, so its content is untrusted and it may not act on
    /// its own (DPES-1105 part 3b). Applies to every kind except one that needs the user's word.
    WebContentRead,
    /// A workstream's task, retry or link, or a global task naming a workstream, writes in a
    /// repository that workstream does not declare. The person decides it, so it stays a card; the
    /// daemon finds it, since the declarations live in the store.
    UndeclaredRepository,
}

impl AutonomyRefusal {
    /// The stable code a proposal that fails this check at execution records.
    pub const fn code(self) -> &'static str {
        match self {
            Self::UserWord => "user_word_required",
            Self::NoUserOrigin => "no_user_origin",
            Self::PullRequest => "pull_request_needs_user",
            Self::ElevatedPermission => "elevated_permission_needs_user",
            Self::WorkItem => "work_item_needs_user",
            Self::TurnCap => "autonomy_turn_cap",
            Self::WebContentRead => "web_content_read",
            Self::UndeclaredRepository => "undeclared_repository",
        }
    }
}

/// Whether the daemon may run `action` on its own as the `ran`-th action of its turn (zero
/// first). `from_user` is true only for a turn the user's own message opened and that read no
/// agent report: only then is there a user instruction the action can cite as its origin.
///
/// A turn with no user origin may still retry, message or raise a decision for existing work;
/// anything that would create or reshape work stays a card. Pure, so the live pass and the
/// restart path apply the same rule.
pub fn autonomy_check(action: &Action, from_user: bool, ran: usize) -> Result<(), AutonomyRefusal> {
    autonomy_check_with(action, from_user, ran, UnattendedTaskPolicy::default())
}

/// [`autonomy_check`] under the user's unattended-task policy (migration 0101). A pull request or an
/// elevated level passes only when the user allowed it; a work item still needs the user's approval.
pub fn autonomy_check_with(
    action: &Action,
    from_user: bool,
    ran: usize,
    policy: UnattendedTaskPolicy,
) -> Result<(), AutonomyRefusal> {
    if action.authority() == ActionAuthority::UserWord {
        return Err(AutonomyRefusal::UserWord);
    }
    if !from_user
        && !action.kind().acts_on_existing_work()
        && !serves_routed_request(action)
        && !splits_a_workstream(action)
    {
        return Err(AutonomyRefusal::NoUserOrigin);
    }
    if let Action::TaskPropose(propose) = action {
        if let Some(refusal) = propose.card_only_refusal_with(policy) {
            return Err(refusal);
        }
    }
    if let Action::WorkstreamSetTaskPolicy(set) = action {
        if let Some(refusal) = set.card_only_refusal_with(policy) {
            return Err(refusal);
        }
    }
    if ran >= MAX_AUTONOMOUS_PER_TURN {
        return Err(AutonomyRefusal::TurnCap);
    }
    Ok(())
}

/// What the user allowed the orchestrator to start without a click (migration 0101). Both are off by
/// default: a pull request or a level above Auto waits for the user's card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnattendedTaskPolicy {
    /// A task whose delivery is a pull request may run unattended.
    pub allow_pull_request: bool,
    /// A task at the Full level may run unattended. Extended is never unlocked: it is not a settable
    /// default, and only an explicit Extended request reaches the check.
    pub allow_full_permission: bool,
    /// The level a task takes when its proposal names none (the saved default). It is judged like a
    /// named level, so a default of Full never starts a Full task the user did not allow.
    pub default_permission: PermissionLevel,
}

impl Default for UnattendedTaskPolicy {
    fn default() -> Self {
        Self {
            allow_pull_request: false,
            allow_full_permission: false,
            default_permission: TASK_DEFAULT_PERMISSION,
        }
    }
}

/// Whether a task at `level` may run without the user's click. Extended and Full are above
/// Auto, so the user sees them first. The match is exhaustive, so a new level must be classed.
const fn permission_above_auto(level: PermissionLevel) -> bool {
    match level {
        PermissionLevel::Restricted | PermissionLevel::Auto => false,
        PermissionLevel::Extended | PermissionLevel::Full => true,
    }
}

/// Whether a task at `level` waits for the user under `policy`. Full waits unless the user allowed
/// it. Extended is never unlocked: no setting reaches it.
fn permission_needs_user(level: PermissionLevel, policy: UnattendedTaskPolicy) -> bool {
    match level {
        PermissionLevel::Full => !policy.allow_full_permission,
        level => permission_above_auto(level),
    }
}

/// The refusal that keeps a task at `permission` and `delivery` a card under `policy`. A plan change
/// judges the level and delivery its replacement would take, whatever the change names.
pub fn task_shape_refusal(
    permission: PermissionLevel,
    delivery: DeliveryPolicy,
    policy: UnattendedTaskPolicy,
) -> Option<AutonomyRefusal> {
    if delivery == DeliveryPolicy::PullRequest && !policy.allow_pull_request {
        return Some(AutonomyRefusal::PullRequest);
    }
    permission_needs_user(permission, policy).then_some(AutonomyRefusal::ElevatedPermission)
}

impl ProposeTask {
    /// The refusal that keeps this proposal a card whatever approves it: a pull request, a level
    /// above Auto, or a work item whose criteria only the user's approval confirms. The autonomous
    /// pass, the grant matcher and the grant run all ask this, so none starts what the user has
    /// not seen.
    pub fn card_only_refusal(&self) -> Option<AutonomyRefusal> {
        self.card_only_refusal_with(UnattendedTaskPolicy::default())
    }

    /// [`Self::card_only_refusal`] under the user's unattended-task policy.
    pub fn card_only_refusal_with(&self, policy: UnattendedTaskPolicy) -> Option<AutonomyRefusal> {
        if self.delivery == DeliveryPolicy::PullRequest && !policy.allow_pull_request {
            return Some(AutonomyRefusal::PullRequest);
        }
        // A task that names no level takes the policy's default, so the default is judged here too.
        if permission_needs_user(self.permission.unwrap_or(policy.default_permission), policy) {
            return Some(AutonomyRefusal::ElevatedPermission);
        }
        self.work_item
            .is_some()
            .then_some(AutonomyRefusal::WorkItem)
    }
}

/// Whether `action` is a task a coordinator proposes for a routed request. Only a coordinator's
/// block may name a request (the global and workstream scopes refuse it), and the daemon checks
/// that the request is open and of the coordinator's workstream. The request was routed by the
/// global orchestrator from a user's word, so it is the task's origin even in a wake turn.
fn serves_routed_request(action: &Action) -> bool {
    matches!(action, Action::TaskPropose(propose) if propose.request.is_some())
}

/// Whether `action` creates a sub-workstream of the conversation's own workstream. A top-level
/// coordinator splits work off on its own wake turns, inside the daemon's bounds (depth, breadth,
/// repository subset), so the split needs no user words to cite. The parser lets only a top-level
/// workstream's conversation write one, and the daemon fills the parent in.
fn splits_a_workstream(action: &Action) -> bool {
    matches!(action, Action::WorkstreamCreate(create) if create.parent_workstream_id.is_some())
}

/// Most text the filter holds: the block plus its fences and slack.
const HELD_LIMIT: usize = MAX_ACTION_BLOCK_BYTES + 256;

/// Kind of action a block may propose. Wire names are the `kind` strings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionKind {
    WorkstreamCreate,
    WorkstreamUpdate,
    ObjectiveAdd,
    ObjectiveRevise,
    TaskPropose,
    TaskCancel,
    TaskRetry,
    WorkstreamLinkTask,
    TaskRevise,
    DeliveryMerge,
    ProjectRemove,
    ProjectRegister,
    TaskArchive,
    TaskDiscard,
    MemoryRemove,
    WorkstreamUnlinkTask,
    WorkstreamPrioritize,
    DecisionHold,
    DecisionAsk,
    DecisionAnswer,
    DecisionEscalate,
    TaskMessage,
    MemorySet,
    KnowledgeSet,
    KnowledgeRemove,
    CoordinatorRoute,
    CoordinatorReport,
    WorkstreamAddRepository,
    WorkstreamRemoveRepository,
    WorkstreamTransferWork,
    PullRequestStopWatch,
    TaskCancelOpen,
    TaskInterrupt,
    TaskSteer,
    TaskRecover,
    WorkstreamSplitTask,
    WorkstreamCombineTasks,
    WorkstreamRemoveTask,
    WorkstreamReassignTask,
    WorkstreamSetTaskPolicy,
}

impl ActionKind {
    /// Every kind, in wire order.
    pub const ALL: [Self; 40] = [
        Self::WorkstreamCreate,
        Self::WorkstreamUpdate,
        Self::ObjectiveAdd,
        Self::ObjectiveRevise,
        Self::TaskPropose,
        Self::TaskCancel,
        Self::TaskRetry,
        Self::WorkstreamLinkTask,
        Self::TaskRevise,
        Self::DeliveryMerge,
        Self::ProjectRemove,
        Self::ProjectRegister,
        Self::TaskArchive,
        Self::TaskDiscard,
        Self::MemoryRemove,
        Self::WorkstreamUnlinkTask,
        Self::WorkstreamPrioritize,
        Self::DecisionHold,
        Self::DecisionAsk,
        Self::DecisionAnswer,
        Self::DecisionEscalate,
        Self::TaskMessage,
        Self::MemorySet,
        Self::KnowledgeSet,
        Self::KnowledgeRemove,
        Self::CoordinatorRoute,
        Self::CoordinatorReport,
        Self::WorkstreamAddRepository,
        Self::WorkstreamRemoveRepository,
        Self::WorkstreamTransferWork,
        Self::PullRequestStopWatch,
        Self::TaskCancelOpen,
        Self::TaskInterrupt,
        Self::TaskSteer,
        Self::TaskRecover,
        Self::WorkstreamSplitTask,
        Self::WorkstreamCombineTasks,
        Self::WorkstreamRemoveTask,
        Self::WorkstreamReassignTask,
        Self::WorkstreamSetTaskPolicy,
    ];

    /// Wire name, such as `workstream.create`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WorkstreamCreate => "workstream.create",
            Self::WorkstreamUpdate => "workstream.update",
            Self::ObjectiveAdd => "objective.add",
            Self::ObjectiveRevise => "objective.revise",
            Self::TaskPropose => "task.propose",
            Self::TaskCancel => "task.cancel",
            Self::TaskRetry => "task.retry",
            Self::WorkstreamLinkTask => "workstream.link_task",
            Self::TaskRevise => "task.revise",
            Self::DeliveryMerge => "delivery.merge",
            Self::ProjectRemove => "project.remove",
            Self::ProjectRegister => "project.register",
            Self::TaskArchive => "task.archive",
            Self::TaskDiscard => "task.discard",
            Self::MemoryRemove => "memory.remove",
            Self::WorkstreamUnlinkTask => "workstream.unlink_task",
            Self::WorkstreamPrioritize => "workstream.prioritize",
            Self::DecisionHold => "decision.hold",
            Self::DecisionAsk => "decision.ask",
            Self::DecisionAnswer => "decision.answer",
            Self::DecisionEscalate => "decision.escalate",
            Self::TaskMessage => "task.message",
            Self::MemorySet => "memory.set",
            Self::KnowledgeSet => "knowledge.set",
            Self::KnowledgeRemove => "knowledge.remove",
            Self::CoordinatorRoute => "coordinator.route",
            Self::CoordinatorReport => "coordinator.report",
            Self::WorkstreamAddRepository => "workstream.add_repository",
            Self::WorkstreamRemoveRepository => "workstream.remove_repository",
            Self::WorkstreamTransferWork => "workstream.transfer_work",
            Self::PullRequestStopWatch => "pr.stop_watch",
            Self::TaskCancelOpen => "task.cancel_open",
            Self::TaskInterrupt => "task.interrupt",
            Self::TaskSteer => "task.steer",
            Self::TaskRecover => "task.recover",
            Self::WorkstreamSplitTask => "workstream.split_task",
            Self::WorkstreamCombineTasks => "workstream.combine_tasks",
            Self::WorkstreamRemoveTask => "workstream.remove_task",
            Self::WorkstreamReassignTask => "workstream.reassign_task",
            Self::WorkstreamSetTaskPolicy => "workstream.set_task_policy",
        }
    }

    /// Whether a grant may cover this kind: not one of [`NEVER_GRANTABLE`].
    pub fn is_grantable(self) -> bool {
        !NEVER_GRANTABLE.contains(&self.as_str())
    }

    /// Whether the kind only acts on work that already exists: a retry or a cancel, a message to a
    /// waiting worker, a question for the user, a coordinator's report up the parent channel, or Global
    /// routing follow-up work to an active coordinator. Only these may run on their own from a
    /// turn with no user words to cite (a wake, or a turn that read an agent's report). A
    /// coordinator's `task.propose` that serves an open routed request is the one exception: the
    /// request is its origin ([`autonomy_check`]). A `workstream.transfer_work` only moves work that
    /// already exists.
    pub const fn acts_on_existing_work(self) -> bool {
        matches!(
            self,
            Self::TaskRetry
                | Self::TaskCancel
                | Self::TaskMessage
                | Self::DecisionAsk
                | Self::DecisionAnswer
                | Self::DecisionEscalate
                | Self::CoordinatorRoute
                | Self::CoordinatorReport
                | Self::WorkstreamTransferWork
                | Self::TaskCancelOpen
                | Self::TaskInterrupt
                | Self::TaskSteer
                | Self::TaskRecover
                | Self::WorkstreamRemoveTask
                | Self::WorkstreamReassignTask
                | Self::WorkstreamSetTaskPolicy
        )
    }

    /// Whether the kind runs while the user has paused work (`work_paused`). The match has no
    /// wildcard, so a new kind must be classed here.
    pub const fn allowed_while_work_paused(self) -> bool {
        match self {
            Self::TaskCancel
            | Self::TaskCancelOpen
            | Self::TaskInterrupt
            | Self::TaskSteer
            | Self::TaskMessage
            | Self::TaskArchive
            | Self::WorkstreamRemoveTask
            | Self::WorkstreamUnlinkTask
            | Self::WorkstreamLinkTask
            | Self::WorkstreamUpdate
            | Self::WorkstreamPrioritize
            | Self::WorkstreamRemoveRepository
            | Self::WorkstreamTransferWork
            | Self::ObjectiveAdd
            | Self::ObjectiveRevise
            | Self::DecisionAnswer
            | Self::DecisionEscalate
            | Self::DecisionAsk
            | Self::CoordinatorReport
            | Self::PullRequestStopWatch
            | Self::MemorySet
            | Self::KnowledgeSet => true,
            Self::TaskPropose
            | Self::TaskRetry
            | Self::TaskRevise
            | Self::TaskRecover
            | Self::CoordinatorRoute
            | Self::WorkstreamCreate
            | Self::WorkstreamSplitTask
            | Self::WorkstreamCombineTasks
            | Self::WorkstreamReassignTask
            | Self::WorkstreamSetTaskPolicy
            | Self::DeliveryMerge
            | Self::ProjectRemove
            | Self::ProjectRegister
            | Self::WorkstreamAddRepository
            | Self::TaskDiscard
            | Self::MemoryRemove
            | Self::KnowledgeRemove
            | Self::DecisionHold => false,
        }
    }

    /// Whether a card of this kind, once the user approves it and it runs, unblocks a request that
    /// waited on it, so its orchestrator is woken to resume that request (DPES-1106). Adding a
    /// repository is a prerequisite the user grants, not the work itself: the request that needed it
    /// continues without a second prompt. Every other kind is the work, or ends it. The match has
    /// no wildcard, so a new kind must be classed here.
    pub const fn resumes_on_approval(self) -> bool {
        match self {
            Self::ProjectRegister | Self::WorkstreamAddRepository => true,
            Self::WorkstreamCreate
            | Self::WorkstreamUpdate
            | Self::ObjectiveAdd
            | Self::ObjectiveRevise
            | Self::TaskPropose
            | Self::TaskCancel
            | Self::TaskRetry
            | Self::WorkstreamLinkTask
            | Self::TaskRevise
            | Self::DeliveryMerge
            | Self::ProjectRemove
            | Self::TaskArchive
            | Self::TaskDiscard
            | Self::MemoryRemove
            | Self::WorkstreamUnlinkTask
            | Self::WorkstreamPrioritize
            | Self::DecisionHold
            | Self::DecisionAsk
            | Self::DecisionAnswer
            | Self::DecisionEscalate
            | Self::TaskMessage
            | Self::MemorySet
            | Self::KnowledgeSet
            | Self::KnowledgeRemove
            | Self::CoordinatorRoute
            | Self::CoordinatorReport
            | Self::WorkstreamRemoveRepository
            | Self::WorkstreamTransferWork
            | Self::PullRequestStopWatch
            | Self::TaskCancelOpen
            | Self::TaskInterrupt
            | Self::TaskSteer
            | Self::TaskRecover
            | Self::WorkstreamSplitTask
            | Self::WorkstreamCombineTasks
            | Self::WorkstreamRemoveTask
            | Self::WorkstreamReassignTask
            | Self::WorkstreamSetTaskPolicy => false,
        }
    }

    /// Who may make an action of this kind happen. One match with no wildcard, so a new kind
    /// does not compile until it is classified. [`Action::authority`] narrows one case further.
    ///
    /// User word: revising and merging work and removing a project (plan 5.5), and
    /// `decision.hold`, which hides the user's pending cards until a date: an orchestrator that
    /// read hostile text must not be able to bury a card the user has to see. A cancel is the
    /// orchestrator's own: it only stops work, which a retry restarts, and an orchestrator
    /// cancels a stalled or drifting worker without asking.
    ///
    /// `memory.set` is autonomous only for a learning; [`Action::authority`] makes a preference
    /// the user's word. `coordinator.report` only informs Global. `coordinator.route` hands work
    /// to a workstream's coordinator, like `task.propose` creates a task: the parser lets only the
    /// global conversation and a top-level workstream route, and the daemon runs it on its own
    /// only to a top-level workstream that is not archived (from Global) or to a direct
    /// sub-workstream (from its parent). Work that fits no workstream is routed by `workstream_ref`
    /// to a `workstream.create` earlier in the same block.
    ///
    /// `knowledge.set` is autonomous for a reference document; [`Action::authority`] makes an
    /// instructions document the user's word, because every worker reads it. `knowledge.remove`
    /// is the user's word, as `memory.remove` is.
    ///
    /// `workstream.transfer_work` is autonomous and not grantable: it only moves objectives and
    /// unstarted tasks from the conversation's own workstream to its direct sub-workstream, which the
    /// store checks again, so it widens nothing and a grant would add nothing. A top-level workstream
    /// alone may write it, and the daemon refuses any destination that is not its own child.
    ///
    /// `workstream.add_repository` is the user's word, like `project.register`: declaring a
    /// repository widens a workstream's autonomous authority, so an agent must not expand its own
    /// bounds without approval. `workstream.remove_repository` narrows bounds and stays autonomous;
    /// `workstream.create` with initial `repositories` stays autonomous for Global's create-and-route
    /// flow.
    ///
    /// `pr.stop_watch` is autonomous: it stops only a watch the user asked to stop, and it never
    /// writes to the forge.
    ///
    /// The queue and plan kinds are autonomous. `task.cancel_open`, `task.interrupt` and
    /// `workstream.remove_task` are also never grantable, as `task.cancel` is.
    pub const fn authority(self) -> ActionAuthority {
        match self {
            Self::WorkstreamCreate
            | Self::WorkstreamUpdate
            | Self::WorkstreamRemoveRepository
            | Self::ObjectiveAdd
            | Self::ObjectiveRevise
            | Self::TaskPropose
            | Self::TaskCancel
            | Self::TaskRetry
            | Self::WorkstreamLinkTask
            | Self::TaskArchive
            | Self::WorkstreamUnlinkTask
            | Self::WorkstreamPrioritize
            | Self::DecisionAsk
            | Self::DecisionAnswer
            | Self::DecisionEscalate
            | Self::TaskMessage
            | Self::MemorySet
            | Self::KnowledgeSet
            | Self::CoordinatorRoute
            | Self::CoordinatorReport
            | Self::PullRequestStopWatch
            | Self::WorkstreamTransferWork
            | Self::TaskCancelOpen
            | Self::TaskInterrupt
            | Self::TaskSteer
            | Self::TaskRecover
            | Self::WorkstreamSplitTask
            | Self::WorkstreamCombineTasks
            | Self::WorkstreamRemoveTask
            | Self::WorkstreamReassignTask
            | Self::WorkstreamSetTaskPolicy => ActionAuthority::Autonomous,
            Self::TaskRevise
            | Self::DeliveryMerge
            | Self::ProjectRemove
            | Self::ProjectRegister
            | Self::WorkstreamAddRepository
            | Self::TaskDiscard
            | Self::MemoryRemove
            | Self::KnowledgeRemove
            | Self::DecisionHold => ActionAuthority::UserWord,
        }
    }

    /// Parses a wire name.
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == value)
    }
}

/// One action in a block, tagged by its wire `kind`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(tag = "kind")]
pub enum Action {
    #[serde(rename = "workstream.create")]
    WorkstreamCreate(CreateWorkstream),
    #[serde(rename = "workstream.update")]
    WorkstreamUpdate(UpdateWorkstream),
    #[serde(rename = "objective.add")]
    ObjectiveAdd(AddObjective),
    #[serde(rename = "objective.revise")]
    ObjectiveRevise(ReviseObjective),
    // Boxed: the proposal's fields make it far larger than the other kinds, and the enum is copied
    // through every block.
    #[serde(rename = "task.propose")]
    TaskPropose(Box<ProposeTask>),
    #[serde(rename = "task.cancel")]
    TaskCancel(CancelTask),
    #[serde(rename = "task.retry")]
    TaskRetry(RetryTask),
    #[serde(rename = "workstream.link_task")]
    WorkstreamLinkTask(LinkTask),
    #[serde(rename = "task.revise")]
    TaskRevise(ReviseTask),
    #[serde(rename = "delivery.merge")]
    DeliveryMerge(MergePullRequest),
    #[serde(rename = "project.remove")]
    ProjectRemove(RemoveProject),
    #[serde(rename = "project.register")]
    ProjectRegister(RegisterProject),
    #[serde(rename = "task.archive")]
    TaskArchive(ArchiveTask),
    #[serde(rename = "task.discard")]
    TaskDiscard(DiscardTask),
    #[serde(rename = "memory.remove")]
    MemoryRemove(RemoveMemory),
    #[serde(rename = "workstream.unlink_task")]
    WorkstreamUnlinkTask(UnlinkTask),
    #[serde(rename = "workstream.prioritize")]
    WorkstreamPrioritize(PrioritizeWorkstream),
    #[serde(rename = "decision.hold")]
    DecisionHold(HoldDecision),
    #[serde(rename = "decision.ask")]
    DecisionAsk(AskDecision),
    #[serde(rename = "decision.answer")]
    DecisionAnswer(AnswerDecision),
    #[serde(rename = "decision.escalate")]
    DecisionEscalate(EscalateDecision),
    #[serde(rename = "task.message")]
    TaskMessage(MessageTask),
    #[serde(rename = "memory.set")]
    MemorySet(SetMemory),
    #[serde(rename = "knowledge.set")]
    KnowledgeSet(SetKnowledge),
    #[serde(rename = "knowledge.remove")]
    KnowledgeRemove(RemoveKnowledge),
    #[serde(rename = "coordinator.route")]
    CoordinatorRoute(RouteWork),
    #[serde(rename = "coordinator.report")]
    CoordinatorReport(ReportToOrchestrator),
    #[serde(rename = "workstream.add_repository")]
    WorkstreamAddRepository(AddWorkstreamRepository),
    #[serde(rename = "workstream.remove_repository")]
    WorkstreamRemoveRepository(RemoveWorkstreamRepository),
    #[serde(rename = "workstream.transfer_work")]
    WorkstreamTransferWork(TransferWork),
    #[serde(rename = "pr.stop_watch")]
    PullRequestStopWatch(StopPullRequestWatch),
    #[serde(rename = "task.cancel_open")]
    TaskCancelOpen(CancelOpenTasks),
    #[serde(rename = "task.interrupt")]
    TaskInterrupt(InterruptTask),
    #[serde(rename = "task.steer")]
    TaskSteer(SteerTask),
    #[serde(rename = "task.recover")]
    TaskRecover(RecoverTask),
    #[serde(rename = "workstream.split_task")]
    WorkstreamSplitTask(SplitWorkstreamTask),
    #[serde(rename = "workstream.combine_tasks")]
    WorkstreamCombineTasks(CombineWorkstreamTasks),
    #[serde(rename = "workstream.remove_task")]
    WorkstreamRemoveTask(RemoveWorkstreamTask),
    #[serde(rename = "workstream.reassign_task")]
    WorkstreamReassignTask(ReassignWorkstreamTask),
    #[serde(rename = "workstream.set_task_policy")]
    WorkstreamSetTaskPolicy(SetWorkstreamTaskPolicy),
}

/// `workstream.create`. `ref` names the workstream for later actions in the block.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CreateWorkstream {
    #[serde(rename = "ref", default, skip_serializing)]
    pub reference: Option<String>,
    pub title: String,
    #[serde(default)]
    pub summary: String,
    /// The `p-xxxxxxxx` codes of the repositories the workstream declares. At least one code is
    /// required on every parsed `workstream.create`; left out of the canonical form when empty so
    /// legacy stored digests stay valid.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repositories: Vec<String>,
    /// The workstream this one is a sub-workstream of. Only a top-level workstream's conversation
    /// creates one, and the daemon fills it in with that workstream, so it names no other. Left
    /// out of the canonical form when absent, so a stored digest stays valid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_workstream_id: Option<String>,
}

/// `workstream.transfer_work`. Moves unstarted work from the conversation's own workstream to one
/// of its direct sub-workstreams. The source is never a field: it is the conversation's workstream.
/// Exactly one of `target_workstream_id` or `target_workstream_ref` is set, and the ref names a
/// `workstream.create` earlier in the block.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TransferWork {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_workstream_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_workstream_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub objective_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub task_ids: Vec<String>,
}

/// `workstream.update`. Only the fields present change.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateWorkstream {
    pub workstream_id: String,
    pub expected_revision: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<WorkstreamState>,
}

/// `workstream.add_repository`. Declares one repository on a workstream. `project` is the
/// repository's `p-xxxxxxxx` code, as in [`ProposeTask::project`].
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AddWorkstreamRepository {
    pub workstream_id: String,
    pub project: String,
    pub expected_revision: i64,
}

/// `workstream.remove_repository`. Stops declaring one repository on a workstream. Linked tasks
/// stay linked.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RemoveWorkstreamRepository {
    pub workstream_id: String,
    pub project: String,
    pub expected_revision: i64,
}

/// `objective.add`. Exactly one of `workstream_id` or `workstream_ref` is set.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AddObjective {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workstream_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workstream_ref: Option<String>,
    pub title: String,
    #[serde(default)]
    pub description: String,
    /// Gate descriptions. The store maps each to an acceptance gate.
    #[serde(default)]
    pub gates: Vec<String>,
}

/// `objective.revise`. Only the fields present change.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReviseObjective {
    pub objective_id: String,
    pub expected_revision: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub add_gates: Vec<String>,
}

fn default_task_kind() -> TaskKind {
    TaskKind::Implement
}

fn default_delivery() -> DeliveryPolicy {
    DeliveryPolicy::LocalReview
}

/// `task.propose`. At most one of `workstream_id` or `workstream_ref` is set;
/// `objective_id` needs `workstream_id`. Both defaults are written into the
/// canonical form, so the card shows what would run. A proposal never names
/// autonomy or verification: the envelope fixes them. It may name a permission,
/// dependencies, a parent and attempt limits, each checked by the contract. It may also
/// name the verification profile, which approval admits the task under (DPES-763).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProposeTask {
    /// The `p-xxxxxxxx` code the snapshot shows after a project's folder name.
    pub project: String,
    pub objective: String,
    /// Optional short summary title (1 to 5 words). Left out when absent so digests stay valid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default = "default_task_agent")]
    pub agent: String,
    #[serde(default = "default_task_kind")]
    pub task_kind: TaskKind,
    #[serde(default = "default_delivery")]
    pub delivery: DeliveryPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workstream_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workstream_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub objective_id: Option<String>,
    /// The finished scout task this promotes to a task that ships. Left out of
    /// the canonical form when absent, so a stored digest stays valid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub promote_from: Option<String>,
    /// The routed request this task serves (DPES-1108 phase 7). Only a coordinator conversation
    /// may name one, and only an open request of its own workstream. Left out of the canonical
    /// form when absent, so a stored digest stays valid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<String>,
    /// The model the task runs on, as the agent's catalog names it. Needs an explicit agent.
    /// Left out of the canonical form when absent, so a stored digest stays valid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The reasoning effort the task runs at. Needs an explicit agent. Left out when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// The permission level the task runs at. Needs an explicit agent. Left out when absent,
    /// and then the task takes [`crate::permission::TASK_DEFAULT_PERMISSION`]. Extended and Full always wait for
    /// the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission: Option<PermissionLevel>,
    /// Tasks that must succeed first. Each must already exist. Left out when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependencies: Vec<String>,
    /// The task this one is a child of. It must already exist. Left out when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    /// The work item the task serves (DPES-673). Its criteria are sent unconfirmed; the user's
    /// approval of the card confirms them. Always a card. Left out when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_item: Option<ProposedWorkItem>,
    /// A named work class whose defaults fill the agent, model and effort the proposal leaves
    /// unset. Left out when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_class: Option<String>,
    /// Retries after a failed run, at most [`crate::contract::limits::MAX_RETRIES`]. Left out when absent, and
    /// then the chat default applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_retries: Option<u32>,
    /// Repairs after failed verification, at most [`crate::contract::limits::MAX_REPAIRS`]. Left out when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_repairs: Option<u32>,
    /// The verification profile the task is admitted under (DPES-763). Left out of the
    /// canonical form when absent, so a stored digest stays valid. Absent, approval admits the
    /// task as the provisional `standard` profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<AssignmentProfile>,
    /// The execution target the task runs on (DPES-882). Absent is denied: `validate_proposal`
    /// requires one. Left out when absent, so a stored digest stays valid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_target: Option<ExecutionTarget>,
    /// The standing cloud-overflow consent (DPES-1296). The daemon sets it from its own and the
    /// project's settings when it proposes the task. `serde(skip)` keeps it off the wire in both
    /// directions, so an agent cannot name it and the canonical form is unchanged.
    #[serde(skip)]
    pub cloud_overflow: Option<CloudOverflowConsent>,
}

/// A work item a `task.propose` carries. Its criteria are plain text, so a proposal cannot mark
/// one confirmed. The user's approval of the card confirms every criterion ([`Self::confirmed`]).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProposedWorkItem {
    pub title: String,
    pub ask: String,
    pub acceptance_criteria: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<WorkSource>,
}

impl ProposedWorkItem {
    /// The work item once the user's approval confirms each criterion. The source is text when
    /// the proposal names none.
    pub fn confirmed(&self) -> WorkItem {
        WorkItem {
            source: self.source.clone().unwrap_or(WorkSource {
                kind: SourceKind::Text,
                reference: None,
            }),
            title: self.title.clone(),
            ask: self.ask.clone(),
            acceptance_criteria: self
                .acceptance_criteria
                .iter()
                .map(|text| Criterion {
                    text: text.clone(),
                    drafted: false,
                    confirmed: true,
                })
                .collect(),
        }
    }
}

impl ProposeTask {
    /// The model and effort the proposal names, or `None` when it names neither.
    pub fn selection(&self) -> Option<ModelSelection> {
        (self.model.is_some() || self.effort.is_some()).then(|| ModelSelection {
            model: self.model.clone(),
            effort: self.effort.clone(),
        })
    }
}

/// `task.cancel`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CancelTask {
    pub task_id: String,
}

fn default_task_agent() -> String {
    "default".to_owned()
}

/// `task.retry`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RetryTask {
    pub task_id: String,
}

/// `workstream.link_task`. Links an existing task to a workstream, and to one
/// of its objectives when `objective_id` is set.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LinkTask {
    pub workstream_id: String,
    pub task_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub objective_id: Option<String>,
}

/// `task.revise`. Stops the task and starts a new one with the old objective
/// plus `added_intent`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReviseTask {
    pub task_id: String,
    /// Appended to the old objective. 1 to [`MAX_ADDED_INTENT_BYTES`] bytes.
    pub added_intent: String,
}

/// `delivery.merge`. Merges the pull request of a task, at one commit. Never grantable: the
/// digest binds the task, the number and the head commit the user was shown, so a pull request
/// that moved is another proposal. The host enforces the same commit at merge time.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MergePullRequest {
    pub task_id: String,
    /// 1 to [`MAX_PULL_REQUEST_NUMBER`].
    pub pr_number: u64,
    /// The head commit: exactly 40 lowercase hex digits, never abbreviated.
    pub head_sha: String,
    /// `merge`, `squash` or `rebase`. Absent means the project's method. A method the
    /// project does not allow is refused when the merge runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
}

/// `pr.stop_watch`. Stops babysitting the open pull request of a task at the user's request. The
/// task keeps its state: nothing fails or cancels it. Never writes to the forge.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StopPullRequestWatch {
    pub task_id: String,
    /// 1 to [`MAX_PULL_REQUEST_NUMBER`]. Must be the task's open pull request.
    pub pr_number: u64,
}

/// `task.cancel_open`. Cancels every open task the filters match. A workstream conversation scopes
/// one that names no workstream to its own. Never grantable.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CancelOpenTasks {
    /// The `p-xxxxxxxx` code, as in [`ProposeTask::project`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workstream_id: Option<String>,
    /// Each of `created`, `queued`, `running`, `waiting` or `verifying`, none repeated. Absent
    /// matches every state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub states: Option<Vec<String>>,
}

/// `task.interrupt`. Stops a task's running worker. Never grantable.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct InterruptTask {
    pub task_id: String,
}

/// `task.steer`. Text for a task's running worker.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SteerTask {
    pub task_id: String,
    /// The text, as the worker reads it: [`crate::question::check_reply`].
    pub text: String,
}

/// `task.recover`. Resumes a task's worker with text.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RecoverTask {
    pub task_id: String,
    /// The text, as the worker reads it: [`crate::question::check_reply`].
    pub text: String,
}

/// `workstream.split_task`. Splits one task of the workstream into one task per objective.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SplitWorkstreamTask {
    pub workstream_id: String,
    pub task_id: String,
    /// Two to [`MAX_TASK_GROUP`] objectives, each checked as a proposed objective is.
    pub objectives: Vec<String>,
}

/// `workstream.combine_tasks`. Replaces two to [`MAX_TASK_GROUP`] distinct tasks of the
/// workstream with one task for `objective`. Each task must belong to the workstream: see
/// [`Action::combined_tasks`].
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CombineWorkstreamTasks {
    pub workstream_id: String,
    pub task_ids: Vec<String>,
    pub objective: String,
}

/// `workstream.remove_task`. Takes one task out of its workstream. Never grantable.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RemoveWorkstreamTask {
    pub workstream_id: String,
    pub task_id: String,
}

/// `workstream.reassign_task`. Sets the agent a task runs on from its next run. The model and
/// effort are optional, and checked as a proposal's are.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReassignWorkstreamTask {
    pub workstream_id: String,
    pub task_id: String,
    /// A local task agent or a cloud harness. The daemon checks which one the task runs on.
    pub agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

/// `workstream.set_task_policy`. Changes a task's permission, delivery or attempt limits. At
/// least one of them is named.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SetWorkstreamTaskPolicy {
    pub workstream_id: String,
    pub task_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission: Option<PermissionLevel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<DeliveryPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_retries: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_repairs: Option<u32>,
}

impl SetWorkstreamTaskPolicy {
    /// The refusal that keeps this change a card whatever approves it: a pull request, or a level
    /// above Auto that the user has not allowed. A change that names no level is not elevated.
    pub fn card_only_refusal_with(&self, policy: UnattendedTaskPolicy) -> Option<AutonomyRefusal> {
        if self.delivery == Some(DeliveryPolicy::PullRequest) && !policy.allow_pull_request {
            return Some(AutonomyRefusal::PullRequest);
        }
        self.permission
            .is_some_and(|level| permission_needs_user(level, policy))
            .then_some(AutonomyRefusal::ElevatedPermission)
    }
}

/// `project.remove`. Stops using a project. Never grantable.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RemoveProject {
    /// The `p-xxxxxxxx` code, as in [`ProposeTask::project`]. Never a path.
    pub project: String,
}

/// `project.register`. Registers a git repository by its absolute path. The card shows the full
/// path, because the approver decides on it. UserWord, global conversation only.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RegisterProject {
    pub path: String,
}

/// `task.archive`. Hides one finished task. The store refuses an unfinished one.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ArchiveTask {
    pub task_id: String,
}

/// `task.discard`. Throws away one task's work. UserWord and never grantable.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DiscardTask {
    pub task_id: String,
}

/// `memory.remove`. Archives one entry of a preference or learning document. UserWord.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RemoveMemory {
    pub document: crate::memory::MemoryDocument,
    pub key: String,
}

/// `workstream.unlink_task`. Takes a task out of one workstream. Same scope as `workstream.link_task`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UnlinkTask {
    pub workstream_id: String,
    pub task_id: String,
}

/// `workstream.prioritize`. Moves one unarchived workstream to the top of the priority order.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PrioritizeWorkstream {
    pub workstream_id: String,
}

/// `decision.hold`. Hides a task's pending approvals until a date.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HoldDecision {
    pub task_id: String,
    /// `YYYY-MM-DD`. Only the shape is checked here; the daemon checks the
    /// range against its clock when it runs the action.
    pub until: String,
}

/// `decision.ask`. Raises a question for the user, bound to a task or to the conversation that
/// raised it when `task_id` is omitted. While open, a task-bound question holds its task back.
/// Only the user closes it (`decisions.answer` or `decisions.reconcile`).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AskDecision {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    /// The question, as the user will read it. See [`crate::question::check_question_detailed`].
    pub question: String,
    /// Suggested answers. The user may still answer in their own words. Left out of the
    /// canonical form when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<crate::question::QuestionOption>,
    /// Optional 0-based index into `options` marking the orchestrator's recommended choice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended: Option<usize>,
    /// A short slug naming the decision. One open question per subject and key: asking again
    /// with the same key finds the open one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

/// `decision.answer`. Orchestrator answers an open worker question routed to it and logs the decision.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AnswerDecision {
    pub question_id: String,
    pub answer: String,
    pub reason: String,
}

/// `decision.escalate`. Orchestrator escalates an open worker question it cannot answer to the next tier.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EscalateDecision {
    pub question_id: String,
    pub reason: String,
}

/// `task.message` (DPES-1108 phase 4). Text for a task whose worker is waiting. The daemon
/// delivers it by resuming the worker's own session with it as the next prompt. Only a waiting
/// task takes one; `task.revise` stays the way to change a task's scope.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MessageTask {
    pub task_id: String,
    /// The message, as the worker will read it. The rules of a reply:
    /// [`crate::question::check_reply`].
    pub text: String,
}

/// `memory.set` (DPES-1108 phase 6). Writes one entry of a preference, learning, brief or
/// commitment document, keyed, so the same key updates the entry in place. `document` is relative
/// to the conversation: the shared preferences, its own preferences, its own learnings, its own
/// standing brief or its own commitments. A commitment whose text is `done` closes it. The daemon
/// refuses a write to the shared preferences from any conversation but the global one
/// ([`crate::memory::resolve`]).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SetMemory {
    pub document: crate::memory::MemoryDocument,
    pub key: String,
    pub text: String,
}

/// `knowledge.set` (DPES-1108). Writes one document of the workstream or repository it names, keyed,
/// so the same key updates it in place. `document` is `reference` unless the block names
/// `instructions`, which reaches every worker and so needs the user's word ([`Action::authority`]).
/// Exactly one of `workstream_id`, `workstream_ref` or `project` is set. A project names a
/// repository, which holds reference documents only.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SetKnowledge {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workstream_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workstream_ref: Option<String>,
    /// The repository's project code: `p-` and eight hex digits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    pub key: String,
    #[serde(default)]
    pub document: DocumentKind,
    pub title: String,
    pub summary: String,
    pub body: String,
}

/// `knowledge.remove` (DPES-1108). Archives one document of the workstream or repository it names.
/// Exactly one of `workstream_id`, `workstream_ref` or `project` is set. UserWord.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RemoveKnowledge {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workstream_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workstream_ref: Option<String>,
    /// The repository's project code: `p-` and eight hex digits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    pub key: String,
}

/// `coordinator.route` (DPES-1108 phase 7). The global orchestrator hands work to a workstream's
/// coordinator. The daemon records a routed request whose id is the correlation id, and the
/// coordinator owns the tasks made for it. Only the global conversation may route, so a
/// coordinator never routes to another one (depth stays two).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RouteWork {
    /// The workstream id to route work to. Exactly one of `workstream_id` or `workstream_ref` is
    /// set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workstream_id: Option<String>,
    /// The `ref` of an earlier `workstream.create` in the block, which the work goes to. Its
    /// canonical form holds that create's proposal id. Exactly one of `workstream_id` or
    /// `workstream_ref` is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workstream_ref: Option<String>,
    /// What the coordinator is asked to do. See [`crate::charter::check_routed_work`].
    pub work: String,
}

/// `coordinator.report` (DPES-1108 phase 7). A coordinator's judgment for the global
/// orchestrator: the answer to a routed request, a caveat, or a blocker of its own. Durable facts
/// (a task done, a question raised) are written by the daemon, never by this action.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReportToOrchestrator {
    pub verb: crate::charter::ReportVerb,
    /// See [`crate::charter::check_report_note`].
    pub note: String,
    /// The routed request this answers or concerns. Required for `answer`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<String>,
    /// A short slug naming the matter, as a question key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

/// A validated block. `parent(i)` is the index of the earlier
/// `workstream.create` that action `i`'s `workstream_ref` names. Indices are positions in
/// `actions()`, which after a rejection is shorter than the block as written.
#[derive(Clone, Debug, PartialEq)]
pub struct ActionBlock {
    actions: Vec<Action>,
    parents: Vec<Option<usize>>,
    /// The envelope's refusal of each action. All `None` until [`Self::checked`].
    denials: Vec<Option<Denial>>,
    /// Why each refused action was refused, in words for the orchestrator and the user. Set by
    /// the daemon, which knows the project; read only where `denials` is set.
    denial_details: Vec<Option<String>>,
    /// The `why` each action gave, trimmed, parallel to `actions`. Display text only: it is not in
    /// the action's canonical JSON, digest or subject.
    whys: Vec<Option<String>>,
    /// The position each kept action had in the block as written.
    indices: Vec<usize>,
    rejections: Vec<Rejection>,
}

/// One action a block refused, with its position in the block as written. The rest of the
/// block still proceeds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rejection {
    pub index: usize,
    pub kind: ActionKind,
    pub error: BlockError,
}

impl Rejection {
    /// The refusal's code as a turn stores it: `invalid_field:<field>`, or the error's own code.
    pub fn code(&self) -> String {
        match self.error {
            BlockError::InvalidField(field) => format!("invalid_field:{field}"),
            other => other.code().to_owned(),
        }
    }

    /// The line a turn stores and the next snapshot shows. It holds codes only, never the
    /// refused action's text, so a refused entry or objective is not kept or repeated.
    pub fn line(&self) -> String {
        format!(
            "action {} {}: {}",
            self.index,
            self.kind.as_str(),
            self.code()
        )
    }
}

impl ActionBlock {
    /// Actions in block order.
    pub fn actions(&self) -> &[Action] {
        &self.actions
    }

    /// The refused actions, in block order.
    pub fn rejections(&self) -> &[Rejection] {
        &self.rejections
    }

    /// The position each kept action had in the block as written, parallel to [`Self::actions`].
    pub fn positions(&self) -> &[usize] {
        &self.indices
    }

    /// Index of the create action that action `index` refers to, if any.
    pub fn parent(&self, index: usize) -> Option<usize> {
        self.parents.get(index).copied().flatten()
    }

    /// The block with each action `check` refuses moved to [`Self::rejections`]. `check` gets
    /// the action's position in the block as written. An action whose `workstream_ref` names a
    /// create that was refused is refused too, with [`BlockError::BadReference`].
    pub fn screened(self, check: impl Fn(usize, &Action) -> Option<BlockError>) -> Self {
        let mut screened = ActionBlock {
            actions: Vec::with_capacity(self.actions.len()),
            parents: Vec::with_capacity(self.actions.len()),
            denials: Vec::with_capacity(self.actions.len()),
            denial_details: Vec::with_capacity(self.actions.len()),
            whys: Vec::with_capacity(self.actions.len()),
            indices: Vec::with_capacity(self.actions.len()),
            rejections: self.rejections,
        };
        let mut kept_position: Vec<Option<usize>> = Vec::with_capacity(self.actions.len());
        // Why each refused action was refused, by position, so what hangs off it can say so.
        let mut refused_with: Vec<Option<BlockError>> = Vec::with_capacity(self.actions.len());
        let entries = self
            .actions
            .into_iter()
            .zip(self.parents)
            .zip(self.denials)
            .zip(self.denial_details)
            .zip(self.whys)
            .zip(self.indices);
        for (((((action, parent), denial), detail), why), index) in entries {
            let parent_refused = parent.is_some_and(|parent| kept_position[parent].is_none());
            let error = if parent_refused {
                // What hangs off a create that went too deep went too deep with it: it is the
                // same attempt to split, not a bad reference.
                let parent_error = parent.and_then(|parent| refused_with[parent]);
                Some(match parent_error {
                    Some(BlockError::DepthCapReached) => BlockError::DepthCapReached,
                    _ => BlockError::BadReference,
                })
            } else {
                check(index, &action)
            };
            refused_with.push(error);
            match error {
                Some(error) => {
                    kept_position.push(None);
                    screened.rejections.push(Rejection {
                        index,
                        kind: action.kind(),
                        error,
                    });
                }
                None => {
                    kept_position.push(Some(screened.actions.len()));
                    screened
                        .parents
                        .push(parent.and_then(|parent| kept_position[parent]));
                    screened.denials.push(denial);
                    screened.denial_details.push(detail);
                    screened.whys.push(why);
                    screened.indices.push(index);
                    screened.actions.push(action);
                }
            }
        }
        screened.rejections.sort_by_key(|rejection| rejection.index);
        screened
    }

    /// The block with each `task.propose` checked against `envelope`.
    /// [`parse_block`] leaves every denial `None`, so a block that was never
    /// checked is never denied. The daemon calls this once, after the scope
    /// checks.
    pub fn checked(self, envelope: &Authorization) -> Self {
        self.checked_with(|action| match action {
            Action::TaskPropose(propose) => check_task(propose, envelope).err(),
            _ => None,
        })
    }

    /// Like [`ActionBlock::checked`], with the refusal of each action chosen by `check`. The
    /// daemon uses it to build the envelope of each task proposal from that proposal's own
    /// project, which a single envelope cannot do. `check` returns `None` for an action it
    /// does not refuse.
    pub fn checked_with(mut self, check: impl Fn(&Action) -> Option<Denial>) -> Self {
        self.denials = self.actions.iter().map(check).collect();
        self
    }

    /// The block with the words that say why each refused action was refused, as `detail`
    /// gives them. The daemon calls it after [`Self::checked_with`], because only it knows
    /// the project a refusal names. A card then stores the reason, not only its key.
    pub fn with_denial_details(mut self, detail: impl Fn(&Action) -> Option<String>) -> Self {
        self.denial_details = self.actions.iter().map(detail).collect();
        self
    }

    /// The block with the parent of each `workstream.create` that names none set to `parent`. The
    /// daemon calls it for a top-level workstream's conversation before the block is stored, so
    /// the card shows, and its digest binds, the workstream the new one hangs under.
    pub fn with_create_parent(mut self, parent: &str) -> Self {
        for action in &mut self.actions {
            if let Action::WorkstreamCreate(create) = action {
                create
                    .parent_workstream_id
                    .get_or_insert_with(|| parent.to_owned());
            }
        }
        self
    }

    /// The block with the method of each `delivery.merge` that names none set to
    /// `resolve(task_id)`, when that gives one. The daemon calls it before the block is stored,
    /// so the digest binds the method the card shows and a later change of the project's
    /// default cannot change what an approved card runs.
    pub fn with_merge_methods(mut self, resolve: impl Fn(&str) -> Option<MergeMethod>) -> Self {
        for action in &mut self.actions {
            if let Action::DeliveryMerge(merge) = action {
                if merge.method.is_none() {
                    merge.method = resolve(&merge.task_id).map(|method| method.as_str().to_owned());
                }
            }
        }
        self
    }

    /// The block with each `task.propose` for a project `in_place(code)` accepts and that asks
    /// for `LocalReview` set to `ReportOnly`. An in-place task leaves no candidate to review
    /// or land, so the card shows, and the digest binds, the delivery that will run.
    pub fn with_in_place_delivery(mut self, in_place: impl Fn(&str) -> bool) -> Self {
        for action in &mut self.actions {
            if let Action::TaskPropose(propose) = action {
                if propose.delivery == DeliveryPolicy::LocalReview && in_place(&propose.project) {
                    propose.delivery = DeliveryPolicy::ReportOnly;
                }
            }
        }
        self
    }

    /// The block with the level of each `task.propose` that names none set to `level`. The daemon calls it
    /// before the block is stored, so the card shows, and its digest binds, the level the task runs at.
    pub fn with_task_permission(mut self, level: PermissionLevel) -> Self {
        for action in &mut self.actions {
            if let Action::TaskPropose(propose) = action {
                if propose.permission.is_none() {
                    propose.permission = Some(level);
                }
            }
        }
        self
    }

    /// The envelope's refusal of action `index`, if any. Always `None` for the other kinds.
    pub fn denial(&self, index: usize) -> Option<Denial> {
        self.denials.get(index).copied().flatten()
    }

    /// The words that say why action `index` was refused, when the daemon gave them. Read it
    /// only where [`Self::denial`] is `Some`.
    pub fn denial_detail(&self, index: usize) -> Option<&str> {
        self.denial_details
            .get(index)
            .and_then(|detail| detail.as_deref())
    }

    /// The `why` action `index` gave: the one-line reason the person reads on its card. It is
    /// display text, never part of the action's parameters, digest or subject.
    pub fn why(&self, index: usize) -> Option<&str> {
        self.whys.get(index).and_then(|why| why.as_deref())
    }
}

/// Where a block was written. A workstream conversation may change only its own workstream. A
/// top-level workstream may also split work off into its own sub-workstreams: create one, move
/// unstarted work into it and route to it. A sub-workstream may not (`depth_cap_reached`), so
/// the tree stops at three levels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockScope<'a> {
    Global,
    /// A top-level workstream, by id.
    Workstream(&'a str),
    /// A sub-workstream, by id.
    SubWorkstream(&'a str),
}

/// Why a block, or one of its actions, was refused. Only [`Rejection::line`] of a refused action
/// is stored, as a code line; the whole-block errors are diagnostics only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockError {
    Unterminated,
    TextAfterBlock,
    MultipleBlocks,
    TooLarge,
    Malformed,
    Version,
    Empty,
    TooManyActions,
    BadReference,
    InvalidField(&'static str),
    OutOfScope,
    /// A sub-workstream tried to create, route to or move work into another workstream. It asks
    /// its parent to split sideways into a sibling instead.
    DepthCapReached,
}

impl BlockError {
    /// Stable diagnostic code.
    pub const fn code(self) -> &'static str {
        match self {
            Self::Unterminated => "unterminated",
            Self::TextAfterBlock => "text_after_block",
            Self::MultipleBlocks => "multiple_blocks",
            Self::TooLarge => "too_large",
            Self::Malformed => "malformed",
            Self::Version => "version",
            Self::Empty => "empty",
            Self::TooManyActions => "too_many_actions",
            Self::BadReference => "bad_reference",
            Self::InvalidField(_) => "invalid_field",
            Self::OutOfScope => "out_of_scope",
            Self::DepthCapReached => "depth_cap_reached",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    mcao_actions: u32,
    actions: Vec<Entry>,
}

/// One action as written. `why` is read here, outside the action, so it never reaches the
/// action's canonical JSON, digest or subject. The action is flattened rather than read into a
/// `Value`, which would keep the last of two duplicate keys instead of refusing the block.
#[derive(Deserialize)]
struct Entry {
    #[serde(default)]
    why: Option<Value>,
    #[serde(flatten)]
    action: Action,
}

/// Whether each action names a `delivery`. serde fills an omitted one before an action is read, so the
/// omission is read here, from the same block text. [`Entry`] has already refused a malformed block.
#[derive(Deserialize)]
struct DeliveryNames {
    actions: Vec<DeliveryName>,
}

#[derive(Deserialize)]
struct DeliveryName {
    delivery: Option<IgnoredAny>,
}

/// Parses held text, which starts at the fence line, into a validated block.
pub fn parse_block(held: &str, scope: BlockScope<'_>) -> Result<ActionBlock, BlockError> {
    parse_block_with_delivery(held, scope, |_| default_delivery())
}

/// Resolve omitted implementation delivery before the card and its digest are stored.
/// An explicit local choice must never become permission to publish.
pub fn parse_block_with_delivery(
    held: &str,
    scope: BlockScope<'_>,
    implementation_delivery: impl Fn(&str) -> DeliveryPolicy,
) -> Result<ActionBlock, BlockError> {
    let (first, after_first) = held.split_once('\n').unwrap_or((held, ""));
    if first.trim_end() != ACTION_FENCE {
        return Err(BlockError::Malformed);
    }
    let (body, remainder) = split_block(after_first).ok_or(BlockError::Unterminated)?;
    if remainder.lines().any(|line| line.starts_with(ACTION_FENCE)) {
        return Err(BlockError::MultipleBlocks);
    }
    if !remainder.trim().is_empty() {
        return Err(BlockError::TextAfterBlock);
    }
    if body.len() > MAX_ACTION_BLOCK_BYTES {
        return Err(BlockError::TooLarge);
    }
    let envelope: Envelope = serde_json::from_str(body).map_err(|_| BlockError::Malformed)?;
    let names: DeliveryNames = serde_json::from_str(body).map_err(|_| BlockError::Malformed)?;
    if envelope.mcao_actions != 1 {
        return Err(BlockError::Version);
    }
    let actions = envelope.actions;
    if actions.is_empty() {
        return Err(BlockError::Empty);
    }
    if actions.len() > MAX_ACTIONS_PER_BLOCK {
        return Err(BlockError::TooManyActions);
    }
    let (mut actions, raw_whys): (Vec<Action>, Vec<Option<Value>>) = actions
        .into_iter()
        .map(|entry| (entry.action, entry.why))
        .unzip();
    for (action, name) in actions.iter_mut().zip(&names.actions) {
        if let Action::TaskPropose(propose) = action {
            if name.delivery.is_none() {
                propose.delivery = match propose.task_kind {
                    TaskKind::Investigate => DeliveryPolicy::ReportOnly,
                    TaskKind::Implement => implementation_delivery(&propose.project),
                };
            }
        }
    }
    if raw_whys.iter().flatten().any(|why| !why.is_string()) {
        return Err(BlockError::Malformed);
    }
    let whys: Vec<Result<Option<String>, BlockError>> = raw_whys
        .iter()
        .map(|why| check_why(why.as_ref().and_then(Value::as_str)))
        .collect();
    let refs = resolve_refs(&actions);
    let refused: Vec<Option<BlockError>> = actions
        .iter()
        .zip(&refs)
        .zip(&whys)
        .map(|((action, reference), why)| {
            reference
                .err()
                .or_else(|| check_fields(action).err())
                .or_else(|| why.as_ref().err().copied())
                .or_else(|| check_scope(action, scope).err())
        })
        .collect();
    let block = ActionBlock {
        parents: refs
            .iter()
            .map(|reference| reference.unwrap_or(None))
            .collect(),
        denials: vec![None; actions.len()],
        denial_details: vec![None; actions.len()],
        whys: whys.into_iter().map(|why| why.ok().flatten()).collect(),
        indices: (0..actions.len()).collect(),
        rejections: Vec::new(),
        actions,
    };
    Ok(block.screened(|index, _| refused[index]))
}

/// Splits the text after the fence line into the body and the text after the closing fence line.
fn split_block(text: &str) -> Option<(&str, &str)> {
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        if line.trim() == "```" {
            return Some((&text[..start], &text[start + line.len()..]));
        }
        start += line.len();
    }
    None
}

/// Whether a complete line is the block's opening fence.
fn is_fence_line(line: &str) -> bool {
    line.trim_end() == ACTION_FENCE
}

/// Whether a partial line could still become the opening fence line. Trailing
/// whitespace is allowed up to 64 bytes; a longer line is shown as text.
fn could_be_fence_line(partial: &str) -> bool {
    ACTION_FENCE.starts_with(partial)
        || (partial.len() <= ACTION_FENCE.len() + 64 && partial.trim_end() == ACTION_FENCE)
}

/// Splits held text (from the opening fence line on) into the closed fence block and any text
/// after its closing fence line.
fn split_closed(held: &str) -> Option<(&str, &str)> {
    let (_, after_first) = held.split_once('\n')?;
    let (_, remainder) = split_block(after_first)?;
    let block_len = held.len() - remainder.len();
    Some((&held[..block_len], remainder))
}
/// Checks `ref` names and resolves each `workstream_ref` to the create action it names.
/// The create each action's `workstream_ref` names, or the error that action alone earns. A
/// create whose ref is malformed or repeats an earlier one is refused; a reference resolves to
/// the first create that carries it, and only to one earlier in the block.
fn resolve_refs(actions: &[Action]) -> Vec<Result<Option<usize>, BlockError>> {
    let mut creates: HashMap<&str, usize> = HashMap::new();
    let mut own_refusal: Vec<Option<BlockError>> = vec![None; actions.len()];
    for (index, action) in actions.iter().enumerate() {
        if let Action::WorkstreamCreate(CreateWorkstream {
            reference: Some(reference),
            ..
        }) = action
        {
            let valid = !reference.is_empty() && reference.chars().count() <= MAX_REF_CHARS;
            if !valid || creates.contains_key(reference.as_str()) {
                own_refusal[index] = Some(BlockError::BadReference);
            } else {
                creates.insert(reference.as_str(), index);
            }
        }
    }
    let resolve = |reference: &str, index: usize| match creates.get(reference) {
        Some(&create) if create < index => Ok(Some(create)),
        _ => Err(BlockError::BadReference),
    };
    actions
        .iter()
        .enumerate()
        .map(|(index, action)| {
            if let Some(refusal) = own_refusal[index] {
                return Err(refusal);
            }
            match action {
                Action::ObjectiveAdd(add) => named_workstream(
                    add.workstream_id.as_deref(),
                    add.workstream_ref.as_deref(),
                    index,
                    &resolve,
                ),
                Action::KnowledgeSet(set) => knowledge_owner(
                    set.workstream_id.as_deref(),
                    set.workstream_ref.as_deref(),
                    set.project.as_deref(),
                    index,
                    &resolve,
                ),
                Action::KnowledgeRemove(remove) => knowledge_owner(
                    remove.workstream_id.as_deref(),
                    remove.workstream_ref.as_deref(),
                    remove.project.as_deref(),
                    index,
                    &resolve,
                ),
                Action::CoordinatorRoute(route) => named_workstream(
                    route.workstream_id.as_deref(),
                    route.workstream_ref.as_deref(),
                    index,
                    &resolve,
                ),
                Action::WorkstreamTransferWork(transfer) => named_workstream(
                    transfer.target_workstream_id.as_deref(),
                    transfer.target_workstream_ref.as_deref(),
                    index,
                    &resolve,
                ),
                // A task names no workstream, an existing one, or one created earlier in the block.
                Action::TaskPropose(task) => match (&task.workstream_id, &task.workstream_ref) {
                    (_, None) => Ok(None),
                    (None, Some(reference)) => resolve(reference, index),
                    (Some(_), Some(_)) => Err(BlockError::BadReference),
                },
                _ => Ok(None),
            }
        })
        .collect()
}

/// The create that a `workstream_id` or a `workstream_ref` names. Exactly one of the two is set,
/// and a ref resolves to a create earlier in the block.
fn named_workstream(
    workstream_id: Option<&str>,
    workstream_ref: Option<&str>,
    index: usize,
    resolve: &impl Fn(&str, usize) -> Result<Option<usize>, BlockError>,
) -> Result<Option<usize>, BlockError> {
    match (workstream_id, workstream_ref) {
        (Some(_), None) => Ok(None),
        (None, Some(reference)) => resolve(reference, index),
        _ => Err(BlockError::InvalidField("workstream")),
    }
}

/// The workstream a knowledge action names, or none when it names a project instead. Exactly one
/// owner is set: a workstream by id or by ref, or a project, which takes no workstream.
fn knowledge_owner(
    workstream_id: Option<&str>,
    workstream_ref: Option<&str>,
    project: Option<&str>,
    index: usize,
    resolve: &impl Fn(&str, usize) -> Result<Option<usize>, BlockError>,
) -> Result<Option<usize>, BlockError> {
    match (workstream_id, workstream_ref, project) {
        (None, None, Some(_)) => Ok(None),
        (None, None, None) => Err(BlockError::InvalidField("workstream_id")),
        (_, _, Some(_)) => Err(BlockError::InvalidField("project")),
        _ => named_workstream(workstream_id, workstream_ref, index, resolve),
    }
}

/// The field a knowledge refusal names. An instructions document is refused as the document; every
/// other refusal `check_document_for` returns names a field.
fn knowledge_field(refusal: KnowledgeRefusal) -> &'static str {
    match refusal {
        KnowledgeRefusal::InstructionsNotAllowed => "document",
        _ => refusal.field().map_or("body", KnowledgeField::as_str),
    }
}

/// The longest `why` a card shows, in characters.
const MAX_WHY_CHARS: usize = 280;

/// The trimmed `why` of an action, or the refusal of one that is blank, longer than
/// [`MAX_WHY_CHARS`], or holds a control, bidi or invisible character anywhere, including a
/// leading or trailing newline.
fn check_why(why: Option<&str>) -> Result<Option<String>, BlockError> {
    let Some(why) = why else {
        return Ok(None);
    };
    let trimmed = why.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > MAX_WHY_CHARS
        || why
            .chars()
            .any(|c| c.is_control() || is_disallowed_objective_char(c))
    {
        return Err(BlockError::InvalidField("why"));
    }
    Ok(Some(trimmed.to_owned()))
}

/// Applies the workstream and objective field rules to one action.
fn check_fields(action: &Action) -> Result<(), BlockError> {
    match action {
        Action::WorkstreamCreate(create) => {
            check(validate_title("title", &create.title), "title")?;
            check(validate_text("summary", &create.summary, false), "summary")?;
            check_repositories(&create.repositories)
        }
        Action::WorkstreamUpdate(update) => {
            check_revision(update.expected_revision)?;
            // An update that changes nothing is not a proposal.
            if update.title.is_none() && update.summary.is_none() && update.state.is_none() {
                return Err(BlockError::InvalidField("changes"));
            }
            check(
                validate_id("workstream_id", &update.workstream_id),
                "workstream_id",
            )?;
            if let Some(title) = &update.title {
                check(validate_title("title", title), "title")?;
            }
            if let Some(summary) = &update.summary {
                check(validate_text("summary", summary, false), "summary")?;
            }
            Ok(())
        }
        Action::ObjectiveAdd(add) => {
            if let Some(workstream_id) = &add.workstream_id {
                check(validate_id("workstream_id", workstream_id), "workstream_id")?;
            }
            check(validate_title("title", &add.title), "title")?;
            check(
                validate_text("description", &add.description, false),
                "description",
            )?;
            check_gates(&add.gates)
        }
        Action::ObjectiveRevise(revise) => {
            check_revision(revise.expected_revision)?;
            if revise.title.is_none() && revise.description.is_none() && revise.add_gates.is_empty()
            {
                return Err(BlockError::InvalidField("changes"));
            }
            check(
                validate_id("objective_id", &revise.objective_id),
                "objective_id",
            )?;
            if let Some(title) = &revise.title {
                check(validate_title("title", title), "title")?;
            }
            if let Some(description) = &revise.description {
                check(
                    validate_text("description", description, false),
                    "description",
                )?;
            }
            check_gates(&revise.add_gates)
        }
        Action::TaskPropose(propose) => check_propose(propose),
        Action::TaskCancel(cancel) => check(validate_id("task_id", &cancel.task_id), "task_id"),
        Action::TaskRetry(retry) => check(validate_id("task_id", &retry.task_id), "task_id"),
        Action::PullRequestStopWatch(stop) => {
            check(validate_id("task_id", &stop.task_id), "task_id")?;
            if !(1..=MAX_PULL_REQUEST_NUMBER).contains(&stop.pr_number) {
                return Err(BlockError::InvalidField("pr_number"));
            }
            Ok(())
        }
        Action::TaskRevise(revise) => {
            check(validate_id("task_id", &revise.task_id), "task_id")?;
            if revise.added_intent.trim().is_empty()
                || revise.added_intent.len() > MAX_ADDED_INTENT_BYTES
                || revise
                    .added_intent
                    .chars()
                    .any(is_disallowed_objective_char)
            {
                return Err(BlockError::InvalidField("added_intent"));
            }
            Ok(())
        }
        Action::DeliveryMerge(merge) => {
            check(validate_id("task_id", &merge.task_id), "task_id")?;
            if !(1..=MAX_PULL_REQUEST_NUMBER).contains(&merge.pr_number) {
                return Err(BlockError::InvalidField("pr_number"));
            }
            if !is_commit_sha(&merge.head_sha) {
                return Err(BlockError::InvalidField("head_sha"));
            }
            match merge.method.as_deref() {
                Some(method) if MergeMethod::parse(method).is_none() => {
                    Err(BlockError::InvalidField("method"))
                }
                _ => Ok(()),
            }
        }
        Action::ProjectRegister(register) => {
            let path = &register.path;
            if path.is_empty()
                || path.len() > MAX_REGISTER_PATH_BYTES
                || path.chars().any(char::is_control)
                || !std::path::Path::new(path).is_absolute()
            {
                return Err(BlockError::InvalidField("path"));
            }
            Ok(())
        }
        Action::TaskArchive(archive) => check(validate_id("task_id", &archive.task_id), "task_id"),
        Action::TaskDiscard(discard) => check(validate_id("task_id", &discard.task_id), "task_id"),
        Action::MemoryRemove(remove) => {
            crate::memory::check_key(&remove.key).map_err(|_| BlockError::InvalidField("key"))
        }
        Action::WorkstreamUnlinkTask(unlink) => {
            check(
                validate_id("workstream_id", &unlink.workstream_id),
                "workstream_id",
            )?;
            check(validate_id("task_id", &unlink.task_id), "task_id")
        }
        Action::WorkstreamPrioritize(prioritize) => check(
            validate_id("workstream_id", &prioritize.workstream_id),
            "workstream_id",
        ),
        Action::ProjectRemove(remove) => {
            if is_project_code(&remove.project) {
                Ok(())
            } else {
                Err(BlockError::InvalidField("project"))
            }
        }
        Action::DecisionHold(hold) => {
            check(validate_id("task_id", &hold.task_id), "task_id")?;
            if is_date_shape(&hold.until) {
                Ok(())
            } else {
                Err(BlockError::InvalidField("until"))
            }
        }
        Action::DecisionAsk(ask) => {
            if let Some(task_id) = &ask.task_id {
                check(validate_id("task_id", task_id), "task_id")?;
            }
            crate::question::check_question_detailed(
                &ask.question,
                &ask.options,
                ask.recommended,
                ask.key.as_deref(),
            )
            .map_err(|field| BlockError::InvalidField(field.as_str()))
        }
        Action::DecisionAnswer(answer) => {
            if !(1..=128).contains(&answer.question_id.chars().count()) {
                return Err(BlockError::InvalidField("question_id"));
            }
            crate::question::check_reply(&answer.answer)
                .map_err(|_| BlockError::InvalidField("answer"))?;
            crate::question::check_reply(&answer.reason)
                .map_err(|_| BlockError::InvalidField("reason"))
        }
        Action::DecisionEscalate(escalate) => {
            if !(1..=128).contains(&escalate.question_id.chars().count()) {
                return Err(BlockError::InvalidField("question_id"));
            }
            crate::question::check_reply(&escalate.reason)
                .map_err(|_| BlockError::InvalidField("reason"))
        }
        Action::TaskMessage(message) => {
            check(validate_id("task_id", &message.task_id), "task_id")?;
            crate::question::check_reply(&message.text)
                .map_err(|_| BlockError::InvalidField("text"))
        }
        Action::MemorySet(set) => {
            crate::memory::check_key(&set.key).map_err(|_| BlockError::InvalidField("key"))?;
            crate::memory::check_text(&set.text).map_err(|_| BlockError::InvalidField("text"))
        }
        Action::KnowledgeSet(set) => {
            if let Some(workstream_id) = &set.workstream_id {
                check(validate_id("workstream_id", workstream_id), "workstream_id")?;
            }
            if set
                .project
                .as_deref()
                .is_some_and(|project| !is_project_code(project))
            {
                return Err(BlockError::InvalidField("project"));
            }
            // The block and the stored parameters bound a proposal, so a larger body is one the user
            // writes in the app.
            if set.body.len() > crate::knowledge::MAX_PROPOSED_BODY_BYTES {
                return Err(BlockError::InvalidField("body"));
            }
            let owner = if set.project.is_some() {
                KnowledgeOwnerKind::Repository
            } else {
                KnowledgeOwnerKind::Workstream
            };
            crate::knowledge::check_document_for(
                owner,
                &set.key,
                set.document,
                &set.title,
                &set.summary,
                &set.body,
            )
            .map_err(|refusal| BlockError::InvalidField(knowledge_field(refusal)))
        }
        Action::KnowledgeRemove(remove) => {
            if let Some(workstream_id) = &remove.workstream_id {
                check(validate_id("workstream_id", workstream_id), "workstream_id")?;
            }
            if remove
                .project
                .as_deref()
                .is_some_and(|project| !is_project_code(project))
            {
                return Err(BlockError::InvalidField("project"));
            }
            crate::knowledge::check_key(&remove.key).map_err(|_| BlockError::InvalidField("key"))
        }
        Action::CoordinatorRoute(route) => {
            if let Some(workstream_id) = &route.workstream_id {
                check(validate_id("workstream_id", workstream_id), "workstream_id")?;
            }
            if !crate::charter::check_routed_work(&route.work) {
                return Err(BlockError::InvalidField("work"));
            }
            Ok(())
        }
        Action::CoordinatorReport(report) => {
            if !crate::charter::check_report_note(&report.note) {
                return Err(BlockError::InvalidField("note"));
            }
            match &report.request {
                Some(request) if !crate::charter::is_request_id(request) => {
                    return Err(BlockError::InvalidField("request"));
                }
                None if report.verb == crate::charter::ReportVerb::Answer => {
                    return Err(BlockError::InvalidField("request"));
                }
                _ => {}
            }
            if let Some(key) = &report.key {
                crate::question::check_question("key", &[], Some(key))
                    .map_err(|_| BlockError::InvalidField("key"))?;
            }
            Ok(())
        }
        Action::WorkstreamLinkTask(link) => {
            check(
                validate_id("workstream_id", &link.workstream_id),
                "workstream_id",
            )?;
            check(validate_id("task_id", &link.task_id), "task_id")?;
            if let Some(objective_id) = &link.objective_id {
                check(validate_id("objective_id", objective_id), "objective_id")?;
            }
            Ok(())
        }
        Action::WorkstreamAddRepository(add) => {
            check_repository_change(&add.workstream_id, add.expected_revision, &add.project)
        }
        Action::WorkstreamRemoveRepository(remove) => check_repository_change(
            &remove.workstream_id,
            remove.expected_revision,
            &remove.project,
        ),
        Action::WorkstreamTransferWork(transfer) => check_transfer(transfer),
        Action::TaskCancelOpen(cancel) => {
            if cancel
                .project
                .as_deref()
                .is_some_and(|project| !is_project_code(project))
            {
                return Err(BlockError::InvalidField("project"));
            }
            if let Some(workstream_id) = &cancel.workstream_id {
                check(validate_id("workstream_id", workstream_id), "workstream_id")?;
            }
            check_states(cancel.states.as_deref())
        }
        Action::TaskInterrupt(interrupt) => {
            check(validate_id("task_id", &interrupt.task_id), "task_id")
        }
        Action::TaskSteer(steer) => {
            check(validate_id("task_id", &steer.task_id), "task_id")?;
            crate::question::check_reply(&steer.text).map_err(|_| BlockError::InvalidField("text"))
        }
        Action::TaskRecover(recover) => {
            check(validate_id("task_id", &recover.task_id), "task_id")?;
            crate::question::check_reply(&recover.text)
                .map_err(|_| BlockError::InvalidField("text"))
        }
        Action::WorkstreamSplitTask(split) => {
            check(
                validate_id("workstream_id", &split.workstream_id),
                "workstream_id",
            )?;
            check(validate_id("task_id", &split.task_id), "task_id")?;
            if !(2..=MAX_TASK_GROUP).contains(&split.objectives.len())
                || !split
                    .objectives
                    .iter()
                    .all(|objective| is_valid_objective(objective))
            {
                return Err(BlockError::InvalidField("objectives"));
            }
            Ok(())
        }
        Action::WorkstreamCombineTasks(combine) => {
            check(
                validate_id("workstream_id", &combine.workstream_id),
                "workstream_id",
            )?;
            let mut seen = std::collections::BTreeSet::new();
            if !(2..=MAX_TASK_GROUP).contains(&combine.task_ids.len())
                || !combine
                    .task_ids
                    .iter()
                    .all(|id| validate_id("task_ids", id).is_ok() && seen.insert(id))
            {
                return Err(BlockError::InvalidField("task_ids"));
            }
            if !is_valid_objective(&combine.objective) {
                return Err(BlockError::InvalidField("objective"));
            }
            Ok(())
        }
        Action::WorkstreamRemoveTask(remove) => {
            check(
                validate_id("workstream_id", &remove.workstream_id),
                "workstream_id",
            )?;
            check(validate_id("task_id", &remove.task_id), "task_id")
        }
        Action::WorkstreamReassignTask(reassign) => {
            check(
                validate_id("workstream_id", &reassign.workstream_id),
                "workstream_id",
            )?;
            check(validate_id("task_id", &reassign.task_id), "task_id")?;
            let agent = reassign.agent.as_str();
            if !TASK_AGENTS.contains(&agent) && !CLOUD_HARNESSES.contains(&agent) {
                return Err(BlockError::InvalidField("agent"));
            }
            if reassign.model.is_some() || reassign.effort.is_some() {
                check_selection(&ModelSelection {
                    model: reassign.model.clone(),
                    effort: reassign.effort.clone(),
                })?;
            }
            Ok(())
        }
        Action::WorkstreamSetTaskPolicy(set) => {
            check(
                validate_id("workstream_id", &set.workstream_id),
                "workstream_id",
            )?;
            check(validate_id("task_id", &set.task_id), "task_id")?;
            if set.permission.is_none()
                && set.delivery.is_none()
                && set.max_retries.is_none()
                && set.max_repairs.is_none()
            {
                return Err(BlockError::InvalidField("changes"));
            }
            if set.max_retries.is_some_and(|n| n > limits::MAX_RETRIES) {
                return Err(BlockError::InvalidField("max_retries"));
            }
            if set.max_repairs.is_some_and(|n| n > limits::MAX_REPAIRS) {
                return Err(BlockError::InvalidField("max_repairs"));
            }
            Ok(())
        }
    }
}

/// Most objectives, and most tasks, one `workstream.transfer_work` names. Keeps the stored
/// parameters inside the proposal's size limit.
const MAX_TRANSFER_IDS: usize = 20;

/// Most objectives a `workstream.split_task` names, and most tasks a `workstream.combine_tasks`
/// names. Each names at least two.
const MAX_TASK_GROUP: usize = 8;

/// Applies the `workstream.transfer_work` field rules. The id and ref pairing is checked earlier,
/// in `resolve_refs`.
fn check_transfer(transfer: &TransferWork) -> Result<(), BlockError> {
    if let Some(target) = &transfer.target_workstream_id {
        check(validate_id("workstream_id", target), "target_workstream_id")?;
    }
    for (field, ids) in [
        ("objective_ids", &transfer.objective_ids),
        ("task_ids", &transfer.task_ids),
    ] {
        let mut seen = std::collections::BTreeSet::new();
        if ids.len() > MAX_TRANSFER_IDS || !ids.iter().all(|id| seen.insert(id.as_str())) {
            return Err(BlockError::InvalidField(field));
        }
        for id in ids {
            check(validate_id(field, id), field)?;
        }
    }
    if transfer.objective_ids.is_empty() && transfer.task_ids.is_empty() {
        return Err(BlockError::InvalidField("objective_ids"));
    }
    Ok(())
}

/// Whether `text` is a proposed task objective: not blank, at most [`MAX_TASK_OBJECTIVE_BYTES`]
/// bytes, and free of the characters a proposal refuses.
fn is_valid_objective(text: &str) -> bool {
    !text.trim().is_empty()
        && text.len() <= MAX_TASK_OBJECTIVE_BYTES
        && !text.chars().any(is_disallowed_objective_char)
}

/// The model and effort a proposal or a reassignment names, checked by the contract.
fn check_selection(selection: &ModelSelection) -> Result<(), BlockError> {
    selection.validate().map_err(|error| match error {
        ContractError::InvalidEffort => BlockError::InvalidField("effort"),
        _ => BlockError::InvalidField("model"),
    })
}

/// The task states a `task.cancel_open` may name. Each is a task that has not finished.
const CANCEL_STATES: [&str; 5] = ["created", "queued", "running", "waiting", "verifying"];

/// The states a `task.cancel_open` names: at least one, none repeated. Absent means every state.
fn check_states(states: Option<&[String]>) -> Result<(), BlockError> {
    let Some(states) = states else {
        return Ok(());
    };
    let mut seen = std::collections::BTreeSet::new();
    if states.is_empty()
        || !states
            .iter()
            .all(|state| CANCEL_STATES.contains(&state.as_str()) && seen.insert(state))
    {
        return Err(BlockError::InvalidField("states"));
    }
    Ok(())
}

/// Applies the `task.propose` field rules. The workstream and ref pairing is
/// checked earlier, in `resolve_refs`.
fn check_propose(propose: &ProposeTask) -> Result<(), BlockError> {
    if !is_project_code(&propose.project) {
        return Err(BlockError::InvalidField("project"));
    }
    if !is_valid_objective(&propose.objective) {
        return Err(BlockError::InvalidField("objective"));
    }
    if let Some(title) = &propose.title {
        crate::contract::validate_task_title(title)
            .map_err(|_| BlockError::InvalidField("title"))?;
    }
    // A cloud run's harness is the cloud protocol's, checked at approval against the list cloud
    // admission uses: this crate does not restate that list, so only a local task is held to the
    // local task agents here.
    let cloud = propose.execution_target == Some(ExecutionTarget::Cloud);
    if propose.agent != "default" && !cloud && !TASK_AGENTS.contains(&propose.agent.as_str()) {
        return Err(BlockError::InvalidField("agent"));
    }
    // The Settings default agent is no cloud harness, so a cloud task must name its agent.
    if cloud && propose.agent == "default" {
        return Err(BlockError::InvalidField("agent"));
    }
    if let Some(selection) = propose.selection() {
        // The Settings default agent is not named in the proposal, so the model would land on
        // whichever agent the user later chose. Only an explicit agent can carry one.
        if propose.agent == "default" {
            return Err(BlockError::InvalidField("agent"));
        }
        check_selection(&selection)?;
    }
    // The same rule as a model: a permission on the Settings agent would apply to whichever agent
    // the user later chose.
    if propose.permission.is_some() && propose.agent == "default" {
        return Err(BlockError::InvalidField("agent"));
    }
    check_dependencies(&propose.dependencies)?;
    if let Some(parent_id) = &propose.parent_id {
        check(validate_id("parent_id", parent_id), "parent_id")?;
    }
    if let Some(item) = &propose.work_item {
        let item = item.confirmed();
        crate::contract::validate_work_item(&item)
            .map_err(|_| BlockError::InvalidField("work_item"))?;
    }
    if let Some(name) = &propose.work_class {
        if !is_work_class_name(name) {
            return Err(BlockError::InvalidField("work_class"));
        }
    }
    if propose.max_retries.is_some_and(|n| n > limits::MAX_RETRIES) {
        return Err(BlockError::InvalidField("max_retries"));
    }
    if propose.max_repairs.is_some_and(|n| n > limits::MAX_REPAIRS) {
        return Err(BlockError::InvalidField("max_repairs"));
    }
    if let Some(workstream_id) = &propose.workstream_id {
        check(validate_id("workstream_id", workstream_id), "workstream_id")?;
    }
    if let Some(objective_id) = &propose.objective_id {
        if propose.workstream_id.is_none() {
            return Err(BlockError::InvalidField("objective_id"));
        }
        check(validate_id("objective_id", objective_id), "objective_id")?;
    }
    if let Some(source) = &propose.promote_from {
        check(validate_id("promote_from", source), "promote_from")?;
    }
    if let Some(request) = &propose.request {
        if !crate::charter::is_request_id(request) {
            return Err(BlockError::InvalidField("request"));
        }
    }
    Ok(())
}

/// Whether `text` is a full commit id: 40 lowercase hex digits.
fn is_commit_sha(text: &str) -> bool {
    text.len() == 40 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Whether `text` is `YYYY-MM-DD`: four digits, a dash, two digits, a dash, two digits.
fn is_date_shape(text: &str) -> bool {
    text.len() == 10
        && text.bytes().enumerate().all(|(index, byte)| match index {
            4 | 7 => byte == b'-',
            _ => byte.is_ascii_digit(),
        })
}

/// Dependencies are task ids, distinct, and no more than the contract allows. A missing one is
/// caught at submit, where the scheduler would otherwise wait on it forever.
fn check_dependencies(dependencies: &[String]) -> Result<(), BlockError> {
    if dependencies.len() > limits::MAX_DEPENDENCIES {
        return Err(BlockError::InvalidField("dependencies"));
    }
    let mut seen = std::collections::BTreeSet::new();
    for dependency in dependencies {
        if validate_id("dependencies", dependency).is_err() || !seen.insert(dependency) {
            return Err(BlockError::InvalidField("dependencies"));
        }
    }
    Ok(())
}

/// Whether `name` is a work class name: lowercase letters, digits and hyphens, at most 32 bytes.
/// Mirrors `is_valid_name` in the daemon's `api_work_classes`, which saves the class.
fn is_work_class_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-')
}

/// Whether `code` is `p-` and exactly eight lowercase hex digits.
fn is_project_code(code: &str) -> bool {
    code.strip_prefix("p-").is_some_and(|digits| {
        digits.len() == 8 && digits.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f'))
    })
}

/// Whether `c` may not appear in a proposed task objective: any control
/// character except tab, LF and CR, the bidirectional formatting controls, and
/// the characters that render as nothing. The first two are the set
/// `contract::check_free_text` refuses; a test keeps them in step. A question
/// refuses the same characters, so remote text put into one is filtered with it.
pub fn is_disallowed_objective_char(c: char) -> bool {
    let bidi_control = matches!(
        c,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    );
    (c.is_control() && !matches!(c, '\n' | '\r' | '\t')) || bidi_control || is_invisible(c)
}

/// Whether `c` renders as nothing: the soft hyphen, the zero-width space, the line
/// and paragraph separators, the word joiner and invisible operators, the
/// byte-order mark and the Unicode tag block. The set the conversation
/// transcript's `sanitize` strips (with the controls and bidi characters above),
/// so the card never shows text the task agent reads differently. The zero-width
/// joiner and non-joiner stay: emoji sequences and several scripts need them.
fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{200B}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{2060}'..='\u{2064}'
            | '\u{FEFF}'
            | '\u{E0000}'..='\u{E007F}'
    )
}

fn check(result: Result<(), WorkstreamRuleError>, field: &'static str) -> Result<(), BlockError> {
    result.map_err(|_| BlockError::InvalidField(field))
}

fn check_revision(expected_revision: i64) -> Result<(), BlockError> {
    if expected_revision < INITIAL_REVISION {
        return Err(BlockError::InvalidField("expected_revision"));
    }
    Ok(())
}

fn check_gates(gates: &[String]) -> Result<(), BlockError> {
    if gates.len() > MAX_GATES {
        return Err(BlockError::InvalidField("gates"));
    }
    for gate in gates {
        check(validate_text("gate", gate, true), "gates")?;
    }
    Ok(())
}

/// The checks `workstream.add_repository` and `workstream.remove_repository` share.
fn check_repository_change(
    workstream_id: &str,
    expected_revision: i64,
    project: &str,
) -> Result<(), BlockError> {
    check_revision(expected_revision)?;
    check(validate_id("workstream_id", workstream_id), "workstream_id")?;
    if is_project_code(project) {
        Ok(())
    } else {
        Err(BlockError::InvalidField("project"))
    }
}

/// The repositories a `workstream.create` declares: at least one project code, none repeated, and
/// at most [`MAX_REPOSITORIES`]. Workstreams are organized by repository or group of repositories,
/// so an orchestrator never creates a repository-less workstream.
fn check_repositories(codes: &[String]) -> Result<(), BlockError> {
    if codes.is_empty() || codes.len() > MAX_REPOSITORIES {
        return Err(BlockError::InvalidField("repositories"));
    }
    let mut seen = std::collections::BTreeSet::new();
    for code in codes {
        if !is_project_code(code) || !seen.insert(code) {
            return Err(BlockError::InvalidField("repositories"));
        }
    }
    Ok(())
}

/// Refuses an action outside the conversation's scope. Only the global conversation routes work,
/// and only a coordinator reports to it or names a routed request.
fn check_scope(action: &Action, scope: BlockScope<'_>) -> Result<(), BlockError> {
    let inside = match scope {
        BlockScope::Global => global_scope(action),
        BlockScope::Workstream(workstream) => workstream_scope(action, workstream),
        BlockScope::SubWorkstream(workstream) => {
            if splits_work(action) {
                return Err(BlockError::DepthCapReached);
            }
            workstream_scope(action, workstream)
        }
    };
    if inside {
        Ok(())
    } else {
        Err(BlockError::OutOfScope)
    }
}

/// The global conversation may do anything but report, and a task it proposes serves no routed
/// request.
fn global_scope(action: &Action) -> bool {
    match action {
        Action::CoordinatorReport(_) | Action::WorkstreamTransferWork(_) => false,
        // Global makes top-level workstreams only. A sub-workstream is its parent's to make.
        Action::WorkstreamCreate(create) => create.parent_workstream_id.is_none(),
        Action::TaskPropose(propose) => propose.request.is_none(),
        _ => true,
    }
}

/// Whether `action` splits work off into another workstream: it creates one, routes to one or
/// moves work into one. Only a top-level workstream may.
fn splits_work(action: &Action) -> bool {
    matches!(
        action,
        Action::WorkstreamCreate(_)
            | Action::CoordinatorRoute(_)
            | Action::WorkstreamTransferWork(_)
    )
}

fn workstream_scope(action: &Action, workstream: &str) -> bool {
    match action {
        // A workstream creates only its own sub-workstreams. The daemon fills the parent in, so a
        // block that names another workstream as the parent is refused.
        Action::WorkstreamCreate(create) => create
            .parent_workstream_id
            .as_deref()
            .is_none_or(|parent| parent == workstream),
        // The daemon checks that the target is a direct sub-workstream, or the create earlier in
        // the block that a ref names.
        Action::CoordinatorRoute(_) | Action::WorkstreamTransferWork(_) => true,
        Action::WorkstreamUpdate(update) => update.workstream_id == workstream,
        Action::ObjectiveAdd(add) => {
            add.workstream_ref.is_none() && add.workstream_id.as_deref() == Some(workstream)
        }
        // The owning workstream of a revised objective is checked against the store.
        Action::ObjectiveRevise(_) => true,
        // A task proposed here is always linked to this workstream.
        Action::TaskPropose(propose) => {
            propose.workstream_ref.is_none() && propose.workstream_id.as_deref() == Some(workstream)
        }
        // The workstream that owns a task this acts on is checked against the store.
        Action::TaskCancel(_)
        | Action::TaskRetry(_)
        | Action::PullRequestStopWatch(_)
        | Action::TaskInterrupt(_)
        | Action::TaskSteer(_)
        | Action::TaskRecover(_) => true,
        Action::WorkstreamLinkTask(link) => link.workstream_id == workstream,
        // The owning workstream of a revised, held or merged task is checked against the store.
        Action::TaskRevise(_)
        | Action::DeliveryMerge(_)
        | Action::DecisionHold(_)
        | Action::DecisionAsk(_)
        | Action::DecisionAnswer(_)
        | Action::DecisionEscalate(_)
        | Action::TaskMessage(_)
        | Action::CoordinatorReport(_) => true,
        // Which document a conversation may write is a denial, not a parse error, so the
        // agent is told to report a shared preference up (`crate::memory::resolve`).
        Action::MemorySet(_) => true,
        // A workstream conversation never removes or registers a project.
        Action::ProjectRemove(_) | Action::ProjectRegister(_) => false,
        // A task's archive, discard or memory removal is checked against the store, as a cancel is.
        Action::TaskArchive(_) | Action::TaskDiscard(_) | Action::MemoryRemove(_) => true,
        Action::WorkstreamUnlinkTask(unlink) => unlink.workstream_id == workstream,
        Action::WorkstreamPrioritize(prioritize) => prioritize.workstream_id == workstream,
        // A repository's document is in scope for any workstream: the daemon checks that the
        // workstream declares the repository.
        Action::KnowledgeSet(set) => {
            set.project.is_some()
                || (set.workstream_ref.is_none()
                    && set.workstream_id.as_deref() == Some(workstream))
        }
        Action::KnowledgeRemove(remove) => {
            remove.project.is_some()
                || (remove.workstream_ref.is_none()
                    && remove.workstream_id.as_deref() == Some(workstream))
        }
        Action::WorkstreamAddRepository(add) => add.workstream_id == workstream,
        Action::WorkstreamRemoveRepository(remove) => remove.workstream_id == workstream,
        // A bulk cancel that names no workstream is scoped to this one by the daemon.
        Action::TaskCancelOpen(cancel) => cancel
            .workstream_id
            .as_deref()
            .is_none_or(|workstream_id| workstream_id == workstream),
        Action::WorkstreamSplitTask(split) => split.workstream_id == workstream,
        Action::WorkstreamCombineTasks(combine) => combine.workstream_id == workstream,
        Action::WorkstreamRemoveTask(remove) => remove.workstream_id == workstream,
        Action::WorkstreamReassignTask(reassign) => reassign.workstream_id == workstream,
        Action::WorkstreamSetTaskPolicy(set) => set.workstream_id == workstream,
    }
}

/// The canonical form of one action, as stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Canonical {
    pub json: String,
    pub digest: ParameterDigest,
    pub subject: String,
}

impl Action {
    /// The kind of this action.
    pub fn kind(&self) -> ActionKind {
        match self {
            Self::WorkstreamCreate(_) => ActionKind::WorkstreamCreate,
            Self::WorkstreamUpdate(_) => ActionKind::WorkstreamUpdate,
            Self::ObjectiveAdd(_) => ActionKind::ObjectiveAdd,
            Self::ObjectiveRevise(_) => ActionKind::ObjectiveRevise,
            Self::TaskPropose(_) => ActionKind::TaskPropose,
            Self::TaskCancel(_) => ActionKind::TaskCancel,
            Self::TaskRetry(_) => ActionKind::TaskRetry,
            Self::WorkstreamLinkTask(_) => ActionKind::WorkstreamLinkTask,
            Self::TaskRevise(_) => ActionKind::TaskRevise,
            Self::DeliveryMerge(_) => ActionKind::DeliveryMerge,
            Self::ProjectRemove(_) => ActionKind::ProjectRemove,
            Self::ProjectRegister(_) => ActionKind::ProjectRegister,
            Self::TaskArchive(_) => ActionKind::TaskArchive,
            Self::TaskDiscard(_) => ActionKind::TaskDiscard,
            Self::MemoryRemove(_) => ActionKind::MemoryRemove,
            Self::WorkstreamUnlinkTask(_) => ActionKind::WorkstreamUnlinkTask,
            Self::WorkstreamPrioritize(_) => ActionKind::WorkstreamPrioritize,
            Self::DecisionHold(_) => ActionKind::DecisionHold,
            Self::DecisionAsk(_) => ActionKind::DecisionAsk,
            Self::DecisionAnswer(_) => ActionKind::DecisionAnswer,
            Self::DecisionEscalate(_) => ActionKind::DecisionEscalate,
            Self::TaskMessage(_) => ActionKind::TaskMessage,
            Self::MemorySet(_) => ActionKind::MemorySet,
            Self::KnowledgeSet(_) => ActionKind::KnowledgeSet,
            Self::KnowledgeRemove(_) => ActionKind::KnowledgeRemove,
            Self::CoordinatorRoute(_) => ActionKind::CoordinatorRoute,
            Self::CoordinatorReport(_) => ActionKind::CoordinatorReport,
            Self::WorkstreamAddRepository(_) => ActionKind::WorkstreamAddRepository,
            Self::WorkstreamRemoveRepository(_) => ActionKind::WorkstreamRemoveRepository,
            Self::WorkstreamTransferWork(_) => ActionKind::WorkstreamTransferWork,
            Self::PullRequestStopWatch(_) => ActionKind::PullRequestStopWatch,
            Self::TaskCancelOpen(_) => ActionKind::TaskCancelOpen,
            Self::TaskInterrupt(_) => ActionKind::TaskInterrupt,
            Self::TaskSteer(_) => ActionKind::TaskSteer,
            Self::TaskRecover(_) => ActionKind::TaskRecover,
            Self::WorkstreamSplitTask(_) => ActionKind::WorkstreamSplitTask,
            Self::WorkstreamCombineTasks(_) => ActionKind::WorkstreamCombineTasks,
            Self::WorkstreamRemoveTask(_) => ActionKind::WorkstreamRemoveTask,
            Self::WorkstreamReassignTask(_) => ActionKind::WorkstreamReassignTask,
            Self::WorkstreamSetTaskPolicy(_) => ActionKind::WorkstreamSetTaskPolicy,
        }
    }

    /// Who may make this action happen: its kind's [`ActionKind::authority`], with two
    /// narrower cases that need the user's word:
    /// - a `workstream.update` that archives the workstream: Archived is terminal, so it cannot
    ///   be undone;
    /// - a `memory.set` of a preference (shared or local). Preferences are the user's standing
    ///   instructions, which later prompts follow, so the orchestrator may only propose them. A
    ///   learning, a standing brief or a commitment is the orchestrator's own record, framed as
    ///   data, so it runs on its own from a user turn.
    /// - a `knowledge.set` of an instructions document. Every worker reads it, so it is a standing
    ///   instruction, which only the user may write.
    pub fn authority(&self) -> ActionAuthority {
        match self {
            Self::WorkstreamUpdate(UpdateWorkstream {
                state: Some(WorkstreamState::Archived),
                ..
            }) => ActionAuthority::UserWord,
            Self::MemorySet(SetMemory {
                document:
                    crate::memory::MemoryDocument::Shared | crate::memory::MemoryDocument::Local,
                ..
            }) => ActionAuthority::UserWord,
            Self::KnowledgeSet(SetKnowledge {
                document: DocumentKind::Instructions,
                ..
            }) => ActionAuthority::UserWord,
            _ => self.kind().authority(),
        }
    }

    /// Canonical JSON, digest, and supersede subject. `parent` is the effective
    /// proposal id that this action's `workstream_ref` resolves to.
    pub fn canonical(&self, parent: Option<&str>) -> Canonical {
        let mut value = serde_json::to_value(self).expect("action fields serialize to JSON");
        if let (Some(parent), Some(object)) = (parent, value.as_object_mut()) {
            for key in ["workstream_ref", "target_workstream_ref"] {
                if let Some(reference) = object.get_mut(key) {
                    *reference = Value::String(parent.to_owned());
                }
            }
        }
        // Keys are sorted because serde_json keeps object keys in a BTreeMap
        // (the `preserve_order` feature is off); a test guards this.
        let json = value.to_string();
        let digest = ParameterDigest::from_sha256(Sha256::digest(json.as_bytes()).into());
        Canonical {
            json,
            digest,
            subject: self.subject(parent),
        }
    }

    /// The objective a `objective.revise` targets, for the daemon's workstream-scope check.
    pub fn revised_objective(&self) -> Option<&str> {
        match self {
            Self::ObjectiveRevise(revise) => Some(revise.objective_id.as_str()),
            _ => None,
        }
    }

    /// The task a single-task action names, which must already belong to the conversation's
    /// workstream: the daemon's workstream-scope check. A `workstream.link_task` is not listed,
    /// because the task it names is not linked yet. A `workstream.combine_tasks` names several:
    /// see [`Self::combined_tasks`].
    pub fn target_task(&self) -> Option<&str> {
        match self {
            Self::TaskCancel(cancel) => Some(cancel.task_id.as_str()),
            Self::TaskRetry(retry) => Some(retry.task_id.as_str()),
            Self::TaskArchive(archive) => Some(archive.task_id.as_str()),
            Self::TaskDiscard(discard) => Some(discard.task_id.as_str()),
            Self::TaskRevise(revise) => Some(revise.task_id.as_str()),
            Self::DeliveryMerge(merge) => Some(merge.task_id.as_str()),
            Self::DecisionHold(hold) => Some(hold.task_id.as_str()),
            Self::DecisionAsk(ask) => ask.task_id.as_deref(),
            Self::TaskMessage(message) => Some(message.task_id.as_str()),
            Self::PullRequestStopWatch(stop) => Some(stop.task_id.as_str()),
            Self::TaskInterrupt(interrupt) => Some(interrupt.task_id.as_str()),
            Self::TaskSteer(steer) => Some(steer.task_id.as_str()),
            Self::TaskRecover(recover) => Some(recover.task_id.as_str()),
            Self::WorkstreamSplitTask(split) => Some(split.task_id.as_str()),
            Self::WorkstreamRemoveTask(remove) => Some(remove.task_id.as_str()),
            Self::WorkstreamReassignTask(reassign) => Some(reassign.task_id.as_str()),
            Self::WorkstreamSetTaskPolicy(set) => Some(set.task_id.as_str()),
            _ => None,
        }
    }

    /// The tasks a `workstream.combine_tasks` names, each of which must already belong to the
    /// conversation's workstream. Empty for any other kind.
    pub fn combined_tasks(&self) -> &[String] {
        match self {
            Self::WorkstreamCombineTasks(combine) => combine.task_ids.as_slice(),
            _ => &[],
        }
    }

    /// The routed request a `task.propose` or a `coordinator.report` names, which the daemon
    /// checks is an open request of the coordinator's workstream.
    pub fn routed_request(&self) -> Option<&str> {
        match self {
            Self::TaskPropose(propose) => propose.request.as_deref(),
            Self::CoordinatorReport(report) => report.request.as_deref(),
            _ => None,
        }
    }

    /// The workstream a `task.propose` (by id) or a `workstream.link_task` names.
    pub fn linked_workstream(&self) -> Option<&str> {
        match self {
            Self::TaskPropose(propose) => propose.workstream_id.as_deref(),
            Self::WorkstreamLinkTask(link) => Some(link.workstream_id.as_str()),
            _ => None,
        }
    }

    /// The objective a `task.propose` or a `workstream.link_task` names.
    pub fn linked_objective(&self) -> Option<&str> {
        match self {
            Self::TaskPropose(propose) => propose.objective_id.as_deref(),
            Self::WorkstreamLinkTask(link) => link.objective_id.as_deref(),
            _ => None,
        }
    }

    /// Supersede key: a pending proposal with the same kind and subject but a
    /// different digest is replaced by the newer one.
    fn subject(&self, parent: Option<&str>) -> String {
        match self {
            Self::WorkstreamCreate(create) => normalize(&create.title),
            Self::WorkstreamUpdate(update) => update.workstream_id.clone(),
            Self::ObjectiveAdd(add) => {
                let workstream = add.workstream_id.as_deref().or(parent).unwrap_or_default();
                format!("objective.add:{workstream}/{}", normalize(&add.title))
            }
            Self::ObjectiveRevise(revise) => revise.objective_id.clone(),
            // The hash keeps the subject inside the store's 512-byte limit and holds no
            // objective text. It covers the agent and the workstream (the id, or the
            // proposal the ref resolves to) too, so the same objective for another agent
            // or workstream is another card. NUL ends each part: none of them holds one.
            Self::TaskPropose(propose) => {
                let workstream = propose
                    .workstream_id
                    .as_deref()
                    .or(parent)
                    .unwrap_or_default();
                let objective = normalize(&propose.objective);
                let mut hash = Sha256::new();
                for part in [objective.as_str(), propose.agent.as_str(), workstream] {
                    hash.update(part.as_bytes());
                    hash.update(b"\0");
                }
                // Tagged, so a model and an effort with the same text are different cards. Added
                // only when named, so a proposal without them keeps its subject.
                for (tag, value) in [("model", &propose.model), ("effort", &propose.effort)] {
                    if let Some(value) = value {
                        hash.update(format!("{tag}={value}").as_bytes());
                        hash.update(b"\0");
                    }
                }
                // Ordering and parent change what the task waits for, so they are a different card.
                for dependency in &propose.dependencies {
                    hash.update(format!("dependency={dependency}").as_bytes());
                    hash.update(b"\0");
                }
                if let Some(parent_id) = &propose.parent_id {
                    hash.update(format!("parent={parent_id}").as_bytes());
                    hash.update(b"\0");
                }
                format!("{}/{}", propose.project, hex(&hash.finalize()))
            }
            Self::TaskCancel(cancel) => cancel.task_id.clone(),
            Self::TaskRetry(retry) => retry.task_id.clone(),
            Self::WorkstreamLinkTask(link) => link.task_id.clone(),
            Self::TaskRevise(revise) => format!("task.revise:{}", revise.task_id),
            Self::DeliveryMerge(merge) => {
                format!("delivery.merge:{}:{}", merge.task_id, merge.pr_number)
            }
            Self::PullRequestStopWatch(stop) => {
                format!("pr.stop_watch:{}:{}", stop.task_id, stop.pr_number)
            }
            Self::ProjectRemove(remove) => format!("project.remove:{}", remove.project),
            Self::ProjectRegister(register) => format!("project.register:{}", register.path),
            Self::TaskArchive(archive) => format!("task.archive:{}", archive.task_id),
            Self::TaskDiscard(discard) => format!("task.discard:{}", discard.task_id),
            Self::MemoryRemove(remove) => {
                format!("memory.remove:{}:{}", remove.document.as_str(), remove.key)
            }
            Self::WorkstreamUnlinkTask(unlink) => {
                format!("workstream.unlink_task:{}", unlink.task_id)
            }
            Self::WorkstreamPrioritize(prioritize) => {
                format!("workstream.prioritize:{}", prioritize.workstream_id)
            }
            Self::WorkstreamAddRepository(add) => {
                format!(
                    "workstream.add_repository:{}/{}",
                    add.workstream_id, add.project
                )
            }
            Self::WorkstreamRemoveRepository(remove) => {
                format!(
                    "workstream.remove_repository:{}/{}",
                    remove.workstream_id, remove.project
                )
            }
            Self::WorkstreamTransferWork(transfer) => {
                // A hash keeps the subject inside the store's limit however many ids move. It
                // covers the destination (the id, or the proposal the ref resolves to) and what
                // moves, so two different moves are two cards. NUL ends each part.
                let target = transfer
                    .target_workstream_id
                    .as_deref()
                    .or(parent)
                    .unwrap_or_default();
                let mut hasher = Sha256::new();
                hasher.update(target.as_bytes());
                for ids in [&transfer.objective_ids, &transfer.task_ids] {
                    hasher.update([0]);
                    for id in ids {
                        hasher.update(id.as_bytes());
                        hasher.update([0]);
                    }
                }
                format!("workstream.transfer_work:{}", hex(&hasher.finalize()))
            }
            Self::DecisionHold(hold) => format!("decision.hold:{}", hold.task_id),
            // A keyed question is one decision whatever its wording; an unkeyed one is its text.
            Self::DecisionAsk(ask) => {
                let target = ask.task_id.as_deref().unwrap_or("conversation");
                match &ask.key {
                    Some(key) => format!("decision.ask:{target}:{key}"),
                    None => {
                        let digest = Sha256::digest(normalize(&ask.question).as_bytes());
                        format!("decision.ask:{target}:{}", hex(&digest))
                    }
                }
            }
            Self::DecisionAnswer(answer) => format!("decision.answer:{}", answer.question_id),
            Self::DecisionEscalate(escalate) => {
                format!("decision.escalate:{}", escalate.question_id)
            }
            // A newer message to the same task replaces one the user has not approved yet.
            Self::TaskMessage(message) => format!("task.message:{}", message.task_id),
            // A newer write to the same entry replaces one the user has not approved yet.
            Self::MemorySet(set) => format!("memory.set:{}:{}", set.document.as_str(), set.key),
            // A newer write to the same document replaces one the user has not approved yet.
            Self::KnowledgeSet(set) => match &set.project {
                Some(project) => format!("knowledge.set:project:{project}:{}", set.key),
                None => {
                    let workstream = set.workstream_id.as_deref().or(parent).unwrap_or_default();
                    format!(
                        "knowledge.set:{workstream}:{}:{}",
                        set.document.as_str(),
                        set.key
                    )
                }
            },
            Self::KnowledgeRemove(remove) => match &remove.project {
                Some(project) => format!("knowledge.remove:project:{project}:{}", remove.key),
                None => {
                    let workstream = remove
                        .workstream_id
                        .as_deref()
                        .or(parent)
                        .unwrap_or_default();
                    format!("knowledge.remove:{workstream}:{}", remove.key)
                }
            },
            // The same work routed to the same workstream again is the same card. A ref names the
            // workstream by the proposal of its create, as an objective or task does.
            Self::CoordinatorRoute(route) => {
                let digest = Sha256::digest(normalize(&route.work).as_bytes());
                let workstream = route
                    .workstream_id
                    .as_deref()
                    .or(parent)
                    .unwrap_or_default();
                format!("coordinator.route:workstream:{workstream}:{}", hex(&digest))
            }
            // A request has one answer, so a newer answer replaces a pending one. Other reports
            // are their text.
            Self::CoordinatorReport(report) => match (report.verb, &report.request) {
                (crate::charter::ReportVerb::Answer, Some(request)) => {
                    format!("coordinator.report:answer:{request}")
                }
                (verb, _) => {
                    let digest = Sha256::digest(normalize(&report.note).as_bytes());
                    format!("coordinator.report:{}:{}", verb.as_str(), hex(&digest))
                }
            },
            // A newer bulk cancel for the same filters replaces one the user has not approved yet.
            // The states are sorted, so the order they are named in is not another card.
            Self::TaskCancelOpen(cancel) => {
                let states = match &cancel.states {
                    None => "*".to_owned(),
                    Some(states) => {
                        let mut sorted: Vec<&str> = states.iter().map(String::as_str).collect();
                        sorted.sort_unstable();
                        sorted.join(",")
                    }
                };
                format!(
                    "task.cancel_open:{}:{}:{}",
                    cancel.project.as_deref().unwrap_or("*"),
                    cancel.workstream_id.as_deref().unwrap_or("*"),
                    states,
                )
            }
            Self::TaskInterrupt(interrupt) => format!("task.interrupt:{}", interrupt.task_id),
            Self::TaskSteer(steer) => format!("task.steer:{}", steer.task_id),
            Self::TaskRecover(recover) => format!("task.recover:{}", recover.task_id),
            // A newer split of a task replaces one the user has not approved yet.
            Self::WorkstreamSplitTask(split) => format!("workstream.split_task:{}", split.task_id),
            // Hashed: eight ids of up to 128 characters would not fit the store's subject limit.
            Self::WorkstreamCombineTasks(combine) => {
                let mut ids: Vec<&str> = combine.task_ids.iter().map(String::as_str).collect();
                ids.sort_unstable();
                let mut hash = Sha256::new();
                for id in ids {
                    hash.update(id.as_bytes());
                    hash.update(b"\0");
                }
                format!(
                    "workstream.combine_tasks:{}:{}",
                    combine.workstream_id,
                    hex(&hash.finalize())
                )
            }
            Self::WorkstreamRemoveTask(remove) => {
                format!(
                    "workstream.remove_task:{}:{}",
                    remove.workstream_id, remove.task_id
                )
            }
            Self::WorkstreamReassignTask(reassign) => {
                format!("workstream.reassign_task:{}", reassign.task_id)
            }
            Self::WorkstreamSetTaskPolicy(set) => {
                format!("workstream.set_task_policy:{}", set.task_id)
            }
        }
    }
}

/// Trimmed, lowercased, with inner whitespace collapsed to one space.
fn normalize(title: &str) -> String {
    title
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Proposal id for the action at `idx` of a turn. Equal to the daemon's
/// `stable_id("proposal", "{turn_id}:{idx}")`.
pub fn proposal_id(turn_id: &str, idx: usize) -> String {
    let digest = Sha256::digest(format!("{turn_id}:{idx}").as_bytes());
    format!("proposal-{}", hex(&digest))
}

/// Lowercase hex of a parameter digest, as stored in `action_proposals.digest`.
pub fn digest_hex(digest: &ParameterDigest) -> String {
    hex(digest.as_bytes())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Splits streamed reply text into the part that may be shown and a held action block.
///
/// A block starts only at a line that is exactly the fence (trailing whitespace
/// allowed) at column zero. Text that could still become that line is held in
/// `line` until it can be told apart.
#[derive(Default)]
pub struct ReplyFilter {
    /// Partial line that could still become the fence.
    line: String,
    /// Whitespace-only lines not yet shown; they are dropped if a block follows.
    blank: String,
    /// Text from the fence line on, once a block has started.
    held: Option<String>,
    /// True when the current partial line already showed text, so no fence can start it.
    mid_line: bool,
    /// A block grew past the hold limit. Its text is dropped until its closing fence line.
    overflow: bool,
    /// A block was dropped, so the reply is refused. Every later block is dropped as well.
    overflowed: bool,
    /// Where the closing-fence scan stands on the current line while `overflow` is set.
    overflow_line: u8,
}

impl ReplyFilter {
    /// Returns the text that may be stored and streamed now (possibly empty).
    pub fn push(&mut self, text: &str) -> String {
        if let Some(held) = &mut self.held {
            if held.len() + text.len() <= HELD_LIMIT {
                held.push_str(text);
                return String::new();
            }
        }
        // A held block that outgrows the limit is re-read from its fence line.
        let buf = match self.held.take() {
            Some(held) => held + text,
            None => std::mem::take(&mut self.line) + text,
        };
        let mut shown = String::new();
        let mut mid_line = self.mid_line;
        let mut rest = buf.as_str();
        if self.overflow {
            let Some(after) = self.drop_block(rest) else {
                return shown;
            };
            rest = after;
            mid_line = false;
        }
        while let Some(end) = rest.find('\n') {
            let line = &rest[..end];
            if !mid_line && is_fence_line(line) {
                self.mid_line = false;
                // After an overflow every later block is dropped too: the reply is refused.
                if !self.overflowed && rest.len() <= HELD_LIMIT {
                    self.held = Some(rest.to_owned());
                    return shown;
                }
                let Some(after) = self.drop_block(rest) else {
                    return shown;
                };
                rest = after;
                mid_line = false;
                continue;
            }
            if !mid_line && line.trim().is_empty() {
                self.blank.push_str(line);
                self.blank.push('\n');
            } else {
                shown.push_str(&self.blank);
                shown.push_str(line);
                shown.push('\n');
                self.blank.clear();
            }
            mid_line = false;
            rest = &rest[end + 1..];
        }

        let seg = rest;
        if seg.is_empty() {
            // Blank lines stay pending until the next visible text or finish.
        } else if !mid_line && could_be_fence_line(seg) {
            self.line = seg.to_owned();
        } else {
            shown.push_str(&self.blank);
            self.blank.clear();
            shown.push_str(seg);
            mid_line = true;
        }
        self.mid_line = mid_line;
        shown
    }

    /// Ends the reply. `tail` is text still to show; `block` is the held block, if any.
    /// A held block without its closing fence was never a block, so it is shown.
    /// Prose written after a single closed block is returned in `tail` and kept out of the block
    /// so models that add a closing summary do not lose their actions; a second block stays in
    /// `held` so `parse_block` still rejects it with `MultipleBlocks`.
    pub fn finish(self) -> FilterEnd {
        if self.overflow {
            return FilterEnd {
                tail: String::new(),
                block: Some(HeldBlock::Overflow),
            };
        }
        if self.overflowed {
            // Text after an oversized block was shown as it came; only a partial line is left.
            return FilterEnd {
                tail: self.blank + &self.line,
                block: Some(HeldBlock::Overflow),
            };
        }
        match self.held {
            Some(held) => match split_closed(&held) {
                Some((block_text, after)) if !after.lines().any(is_fence_line) => {
                    let tail = if after.trim().is_empty() {
                        String::new()
                    } else {
                        let trimmed = after.trim_start_matches(['\r', '\n']);
                        if self.blank.is_empty() {
                            trimmed.to_owned()
                        } else {
                            format!("{}{trimmed}", self.blank)
                        }
                    };
                    FilterEnd {
                        tail,
                        block: Some(HeldBlock::Text(block_text.to_owned())),
                    }
                }
                Some(_) => FilterEnd {
                    tail: String::new(),
                    block: Some(HeldBlock::Text(held)),
                },
                None => FilterEnd {
                    tail: self.blank + &held,
                    block: None,
                },
            },
            None => FilterEnd {
                tail: self.blank + &self.line,
                block: None,
            },
        }
    }

    /// Drops a block's text, from its fence line (or where an earlier call stopped) through its
    /// closing fence line. Returns the text after that line, or `None` until the line arrives.
    fn drop_block<'a>(&mut self, text: &'a str) -> Option<&'a str> {
        self.overflow = true;
        self.overflowed = true;
        self.blank.clear();
        let mut line = self.overflow_line;
        for (index, byte) in text.bytes().enumerate() {
            if byte == b'\n' {
                if line == 3 {
                    self.overflow = false;
                    self.overflow_line = 0;
                    return Some(&text[index + 1..]);
                }
                line = 0;
                continue;
            }
            line = match (line, byte.is_ascii_whitespace(), byte) {
                (0, true, _) | (3, true, _) => line,
                (0, false, b'`') => 1,
                (1, false, b'`') => 2,
                (2, false, b'`') => 3,
                _ => 4,
            };
        }
        self.overflow_line = line;
        None
    }
}

/// What [`ReplyFilter::finish`] leaves: the last text to show, and the held block.
#[derive(Debug, PartialEq, Eq)]
pub struct FilterEnd {
    pub tail: String,
    pub block: Option<HeldBlock>,
}

/// A block the filter withheld from the reply.
#[derive(Debug, PartialEq, Eq)]
pub enum HeldBlock {
    /// The held text, from the fence line on.
    Text(String),
    /// The block exceeded the hold limit and was dropped.
    Overflow,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::{validate_proposal, ModelSelection, Validation};
    use crate::task_envelope::{chat_task_envelope, task_proposal};
    use serde_json::json;

    const CREATE: &str = r#"{"kind":"workstream.create","ref":"a","title":"Post-MVP work","summary":"Work after the MVP.","repositories":["p-3fa9c1d2"]}"#;
    const ADD_REF: &str = r#"{"kind":"objective.add","workstream_ref":"a","title":"Plan post-MVP scope","gates":["Scope list approved"]}"#;
    const PROPOSE: &str = r#"{"kind":"task.propose","project":"p-3fa9c1d2","objective":"Add unit tests for the retry module.","agent":"codex"}"#;
    const PROPOSE_LOCAL: &str = r#"{"kind":"task.propose","execution_target":"local","project":"p-3fa9c1d2","objective":"Add unit tests for the retry module.","agent":"codex"}"#;
    const CANCEL: &str = r#"{"kind":"task.cancel","task_id":"task-1"}"#;
    const RETRY: &str = r#"{"kind":"task.retry","task_id":"task-1"}"#;
    const LINK: &str =
        r#"{"kind":"workstream.link_task","workstream_id":"ws-1","task_id":"task-1"}"#;

    /// A `task.propose` action: the valid base with `fields` set over it.
    fn propose(fields: &[(&str, Value)]) -> String {
        let mut action = json!({
            "kind": "task.propose",
            "execution_target": "local",
            "project": "p-3fa9c1d2",
            "objective": "Add unit tests for the retry module.",
            "agent": "codex",
        });
        for (key, value) in fields {
            action[*key] = value.clone();
        }
        action.to_string()
    }

    fn fenced(body: &str) -> String {
        format!("{ACTION_FENCE}\n{body}\n```")
    }

    fn block(actions: &str) -> String {
        fenced(&format!("{{\"mcao_actions\":1,\"actions\":[{actions}]}}"))
    }

    #[test]
    fn a_cloud_proposal_is_not_limited_to_the_local_task_agents() {
        let cloud = propose(&[("execution_target", json!("cloud")), ("agent", json!("pi"))]);
        assert!(parse(&block(&cloud)).is_ok());
        let local = propose(&[("agent", json!("pi"))]);
        assert_eq!(
            parse(&block(&local)),
            Err(BlockError::InvalidField("agent"))
        );
    }

    #[test]
    fn an_agent_cannot_name_its_cloud_overflow_consent() {
        let named = propose(&[(
            "cloud_overflow",
            json!({"agent": "deepagents", "model": "gemini-3.8-flash", "thinking": "medium"}),
        )]);
        assert!(parse(&block(&named)).is_err());
    }

    fn parse(text: &str) -> Result<ActionBlock, BlockError> {
        let block = parse_block(text, BlockScope::Global)?;
        match block.rejections().first() {
            Some(rejection) => Err(rejection.error),
            None => Ok(block),
        }
    }

    /// The reason the only action in `text` is refused, under `scope`.
    pub(super) fn sole_refusal(text: &str, scope: BlockScope<'_>) -> Result<(), BlockError> {
        let block = parse_block(text, scope)?;
        match block.rejections() {
            [only] => Err(only.error),
            [] => Ok(()),
            many => panic!("expected one refusal, got {many:?}"),
        }
    }

    fn next_random(state: &mut u64) -> u64 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        *state
    }

    /// Feeds chunks through a filter; returns the shown text and the finish result.
    fn reply(chunks: &[&str]) -> (String, FilterEnd) {
        let mut filter = ReplyFilter::default();
        let mut shown = String::new();
        for chunk in chunks {
            shown.push_str(&filter.push(chunk));
        }
        (shown, filter.finish())
    }

    fn action(text: &str) -> Action {
        serde_json::from_str(text).unwrap()
    }

    /// Plan 5.5's table, kind by kind. A new kind fails to compile in `authority` and then
    /// fails here until the table below names it.
    #[test]
    fn every_kind_has_the_authority_of_the_plan_table() {
        use ActionAuthority::{Autonomous, UserWord};
        for kind in ActionKind::ALL {
            let expected = match kind.as_str() {
                "workstream.create"
                | "workstream.update"
                | "objective.add"
                | "objective.revise"
                | "task.propose"
                | "task.cancel"
                | "task.retry"
                | "workstream.link_task"
                | "workstream.remove_repository"
                | "decision.ask"
                | "decision.answer"
                | "decision.escalate"
                | "task.message"
                // A preference narrows to the user's word in `Action::authority`.
                | "memory.set"
                // A reference document; an instructions one narrows to the user's word.
                | "knowledge.set"
                // Only the global conversation may route; the daemon adds the workstream bound.
                | "coordinator.route"
                | "coordinator.report"
                // Moves unstarted work to the workstream's own child; the daemon bounds it.
                | "workstream.transfer_work"
                // Stops a watch the user asked to stop; it writes nothing to the forge.
                | "pr.stop_watch"
                // Acts on the user's own finished or existing work. Only a user-origin turn runs it.
                | "task.archive" | "workstream.unlink_task" | "workstream.prioritize"
                // The queue and plan kinds run on their own, as a cancel does.
                | "task.cancel_open" | "task.interrupt" | "task.steer" | "task.recover"
                | "workstream.split_task" | "workstream.combine_tasks" | "workstream.remove_task"
                | "workstream.reassign_task" | "workstream.set_task_policy" => Autonomous,
                "task.revise" | "delivery.merge" | "project.remove"
                | "decision.hold" | "project.register" | "workstream.add_repository"
                | "task.discard" | "memory.remove" | "knowledge.remove" => UserWord,
                other => panic!("{other} is not classified in this test"),
            };
            assert_eq!(kind.authority(), expected, "{}", kind.as_str());
        }
    }

    /// Nothing a grant may never cover, and no merge, can run on its own, except the queue
    /// operations that stop or drop work: they run on their own while the user's autonomy switch
    /// is on, and no grant covers them when the switch is off.
    #[test]
    fn never_grantable_kinds_and_merge_need_the_users_word() {
        for kind in ActionKind::ALL {
            if matches!(
                kind,
                ActionKind::TaskCancel
                    | ActionKind::TaskCancelOpen
                    | ActionKind::TaskInterrupt
                    | ActionKind::WorkstreamRemoveTask
            ) {
                assert_eq!(kind.authority(), ActionAuthority::Autonomous, "{kind:?}");
            } else if NEVER_GRANTABLE.contains(&kind.as_str()) || kind == ActionKind::DeliveryMerge
            {
                assert_eq!(kind.authority(), ActionAuthority::UserWord, "{kind:?}");
            }
        }
        for name in NEVER_GRANTABLE {
            assert!(ActionKind::parse(name).is_some(), "{name}");
        }
    }

    #[test]
    fn archiving_a_workstream_needs_the_users_word_and_other_updates_do_not() {
        let archive = action(
            r#"{"kind":"workstream.update","workstream_id":"ws-1","expected_revision":1,"state":"archived"}"#,
        );
        assert_eq!(archive.authority(), ActionAuthority::UserWord);
        assert_eq!(
            autonomy_check(&archive, true, 0),
            Err(AutonomyRefusal::UserWord)
        );
        for update in [
            r#"{"kind":"workstream.update","workstream_id":"ws-1","expected_revision":1,"state":"suspended"}"#,
            r#"{"kind":"workstream.update","workstream_id":"ws-1","expected_revision":1,"title":"New"}"#,
        ] {
            assert_eq!(action(update).authority(), ActionAuthority::Autonomous);
            assert_eq!(autonomy_check(&action(update), true, 0), Ok(()));
        }
    }

    /// A turn with no user words (a wake, or one that read a report) may act only on existing
    /// work. It may not create a task, a workstream or an objective.
    #[test]
    fn a_turn_without_a_user_origin_may_only_retry_message_or_ask() {
        let existing = [
            RETRY,
            CANCEL,
            r#"{"kind":"task.message","task_id":"task-1","text":"Use the main branch."}"#,
            r#"{"kind":"decision.ask","task_id":"task-1","question":"Ship it?"}"#,
        ];
        for text in existing {
            assert_eq!(autonomy_check(&action(text), false, 0), Ok(()), "{text}");
        }
        let new_work = [
            PROPOSE,
            CREATE,
            LINK,
            r#"{"kind":"objective.add","workstream_id":"ws-1","title":"Plan"}"#,
            r#"{"kind":"objective.revise","objective_id":"obj-1","expected_revision":1,"title":"T"}"#,
            r#"{"kind":"workstream.update","workstream_id":"ws-1","expected_revision":1,"title":"T"}"#,
        ];
        for text in new_work {
            assert_eq!(
                autonomy_check(&action(text), false, 0),
                Err(AutonomyRefusal::NoUserOrigin),
                "{text}"
            );
            assert_eq!(autonomy_check(&action(text), true, 0), Ok(()), "{text}");
        }
    }

    /// A coordinator's wake turn may report up and start a task for an open routed request: the
    /// request is the origin. Global may also route to a workstream from a wake turn;
    /// `inside_bounds` still checks that the workstream is not archived.
    #[test]
    fn a_coordinator_wake_may_report_and_serve_a_routed_request_and_global_wake_may_route() {
        let report = action(
            r#"{"kind":"coordinator.report","verb":"answer","note":"Done.","request":"r-0123456789abcdef"}"#,
        );
        assert_eq!(autonomy_check(&report, false, 0), Ok(()));
        let routed = action(&propose(&[("request", json!("r-0123456789abcdef"))]));
        assert_eq!(autonomy_check(&routed, false, 0), Ok(()));
        // The same task with no request has no origin in a wake turn.
        assert_eq!(
            autonomy_check(&action(PROPOSE), false, 0),
            Err(AutonomyRefusal::NoUserOrigin)
        );
        let route = action(
            r#"{"kind":"coordinator.route","workstream_id":"ws-1","work":"Fix the build."}"#,
        );
        assert_eq!(autonomy_check(&route, true, 0), Ok(()));
        assert_eq!(autonomy_check(&route, false, 0), Ok(()));
        // A routed task still may not open a pull request on its own.
        let routed_pr = action(&propose(&[
            ("request", json!("r-0123456789abcdef")),
            ("delivery", json!("PullRequest")),
        ]));
        assert_eq!(
            autonomy_check(&routed_pr, false, 0),
            Err(AutonomyRefusal::PullRequest)
        );
    }

    #[test]
    fn user_word_kinds_stay_cards_whatever_the_turn() {
        for text in [
            r#"{"kind":"task.revise","task_id":"task-1","added_intent":"More."}"#,
            r#"{"kind":"project.remove","project":"p-3fa9c1d2"}"#,
            r#"{"kind":"decision.hold","task_id":"task-1","until":"2030-01-01"}"#,
            r#"{"kind":"delivery.merge","task_id":"task-1","pr_number":7,"head_sha":"0123456789abcdef0123456789abcdef01234567"}"#,
        ] {
            for from_user in [true, false] {
                assert_eq!(
                    autonomy_check(&action(text), from_user, 0),
                    Err(AutonomyRefusal::UserWord),
                    "{text}"
                );
            }
        }
    }

    /// A learning runs on its own from a user turn; a preference is the user's standing
    /// instruction, so the orchestrator may only propose it (DPES-1108 integration).
    #[test]
    fn a_learning_runs_on_its_own_and_a_preference_stays_a_card() {
        let learning = action(
            r#"{"kind":"memory.set","document":"learnings","key":"ci","text":"CI runs on push."}"#,
        );
        assert_eq!(learning.authority(), ActionAuthority::Autonomous);
        assert_eq!(autonomy_check(&learning, true, 0), Ok(()));
        // A turn with no user words writes no learning on its own: worker output is its input.
        assert_eq!(
            autonomy_check(&learning, false, 0),
            Err(AutonomyRefusal::NoUserOrigin)
        );
        for document in ["shared", "local"] {
            let preference = action(&format!(
                r#"{{"kind":"memory.set","document":"{document}","key":"tone","text":"Be brief."}}"#
            ));
            assert_eq!(
                preference.authority(),
                ActionAuthority::UserWord,
                "{document}"
            );
            for from_user in [true, false] {
                assert_eq!(
                    autonomy_check(&preference, from_user, 0),
                    Err(AutonomyRefusal::UserWord),
                    "{document}"
                );
            }
        }
    }

    /// A brief and a commitment are the orchestrator's own records: from a user turn they run on
    /// their own, and a write from a turn with no user words is a card, as a learning's is.
    #[test]
    fn a_brief_and_a_commitment_run_on_their_own_only_from_a_user_turn() {
        for document in ["brief", "commitment"] {
            let write = action(&format!(
                r#"{{"kind":"memory.set","document":"{document}","key":"goal","text":"Ship the plan."}}"#
            ));
            assert_eq!(write.authority(), ActionAuthority::Autonomous, "{document}");
            assert_eq!(autonomy_check(&write, true, 0), Ok(()), "{document}");
            assert_eq!(
                autonomy_check(&write, false, 0),
                Err(AutonomyRefusal::NoUserOrigin),
                "{document}"
            );
        }
    }

    #[test]
    fn a_pull_request_task_and_the_turn_cap_stay_cards() {
        let pull_request = action(&propose(&[("delivery", json!("PullRequest"))]));
        assert_eq!(
            autonomy_check(&pull_request, true, 0),
            Err(AutonomyRefusal::PullRequest)
        );
        let local = action(&propose(&[("delivery", json!("LocalReview"))]));
        assert_eq!(
            autonomy_check(&local, true, MAX_AUTONOMOUS_PER_TURN - 1),
            Ok(())
        );
        assert_eq!(
            autonomy_check(&local, true, MAX_AUTONOMOUS_PER_TURN),
            Err(AutonomyRefusal::TurnCap)
        );
    }

    /// The proposal a `task.propose` block names, for the checks that take the proposal itself.
    fn proposal_of(text: &str) -> ProposeTask {
        match action(text) {
            Action::TaskPropose(propose) => *propose,
            _ => panic!("not a task proposal"),
        }
    }

    #[test]
    fn the_unattended_policy_lets_a_pull_request_run_without_a_click_and_a_work_item_still_waits() {
        let allowed = UnattendedTaskPolicy {
            allow_pull_request: true,
            ..UnattendedTaskPolicy::default()
        };
        let pull_request = action(&propose(&[("delivery", json!("PullRequest"))]));
        assert_eq!(
            autonomy_check_with(&pull_request, true, 0, UnattendedTaskPolicy::default()),
            Err(AutonomyRefusal::PullRequest)
        );
        assert_eq!(autonomy_check_with(&pull_request, true, 0, allowed), Ok(()));
        let with_item = action(&propose(&[
            ("delivery", json!("PullRequest")),
            (
                "work_item",
                json!({
                    "title": "Fix login",
                    "ask": "Stop the crash on sign-in.",
                    "acceptance_criteria": ["Login stays signed in"],
                }),
            ),
        ]));
        assert_eq!(
            autonomy_check_with(&with_item, true, 0, allowed),
            Err(AutonomyRefusal::WorkItem)
        );
    }

    #[test]
    fn the_unattended_policy_lets_a_full_task_run_without_a_click_but_never_extended() {
        let allowed = UnattendedTaskPolicy {
            allow_full_permission: true,
            ..UnattendedTaskPolicy::default()
        };
        let full = action(&propose(&[("permission", json!("full"))]));
        assert_eq!(
            autonomy_check_with(&full, true, 0, UnattendedTaskPolicy::default()),
            Err(AutonomyRefusal::ElevatedPermission)
        );
        assert_eq!(autonomy_check_with(&full, true, 0, allowed), Ok(()));
        // Extended is never unlocked: no setting reaches it, whatever else is allowed.
        let extended = action(&propose(&[("permission", json!("extended"))]));
        let everything = UnattendedTaskPolicy {
            allow_pull_request: true,
            allow_full_permission: true,
            default_permission: PermissionLevel::Full,
        };
        assert_eq!(
            autonomy_check_with(&extended, true, 0, everything),
            Err(AutonomyRefusal::ElevatedPermission)
        );
        for level in ["restricted", "auto"] {
            let named = action(&propose(&[("permission", json!(level))]));
            assert_eq!(
                autonomy_check_with(&named, true, 0, UnattendedTaskPolicy::default()),
                Ok(()),
                "{level}"
            );
        }
    }

    #[test]
    fn a_task_that_names_no_level_is_judged_at_the_default_level() {
        let unnamed = proposal_of(&propose(&[]));
        let full_default = UnattendedTaskPolicy {
            default_permission: PermissionLevel::Full,
            ..UnattendedTaskPolicy::default()
        };
        assert_eq!(
            unnamed.card_only_refusal_with(full_default),
            Some(AutonomyRefusal::ElevatedPermission)
        );
        let allowed = UnattendedTaskPolicy {
            allow_full_permission: true,
            ..full_default
        };
        assert_eq!(unnamed.card_only_refusal_with(allowed), None);
        // The default Auto keeps an unnamed task unattended, as before.
        assert_eq!(unnamed.card_only_refusal(), None);
    }

    #[test]
    fn with_task_permission_names_only_the_unnamed_level() {
        let actions = format!(
            "{},{}",
            propose(&[]),
            propose(&[("permission", json!("restricted"))])
        );
        let checked = parse(&block(&actions))
            .expect("valid block")
            .with_task_permission(PermissionLevel::Full);
        let levels: Vec<_> = checked
            .actions()
            .iter()
            .map(|action| match action {
                Action::TaskPropose(propose) => propose.permission,
                _ => None,
            })
            .collect();
        assert_eq!(
            levels,
            [
                Some(PermissionLevel::Full),
                Some(PermissionLevel::Restricted)
            ]
        );
        // The canonical form names the level, so the digest a card is approved under binds it.
        assert!(checked.actions()[0]
            .canonical(None)
            .json
            .contains(r#""permission":"full""#));
    }

    #[test]
    fn an_update_or_revise_that_changes_nothing_rejects_the_block() {
        for action in [
            r#"{"kind":"workstream.update","workstream_id":"ws-1","expected_revision":1}"#,
            r#"{"kind":"objective.revise","objective_id":"obj-1","expected_revision":1}"#,
        ] {
            assert_eq!(
                parse(&block(action)).err(),
                Some(BlockError::InvalidField("changes")),
                "{action}"
            );
        }
    }

    #[test]
    fn one_valid_block_parses_in_order() {
        let parsed = parse(&block(&format!("{CREATE},{ADD_REF}"))).expect("valid block");
        assert_eq!(parsed.actions().len(), 2);
        assert_eq!(parsed.actions()[0].kind(), ActionKind::WorkstreamCreate);
        assert_eq!(parsed.actions()[1].kind(), ActionKind::ObjectiveAdd);
        assert_eq!(parsed.parent(0), None);
        assert_eq!(parsed.parent(1), Some(0));
    }

    #[test]
    fn a_why_is_display_text_kept_out_of_the_action_and_its_digest() {
        let plain = parse_block(&block(&propose(&[])), BlockScope::Global).unwrap();
        let reason = json!("  Lets the retry module get tests.  ");
        let text = block(&propose(&[("why", reason)]));
        let explained = parse_block(&text, BlockScope::Global).unwrap();
        assert_eq!(explained.why(0), Some("Lets the retry module get tests."));
        assert_eq!(plain.why(0), None);
        assert_eq!(
            explained.actions()[0].canonical(None),
            plain.actions()[0].canonical(None)
        );
    }

    #[test]
    fn a_why_that_is_blank_long_or_holds_hidden_characters_refuses_only_its_action() {
        let long = "x".repeat(281);
        for why in [
            long.as_str(),
            "   ",
            "Keep the\nlog.",
            "\nKeep the log.",
            "Keep \u{202E}the log.",
            "Keep\u{200B} the log.",
            "Keep the log.\u{2028}",
        ] {
            let text = block(&format!("{},{CANCEL}", propose(&[("why", json!(why))])));
            let parsed = parse_block(&text, BlockScope::Global).unwrap();
            assert_eq!(parsed.rejections().len(), 1, "{why:?}");
            assert_eq!(
                parsed.rejections()[0].line(),
                "action 0 task.propose: invalid_field:why"
            );
            assert_eq!(parsed.actions().len(), 1, "{why:?}");
            assert_eq!(parsed.actions()[0].kind(), ActionKind::TaskCancel);
        }
        let at_limit = parse(&block(&propose(&[("why", json!("x".repeat(280)))]))).unwrap();
        assert_eq!(at_limit.why(0).map(str::len), Some(280));
    }

    #[test]
    fn a_why_that_is_not_a_string_makes_the_block_malformed_and_null_reads_as_absent() {
        let text = block(&format!("{},{CANCEL}", propose(&[("why", json!(5))])));
        assert_eq!(
            parse_block(&text, BlockScope::Global).err(),
            Some(BlockError::Malformed)
        );
        let unset = parse_block(
            &block(&propose(&[("why", json!(null))])),
            BlockScope::Global,
        )
        .unwrap();
        assert_eq!(unset.actions().len(), 1);
        assert_eq!(unset.why(0), None);
    }

    #[test]
    fn screened_keeps_each_why_with_its_action() {
        let text = block(
            r#"{"kind":"task.cancel","task_id":"task-1","why":"Stop the stale attempt."},{"kind":"task.retry","task_id":"task-2","why":"Try the task again."}"#,
        );
        let parsed = parse_block(&text, BlockScope::Global).unwrap();
        let screened = parsed.screened(|index, _| (index == 0).then_some(BlockError::OutOfScope));
        assert_eq!(screened.actions().len(), 1);
        assert_eq!(screened.why(0), Some("Try the task again."));
    }

    #[test]
    fn malformed_json_unknown_kind_unknown_field_duplicate_key_and_wrong_version_reject() {
        let cases = [
            (
                fenced(r#"{"mcao_actions":1,"actions":["#),
                BlockError::Malformed,
            ),
            (
                fenced(
                    r#"{"mcao_actions":1,"actions":[{"kind":"workstream.delete","title":"T"}]}"#,
                ),
                BlockError::Malformed,
            ),
            (
                fenced(
                    r#"{"mcao_actions":1,"actions":[{"kind":"workstream.create","title":"T","colour":"red"}]}"#,
                ),
                BlockError::Malformed,
            ),
            (
                fenced(
                    r#"{"mcao_actions":1,"actions":[{"kind":"workstream.create","title":"T","title":"U"}]}"#,
                ),
                BlockError::Malformed,
            ),
            (
                fenced(
                    r#"{"mcao_actions":1,"mcao_actions":1,"actions":[{"kind":"workstream.create","title":"T"}]}"#,
                ),
                BlockError::Malformed,
            ),
            (
                fenced(
                    r#"{"mcao_actions":1,"actions":[{"kind":"workstream.create","title":"T"}],"extra":true}"#,
                ),
                BlockError::Malformed,
            ),
            (
                fenced(
                    r#"{"mcao_actions":2,"actions":[{"kind":"workstream.create","title":"T"}]}"#,
                ),
                BlockError::Version,
            ),
        ];
        for (text, expected) in cases {
            assert_eq!(parse(&text), Err(expected), "{text}");
        }
    }

    #[test]
    fn a_body_over_16_kib_rejects() {
        let body = format!(
            "{{\"mcao_actions\":1,\"actions\":[{CREATE}]}}{}",
            " ".repeat(MAX_ACTION_BLOCK_BYTES)
        );
        assert_eq!(parse(&fenced(&body)), Err(BlockError::TooLarge));
    }

    #[test]
    fn eleven_actions_reject_and_an_empty_list_rejects() {
        let eleven = (0..11)
            .map(|n| {
                format!(r#"{{"kind":"workstream.update","workstream_id":"ws-{n}","expected_revision":1,"title":"T"}}"#)
            })
            .collect::<Vec<_>>()
            .join(",");
        assert_eq!(parse(&block(&eleven)), Err(BlockError::TooManyActions));
        assert_eq!(parse(&block("")), Err(BlockError::Empty));
    }

    #[test]
    fn two_blocks_reject_both() {
        let text = format!("{}\n{}", block(CREATE), block(CREATE));
        assert_eq!(parse(&text), Err(BlockError::MultipleBlocks));
    }

    #[test]
    fn prose_after_the_block_is_kept_as_tail_and_the_block_still_parses() {
        let reply_text = format!(
            "Starting the task.\n\n{}\n\nSummary paragraph after the block.\n",
            block(CREATE)
        );
        for split in 0..=reply_text.len() {
            let (head, tail) = reply_text.split_at(split);
            let (shown, end) = reply(&[head, tail]);
            assert_eq!(
                format!("{shown}{}", end.tail),
                "Starting the task.\n\nSummary paragraph after the block.\n",
                "split {split}"
            );
            let Some(HeldBlock::Text(held)) = end.block else {
                panic!("expected held block at split {split}");
            };
            assert!(parse(&held).is_ok(), "split {split}");
        }
        let trailing = format!("{}\n  \n", block(CREATE));
        assert!(parse(&trailing).is_ok());
    }

    #[test]
    fn an_unterminated_block_or_other_info_string_rejects() {
        let unterminated = format!("{ACTION_FENCE}\n{{\"mcao_actions\":1,\"actions\":[{CREATE}]}}");
        assert_eq!(parse(&unterminated), Err(BlockError::Unterminated));
        let other = format!("```json\n{{\"mcao_actions\":1,\"actions\":[{CREATE}]}}\n```");
        assert_eq!(parse(&other), Err(BlockError::Malformed));
        let versioned =
            format!("```mcao-actions-v2\n{{\"mcao_actions\":1,\"actions\":[{CREATE}]}}\n```");
        assert_eq!(parse(&versioned), Err(BlockError::Malformed));
    }

    #[test]
    fn workstream_ref_must_name_an_earlier_create() {
        let forward = format!("{ADD_REF},{CREATE}");
        assert_eq!(parse(&block(&forward)), Err(BlockError::BadReference));
        let unknown = format!("{CREATE},{}", ADD_REF.replace(r#""a""#, r#""zz""#));
        assert_eq!(parse(&block(&unknown)), Err(BlockError::BadReference));
        let duplicate = format!("{CREATE},{CREATE}");
        assert_eq!(parse(&block(&duplicate)), Err(BlockError::BadReference));
    }

    #[test]
    fn objective_add_needs_exactly_one_target() {
        let none = r#"{"kind":"objective.add","title":"Plan"}"#;
        assert_eq!(
            parse(&block(none)),
            Err(BlockError::InvalidField("workstream"))
        );
        let both = format!(
            "{CREATE},{}",
            r#"{"kind":"objective.add","workstream_id":"ws-1","workstream_ref":"a","title":"Plan"}"#
        );
        assert_eq!(
            parse(&block(&both)),
            Err(BlockError::InvalidField("workstream"))
        );
    }

    #[test]
    fn fields_follow_the_workstream_limits() {
        let long_title = format!(
            r#"{{"kind":"workstream.create","title":"{}"}}"#,
            "x".repeat(201)
        );
        assert_eq!(
            parse(&block(&long_title)),
            Err(BlockError::InvalidField("title"))
        );
        let blank_title = r#"{"kind":"workstream.create","title":"  "}"#;
        assert_eq!(
            parse(&block(blank_title)),
            Err(BlockError::InvalidField("title"))
        );
        let revision = r#"{"kind":"workstream.update","workstream_id":"ws-1","expected_revision":0,"title":"T"}"#;
        assert_eq!(
            parse(&block(revision)),
            Err(BlockError::InvalidField("expected_revision"))
        );
        let spaced_id = r#"{"kind":"workstream.update","workstream_id":"ws 1","expected_revision":1,"title":"T"}"#;
        assert_eq!(
            parse(&block(spaced_id)),
            Err(BlockError::InvalidField("workstream_id"))
        );
        let blank_gate =
            r#"{"kind":"objective.add","workstream_id":"ws-1","title":"Plan","gates":["  "]}"#;
        assert_eq!(
            parse(&block(blank_gate)),
            Err(BlockError::InvalidField("gates"))
        );
    }

    #[test]
    fn a_workstream_scope_refuses_foreign_targets() {
        let scope = BlockScope::Workstream("ws-1");
        let refused = [
            r#"{"kind":"workstream.update","workstream_id":"ws-2","expected_revision":1,"title":"T"}"#
                .to_owned(),
            r#"{"kind":"objective.add","workstream_id":"ws-2","title":"Plan"}"#.to_owned(),
        ];
        for action in refused {
            assert_eq!(
                sole_refusal(&block(&action), scope),
                Err(BlockError::OutOfScope),
                "{action}"
            );
        }
        let allowed = [
            r#"{"kind":"workstream.update","workstream_id":"ws-1","expected_revision":1,"title":"T"}"#,
            r#"{"kind":"objective.add","workstream_id":"ws-1","title":"Plan"}"#,
            r#"{"kind":"objective.revise","objective_id":"obj-9","expected_revision":1,"title":"T"}"#,
        ];
        for action in allowed {
            assert!(parse_block(&block(action), scope).is_ok(), "{action}");
        }
        assert!(parse_block(&block(CREATE), BlockScope::Global).is_ok());
    }

    const SPLIT_CREATE: &str = r#"{"kind":"workstream.create","ref":"a","title":"Export fixes","repositories":["p-3fa9c1d2"],"parent_workstream_id":"ws-1"}"#;
    const SPLIT_TRANSFER: &str = r#"{"kind":"workstream.transfer_work","target_workstream_ref":"a","objective_ids":["obj-1"],"task_ids":["task-1"]}"#;
    const SPLIT_ROUTE: &str =
        r#"{"kind":"coordinator.route","workstream_ref":"a","work":"Fix the nightly export."}"#;

    #[test]
    fn a_top_level_workstream_creates_moves_work_into_and_routes_to_its_child_in_one_block() {
        let scope = BlockScope::Workstream("ws-1");
        let text = block(&format!("{SPLIT_CREATE},{SPLIT_TRANSFER},{SPLIT_ROUTE}"));
        let parsed = parse_block(&text, scope).unwrap();
        assert!(parsed.rejections().is_empty());
        assert_eq!(parsed.actions().len(), 3);
        // Both later actions hang off the create, so each runs only once it ran.
        assert_eq!(parsed.parent(1), Some(0));
        assert_eq!(parsed.parent(2), Some(0));
        // A create that names no parent is filled in with the conversation's workstream, and one
        // that names another workstream is refused.
        let bare = r#"{"kind":"workstream.create","title":"Export fixes","repositories":["p-3fa9c1d2"]}"#;
        let filled = parse_block(&block(bare), scope)
            .unwrap()
            .with_create_parent("ws-1");
        let Action::WorkstreamCreate(create) = &filled.actions()[0] else {
            panic!("not a create");
        };
        assert_eq!(create.parent_workstream_id.as_deref(), Some("ws-1"));
        let foreign = SPLIT_CREATE.replace("ws-1", "ws-2");
        assert_eq!(
            sole_refusal(&block(&foreign), scope),
            Err(BlockError::OutOfScope)
        );
    }

    #[test]
    fn a_sub_workstream_cannot_create_route_or_move_work_and_each_refusal_is_the_depth_cap() {
        let scope = BlockScope::SubWorkstream("ws-2");
        let text = block(&format!("{SPLIT_CREATE},{SPLIT_TRANSFER},{SPLIT_ROUTE}"));
        let parsed = parse_block(&text, scope).unwrap();
        assert!(parsed.actions().is_empty());
        let errors: Vec<_> = parsed.rejections().iter().map(|r| r.error).collect();
        assert_eq!(errors, [BlockError::DepthCapReached; 3]);
        assert_eq!(
            parsed.rejections()[0].line(),
            "action 0 workstream.create: depth_cap_reached"
        );
        // Its own work is still its own.
        let own = r#"{"kind":"workstream.update","workstream_id":"ws-2","expected_revision":1,"title":"T"}"#;
        assert!(parse_block(&block(own), scope).is_ok());
    }

    #[test]
    fn global_never_creates_a_sub_workstream_or_moves_work() {
        let transfer = r#"{"kind":"workstream.transfer_work","target_workstream_id":"ws-2","task_ids":["task-1"]}"#;
        for action in [SPLIT_CREATE, transfer] {
            assert_eq!(
                sole_refusal(&block(action), BlockScope::Global),
                Err(BlockError::OutOfScope),
                "{action}"
            );
        }
    }

    #[test]
    fn a_transfer_names_one_target_and_something_to_move() {
        let scope = BlockScope::Workstream("ws-1");
        let by_id = r#"{"kind":"workstream.transfer_work","target_workstream_id":"ws-2","task_ids":["task-1"]}"#;
        assert!(parse_block(&block(by_id), scope).is_ok());
        for refused in [
            r#"{"kind":"workstream.transfer_work","task_ids":["task-1"]}"#,
            r#"{"kind":"workstream.transfer_work","target_workstream_id":"ws-2"}"#,
            r#"{"kind":"workstream.transfer_work","target_workstream_id":"ws-2","target_workstream_ref":"a","task_ids":["task-1"]}"#,
            r#"{"kind":"workstream.transfer_work","target_workstream_id":"ws-2","task_ids":["task-1","task-1"]}"#,
        ] {
            assert!(sole_refusal(&block(refused), scope).is_err(), "{refused}");
        }
    }

    #[test]
    fn a_wake_turn_may_split_a_workstream_but_not_make_a_top_level_one() {
        let split = parse_block(&block(SPLIT_CREATE), BlockScope::Workstream("ws-1"))
            .unwrap()
            .actions()[0]
            .clone();
        assert_eq!(autonomy_check(&split, false, 0), Ok(()));
        assert_eq!(
            autonomy_check(&split, false, MAX_AUTONOMOUS_PER_TURN),
            Err(AutonomyRefusal::TurnCap)
        );
        let top_level = parse(&block(CREATE)).unwrap().actions()[0].clone();
        assert_eq!(
            autonomy_check(&top_level, false, 0),
            Err(AutonomyRefusal::NoUserOrigin)
        );
    }

    #[test]
    fn canonical_json_sorts_keys_and_omits_ref() {
        let parsed = parse(&block(CREATE)).expect("valid block");
        let canonical = parsed.actions()[0].canonical(None);
        assert_eq!(
            canonical.json,
            r#"{"kind":"workstream.create","repositories":["p-3fa9c1d2"],"summary":"Work after the MVP.","title":"Post-MVP work"}"#
        );
        assert_eq!(canonical.subject, "post-mvp work");
    }

    #[test]
    fn digest_ignores_ref_and_defaults_and_binds_the_resolved_parent() {
        let digest_of = |text: &str| {
            let parsed = parse(&block(text)).expect("valid block");
            parsed.actions()[0].canonical(None).digest
        };
        let bare = digest_of(
            r#"{"kind":"workstream.create","title":"Post-MVP work","repositories":["p-3fa9c1d2"]}"#,
        );
        let explicit = digest_of(
            r#"{"kind":"workstream.create","ref":"zz","title":"Post-MVP work","summary":"","repositories":["p-3fa9c1d2"]}"#,
        );
        assert_eq!(bare, explicit);
        assert_ne!(
            bare,
            digest_of(r#"{"kind":"workstream.create","title":"Other","repositories":["p-3fa9c1d2"]}"#)
        );

        let parsed = parse(&block(&format!("{CREATE},{ADD_REF}"))).expect("valid block");
        let action = &parsed.actions()[1];
        let first = action.canonical(Some("proposal-1"));
        let second = action.canonical(Some("proposal-2"));
        assert_ne!(first.digest, second.digest);
        assert!(first.json.contains(r#""workstream_ref":"proposal-1""#));
        assert_eq!(
            first.subject,
            "objective.add:proposal-1/plan post-mvp scope"
        );
        assert_eq!(digest_hex(&first.digest).len(), 64);
    }

    #[test]
    fn kinds_round_trip_by_wire_name() {
        for kind in ActionKind::ALL {
            assert_eq!(ActionKind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(ActionKind::parse("workstream.delete"), None);
    }

    #[test]
    fn the_action_kind_list_names_all_forty_kinds() {
        let names = ActionKind::ALL.map(ActionKind::as_str);
        assert_eq!(
            names,
            [
                "workstream.create",
                "workstream.update",
                "objective.add",
                "objective.revise",
                "task.propose",
                "task.cancel",
                "task.retry",
                "workstream.link_task",
                "task.revise",
                "delivery.merge",
                "project.remove",
                "project.register",
                "task.archive",
                "task.discard",
                "memory.remove",
                "workstream.unlink_task",
                "workstream.prioritize",
                "decision.hold",
                "decision.ask",
                "decision.answer",
                "decision.escalate",
                "task.message",
                "memory.set",
                "knowledge.set",
                "knowledge.remove",
                "coordinator.route",
                "coordinator.report",
                "workstream.add_repository",
                "workstream.remove_repository",
                "workstream.transfer_work",
                "pr.stop_watch",
                "task.cancel_open",
                "task.interrupt",
                "task.steer",
                "task.recover",
                "workstream.split_task",
                "workstream.combine_tasks",
                "workstream.remove_task",
                "workstream.reassign_task",
                "workstream.set_task_policy",
            ]
        );
        assert_eq!(
            ActionKind::parse("task.propose"),
            Some(ActionKind::TaskPropose)
        );
        assert_eq!(ActionKind::parse("task.delete"), None);
        for text in [PROPOSE, CANCEL, RETRY, LINK] {
            let parsed = parse(&block(text)).expect("valid block");
            assert!(
                names.contains(&parsed.actions()[0].kind().as_str()),
                "{text}"
            );
        }
    }

    #[test]
    fn task_propose_parses_and_defaults_are_written_into_the_canonical_form() {
        let parsed = parse(&block(PROPOSE)).expect("valid block");
        let action = &parsed.actions()[0];
        assert_eq!(action.kind(), ActionKind::TaskPropose);
        let Action::TaskPropose(task) = action else {
            panic!("expected a task.propose action");
        };
        assert_eq!(task.task_kind, TaskKind::Implement);
        assert_eq!(task.delivery, DeliveryPolicy::LocalReview);
        assert_eq!(parsed.parent(0), None);
        assert_eq!(parsed.denial(0), None);
        assert_eq!(
            action.canonical(None).json,
            r#"{"agent":"codex","delivery":"LocalReview","kind":"task.propose","objective":"Add unit tests for the retry module.","project":"p-3fa9c1d2","task_kind":"Implement"}"#
        );

        let explicit = propose(&[
            ("task_kind", json!("Investigate")),
            ("delivery", json!("ReportOnly")),
            ("workstream_id", json!("ws-1")),
            ("objective_id", json!("obj-1")),
        ]);
        let parsed = parse(&block(&explicit)).expect("valid block");
        let action = &parsed.actions()[0];
        assert_eq!(action.linked_workstream(), Some("ws-1"));
        assert_eq!(action.linked_objective(), Some("obj-1"));
        assert_eq!(action.target_task(), None);
        assert_eq!(
            action.canonical(None).json,
            r#"{"agent":"codex","delivery":"ReportOnly","execution_target":"local","kind":"task.propose","objective":"Add unit tests for the retry module.","objective_id":"obj-1","project":"p-3fa9c1d2","task_kind":"Investigate","workstream_id":"ws-1"}"#
        );

        // `PullRequest` parses so that the envelope, not the parser, denies it.
        let pull_request = propose(&[("delivery", json!("PullRequest"))]);
        assert!(parse(&block(&pull_request)).is_ok());
        for (field, value) in [("delivery", "Merge"), ("task_kind", "Refactor")] {
            let bad = propose(&[(field, json!(value))]);
            assert_eq!(parse(&block(&bad)), Err(BlockError::Malformed), "{field}");
        }
    }

    #[test]
    fn an_omitted_delivery_and_an_explicit_local_review_share_one_digest() {
        let digest_of = |text: &str| {
            let parsed = parse(&block(text)).expect("valid block");
            parsed.actions()[0].canonical(None).digest
        };
        let bare = digest_of(&propose(&[]));
        let explicit = digest_of(&propose(&[
            ("delivery", json!("LocalReview")),
            ("task_kind", json!("Implement")),
        ]));
        assert_eq!(bare, explicit);
        assert_ne!(
            bare,
            digest_of(&propose(&[("delivery", json!("ReportOnly"))]))
        );
        assert_ne!(
            bare,
            digest_of(&propose(&[("task_kind", json!("Investigate"))]))
        );
    }

    #[test]
    fn a_scout_that_names_no_delivery_is_report_only_and_other_proposals_keep_local_review() {
        let delivery_of = |text: &str| {
            let parsed = parse(&block(text)).expect("valid block");
            match &parsed.actions()[0] {
                Action::TaskPropose(propose) => propose.delivery,
                _ => panic!("not a task proposal"),
            }
        };
        assert_eq!(
            delivery_of(&propose(&[("task_kind", json!("Investigate"))])),
            DeliveryPolicy::ReportOnly
        );
        assert_eq!(
            delivery_of(&propose(&[
                ("task_kind", json!("Investigate")),
                ("delivery", json!("LocalReview")),
            ])),
            DeliveryPolicy::LocalReview
        );
        assert_eq!(delivery_of(&propose(&[])), DeliveryPolicy::LocalReview);
    }

    #[test]
    fn task_propose_rejects_a_bad_project_code_an_empty_or_oversize_objective_a_control_character_and_an_unknown_agent(
    ) {
        let oversize = "x".repeat(MAX_TASK_OBJECTIVE_BYTES + 1);
        let rejected = [
            ("project", ""),
            ("project", "p-3fa9c1d"),
            ("project", "p-3fa9c1d22"),
            ("project", "p-3FA9C1D2"),
            ("project", "q-3fa9c1d2"),
            ("project", "p-3fa9c1dg"),
            ("project", "/Users/someone/repo"),
            ("objective", ""),
            ("objective", " \n\t "),
            ("objective", oversize.as_str()),
            ("objective", "a\u{0}b"),
            ("objective", "a\u{7}b"),
            ("objective", "a\u{1b}[31mb"),
            ("objective", "a\u{7f}b"),
            ("objective", "a\u{85}b"),
            ("objective", "a\u{202e}b"),
            ("objective", "a\u{200f}b"),
            ("objective", "a\u{2066}b"),
            ("agent", ""),
            ("agent", "gemini"),
            ("agent", "Codex"),
            ("agent", "claude"),
            ("agent", "codex claude-code"),
            ("agent", "pi"),
            ("agent", "copilot"),
            ("agent", "GitHub Copilot"),
        ];
        for (field, value) in rejected {
            let text = propose(&[(field, json!(value))]);
            assert_eq!(
                parse(&block(&text)),
                Err(BlockError::InvalidField(field)),
                "{field}: {value:.40?}"
            );
        }

        let exactly_full = "y".repeat(MAX_TASK_OBJECTIVE_BYTES);
        let accepted = [
            ("project", "p-0123abcd"),
            ("objective", exactly_full.as_str()),
            ("objective", "Line one.\n\tLine two.\r\nLine three."),
            ("agent", "claude-code"),
            ("agent", "github-copilot"),
        ];
        for (field, value) in accepted {
            let text = propose(&[(field, json!(value))]);
            assert!(parse(&block(&text)).is_ok(), "{field}: {value:.40?}");
        }
    }

    #[test]
    fn task_propose_canonical_form_names_the_model_and_effort_it_was_given() {
        let explicit = propose(&[
            ("agent", json!("github-copilot")),
            ("model", json!("gemini-4-neon")),
            ("effort", json!("high")),
        ]);
        let parsed = parse(&block(&explicit)).expect("valid block");
        assert_eq!(
            parsed.actions()[0].canonical(None).json,
            r#"{"agent":"github-copilot","delivery":"LocalReview","effort":"high","execution_target":"local","kind":"task.propose","model":"gemini-4-neon","objective":"Add unit tests for the retry module.","project":"p-3fa9c1d2","task_kind":"Implement"}"#
        );
    }

    #[test]
    fn task_propose_refuses_a_model_or_effort_when_the_agent_is_the_settings_default() {
        for fields in [
            vec![("agent", json!("default")), ("model", json!("gpt-6-luna"))],
            vec![("agent", json!("default")), ("effort", json!("high"))],
        ] {
            assert_eq!(
                parse(&block(&propose(&fields))),
                Err(BlockError::InvalidField("agent"))
            );
        }
    }

    #[test]
    fn task_propose_refuses_a_model_id_the_selection_rules_refuse_at_its_length_limit() {
        let longest = "m".repeat(128);
        let too_long = "m".repeat(129);
        for model in ["", "-gemini", "gemini 4", "gemini\n4", too_long.as_str()] {
            let text = propose(&[("agent", json!("github-copilot")), ("model", json!(model))]);
            assert_eq!(
                parse(&block(&text)),
                Err(BlockError::InvalidField("model")),
                "{model:.40?}"
            );
        }
        let text = propose(&[
            ("agent", json!("github-copilot")),
            ("model", json!(longest.as_str())),
        ]);
        assert!(parse(&block(&text)).is_ok());
    }

    #[test]
    fn task_propose_refuses_an_effort_the_selection_rules_refuse_at_its_length_limit() {
        let longest = "h".repeat(32);
        let too_long = "h".repeat(33);
        for effort in ["", "-high", "High", "very high", too_long.as_str()] {
            let text = propose(&[
                ("agent", json!("github-copilot")),
                ("effort", json!(effort)),
            ]);
            assert_eq!(
                parse(&block(&text)),
                Err(BlockError::InvalidField("effort")),
                "{effort:.40?}"
            );
        }
        let text = propose(&[
            ("agent", json!("github-copilot")),
            ("effort", json!(longest.as_str())),
        ]);
        assert!(parse(&block(&text)).is_ok());
    }

    #[test]
    fn task_propose_accepts_a_model_and_effort_exactly_when_the_contract_validates_them() {
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let valid_chars: Vec<char> = "abzAZ09-._:/@+".chars().collect();
        let stray_chars: Vec<char> = "abz09 \t\n\u{e9}\u{200b}\u{0}".chars().collect();
        let (mut accepted, mut refused) = (0, 0);
        for _ in 0..2_000 {
            let length = (if next() % 2 == 0 {
                next() % 12
            } else {
                next() % 140
            }) as usize;
            let alphabet = if next() % 4 == 0 {
                &stray_chars
            } else {
                &valid_chars
            };
            let text: String = (0..length)
                .map(|_| alphabet[(next() % alphabet.len() as u64) as usize])
                .collect();
            for field in ["model", "effort"] {
                let selection = if field == "model" {
                    ModelSelection {
                        model: Some(text.clone()),
                        effort: None,
                    }
                } else {
                    ModelSelection {
                        model: None,
                        effort: Some(text.clone()),
                    }
                };
                let text_block =
                    propose(&[("agent", json!("github-copilot")), (field, json!(text))]);
                let parsed = parse(&block(&text_block)).is_ok();
                assert_eq!(parsed, selection.validate().is_ok(), "{field}: {text:.60?}");
                if parsed {
                    accepted += 1;
                } else {
                    refused += 1;
                }
            }
        }
        assert!(
            accepted > 0 && refused > 0,
            "{accepted} accepted, {refused} refused"
        );
    }

    #[test]
    fn task_propose_canonical_form_names_each_order_field_it_was_given() {
        let text = propose(&[
            ("agent", json!("claude-code")),
            ("permission", json!("auto")),
            ("dependencies", json!(["task-1", "task-2"])),
            ("parent_id", json!("task-0")),
            ("work_class", json!("quick")),
            ("max_retries", json!(3)),
            ("max_repairs", json!(2)),
        ]);
        let canonical = parse(&block(&text)).expect("valid block").actions()[0]
            .canonical(None)
            .json;
        for part in [
            r#""dependencies":["task-1","task-2"]"#,
            r#""max_repairs":2"#,
            r#""max_retries":3"#,
            r#""parent_id":"task-0""#,
            r#""permission":"auto""#,
            r#""work_class":"quick""#,
        ] {
            assert!(canonical.contains(part), "{part} missing from {canonical}");
        }
    }

    #[test]
    fn task_propose_refuses_a_permission_when_the_agent_is_the_settings_default() {
        let text = propose(&[("agent", json!("default")), ("permission", json!("auto"))]);
        assert_eq!(parse(&block(&text)), Err(BlockError::InvalidField("agent")));
    }

    #[test]
    fn task_propose_refuses_a_permission_level_the_schema_does_not_name() {
        for level in ["root", "Full", ""] {
            let text = propose(&[("permission", json!(level))]);
            assert!(parse(&block(&text)).is_err(), "{level:?}");
        }
    }

    #[test]
    fn an_extended_or_full_task_stays_a_card_even_when_a_user_turn_proposes_it() {
        for level in ["extended", "full"] {
            let text = propose(&[
                ("agent", json!("claude-code")),
                ("permission", json!(level)),
            ]);
            assert_eq!(
                autonomy_check(&action(&text), true, 0),
                Err(AutonomyRefusal::ElevatedPermission),
                "{level}"
            );
        }
        for level in ["restricted", "auto"] {
            let text = propose(&[
                ("agent", json!("claude-code")),
                ("permission", json!(level)),
            ]);
            assert_eq!(autonomy_check(&action(&text), true, 0), Ok(()), "{level}");
        }
    }

    #[test]
    fn a_task_with_a_work_item_stays_a_card_and_cannot_confirm_its_own_criteria() {
        let text = propose(&[("work_item", work_item(&["Login stays signed in"]))]);
        assert_eq!(
            autonomy_check(&action(&text), true, 0),
            Err(AutonomyRefusal::WorkItem)
        );
        let confirmed = propose(&[(
            "work_item",
            json!({
                "title": "Fix login",
                "ask": "Stop the crash on sign-in.",
                "acceptance_criteria": [
                    {"text": "Login stays signed in", "drafted": false, "confirmed": true}
                ],
            }),
        )]);
        assert!(parse(&block(&confirmed)).is_err());
    }

    fn work_item(criteria: &[&str]) -> Value {
        json!({
            "title": "Fix login",
            "ask": "Stop the crash on sign-in.",
            "acceptance_criteria": criteria,
        })
    }

    #[test]
    fn a_block_with_one_capitalized_permission_word_is_refused_whole() {
        let text = block(&format!(
            "{CREATE},{}",
            propose(&[("permission", json!("Auto"))])
        ));
        assert_eq!(
            parse_block(&text, BlockScope::Global).map(|_| ()),
            Err(BlockError::Malformed)
        );
    }

    #[test]
    fn task_propose_refuses_a_work_item_the_intake_bounds_refuse() {
        let too_many: Vec<String> = (0..21).map(|n| format!("criterion {n}")).collect();
        let cases = [
            json!({"title": "Fix", "ask": "Ask.", "acceptance_criteria": []}),
            json!({"title": " ", "ask": "Ask.", "acceptance_criteria": ["Works"]}),
            json!({"title": "Fix", "ask": " ", "acceptance_criteria": ["Works"]}),
            json!({"title": "t".repeat(201), "ask": "Ask.", "acceptance_criteria": ["Works"]}),
            json!({"title": "Fix", "ask": "Ask.", "acceptance_criteria": ["c".repeat(501)]}),
            json!({"title": "Fix", "ask": "Ask.", "acceptance_criteria": too_many}),
            json!({"title": "Fix", "ask": "Ask.", "acceptance_criteria": ["  "]}),
        ];
        for item in cases {
            let text = propose(&[("work_item", item.clone())]);
            assert_eq!(
                parse(&block(&text)),
                Err(BlockError::InvalidField("work_item")),
                "{item}"
            );
        }
    }

    #[test]
    fn task_propose_refuses_dependencies_that_are_not_task_ids_repeated_or_too_many() {
        let too_many: Vec<String> = (0..257).map(|n| format!("task-{n}")).collect();
        let cases = [
            json!([""]),
            json!(["task 1"]),
            json!(["t".repeat(129)]),
            json!(["task-1", "task-1"]),
            json!(too_many),
        ];
        for dependencies in cases {
            let text = propose(&[("dependencies", dependencies.clone())]);
            assert_eq!(
                parse(&block(&text)),
                Err(BlockError::InvalidField("dependencies")),
                "{dependencies}"
            );
        }
    }

    #[test]
    fn task_propose_accepts_dependency_lists_and_ids_at_their_limits() {
        let most: Vec<String> = (0..256).map(|n| format!("task-{n}")).collect();
        for dependencies in [json!(most), json!(["t".repeat(128)])] {
            let text = propose(&[("dependencies", dependencies)]);
            assert!(parse(&block(&text)).is_ok());
        }
    }

    #[test]
    fn task_propose_accepts_dependencies_exactly_when_each_is_a_task_id_and_none_repeats() {
        let mut state = 0xD1B5_4A32_D192_ED03_u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let alphabet: Vec<char> = "ab9-_ \t\u{e9}".chars().collect();
        let (mut accepted, mut refused) = (0, 0);
        for _ in 0..2_000 {
            let count = (next() % 4) as usize;
            let dependencies: Vec<String> = (0..count)
                .map(|_| {
                    let length = if next() % 2 == 0 {
                        next() % 4
                    } else {
                        next() % 140
                    };
                    (0..length)
                        .map(|_| alphabet[(next() % alphabet.len() as u64) as usize])
                        .collect()
                })
                .collect();
            let each_is_an_id = dependencies.iter().all(|id| {
                !id.is_empty()
                    && id.chars().count() <= 128
                    && id.chars().all(|c| c.is_ascii_graphic())
            });
            let distinct = dependencies
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len();
            let expected = each_is_an_id && distinct == dependencies.len();
            let text = propose(&[("dependencies", json!(dependencies))]);
            let parsed = parse(&block(&text)).is_ok();
            assert_eq!(parsed, expected, "{dependencies:?}");
            if parsed {
                accepted += 1;
            } else {
                refused += 1;
            }
        }
        assert!(
            accepted > 0 && refused > 0,
            "{accepted} accepted, {refused} refused"
        );
    }

    #[test]
    fn task_propose_limits_retries_and_repairs_to_zero_through_ten() {
        for field in ["max_retries", "max_repairs"] {
            for count in [0, 10] {
                let text = propose(&[(field, json!(count))]);
                assert!(parse(&block(&text)).is_ok(), "{field} {count}");
            }
            let too_many = propose(&[(field, json!(11))]);
            assert_eq!(
                parse(&block(&too_many)),
                Err(BlockError::InvalidField(field)),
                "{field}"
            );
            assert!(
                parse(&block(&propose(&[(field, json!(-1))]))).is_err(),
                "{field}"
            );
        }
    }

    #[test]
    fn task_propose_accepts_a_work_class_name_only_as_lowercase_letters_digits_and_hyphens() {
        for name in ["quick", "code-review-2", &"a".repeat(32)] {
            let text = propose(&[("work_class", json!(name))]);
            assert!(parse(&block(&text)).is_ok(), "{name}");
        }
        for name in [
            "",
            "Quick",
            "a b",
            "quick_x",
            &"a".repeat(33),
            "quick\u{e9}",
        ] {
            let text = propose(&[("work_class", json!(name))]);
            assert_eq!(
                parse(&block(&text)),
                Err(BlockError::InvalidField("work_class")),
                "{name:?}"
            );
        }
    }

    #[test]
    fn task_propose_subject_tells_dependencies_and_parent_apart_only_when_named() {
        let subject_of = |fields: &[(&str, Value)]| {
            let parsed = parse(&block(&propose(fields))).expect("valid block");
            parsed.actions()[0].canonical(None).subject
        };
        let bare = subject_of(&[]);
        let depends_on_one = subject_of(&[("dependencies", json!(["task-1"]))]);
        let depends_on_two = subject_of(&[("dependencies", json!(["task-2"]))]);
        let child_of_one = subject_of(&[("parent_id", json!("task-1"))]);
        assert_ne!(bare, depends_on_one);
        assert_ne!(depends_on_one, depends_on_two);
        assert_ne!(bare, child_of_one);
        assert_eq!(bare, subject_of(&[("permission", json!("full"))]));
        assert_eq!(bare, subject_of(&[("max_retries", json!(3))]));
    }

    #[test]
    fn task_propose_subject_tells_a_model_from_an_effort_with_the_same_text() {
        let subject_of = |fields: &[(&str, Value)]| {
            let parsed = parse(&block(&propose(fields))).expect("valid block");
            parsed.actions()[0].canonical(None).subject
        };
        let agent = ("agent", json!("github-copilot"));
        let bare = subject_of(std::slice::from_ref(&agent));
        let model = subject_of(&[agent.clone(), ("model", json!("high"))]);
        let effort = subject_of(&[agent.clone(), ("effort", json!("high"))]);
        assert_ne!(bare, model);
        assert_ne!(bare, effort);
        assert_ne!(model, effort);
    }

    #[test]
    fn task_propose_refuses_both_workstream_id_and_ref_and_an_objective_with_a_ref() {
        let with_create = |fields: &[(&str, Value)]| format!("{CREATE},{}", propose(fields));
        let both = with_create(&[
            ("workstream_id", json!("ws-1")),
            ("workstream_ref", json!("a")),
        ]);
        assert_eq!(parse(&block(&both)), Err(BlockError::BadReference));

        let objective_with_ref = with_create(&[
            ("workstream_ref", json!("a")),
            ("objective_id", json!("obj-1")),
        ]);
        assert_eq!(
            parse(&block(&objective_with_ref)),
            Err(BlockError::InvalidField("objective_id"))
        );
        let objective_alone = propose(&[("objective_id", json!("obj-1"))]);
        assert_eq!(
            parse(&block(&objective_alone)),
            Err(BlockError::InvalidField("objective_id"))
        );

        let bad_workstream = propose(&[("workstream_id", json!("ws 1"))]);
        assert_eq!(
            parse(&block(&bad_workstream)),
            Err(BlockError::InvalidField("workstream_id"))
        );
        let bad_objective = propose(&[
            ("workstream_id", json!("ws-1")),
            ("objective_id", json!("obj 1")),
        ]);
        assert_eq!(
            parse(&block(&bad_objective)),
            Err(BlockError::InvalidField("objective_id"))
        );
        let linked = propose(&[
            ("workstream_id", json!("ws-1")),
            ("objective_id", json!("obj-1")),
        ]);
        assert!(parse(&block(&linked)).is_ok());
    }

    #[test]
    fn task_propose_may_name_a_workstream_create_ref_and_becomes_its_dependent() {
        let by_ref = propose(&[("workstream_ref", json!("a"))]);
        let parsed = parse(&block(&format!("{CREATE},{by_ref}"))).expect("valid block");
        assert_eq!(parsed.parent(0), None);
        assert_eq!(parsed.parent(1), Some(0));

        let action = &parsed.actions()[1];
        let first = action.canonical(Some("proposal-1"));
        let second = action.canonical(Some("proposal-2"));
        assert!(first.json.contains(r#""workstream_ref":"proposal-1""#));
        assert_ne!(first.digest, second.digest);
        // The workstream is part of the subject, so another create is another subject.
        assert_ne!(first.subject, second.subject);

        let unlinked = parse(&block(PROPOSE)).expect("valid block");
        assert_eq!(unlinked.parent(0), None);

        let forward = format!("{by_ref},{CREATE}");
        assert_eq!(parse(&block(&forward)), Err(BlockError::BadReference));
        let unknown = propose(&[("workstream_ref", json!("zz"))]);
        assert_eq!(
            parse(&block(&format!("{CREATE},{unknown}"))),
            Err(BlockError::BadReference)
        );
        assert_eq!(parse(&block(&by_ref)), Err(BlockError::BadReference));
    }

    #[test]
    fn coordinator_route_names_a_workstream_by_id_or_by_an_earlier_create_ref() {
        let by_id =
            r#"{"kind":"coordinator.route","workstream_id":"ws-1","work":"Fix the build."}"#;
        assert!(parse(&block(by_id)).is_ok());

        let by_ref = r#"{"kind":"coordinator.route","workstream_ref":"a","work":"Fix the build."}"#;
        let parsed = parse(&block(&format!("{CREATE},{by_ref}"))).expect("valid block");
        assert_eq!(parsed.parent(0), None);
        assert_eq!(parsed.parent(1), Some(0));
        let first = parsed.actions()[1].canonical(Some("proposal-1"));
        assert!(
            first.json.contains(r#""workstream_ref":"proposal-1""#),
            "{}",
            first.json
        );
        assert!(first
            .subject
            .starts_with("coordinator.route:workstream:proposal-1:"));

        let forward = format!("{by_ref},{CREATE}");
        assert_eq!(parse(&block(&forward)), Err(BlockError::BadReference));
        let unknown = by_ref.replace(r#""a""#, r#""zz""#);
        assert_eq!(
            parse(&block(&format!("{CREATE},{unknown}"))),
            Err(BlockError::BadReference)
        );
        let both = r#"{"kind":"coordinator.route","workstream_id":"ws-1","workstream_ref":"a","work":"Fix the build."}"#;
        assert_eq!(
            parse(&block(&format!("{CREATE},{both}"))),
            Err(BlockError::InvalidField("workstream"))
        );
        let neither = r#"{"kind":"coordinator.route","work":"Fix the build."}"#;
        assert_eq!(
            parse(&block(neither)),
            Err(BlockError::InvalidField("workstream"))
        );
    }

    #[test]
    fn a_route_naming_a_repository_refuses_the_whole_block_as_malformed() {
        let route =
            r#"{"kind":"coordinator.route","project":"p-3fa9c1d2","work":"Fix the build."}"#;
        assert_eq!(parse(&block(route)), Err(BlockError::Malformed));
    }

    #[test]
    fn task_cancel_retry_and_link_reject_unknown_fields_and_bad_ids() {
        let parsed = parse(&block(&format!("{CANCEL},{RETRY},{LINK}"))).expect("valid block");
        let [cancel, retry, link] = parsed.actions() else {
            panic!("expected three actions");
        };
        assert_eq!(cancel.target_task(), Some("task-1"));
        assert_eq!(retry.target_task(), Some("task-1"));
        // A linked task belongs to no workstream yet, so there is no target to check.
        assert_eq!(link.target_task(), None);
        assert_eq!(link.linked_workstream(), Some("ws-1"));
        assert_eq!(link.linked_objective(), None);
        assert_eq!(cancel.linked_workstream(), None);
        assert_eq!(
            cancel.canonical(None).json,
            r#"{"kind":"task.cancel","task_id":"task-1"}"#
        );
        assert_eq!(
            retry.canonical(None).json,
            r#"{"kind":"task.retry","task_id":"task-1"}"#
        );
        assert_eq!(
            link.canonical(None).json,
            r#"{"kind":"workstream.link_task","task_id":"task-1","workstream_id":"ws-1"}"#
        );

        for text in [CANCEL, RETRY, LINK, PROPOSE] {
            let extra = text.replace('}', r#","force":true}"#);
            assert_eq!(parse(&block(&extra)), Err(BlockError::Malformed), "{extra}");
        }
        // A proposal never carries autonomy or verification: the envelope fixes both.
        for field in ["autonomy", "verification", "model_selection"] {
            let text = propose(&[(field, json!("x"))]);
            assert_eq!(parse(&block(&text)), Err(BlockError::Malformed), "{field}");
        }

        let missing = [
            r#"{"kind":"task.cancel"}"#,
            r#"{"kind":"task.retry"}"#,
            r#"{"kind":"workstream.link_task","task_id":"task-1"}"#,
            r#"{"kind":"workstream.link_task","workstream_id":"ws-1"}"#,
        ];
        for text in missing {
            assert_eq!(parse(&block(text)), Err(BlockError::Malformed), "{text}");
        }

        for bad in ["", "task 1", "t\u{e9}che", &"t".repeat(129)] {
            for kind in ["task.cancel", "task.retry"] {
                let text = json!({"kind": kind, "task_id": bad}).to_string();
                assert_eq!(
                    parse(&block(&text)),
                    Err(BlockError::InvalidField("task_id")),
                    "{kind} {bad:.20?}"
                );
            }
            let text =
                json!({"kind": "workstream.link_task", "workstream_id": "ws-1", "task_id": bad})
                    .to_string();
            assert_eq!(
                parse(&block(&text)),
                Err(BlockError::InvalidField("task_id")),
                "link {bad:.20?}"
            );
        }
        let bad_workstream =
            r#"{"kind":"workstream.link_task","workstream_id":"ws 1","task_id":"task-1"}"#;
        assert_eq!(
            parse(&block(bad_workstream)),
            Err(BlockError::InvalidField("workstream_id"))
        );
        let bad_objective = r#"{"kind":"workstream.link_task","workstream_id":"ws-1","task_id":"task-1","objective_id":"obj 1"}"#;
        assert_eq!(
            parse(&block(bad_objective)),
            Err(BlockError::InvalidField("objective_id"))
        );
        let objective = r#"{"kind":"workstream.link_task","workstream_id":"ws-1","task_id":"task-1","objective_id":"obj-1"}"#;
        let parsed = parse(&block(objective)).expect("valid block");
        assert_eq!(parsed.actions()[0].linked_objective(), Some("obj-1"));
    }

    #[test]
    fn in_a_workstream_conversation_propose_and_link_must_name_that_workstream() {
        let scope = BlockScope::Workstream("ws-1");
        let refused = [
            PROPOSE.to_owned(),
            propose(&[("workstream_id", json!("ws-2"))]),
            LINK.replace("ws-1", "ws-2"),
        ];
        for action in refused {
            assert_eq!(
                sole_refusal(&block(&action), scope),
                Err(BlockError::OutOfScope),
                "{action}"
            );
        }
        // A create under another workstream is refused, and the task that names it goes with it.
        let foreign_create = r#"{"kind":"workstream.create","ref":"a","title":"Post-MVP work","repositories":["p-3fa9c1d2"],"parent_workstream_id":"ws-2"}"#;
        let cascade = parse_block(
            &block(&format!(
                "{foreign_create},{}",
                propose(&[("workstream_ref", json!("a"))])
            )),
            scope,
        )
        .unwrap();
        assert_eq!(
            cascade
                .rejections()
                .iter()
                .map(|r| (r.index, r.error))
                .collect::<Vec<_>>(),
            [(0, BlockError::OutOfScope), (1, BlockError::BadReference),]
        );
        let allowed = [
            propose(&[("workstream_id", json!("ws-1"))]),
            propose(&[
                ("workstream_id", json!("ws-1")),
                ("objective_id", json!("obj-1")),
            ]),
            LINK.to_owned(),
            // The owning workstream of a cancelled or retried task is checked against the store.
            CANCEL.to_owned(),
            RETRY.to_owned(),
        ];
        for action in allowed {
            assert!(parse_block(&block(&action), scope).is_ok(), "{action}");
        }
        let global = [
            PROPOSE.to_owned(),
            propose(&[("workstream_id", json!("ws-2"))]),
            CANCEL.to_owned(),
            RETRY.to_owned(),
            LINK.replace("ws-1", "ws-2"),
        ];
        for action in global {
            assert!(parse(&block(&action)).is_ok(), "{action}");
        }
    }

    #[test]
    fn a_task_subject_supersedes_only_the_same_kind_and_target() {
        let canonical_of = |text: &str| {
            let parsed = parse(&block(text)).expect("valid block");
            parsed.actions()[0].canonical(None)
        };
        let base = canonical_of(PROPOSE);
        // Normalized objective, agent and workstream (none here), each ended by NUL.
        let hashed_subject = hex(&Sha256::digest(
            b"add unit tests for the retry module.\0codex\0\0",
        ));
        assert_eq!(base.subject, format!("p-3fa9c1d2/{hashed_subject}"));
        assert!(base.subject.len() <= 512);

        // Same project and objective text up to case and spacing: same subject. A
        // different delivery changes the digest, so the newer proposal supersedes.
        let respaced = canonical_of(&propose(&[(
            "objective",
            json!("  ADD unit   tests for\nthe retry module. "),
        )]));
        let report = canonical_of(&propose(&[("delivery", json!("ReportOnly"))]));
        assert_eq!(respaced.subject, base.subject);
        assert_eq!(report.subject, base.subject);
        assert_ne!(report.digest, base.digest);

        let other_objective = canonical_of(&propose(&[("objective", json!("Fix the parser."))]));
        let other_project = canonical_of(&propose(&[("project", json!("p-00000000"))]));
        assert_ne!(other_objective.subject, base.subject);
        assert_ne!(other_project.subject, base.subject);

        // Cancel, retry and link subjects are the task id; the store keys on the kind too.
        let cancel = canonical_of(CANCEL);
        assert_eq!(cancel.subject, "task-1");
        assert_eq!(canonical_of(RETRY).subject, "task-1");
        assert_eq!(canonical_of(LINK).subject, "task-1");
        assert_eq!(
            canonical_of(&LINK.replace("ws-1", "ws-2")).subject,
            "task-1"
        );
        assert_ne!(
            canonical_of(&CANCEL.replace("task-1", "task-2")).subject,
            cancel.subject
        );
        assert_ne!(cancel.json, canonical_of(RETRY).json);
    }

    #[test]
    fn the_same_objective_for_two_agents_or_two_workstreams_is_two_subjects() {
        let canonical_of = |text: &str| {
            let parsed = parse(&block(text)).expect("valid block");
            parsed.actions()[0].canonical(None)
        };
        let base = canonical_of(PROPOSE);
        let other_agent = canonical_of(&propose(&[("agent", json!("claude-code"))]));
        let first = canonical_of(&propose(&[("workstream_id", json!("ws-1"))]));
        let second = canonical_of(&propose(&[("workstream_id", json!("ws-2"))]));
        let subjects = [&base, &other_agent, &first, &second].map(|canonical| &canonical.subject);
        for (index, subject) in subjects.iter().enumerate() {
            assert!(subject.len() <= 512);
            assert!(subjects[index + 1..].iter().all(|other| other != subject));
        }

        // A ref stands for the proposal that creates the workstream, so two creates
        // are two workstreams even when the ref and the objective are the same.
        let by_ref = propose(&[("workstream_ref", json!("a"))]);
        let parsed = parse(&block(&format!("{CREATE},{by_ref}"))).expect("valid block");
        let in_first_create = parsed.actions()[1].canonical(Some("proposal-1"));
        let in_second_create = parsed.actions()[1].canonical(Some("proposal-2"));
        assert_ne!(in_first_create.subject, in_second_create.subject);
        assert_ne!(in_first_create.subject, base.subject);
    }

    #[test]
    fn a_checked_block_denies_only_a_pull_request_task_propose() {
        let pull_request = propose(&[("delivery", json!("PullRequest"))]);
        let text = block(&format!("{CREATE},{PROPOSE_LOCAL},{pull_request},{CANCEL}"));
        let parsed = parse(&text).expect("valid block");
        assert!((0..4).all(|index| parsed.denial(index).is_none()));

        let checked = parsed.clone().checked(&chat_task_envelope());
        assert_eq!(checked.actions(), parsed.actions());
        assert_eq!(checked.parent(1), parsed.parent(1));
        let denials: Vec<_> = (0..5).map(|index| checked.denial(index)).collect();
        assert_eq!(denials, [None, None, Some(Denial::Delivery), None, None]);
    }

    #[test]
    fn checked_with_lets_the_caller_choose_each_actions_refusal() {
        let text = block(&format!("{CREATE},{PROPOSE},{CANCEL}"));
        let parsed = parse(&text).expect("valid block");
        // Refuse every task.propose with the verification key and leave the others alone.
        let refused = parsed.clone().checked_with(|action| match action {
            Action::TaskPropose(_) => Some(Denial::Verification),
            _ => None,
        });
        let denials: Vec<_> = (0..4).map(|index| refused.denial(index)).collect();
        assert_eq!(denials, [None, Some(Denial::Verification), None, None]);
        assert_eq!(refused.actions(), parsed.actions());
        // A check that refuses nothing leaves the block as if it was never checked.
        let allowed = parsed.clone().checked_with(|_| None);
        assert!((0..4).all(|index| allowed.denial(index).is_none()));
        // `checked` is `checked_with` over the fixed envelope.
        let by_envelope = parsed.clone().checked(&chat_task_envelope());
        let same = parsed.checked_with(|action| match action {
            Action::TaskPropose(propose) => check_task(propose, &chat_task_envelope()).err(),
            _ => None,
        });
        assert_eq!(
            (0..4)
                .map(|index| by_envelope.denial(index))
                .collect::<Vec<_>>(),
            (0..4).map(|index| same.denial(index)).collect::<Vec<_>>()
        );
    }

    #[test]
    fn the_objective_rule_refuses_the_same_characters_as_the_contract_check() {
        let Action::TaskPropose(base) =
            parse(&block(PROPOSE)).expect("valid block").actions()[0].clone()
        else {
            panic!("expected a task.propose action");
        };
        let envelope = chat_task_envelope();
        for c in (0..=0xFFFF).filter_map(char::from_u32) {
            let action = ProposeTask {
                execution_target: Some(ExecutionTarget::Local),
                objective: format!("a{c}b"),
                ..(*base).clone()
            };
            let verdict = validate_proposal(&task_proposal(&action, &envelope), &envelope);
            // Apart from the invisible characters, which the contract accepts and the
            // rule refuses, the two refuse the same characters.
            assert_eq!(
                matches!(verdict, Validation::Invalid(_)),
                is_disallowed_objective_char(c) && !is_invisible(c),
                "{c:?}"
            );
        }
    }

    #[test]
    fn a_task_objective_with_an_invisible_character_is_refused() {
        // Representatives of every group the conversation transcript's `sanitize`
        // strips, so the card never shows text the task agent reads differently: the
        // controls, the bidirectional marks and isolates, and the characters that
        // render as nothing (soft hyphen, zero-width space, word joiner and invisible
        // operators, line and paragraph separators, byte-order mark, tag block).
        let refused = [
            ("escape", '\u{1b}'),
            ("delete", '\u{7f}'),
            ("next line", '\u{85}'),
            ("soft hyphen", '\u{ad}'),
            ("Arabic letter mark", '\u{61c}'),
            ("zero-width space", '\u{200b}'),
            ("left-to-right mark", '\u{200e}'),
            ("right-to-left mark", '\u{200f}'),
            ("line separator", '\u{2028}'),
            ("paragraph separator", '\u{2029}'),
            ("right-to-left override", '\u{202e}'),
            ("word joiner", '\u{2060}'),
            ("invisible times", '\u{2062}'),
            ("invisible plus", '\u{2064}'),
            ("left-to-right isolate", '\u{2066}'),
            ("pop directional isolate", '\u{2069}'),
            ("byte-order mark", '\u{feff}'),
            ("tag block start", '\u{e0000}'),
            ("tag letter", '\u{e0041}'),
            ("tag block end", '\u{e007f}'),
        ];
        for (name, c) in refused {
            let text = propose(&[(
                "objective",
                json!(format!("Add tests{c}for the retry module.")),
            )]);
            assert_eq!(
                parse(&block(&text)),
                Err(BlockError::InvalidField("objective")),
                "{name}: {c:?}"
            );
        }

        // The joiners that emoji sequences and several scripts need stay allowed.
        for c in ['\u{200c}', '\u{200d}'] {
            let text = propose(&[(
                "objective",
                json!(format!("Add tests{c}for the retry module.")),
            )]);
            assert!(parse(&block(&text)).is_ok(), "{c:?}");
        }
    }

    const REVISE: &str =
        r#"{"kind":"task.revise","task_id":"task-1","added_intent":"Also cover the error path."}"#;
    const REMOVE: &str = r#"{"kind":"project.remove","project":"p-3fa9c1d2"}"#;
    const HOLD: &str = r#"{"kind":"decision.hold","task_id":"task-1","until":"2026-12-01"}"#;

    #[test]
    fn the_never_grantable_list_is_exactly_the_reviewed_set() {
        // Changing this list changes what runs without a per-action approval. A change to the
        // constant fails here until a person edits this pin in the same diff. `task.discard` joined
        // in DPES-1105 part 4: discarding work must never be covered by a standing grant. The queue
        // operations that stop or drop work joined in DPES-940.
        assert_eq!(
            NEVER_GRANTABLE,
            [
                "project.remove",
                "task.cancel",
                "task.revise",
                "task.discard",
                "task.cancel_open",
                "task.interrupt",
                "workstream.remove_task"
            ]
        );
        assert!(!ActionKind::TaskDiscard.is_grantable());
        assert!(!ActionKind::ProjectRemove.is_grantable());
        assert!(!ActionKind::TaskCancel.is_grantable());
        assert!(!ActionKind::TaskRevise.is_grantable());
        // `delivery.merge` parses and is grantable only through a merge grant, whose rules
        // (alone, one project, confirmed) `GrantTerms::validate` holds.
        assert_eq!(
            ActionKind::parse("delivery.merge"),
            Some(ActionKind::DeliveryMerge)
        );
        assert!(ActionKind::DeliveryMerge.is_grantable());
    }

    #[test]
    fn every_action_kind_is_grantable_or_never_grantable() {
        for kind in ActionKind::ALL {
            assert_eq!(
                kind.is_grantable(),
                !NEVER_GRANTABLE.contains(&kind.as_str()),
                "{kind:?}"
            );
        }
        for name in NEVER_GRANTABLE {
            // A listed kind that parses is never grantable.
            if let Some(kind) = ActionKind::parse(name) {
                assert!(!kind.is_grantable(), "{name}");
            }
        }
        assert!(ActionKind::DecisionHold.is_grantable());
    }

    #[test]
    fn a_task_propose_without_promote_from_keeps_its_old_digest() {
        let parsed = parse(&block(PROPOSE)).expect("valid block");
        let canonical = parsed.actions()[0].canonical(None);
        // The canonical form Phase 2 stored: no `promote_from` key.
        let old_json = r#"{"agent":"codex","delivery":"LocalReview","kind":"task.propose","objective":"Add unit tests for the retry module.","project":"p-3fa9c1d2","task_kind":"Implement"}"#;
        assert_eq!(canonical.json, old_json);
        let old_digest = ParameterDigest::from_sha256(Sha256::digest(old_json.as_bytes()).into());
        assert_eq!(canonical.digest, old_digest);

        let promoted = propose(&[("promote_from", json!("task-9"))]);
        let parsed = parse(&block(&promoted)).expect("valid block");
        let promoted = parsed.actions()[0].canonical(None);
        assert!(promoted.json.contains(r#""promote_from":"task-9""#));
        assert_ne!(promoted.digest, old_digest);
        assert_eq!(promoted.subject, canonical.subject);
    }

    #[test]
    fn promote_from_must_be_a_task_id() {
        for bad in ["", "task 9", &"t".repeat(129)] {
            let text = propose(&[("promote_from", json!(bad))]);
            assert_eq!(
                parse(&block(&text)),
                Err(BlockError::InvalidField("promote_from")),
                "{bad:.20?}"
            );
        }
    }

    #[test]
    fn the_new_kinds_parse_once_with_canonical_json_and_subjects() {
        let parsed = parse(&block(&format!("{REVISE},{REMOVE},{HOLD}"))).expect("valid block");
        let [revise, remove, hold] = parsed.actions() else {
            panic!("expected three actions");
        };
        assert_eq!(revise.kind(), ActionKind::TaskRevise);
        assert_eq!(remove.kind(), ActionKind::ProjectRemove);
        assert_eq!(hold.kind(), ActionKind::DecisionHold);
        assert_eq!(
            revise.canonical(None).json,
            r#"{"added_intent":"Also cover the error path.","kind":"task.revise","task_id":"task-1"}"#
        );
        assert_eq!(
            remove.canonical(None).json,
            r#"{"kind":"project.remove","project":"p-3fa9c1d2"}"#
        );
        assert_eq!(
            hold.canonical(None).json,
            r#"{"kind":"decision.hold","task_id":"task-1","until":"2026-12-01"}"#
        );
        assert_eq!(revise.canonical(None).subject, "task.revise:task-1");
        assert_eq!(remove.canonical(None).subject, "project.remove:p-3fa9c1d2");
        assert_eq!(hold.canonical(None).subject, "decision.hold:task-1");
        assert_eq!(revise.target_task(), Some("task-1"));
        assert_eq!(hold.target_task(), Some("task-1"));
        assert_eq!(remove.target_task(), None);
        assert_ne!(
            hold.canonical(None).digest,
            parse(&block(&HOLD.replace("2026-12-01", "2026-12-02")))
                .expect("valid block")
                .actions()[0]
                .canonical(None)
                .digest
        );
    }

    const MERGE_HEAD: &str = "0123456789abcdef0123456789abcdef01234567";

    fn merge_text(extra: &[(&str, Value)]) -> String {
        let mut value = json!({
            "kind": "delivery.merge",
            "task_id": "task-1",
            "pr_number": 42,
            "head_sha": MERGE_HEAD,
        });
        for (name, field) in extra {
            value[*name] = field.clone();
        }
        value.to_string()
    }

    #[test]
    fn a_delivery_merge_parses_with_canonical_json_a_subject_and_a_bound_digest() {
        let parsed = parse(&block(&merge_text(&[]))).expect("valid block");
        let merge = &parsed.actions()[0];
        assert_eq!(merge.kind(), ActionKind::DeliveryMerge);
        assert_eq!(
            merge.canonical(None).json,
            format!(
                r#"{{"head_sha":"{MERGE_HEAD}","kind":"delivery.merge","pr_number":42,"task_id":"task-1"}}"#
            )
        );
        assert_eq!(merge.canonical(None).subject, "delivery.merge:task-1:42");
        assert_eq!(merge.target_task(), Some("task-1"));
        // The head commit, the number, the task and the method each change the digest.
        let digest = |extra: &[(&str, Value)]| {
            parse(&block(&merge_text(extra)))
                .expect("valid block")
                .actions()[0]
                .canonical(None)
                .digest
        };
        let base = digest(&[]);
        let moved = "f".repeat(40);
        for other in [
            digest(&[("head_sha", json!(moved))]),
            digest(&[("pr_number", json!(43))]),
            digest(&[("task_id", json!("task-2"))]),
            digest(&[("method", json!("rebase"))]),
        ] {
            assert_ne!(base, other);
        }
        assert_eq!(base, digest(&[]));
    }

    #[test]
    fn landing_a_merge_without_a_method_gets_the_resolved_one_in_its_digest() {
        let canonical = |text: &str, resolved: Option<MergeMethod>| {
            parse(&block(text))
                .expect("valid block")
                .with_merge_methods(|_| resolved)
                .actions()[0]
                .canonical(None)
        };
        let bare = merge_text(&[]);

        let squash = canonical(&bare, Some(MergeMethod::Squash));
        let rebase = canonical(&bare, Some(MergeMethod::Rebase));

        assert!(
            squash.json.contains(r#""method":"squash""#),
            "{}",
            squash.json
        );
        assert_ne!(squash.digest, rebase.digest);
        // The filled-in method is the same as one written by the model.
        let written = merge_text(&[("method", json!("squash"))]);
        assert_eq!(squash, canonical(&written, None));
        // A method the model wrote is never replaced, and nothing resolved leaves it absent.
        assert_eq!(squash, canonical(&written, Some(MergeMethod::Rebase)));
        assert!(!canonical(&bare, None).json.contains("method"));
    }

    #[test]
    fn a_task_for_an_in_place_project_gets_report_only_delivery_in_its_digest() {
        let canonical = |text: &str, in_place: bool| {
            parse(&block(text))
                .expect("valid block")
                .with_in_place_delivery(|code| in_place && code == "p-3fa9c1d2")
                .actions()[0]
                .canonical(None)
        };
        let bare = propose(&[]);
        let moved = canonical(&bare, true);
        assert!(
            moved.json.contains(r#""delivery":"ReportOnly""#),
            "{}",
            moved.json
        );
        // The same as a proposal that asked for it.
        let asked = propose(&[("delivery", json!("ReportOnly"))]);
        assert_eq!(moved, canonical(&asked, false));
        // Another project, or one not in place, keeps what the model wrote.
        assert!(canonical(&bare, false).json.contains("LocalReview"));
        let other = propose(&[("project", json!("p-00000000"))]);
        assert!(canonical(&other, true).json.contains("LocalReview"));
    }

    #[test]
    fn a_delivery_merge_refuses_a_bad_head_number_task_or_method() {
        let upper = MERGE_HEAD.to_uppercase();
        let short = &MERGE_HEAD[..39];
        let long = format!("{MERGE_HEAD}0");
        let bad_sha = [
            upper.as_str(),
            short,
            long.as_str(),
            "",
            "abc1234",
            "g".repeat(40).as_str(),
        ]
        .map(str::to_owned);
        for sha in bad_sha {
            let text = merge_text(&[("head_sha", json!(sha))]);
            assert_eq!(
                parse(&block(&text)),
                Err(BlockError::InvalidField("head_sha")),
                "{sha}"
            );
        }
        for number in [0_u64, 1_000_000, u64::MAX] {
            let text = merge_text(&[("pr_number", json!(number))]);
            assert_eq!(
                parse(&block(&text)),
                Err(BlockError::InvalidField("pr_number")),
                "{number}"
            );
        }
        for number in [1_u64, 999_999] {
            assert!(parse(&block(&merge_text(&[("pr_number", json!(number))]))).is_ok());
        }
        for task in ["", "task 1"] {
            let text = merge_text(&[("task_id", json!(task))]);
            assert_eq!(
                parse(&block(&text)),
                Err(BlockError::InvalidField("task_id")),
                "{task}"
            );
        }
        for method in ["", "Squash", "fast-forward", "admin"] {
            let text = merge_text(&[("method", json!(method))]);
            assert_eq!(
                parse(&block(&text)),
                Err(BlockError::InvalidField("method")),
                "{method}"
            );
        }
        for method in ["merge", "squash", "rebase"] {
            assert!(parse(&block(&merge_text(&[("method", json!(method))]))).is_ok());
        }
    }

    #[test]
    fn a_delivery_merge_rejects_unknown_and_missing_fields_and_stays_in_a_workstream_scope() {
        for text in [
            merge_text(&[("force", json!(true))]),
            merge_text(&[("admin", json!(true))]),
            merge_text(&[("auto", json!(true))]),
            r#"{"kind":"delivery.merge","task_id":"task-1","pr_number":42}"#.to_owned(),
            format!(r#"{{"kind":"delivery.merge","pr_number":42,"head_sha":"{MERGE_HEAD}"}}"#),
            format!(r#"{{"kind":"delivery.merge","task_id":"task-1","head_sha":"{MERGE_HEAD}"}}"#),
        ] {
            assert_eq!(parse(&block(&text)), Err(BlockError::Malformed), "{text}");
        }
        // The owning workstream of the task is checked against the store, so the parser passes it.
        let scope = BlockScope::Workstream("ws-1");
        assert!(parse_block(&block(&merge_text(&[])), scope).is_ok());
    }

    #[test]
    fn the_new_kinds_reject_unknown_and_missing_fields() {
        for text in [REVISE, REMOVE, HOLD] {
            let extra = text.replace('}', r#","force":true}"#);
            assert_eq!(parse(&block(&extra)), Err(BlockError::Malformed), "{extra}");
        }
        for text in [
            r#"{"kind":"task.revise","task_id":"task-1"}"#,
            r#"{"kind":"task.revise","added_intent":"x"}"#,
            r#"{"kind":"project.remove"}"#,
            r#"{"kind":"decision.hold","task_id":"task-1"}"#,
            r#"{"kind":"decision.hold","until":"2026-12-01"}"#,
        ] {
            assert_eq!(parse(&block(text)), Err(BlockError::Malformed), "{text}");
        }
    }

    #[test]
    fn pr_stop_watch_parses_validates_the_pr_number_and_runs_on_its_own() {
        let text = r#"{"kind":"pr.stop_watch","task_id":"task-1","pr_number":42}"#;
        let parsed = parse(&block(text)).unwrap();
        assert!(matches!(
            parsed.actions(),
            [Action::PullRequestStopWatch(stop)] if stop.task_id == "task-1" && stop.pr_number == 42
        ));
        assert_eq!(
            ActionKind::parse("pr.stop_watch"),
            Some(ActionKind::PullRequestStopWatch)
        );
        assert_eq!(ActionKind::PullRequestStopWatch.as_str(), "pr.stop_watch");
        assert_eq!(
            ActionKind::PullRequestStopWatch.authority(),
            ActionAuthority::Autonomous
        );
        for number in [0_u64, 1_000_000, u64::MAX] {
            let text =
                format!(r#"{{"kind":"pr.stop_watch","task_id":"task-1","pr_number":{number}}}"#);
            assert_eq!(
                parse(&block(&text)),
                Err(BlockError::InvalidField("pr_number")),
                "{text}"
            );
        }
        let no_task = r#"{"kind":"pr.stop_watch","task_id":"","pr_number":42}"#;
        assert_eq!(
            parse(&block(no_task)),
            Err(BlockError::InvalidField("task_id"))
        );
        let missing = r#"{"kind":"pr.stop_watch","task_id":"task-1"}"#;
        assert_eq!(parse(&block(missing)), Err(BlockError::Malformed));
        assert!(parse_block(&block(text), BlockScope::Workstream("ws-1")).is_ok());
    }

    #[test]
    fn a_revise_with_a_blank_or_oversize_intent_or_a_bad_task_id_is_refused() {
        let oversize = "x".repeat(MAX_ADDED_INTENT_BYTES + 1);
        for (field, value) in [
            ("added_intent", ""),
            ("added_intent", " \n\t "),
            ("added_intent", oversize.as_str()),
            ("task_id", ""),
            ("task_id", "task 1"),
        ] {
            let text = json!({"kind": "task.revise", "task_id": "task-1", "added_intent": "More.", field: value})
                .to_string();
            assert_eq!(
                parse(&block(&text)),
                Err(BlockError::InvalidField(field)),
                "{field}: {value:.20?}"
            );
        }
        let full = "y".repeat(MAX_ADDED_INTENT_BYTES);
        let text =
            json!({"kind": "task.revise", "task_id": "task-1", "added_intent": full}).to_string();
        assert!(parse(&block(&text)).is_ok());
    }

    #[test]
    fn a_revise_with_an_invisible_character_is_refused() {
        for c in [
            '\u{1b}',
            '\u{7f}',
            '\u{ad}',
            '\u{200b}',
            '\u{202e}',
            '\u{2066}',
            '\u{feff}',
            '\u{e0041}',
        ] {
            let text = json!({
                "kind": "task.revise",
                "task_id": "task-1",
                "added_intent": format!("Also{c}cover it."),
            })
            .to_string();
            assert_eq!(
                parse(&block(&text)),
                Err(BlockError::InvalidField("added_intent")),
                "{c:?}"
            );
        }
        let text = json!({
            "kind": "task.revise",
            "task_id": "task-1",
            "added_intent": "Line one.\n\tLine two.",
        })
        .to_string();
        assert!(parse(&block(&text)).is_ok());
    }

    #[test]
    fn a_remove_names_a_project_code_never_a_path() {
        for bad in [
            "",
            "p-3fa9c1d",
            "P-3FA9C1D2",
            "/Users/someone/repo",
            "../repo",
        ] {
            let text = json!({"kind": "project.remove", "project": bad}).to_string();
            assert_eq!(
                parse(&block(&text)),
                Err(BlockError::InvalidField("project")),
                "{bad}"
            );
        }
    }

    #[test]
    fn a_hold_needs_a_date_shape_and_leaves_the_range_to_the_daemon() {
        for bad in [
            "",
            "2026-1-01",
            "2026/12/01",
            "20261201",
            "2026-12-011",
            "2026-12-0a",
            "tomorrow",
            "2026-12-01T00:00:00Z",
            " 2026-12-01",
        ] {
            let text =
                json!({"kind": "decision.hold", "task_id": "task-1", "until": bad}).to_string();
            assert_eq!(
                parse(&block(&text)),
                Err(BlockError::InvalidField("until")),
                "{bad}"
            );
        }
        // Shape only: a far or past date parses, and a bad task id still refuses.
        for ok in ["1999-01-01", "2999-12-31", "2026-13-45"] {
            let text =
                json!({"kind": "decision.hold", "task_id": "task-1", "until": ok}).to_string();
            assert!(parse(&block(&text)).is_ok(), "{ok}");
        }
        let text =
            json!({"kind": "decision.hold", "task_id": "t 1", "until": "2026-12-01"}).to_string();
        assert_eq!(
            parse(&block(&text)),
            Err(BlockError::InvalidField("task_id"))
        );
    }

    #[test]
    fn decision_ask_parses_with_a_subject_per_key_or_question() {
        let keyed = json!({"kind": "decision.ask", "task_id": "task-1",
            "question": "Use SQLite or Postgres?", "options": ["SQLite", "Postgres"],
            "key": "db-choice"})
        .to_string();
        let parsed = parse(&block(&keyed)).expect("valid block");
        let ask = &parsed.actions()[0];
        assert_eq!(ask.kind(), ActionKind::DecisionAsk);
        assert_eq!(ask.target_task(), Some("task-1"));
        assert_eq!(ask.canonical(None).subject, "decision.ask:task-1:db-choice");
        assert_eq!(
            ask.canonical(None).json,
            r#"{"key":"db-choice","kind":"decision.ask","options":["SQLite","Postgres"],"question":"Use SQLite or Postgres?","task_id":"task-1"}"#
        );
        // Without a key the subject follows the question text, so another question is another card.
        let bare = |question: &str| {
            let text = json!({"kind": "decision.ask", "task_id": "task-1", "question": question})
                .to_string();
            parse(&block(&text)).expect("valid block").actions()[0]
                .canonical(None)
                .subject
        };
        assert_eq!(bare("Ship  it?"), bare("ship it?"));
        assert_ne!(bare("Ship it?"), bare("Hold it?"));
        assert!(!bare("Ship it?").contains("Ship"));
    }

    #[test]
    fn task_message_parses_with_one_subject_per_task_and_refuses_bad_text() {
        let text = json!({"kind": "task.message", "task_id": "task-1",
            "text": "The test database is back; run the suite again."})
        .to_string();
        let parsed = parse(&block(&text)).expect("valid block");
        let message = &parsed.actions()[0];
        assert_eq!(message.kind(), ActionKind::TaskMessage);
        assert_eq!(message.target_task(), Some("task-1"));
        assert_eq!(message.canonical(None).subject, "task.message:task-1");
        for (fields, field) in [
            (json!({"task_id": "t 1", "text": "go"}), "task_id"),
            (json!({"task_id": "task-1", "text": " "}), "text"),
            (json!({"task_id": "task-1", "text": "a\u{202E}b"}), "text"),
            (
                json!({"task_id": "task-1", "text": "x".repeat(4097)}),
                "text",
            ),
        ] {
            let mut action = fields;
            action["kind"] = json!("task.message");
            let text = action.to_string();
            assert_eq!(
                parse(&block(&text)),
                Err(BlockError::InvalidField(field)),
                "{text}"
            );
        }
        let unknown = r#"{"kind":"task.message","task_id":"task-1","text":"go","to":"user"}"#;
        assert!(parse(&block(unknown)).is_err());
    }

    #[test]
    fn memory_set_parses_with_one_subject_per_entry_and_refuses_bad_fields() {
        let text = json!({"kind": "memory.set", "document": "shared", "key": "pr-size",
            "text": "Keep pull requests under 400 changed lines."})
        .to_string();
        let parsed = parse(&block(&text)).expect("valid block");
        let set = &parsed.actions()[0];
        assert_eq!(set.kind(), ActionKind::MemorySet);
        assert_eq!(set.target_task(), None);
        assert_eq!(set.canonical(None).subject, "memory.set:shared:pr-size");
        // A workstream conversation may name any document; which one it may write is a
        // denial the daemon adds, so the agent learns why.
        assert!(parse_block(&block(&text), BlockScope::Workstream("ws-1")).is_ok());
        for (fields, field) in [
            (
                json!({"document": "local", "key": "Bad Key", "text": "x"}),
                "key",
            ),
            (
                json!({"document": "local", "key": "k", "text": " "}),
                "text",
            ),
            (
                json!({"document": "local", "key": "k", "text": "a\nb"}),
                "text",
            ),
            (
                json!({"document": "local", "key": "k", "text": "token ghp_abcdefghijklmnop"}),
                "text",
            ),
            (
                json!({"document": "learnings", "key": "k", "text": "x".repeat(281)}),
                "text",
            ),
        ] {
            let mut action = fields;
            action["kind"] = json!("memory.set");
            let text = action.to_string();
            assert_eq!(
                parse(&block(&text)),
                Err(BlockError::InvalidField(field)),
                "{text}"
            );
        }
        for unknown in [
            r#"{"kind":"memory.set","document":"global","key":"k","text":"x"}"#,
            r#"{"kind":"memory.set","document":"local","key":"k","text":"x","scope":"global"}"#,
        ] {
            assert!(parse(&block(unknown)).is_err(), "{unknown}");
        }
    }

    #[test]
    fn decision_ask_refuses_bad_fields() {
        for (fields, field) in [
            (json!({"task_id": "t 1", "question": "Q?"}), "task_id"),
            (json!({"task_id": "task-1", "question": "  "}), "question"),
            (
                json!({"task_id": "task-1", "question": "Q?", "options": ["a\nb"]}),
                "options",
            ),
            (
                json!({"task_id": "task-1", "question": "Q?", "key": "Not A Slug"}),
                "key",
            ),
        ] {
            let mut action = fields;
            action["kind"] = json!("decision.ask");
            let text = action.to_string();
            assert_eq!(
                parse(&block(&text)),
                Err(BlockError::InvalidField(field)),
                "{text}"
            );
        }
        let unknown = r#"{"kind":"decision.ask","task_id":"task-1","question":"Q?","answer":"A"}"#;
        assert!(parse(&block(unknown)).is_err());
    }

    const BAD_KEY_MEMORY: &str =
        r#"{"kind":"memory.set","document":"local","key":"Bad Key","text":"fine"}"#;

    fn register(path: &str) -> String {
        json!({"kind": "project.register", "path": path}).to_string()
    }

    #[test]
    fn project_register_takes_an_absolute_path_and_refuses_the_rest() {
        let ok = parse_block(&block(&register("/Users/me/repo")), BlockScope::Global).unwrap();
        assert_eq!(ok.actions().len(), 1);
        assert_eq!(ok.actions()[0].kind(), ActionKind::ProjectRegister);
        for refused in ["", "repo", "relative/path", "/a\nb", "/a\u{0}b"] {
            assert_eq!(
                sole_refusal(&block(&register(refused)), BlockScope::Global),
                Err(BlockError::InvalidField("path")),
                "{refused:?}"
            );
        }
    }

    #[test]
    fn project_register_path_length_is_bounded_at_the_limit() {
        let at_limit = format!("/{}", "a".repeat(MAX_REGISTER_PATH_BYTES - 1));
        let over = format!("/{}", "a".repeat(MAX_REGISTER_PATH_BYTES));
        assert!(parse(&block(&register(&at_limit))).is_ok());
        assert_eq!(
            sole_refusal(&block(&register(&over)), BlockScope::Global),
            Err(BlockError::InvalidField("path"))
        );
    }

    #[test]
    fn random_paths_are_refused_exactly_when_relative_empty_long_or_control_bearing() {
        let mut state = 0x243F_6A88_85A3_08D3_u64;
        let alphabet: Vec<char> = "abcXYZ019/._- ~\u{1}\t".chars().collect();
        for _ in 0..500 {
            let length = (next_random(&mut state) % 4200) as usize;
            let body: String = (0..length)
                .map(|_| alphabet[(next_random(&mut state) % alphabet.len() as u64) as usize])
                .collect();
            let path = if next_random(&mut state) % 2 == 0 {
                format!("/{body}")
            } else {
                body
            };
            let expected_ok = path.starts_with('/')
                && !path.is_empty()
                && path.len() <= MAX_REGISTER_PATH_BYTES
                && !path.chars().any(char::is_control);
            let result = sole_refusal(&block(&register(&path)), BlockScope::Global);
            assert_eq!(result.is_ok(), expected_ok, "{path:?}");
        }
    }

    #[test]
    fn project_register_is_refused_outside_the_global_conversation() {
        let text = register("/Users/me/repo");
        assert_eq!(
            sole_refusal(&block(&text), BlockScope::Workstream("ws-1")),
            Err(BlockError::OutOfScope)
        );
    }

    #[test]
    fn task_archive_and_discard_name_a_task_id_and_refuse_a_blank_one() {
        for kind in ["task.archive", "task.discard"] {
            let ok = json!({"kind": kind, "task_id": "task-1"}).to_string();
            assert!(parse(&block(&ok)).is_ok(), "{kind}");
            let blank = json!({"kind": kind, "task_id": ""}).to_string();
            assert_eq!(
                sole_refusal(&block(&blank), BlockScope::Global),
                Err(BlockError::InvalidField("task_id")),
                "{kind}"
            );
        }
    }

    #[test]
    fn knowledge_set_names_one_workstream_and_defaults_to_a_reference_document() {
        let text = json!({"kind": "knowledge.set", "workstream_id": "ws-1", "key": "pr-size",
            "title": "PR size", "summary": "Keep pull requests small.",
            "body": "Keep pull requests under 400 changed lines."})
        .to_string();
        let parsed = parse(&block(&text)).expect("valid block");
        let set = &parsed.actions()[0];
        assert_eq!(set.kind(), ActionKind::KnowledgeSet);
        assert_eq!(set.authority(), ActionAuthority::Autonomous);
        let canonical = set.canonical(None);
        assert_eq!(canonical.subject, "knowledge.set:ws-1:reference:pr-size");
        assert!(
            canonical.json.contains(r#""document":"reference""#),
            "{}",
            canonical.json
        );
        assert!(parse_block(&block(&text), BlockScope::Workstream("ws-1")).is_ok());
        assert_eq!(
            sole_refusal(&block(&text), BlockScope::Workstream("ws-2")),
            Err(BlockError::OutOfScope)
        );
    }

    #[test]
    fn an_instructions_document_and_a_knowledge_remove_need_the_users_word() {
        let instructions = json!({"kind": "knowledge.set", "workstream_id": "ws-1",
            "document": "instructions", "key": "standing", "title": "Standing rules",
            "summary": "How every worker runs.", "body": "Run the tests before a pull request."})
        .to_string();
        let parsed = parse(&block(&instructions)).expect("valid block");
        let set = &parsed.actions()[0];
        assert_eq!(set.authority(), ActionAuthority::UserWord);
        assert_eq!(
            set.canonical(None).subject,
            "knowledge.set:ws-1:instructions:standing"
        );
        let remove = json!({"kind": "knowledge.remove", "workstream_id": "ws-1", "key": "pr-size"})
            .to_string();
        let parsed = parse(&block(&remove)).expect("valid block");
        let removal = &parsed.actions()[0];
        assert_eq!(removal.kind(), ActionKind::KnowledgeRemove);
        assert_eq!(removal.authority(), ActionAuthority::UserWord);
        assert_eq!(
            removal.canonical(None).subject,
            "knowledge.remove:ws-1:pr-size"
        );
    }

    #[test]
    fn a_reference_document_runs_on_its_own_only_from_a_user_turn() {
        let reference = json!({"kind": "knowledge.set", "workstream_id": "ws-1", "key": "pr-size",
            "title": "PR size", "summary": "Keep pull requests small.", "body": "Under 400 lines."})
        .to_string();
        let instructions = json!({"kind": "knowledge.set", "workstream_id": "ws-1",
            "document": "instructions", "key": "standing", "title": "Standing rules",
            "summary": "How every worker runs.", "body": "Run the tests."})
        .to_string();
        let reference = parse(&block(&reference)).expect("valid block").actions()[0].clone();
        let instructions = parse(&block(&instructions)).expect("valid block").actions()[0].clone();
        assert_eq!(autonomy_check(&reference, true, 0), Ok(()));
        assert_eq!(
            autonomy_check(&reference, false, 0),
            Err(AutonomyRefusal::NoUserOrigin)
        );
        assert_eq!(
            autonomy_check(&instructions, true, 0),
            Err(AutonomyRefusal::UserWord)
        );
    }

    #[test]
    fn a_knowledge_document_refuses_a_bad_key_a_secret_and_a_hidden_character() {
        let set = |key: &str, title: &str, body: &str| {
            json!({"kind": "knowledge.set", "workstream_id": "ws-1", "key": key,
                "title": title, "summary": "Summary.", "body": body})
            .to_string()
        };
        for (text, field) in [
            (set("Bad Key", "Title", "Body."), "key"),
            (set("ok", "PR\u{200b}size", "Body."), "title"),
            (set("ok", "token ghp_abcdefghijklmnop", "Body."), "title"),
            (set("ok", "Title", "token ghp_abcdefghijklmnop"), "body"),
            (set("ok", "Title", "Line one.\n\u{200b}hidden"), "body"),
        ] {
            assert_eq!(
                sole_refusal(&block(&text), BlockScope::Global),
                Err(BlockError::InvalidField(field)),
                "{field}"
            );
        }
    }

    #[test]
    fn a_knowledge_action_stays_in_its_own_workstream() {
        let set = json!({"kind": "knowledge.set", "workstream_id": "ws-2", "key": "k",
            "title": "t", "summary": "s", "body": "b"})
        .to_string();
        let remove =
            json!({"kind": "knowledge.remove", "workstream_id": "ws-2", "key": "k"}).to_string();
        for text in [&set, &remove] {
            assert_eq!(
                sole_refusal(&block(text), BlockScope::Workstream("ws-1")),
                Err(BlockError::OutOfScope)
            );
            assert!(parse_block(&block(text), BlockScope::Global).is_ok());
        }
    }

    #[test]
    fn a_repository_document_names_a_project_and_no_workstream() {
        let set = json!({"kind": "knowledge.set", "project": "p-3fa9c1d2", "key": "pr-size",
            "title": "PR size", "summary": "Keep pull requests small.",
            "body": "Keep pull requests under 400 changed lines."})
        .to_string();
        let parsed = parse(&block(&set)).expect("valid block");
        let action = &parsed.actions()[0];
        assert_eq!(action.kind(), ActionKind::KnowledgeSet);
        assert_eq!(action.authority(), ActionAuthority::Autonomous);
        assert_eq!(
            action.canonical(None).subject,
            "knowledge.set:project:p-3fa9c1d2:pr-size"
        );
        let remove = json!({"kind": "knowledge.remove", "project": "p-3fa9c1d2", "key": "pr-size"})
            .to_string();
        let parsed = parse(&block(&remove)).expect("valid block");
        let removal = &parsed.actions()[0];
        assert_eq!(removal.authority(), ActionAuthority::UserWord);
        assert_eq!(
            removal.canonical(None).subject,
            "knowledge.remove:project:p-3fa9c1d2:pr-size"
        );
    }

    #[test]
    fn a_repository_document_is_in_scope_for_global_and_a_workstream() {
        let set = json!({"kind": "knowledge.set", "project": "p-3fa9c1d2", "key": "k",
            "title": "t", "summary": "s", "body": "b"})
        .to_string();
        let remove =
            json!({"kind": "knowledge.remove", "project": "p-3fa9c1d2", "key": "k"}).to_string();
        for text in [&set, &remove] {
            assert_eq!(sole_refusal(&block(text), BlockScope::Global), Ok(()));
            assert_eq!(
                sole_refusal(&block(text), BlockScope::Workstream("ws-1")),
                Ok(())
            );
        }
    }

    #[test]
    fn a_repository_document_names_exactly_one_owner_and_a_project_code() {
        let both = json!({"kind": "knowledge.set", "workstream_id": "ws-1",
            "project": "p-3fa9c1d2", "key": "k", "title": "t", "summary": "s", "body": "b"})
        .to_string();
        let neither = json!({"kind": "knowledge.set", "key": "k", "title": "t",
            "summary": "s", "body": "b"})
        .to_string();
        let blank = json!({"kind": "knowledge.set", "project": "", "key": "k", "title": "t",
            "summary": "s", "body": "b"})
        .to_string();
        let remove_both = json!({"kind": "knowledge.remove", "workstream_id": "ws-1",
            "project": "p-3fa9c1d2", "key": "k"})
        .to_string();
        assert_eq!(
            sole_refusal(&block(&both), BlockScope::Global),
            Err(BlockError::InvalidField("project"))
        );
        assert_eq!(
            sole_refusal(&block(&neither), BlockScope::Global),
            Err(BlockError::InvalidField("workstream_id"))
        );
        assert_eq!(
            sole_refusal(&block(&blank), BlockScope::Global),
            Err(BlockError::InvalidField("project"))
        );
        assert_eq!(
            sole_refusal(&block(&remove_both), BlockScope::Global),
            Err(BlockError::InvalidField("project"))
        );
    }

    #[test]
    fn a_repository_refuses_an_instructions_document() {
        let instructions = json!({"kind": "knowledge.set", "project": "p-3fa9c1d2",
            "document": "instructions", "key": "standing", "title": "Standing rules",
            "summary": "How every worker runs.", "body": "Run the tests before a pull request."})
        .to_string();
        assert_eq!(
            sole_refusal(&block(&instructions), BlockScope::Global),
            Err(BlockError::InvalidField("document"))
        );
    }

    #[test]
    fn a_knowledge_set_by_ref_joins_the_workstream_created_earlier_in_the_block() {
        let create = json!({"kind": "workstream.create", "ref": "a", "title": "Docs", "repositories": ["p-3fa9c1d2"]}).to_string();
        let set = json!({"kind": "knowledge.set", "workstream_ref": "a", "key": "k",
            "title": "t", "summary": "s", "body": "b"})
        .to_string();
        let parsed = parse(&block(&format!("{create},{set}"))).expect("valid block");
        assert_eq!(parsed.parent(1), Some(0));
        let orphan = json!({"kind": "knowledge.set", "workstream_ref": "missing", "key": "k",
            "title": "t", "summary": "s", "body": "b"})
        .to_string();
        assert_eq!(
            sole_refusal(&block(&orphan), BlockScope::Global),
            Err(BlockError::BadReference)
        );
    }

    #[test]
    fn a_proposed_body_at_the_limit_parses_even_when_every_byte_is_escaped() {
        let limit = crate::knowledge::MAX_PROPOSED_BODY_BYTES;
        let quotes = |bytes: usize| "\"".repeat(bytes);
        let text = json!({"kind": "knowledge.set", "workstream_id": "ws-1", "key": "quotes",
            "title": quotes(200), "summary": quotes(200), "body": quotes(limit)})
        .to_string();
        let parsed = parse(&block(&text)).expect("a body at the limit parses");
        assert!(parsed.actions()[0].canonical(None).json.len() <= 20 * 1024);
    }

    #[test]
    fn a_proposed_body_one_byte_over_the_limit_refuses_only_its_own_action() {
        let limit = crate::knowledge::MAX_PROPOSED_BODY_BYTES;
        let over = json!({"kind": "knowledge.set", "workstream_id": "ws-1", "key": "over",
            "title": "Over", "summary": "Over.", "body": "\"".repeat(limit + 1)})
        .to_string();
        let small = json!({"kind": "knowledge.set", "workstream_id": "ws-1", "key": "small",
            "title": "Small", "summary": "Small.", "body": "Short."})
        .to_string();
        let parsed = parse_block(&block(&format!("{over},{small}")), BlockScope::Global).unwrap();
        assert_eq!(parsed.rejections().len(), 1);
        assert_eq!(
            parsed.rejections()[0],
            Rejection {
                index: 0,
                kind: ActionKind::KnowledgeSet,
                error: BlockError::InvalidField("body"),
            }
        );
        assert_eq!(parsed.actions().len(), 1);
        assert_eq!(
            parsed.actions()[0].canonical(None).subject,
            "knowledge.set:ws-1:reference:small"
        );
    }

    #[test]
    fn memory_remove_names_a_valid_key_and_refuses_a_bad_one() {
        let ok = json!({"kind": "memory.remove", "document": "local", "key": "ok"}).to_string();
        assert!(parse(&block(&ok)).is_ok());
        let bad =
            json!({"kind": "memory.remove", "document": "local", "key": "Bad Key"}).to_string();
        assert_eq!(
            sole_refusal(&block(&bad), BlockScope::Global),
            Err(BlockError::InvalidField("key"))
        );
    }

    #[test]
    fn unlink_and_prioritize_are_scoped_to_their_own_workstream() {
        let unlink = |ws: &str| {
            json!({"kind": "workstream.unlink_task", "workstream_id": ws, "task_id": "task-1"})
                .to_string()
        };
        let prioritize =
            |ws: &str| json!({"kind": "workstream.prioritize", "workstream_id": ws}).to_string();
        let own = BlockScope::Workstream("ws-1");
        assert!(parse_block(&block(&unlink("ws-1")), own).is_ok());
        assert_eq!(
            sole_refusal(&block(&unlink("ws-2")), own),
            Err(BlockError::OutOfScope)
        );
        assert!(parse_block(&block(&prioritize("ws-1")), own).is_ok());
        assert_eq!(
            sole_refusal(&block(&prioritize("ws-2")), own),
            Err(BlockError::OutOfScope)
        );
        assert!(
            parse(&block(&prioritize("ws-2"))).is_ok(),
            "the global conversation may prioritize any"
        );
    }

    #[test]
    fn a_bad_action_in_a_block_is_rejected_alone_and_the_others_proceed() {
        let parsed = parse_block(
            &block(&format!("{PROPOSE},{BAD_KEY_MEMORY},{CANCEL}")),
            BlockScope::Global,
        )
        .unwrap();
        let kinds: Vec<ActionKind> = parsed.actions().iter().map(Action::kind).collect();
        assert_eq!(kinds, [ActionKind::TaskPropose, ActionKind::TaskCancel]);
        assert_eq!(
            parsed.rejections(),
            [Rejection {
                index: 1,
                kind: ActionKind::MemorySet,
                error: BlockError::InvalidField("key"),
            }]
        );
    }

    #[test]
    fn a_rejected_create_takes_each_action_that_names_its_ref_down_with_it() {
        let bad_create = r#"{"kind":"workstream.create","ref":"a","title":" ","summary":"Work."}"#;
        let parsed = parse_block(
            &block(&format!("{bad_create},{ADD_REF},{PROPOSE}")),
            BlockScope::Global,
        )
        .unwrap();
        let kinds: Vec<ActionKind> = parsed.actions().iter().map(Action::kind).collect();
        assert_eq!(kinds, [ActionKind::TaskPropose]);
        assert_eq!(
            parsed
                .rejections()
                .iter()
                .map(|r| (r.index, r.error))
                .collect::<Vec<_>>(),
            [
                (0, BlockError::InvalidField("title")),
                (1, BlockError::BadReference),
            ]
        );
    }

    #[test]
    fn a_block_where_every_action_is_rejected_keeps_no_action_and_lists_each_reason() {
        let parsed = parse_block(
            &block(&format!("{BAD_KEY_MEMORY},{BAD_KEY_MEMORY}")),
            BlockScope::Global,
        )
        .unwrap();
        assert!(parsed.actions().is_empty());
        assert_eq!(
            parsed
                .rejections()
                .iter()
                .map(|r| r.index)
                .collect::<Vec<_>>(),
            [0, 1]
        );
    }

    #[test]
    fn a_refusal_line_names_the_position_kind_and_code_and_never_the_text() {
        let invalid = Rejection {
            index: 3,
            kind: ActionKind::MemorySet,
            error: BlockError::InvalidField("key"),
        };
        let out_of_scope = Rejection {
            index: 0,
            kind: ActionKind::TaskCancel,
            error: BlockError::OutOfScope,
        };
        assert_eq!(invalid.line(), "action 3 memory.set: invalid_field:key");
        assert_eq!(out_of_scope.line(), "action 0 task.cancel: out_of_scope");
    }

    #[test]
    fn the_archive_unlink_and_prioritize_kinds_run_on_their_own_only_from_a_user_turn() {
        let archive = action(r#"{"kind":"task.archive","task_id":"task-1"}"#);
        let unlink = action(
            r#"{"kind":"workstream.unlink_task","workstream_id":"ws-1","task_id":"task-1"}"#,
        );
        let prioritize = action(r#"{"kind":"workstream.prioritize","workstream_id":"ws-1"}"#);
        for kind_action in [&archive, &unlink, &prioritize] {
            assert_eq!(
                autonomy_check(kind_action, true, 0),
                Ok(()),
                "{:?}",
                kind_action.kind()
            );
            assert_eq!(
                autonomy_check(kind_action, false, 0),
                Err(AutonomyRefusal::NoUserOrigin),
                "{:?}",
                kind_action.kind()
            );
        }
    }

    #[test]
    fn a_block_of_only_valid_actions_has_no_rejections() {
        let parsed =
            parse_block(&block(&format!("{PROPOSE},{CANCEL}")), BlockScope::Global).unwrap();
        assert!(parsed.rejections().is_empty());
    }

    #[test]
    fn scope_is_checked_per_action_in_a_workstream() {
        let objective_add = r#"{"kind":"objective.add","workstream_id":"ws-1","title":"Plan","gates":["Scope approved"]}"#;
        let foreign_create =
            r#"{"kind":"workstream.create","title":"Post-MVP work","repositories":["p-3fa9c1d2"],"parent_workstream_id":"ws-2"}"#;
        let parsed = parse_block(
            &block(&format!("{foreign_create},{objective_add}")),
            BlockScope::Workstream("ws-1"),
        )
        .unwrap();
        let kinds: Vec<ActionKind> = parsed.actions().iter().map(Action::kind).collect();
        assert_eq!(kinds, [ActionKind::ObjectiveAdd]);
        assert_eq!(
            parsed.rejections(),
            [Rejection {
                index: 0,
                kind: ActionKind::WorkstreamCreate,
                error: BlockError::OutOfScope,
            }]
        );
    }

    #[test]
    fn a_kept_action_points_at_its_create_after_an_earlier_action_is_dropped() {
        let parsed = parse_block(
            &block(&format!("{BAD_KEY_MEMORY},{CREATE},{ADD_REF}")),
            BlockScope::Global,
        )
        .unwrap();
        assert_eq!(parsed.actions().len(), 2);
        assert_eq!(parsed.parent(0), None);
        assert_eq!(parsed.parent(1), Some(0));
    }

    #[test]
    fn a_random_mix_of_valid_and_invalid_actions_keeps_the_valid_ones_in_order() {
        let mut state = 0x6A09_E667_F3BC_C908_u64;
        for _ in 0..500 {
            let count = 1 + (next_random(&mut state) % 10) as usize;
            let mut actions = Vec::new();
            let mut invalid = Vec::new();
            for index in 0..count {
                if next_random(&mut state) % 2 == 0 {
                    actions.push(format!(
                        r#"{{"kind":"memory.set","document":"local","key":"k{index}","text":"ok"}}"#
                    ));
                } else {
                    actions.push(BAD_KEY_MEMORY.to_owned());
                    invalid.push(index);
                }
            }
            let parsed = parse_block(&block(&actions.join(",")), BlockScope::Global).unwrap();
            let rejected: Vec<usize> = parsed.rejections().iter().map(|r| r.index).collect();
            assert_eq!(rejected, invalid);
            let kept_keys: Vec<String> = parsed
                .actions()
                .iter()
                .map(|action| match action {
                    Action::MemorySet(set) => set.key.clone(),
                    other => panic!("unexpected {other:?}"),
                })
                .collect();
            let expected: Vec<String> = (0..count)
                .filter(|index| !invalid.contains(index))
                .map(|index| format!("k{index}"))
                .collect();
            assert_eq!(kept_keys, expected);
            assert_eq!(parsed.actions().len() + rejected.len(), count);
        }
    }

    #[test]
    fn a_workstream_scope_refuses_project_remove_and_allows_revise_and_hold() {
        let scope = BlockScope::Workstream("ws-1");
        assert_eq!(
            sole_refusal(&block(REMOVE), scope),
            Err(BlockError::OutOfScope)
        );
        for action in [REVISE, HOLD] {
            assert!(parse_block(&block(action), scope).is_ok(), "{action}");
        }
        for action in [REVISE, REMOVE, HOLD] {
            assert!(parse(&block(action)).is_ok(), "{action}");
        }
    }

    #[test]
    fn proposal_id_is_prefixed_and_matches_sha256_of_turn_and_index() {
        assert_eq!(
            proposal_id("turn-1", 0),
            "proposal-ec4a47d6b5c54abe3a972735dd31406d0e40aa58c2c45d5c54d508867d917e92"
        );
        assert_ne!(proposal_id("turn-1", 0), proposal_id("turn-1", 1));
        assert_eq!(
            proposal_id("turn-1", 1),
            "proposal-b671056853c6cb328fe9da892712245819544c3a90428ad28662f8fa2cfd9b93"
        );
    }

    #[test]
    fn text_without_a_fence_passes_through_for_every_split() {
        let text = "Hello\n\nworld ``` not a fence\n";
        for split in 0..=text.len() {
            let (head, tail) = text.split_at(split);
            let (shown, end) = reply(&[head, tail]);
            assert_eq!(format!("{shown}{}", end.tail), text, "split {split}");
            assert_eq!(end.block, None, "split {split}");
        }
    }

    #[test]
    fn a_fence_split_at_every_byte_boundary_is_held() {
        let text = format!("Hi\n{}", block(CREATE));
        for split in 0..=text.len() {
            let (head, tail) = text.split_at(split);
            let (shown, end) = reply(&[head, tail]);
            assert_eq!(format!("{shown}{}", end.tail), "Hi\n", "split {split}");
            assert_eq!(
                end.block,
                Some(HeldBlock::Text(block(CREATE))),
                "split {split}"
            );
        }
    }

    #[test]
    fn a_fence_after_shown_text_on_the_same_line_is_not_a_block() {
        let (shown, end) = reply(&["see ", "```mcao-actions\n{}\n```"]);
        assert_eq!(
            format!("{shown}{}", end.tail),
            "see ```mcao-actions\n{}\n```"
        );
        assert_eq!(end.block, None);
    }

    #[test]
    fn a_diverging_prefix_like_a_rust_fence_is_flushed() {
        let text = "```rust\nfn main() {}\n```\n";
        for split in 0..=text.len() {
            let (head, tail) = text.split_at(split);
            let (shown, end) = reply(&[head, tail]);
            assert_eq!(format!("{shown}{}", end.tail), text, "split {split}");
            assert_eq!(end.block, None, "split {split}");
        }
    }

    #[test]
    fn a_trailing_fence_prefix_is_flushed_at_finish() {
        let (shown, end) = reply(&["Hi\n```mca"]);
        assert_eq!(shown, "Hi\n");
        assert_eq!(end.tail, "```mca");
        assert_eq!(end.block, None);
    }

    #[test]
    fn a_prose_line_starting_with_the_fence_is_shown() {
        let text = "```mcao-actions is the format\nnext line\n";
        for split in 0..=text.len() {
            let (head, tail) = text.split_at(split);
            let (shown, end) = reply(&[head, tail]);
            assert_eq!(format!("{shown}{}", end.tail), text, "split {split}");
            assert_eq!(end.block, None, "split {split}");
        }
    }

    #[test]
    fn an_unclosed_fence_at_the_end_is_shown_as_tail() {
        let text = "Hi\n\n```mcao-actions\n{\"mcao_actions\":1";
        for split in 0..=text.len() {
            let (head, tail) = text.split_at(split);
            let (shown, end) = reply(&[head, tail]);
            assert_eq!(format!("{shown}{}", end.tail), text, "split {split}");
            assert_eq!(end.block, None, "split {split}");
        }
    }

    #[test]
    fn a_fence_line_padded_past_the_cap_is_shown_not_held() {
        let padding = " ".repeat(10 * 1024);
        let mut filter = ReplyFilter::default();
        assert_eq!(filter.push(ACTION_FENCE), "");
        let shown = filter.push(&padding);
        assert_eq!(shown, format!("{ACTION_FENCE}{padding}"));
        let end = filter.finish();
        assert_eq!(end.tail, "");
        assert_eq!(end.block, None);
    }

    #[test]
    fn a_closed_fence_still_holds() {
        let text = "```mcao-actions \n{}\n```";
        let (shown, end) = reply(&[text]);
        assert_eq!(shown, "");
        assert_eq!(end.tail, "");
        assert_eq!(end.block, Some(HeldBlock::Text(text.to_owned())));
    }

    #[test]
    fn an_indented_fence_is_shown() {
        let text = "  ```mcao-actions\n{}\n```\n";
        let (shown, end) = reply(&[text]);
        assert_eq!(format!("{shown}{}", end.tail), text);
        assert_eq!(end.block, None);
    }

    #[test]
    fn blank_lines_before_a_block_are_dropped_and_kept_otherwise() {
        let text = "a\n\n\nb\n\n```mcao-actions\n{}\n```";
        let (shown, end) = reply(&[text]);
        assert_eq!(shown, "a\n\n\nb\n");
        assert_eq!(end.tail, "");
        assert_eq!(
            end.block,
            Some(HeldBlock::Text("```mcao-actions\n{}\n```".to_owned()))
        );
    }

    #[test]
    fn a_codex_message_prefix_before_a_block_is_dropped() {
        let (shown, end) = reply(&["\n\n", "```mcao-actions\n{}\n```"]);
        assert_eq!(shown, "");
        assert_eq!(
            end.block,
            Some(HeldBlock::Text("```mcao-actions\n{}\n```".to_owned()))
        );
    }

    #[test]
    fn held_text_is_capped() {
        let mut filter = ReplyFilter::default();
        assert_eq!(filter.push(&format!("{ACTION_FENCE}\n")), "");
        let chunk = "x".repeat(1024);
        for _ in 0..(HELD_LIMIT / 1024 + 2) {
            assert_eq!(filter.push(&chunk), "");
        }
        assert_eq!(filter.finish().block, Some(HeldBlock::Overflow));
    }

    #[test]
    fn overflow_preserves_prose_before_and_after_the_action_fence() {
        let mut filter = ReplyFilter::default();
        let before = "Visible explanation.\n";
        assert_eq!(filter.push(before), before);
        let oversized = format!(
            "{ACTION_FENCE}\n{}\n```\nVisible tail.",
            "x".repeat(HELD_LIMIT)
        );
        let tail = filter.push(&oversized);
        assert_eq!(tail, "Visible tail.");
        let end = filter.finish();
        assert_eq!(end.tail, "");
        assert_eq!(end.block, Some(HeldBlock::Overflow));
    }

    #[test]
    fn a_second_block_after_an_overflowed_one_is_withheld_and_its_prose_kept() {
        let oversized = format!("{ACTION_FENCE}\n{}\n```\n", "x".repeat(HELD_LIMIT));
        let text = format!("Before.\n{oversized}Between.\n{}\nAfter.", block(CREATE));
        let (shown, end) = reply(&[text.as_str()]);
        assert_eq!(shown, "Before.\nBetween.\nAfter.");
        assert_eq!(end.tail, "");
        assert_eq!(end.block, Some(HeldBlock::Overflow));
    }

    #[test]
    fn a_second_block_after_an_overflowed_one_is_withheld_for_every_split() {
        let oversized = format!("{ACTION_FENCE}\n{}\n```\n", "x".repeat(HELD_LIMIT));
        let after = format!("Between.\n{}\nAfter.", block(CREATE));
        let expected = "Before.\nBetween.\nAfter.";
        for split in 0..=after.len() {
            let (head, tail) = after.split_at(split);
            let mut filter = ReplyFilter::default();
            let mut shown = filter.push("Before.\n");
            shown.push_str(&filter.push(&oversized));
            shown.push_str(&filter.push(head));
            shown.push_str(&filter.push(tail));
            let end = filter.finish();
            assert_eq!(format!("{shown}{}", end.tail), expected, "split {split}");
            assert_eq!(end.block, Some(HeldBlock::Overflow), "split {split}");
        }
    }

    /// A `workstream.add_repository` or `workstream.remove_repository` action for `workstream`.
    fn repository_change(kind: &str, workstream: &str) -> String {
        json!({
            "kind": kind,
            "workstream_id": workstream,
            "project": "p-3fa9c1d2",
            "expected_revision": 1,
        })
        .to_string()
    }

    #[test]
    fn the_repository_kinds_have_canonical_json_and_subjects() {
        let add = action(
            r#"{"kind":"workstream.add_repository","workstream_id":"ws-1","project":"p-3fa9c1d2","expected_revision":3}"#,
        );
        let remove = action(
            r#"{"kind":"workstream.remove_repository","workstream_id":"ws-1","project":"p-3fa9c1d2","expected_revision":3}"#,
        );
        assert_eq!(add.kind(), ActionKind::WorkstreamAddRepository);
        assert_eq!(remove.kind(), ActionKind::WorkstreamRemoveRepository);
        assert_eq!(
            add.canonical(None).json,
            r#"{"expected_revision":3,"kind":"workstream.add_repository","project":"p-3fa9c1d2","workstream_id":"ws-1"}"#
        );
        assert_eq!(
            remove.canonical(None).json,
            r#"{"expected_revision":3,"kind":"workstream.remove_repository","project":"p-3fa9c1d2","workstream_id":"ws-1"}"#
        );
        assert_eq!(
            add.canonical(None).subject,
            "workstream.add_repository:ws-1/p-3fa9c1d2"
        );
        assert_eq!(
            remove.canonical(None).subject,
            "workstream.remove_repository:ws-1/p-3fa9c1d2"
        );
        assert_ne!(add.canonical(None).digest, remove.canonical(None).digest);
    }

    #[test]
    fn a_create_names_repository_codes_and_keeps_its_form_without_them() {
        let named = action(
            r#"{"kind":"workstream.create","title":"Alpha","repositories":["p-3fa9c1d2","p-00000001"]}"#,
        );
        assert_eq!(
            named.canonical(None).json,
            r#"{"kind":"workstream.create","repositories":["p-3fa9c1d2","p-00000001"],"summary":"","title":"Alpha"}"#
        );
        let plain: Action =
            serde_json::from_str(r#"{"kind":"workstream.create","title":"Alpha"}"#).unwrap();
        assert_eq!(
            plain.canonical(None).json,
            r#"{"kind":"workstream.create","summary":"","title":"Alpha"}"#
        );
    }

    #[test]
    fn a_create_accepts_repository_codes_and_refuses_a_bad_repeated_or_oversize_list() {
        let create = |repositories: &str| {
            format!(
                r#"{{"kind":"workstream.create","title":"Alpha","repositories":{repositories}}}"#
            )
        };
        assert!(parse(&block(&create(r#"["p-3fa9c1d2","p-00000001"]"#))).is_ok());
        for bad in [
            r#"[]"#,
            r#"["/Users/me/repo"]"#,
            r#"["p-3fa9c1d"]"#,
            r#"["P-3FA9C1D2"]"#,
            r#"["p-3fa9c1d2","p-3fa9c1d2"]"#,
        ] {
            assert_eq!(
                parse(&block(&create(bad))),
                Err(BlockError::InvalidField("repositories")),
                "{bad}"
            );
        }
        assert_eq!(
            parse(&block(r#"{"kind":"workstream.create","title":"Alpha"}"#)),
            Err(BlockError::InvalidField("repositories")),
            "missing repositories must be rejected"
        );
        let list = |count: usize| {
            let items: Vec<String> = (0..count).map(|n| format!("\"p-{n:08x}\"")).collect();
            format!("[{}]", items.join(","))
        };
        assert!(parse(&block(&create(&list(MAX_REPOSITORIES)))).is_ok());
        assert_eq!(
            parse(&block(&create(&list(MAX_REPOSITORIES + 1)))),
            Err(BlockError::InvalidField("repositories"))
        );
    }

    #[test]
    fn a_repository_change_needs_a_revision_a_workstream_id_and_a_project_code() {
        for (field, text) in [
            (
                "expected_revision",
                r#"{"kind":"workstream.add_repository","workstream_id":"ws-1","project":"p-3fa9c1d2","expected_revision":0}"#,
            ),
            (
                "workstream_id",
                r#"{"kind":"workstream.remove_repository","workstream_id":"ws 1","project":"p-3fa9c1d2","expected_revision":1}"#,
            ),
            (
                "project",
                r#"{"kind":"workstream.add_repository","workstream_id":"ws-1","project":"/Users/me/repo","expected_revision":1}"#,
            ),
            (
                "project",
                r#"{"kind":"workstream.remove_repository","workstream_id":"ws-1","project":"p-3fa9c1d","expected_revision":1}"#,
            ),
        ] {
            assert_eq!(
                sole_refusal(&block(text), BlockScope::Global),
                Err(BlockError::InvalidField(field)),
                "{text}"
            );
        }
    }

    #[test]
    fn the_repository_kinds_reject_unknown_and_missing_fields() {
        for text in [
            r#"{"kind":"workstream.add_repository","workstream_id":"ws-1","project":"p-3fa9c1d2","expected_revision":1,"force":true}"#,
            r#"{"kind":"workstream.remove_repository","workstream_id":"ws-1","expected_revision":1}"#,
            r#"{"kind":"workstream.add_repository","project":"p-3fa9c1d2","expected_revision":1}"#,
            r#"{"kind":"workstream.add_repository","workstream_id":"ws-1","project":"p-3fa9c1d2"}"#,
        ] {
            assert_eq!(parse(&block(text)), Err(BlockError::Malformed), "{text}");
        }
    }

    #[test]
    fn repository_changes_are_scoped_to_their_own_workstream() {
        let own = BlockScope::Workstream("ws-1");
        for kind in ["workstream.add_repository", "workstream.remove_repository"] {
            assert_eq!(
                sole_refusal(&block(&repository_change(kind, "ws-1")), own),
                Ok(()),
                "{kind}"
            );
            assert_eq!(
                sole_refusal(&block(&repository_change(kind, "ws-2")), own),
                Err(BlockError::OutOfScope),
                "{kind}"
            );
            assert_eq!(
                sole_refusal(&block(&repository_change(kind, "ws-2")), BlockScope::Global),
                Ok(()),
                "{kind}"
            );
        }
    }

    #[test]
    fn a_repository_change_runs_on_its_own_only_from_a_user_turn() {
        let add = action(&repository_change("workstream.add_repository", "ws-1"));
        assert_eq!(add.authority(), ActionAuthority::UserWord);
        assert_eq!(
            autonomy_check(&add, true, 0),
            Err(AutonomyRefusal::UserWord)
        );
        assert_eq!(
            autonomy_check(&add, false, 0),
            Err(AutonomyRefusal::UserWord)
        );

        let remove = action(&repository_change("workstream.remove_repository", "ws-1"));
        assert_eq!(remove.authority(), ActionAuthority::Autonomous);
        assert_eq!(autonomy_check(&remove, true, 0), Ok(()));
        assert_eq!(
            autonomy_check(&remove, false, 0),
            Err(AutonomyRefusal::NoUserOrigin)
        );
    }

    /// A `workstream.set_task_policy` action with `fields` set over the base task.
    fn set_policy(fields: &[(&str, Value)]) -> String {
        let mut action = json!({
            "kind": "workstream.set_task_policy",
            "workstream_id": "ws-1",
            "task_id": "task-1",
        });
        for (key, value) in fields {
            action[*key] = value.clone();
        }
        action.to_string()
    }

    #[test]
    fn the_queue_and_plan_kinds_parse_under_their_wire_names() {
        let valid = [
            (r#"{"kind":"task.cancel_open"}"#, "task.cancel_open"),
            (
                r#"{"kind":"task.cancel_open","project":"p-3fa9c1d2","workstream_id":"ws-1","states":["queued","running"]}"#,
                "task.cancel_open",
            ),
            (
                r#"{"kind":"task.interrupt","task_id":"task-1"}"#,
                "task.interrupt",
            ),
            (
                r#"{"kind":"task.steer","task_id":"task-1","text":"Use the main branch."}"#,
                "task.steer",
            ),
            (
                r#"{"kind":"task.recover","task_id":"task-1","text":"Retry the export test."}"#,
                "task.recover",
            ),
            (
                r#"{"kind":"workstream.split_task","workstream_id":"ws-1","task_id":"task-1","objectives":["Fix the parser.","Add the tests."]}"#,
                "workstream.split_task",
            ),
            (
                r#"{"kind":"workstream.combine_tasks","workstream_id":"ws-1","task_ids":["task-1","task-2"],"objective":"Fix the export."}"#,
                "workstream.combine_tasks",
            ),
            (
                r#"{"kind":"workstream.remove_task","workstream_id":"ws-1","task_id":"task-1"}"#,
                "workstream.remove_task",
            ),
            (
                r#"{"kind":"workstream.reassign_task","workstream_id":"ws-1","task_id":"task-1","agent":"deepagents","model":"gemini-3.8-flash","effort":"medium"}"#,
                "workstream.reassign_task",
            ),
            (
                r#"{"kind":"workstream.set_task_policy","workstream_id":"ws-1","task_id":"task-1","max_retries":2}"#,
                "workstream.set_task_policy",
            ),
        ];
        let scope = BlockScope::Workstream("ws-1");
        for (text, wire) in valid {
            assert_eq!(action(text).kind().as_str(), wire, "{text}");
            assert_eq!(sole_refusal(&block(text), scope), Ok(()), "{text}");
        }
    }

    #[test]
    fn a_queue_or_plan_action_names_the_fields_it_needs() {
        let refused = [
            (
                r#"{"kind":"task.cancel_open","project":"p-XYZ"}"#,
                "project",
            ),
            (r#"{"kind":"task.cancel_open","states":[]}"#, "states"),
            (
                r#"{"kind":"task.cancel_open","states":["running","running"]}"#,
                "states",
            ),
            (r#"{"kind":"task.cancel_open","states":["done"]}"#, "states"),
            (
                r#"{"kind":"task.steer","task_id":"task-1","text":"   "}"#,
                "text",
            ),
            (
                r#"{"kind":"task.recover","task_id":"task-1","text":""}"#,
                "text",
            ),
            (
                r#"{"kind":"workstream.split_task","workstream_id":"ws-1","task_id":"task-1","objectives":["Only one."]}"#,
                "objectives",
            ),
            (
                r#"{"kind":"workstream.split_task","workstream_id":"ws-1","task_id":"task-1","objectives":["a","b","c","d","e","f","g","h","i"]}"#,
                "objectives",
            ),
            (
                r#"{"kind":"workstream.combine_tasks","workstream_id":"ws-1","task_ids":["task-1","task-1"],"objective":"Fix."}"#,
                "task_ids",
            ),
            (
                r#"{"kind":"workstream.combine_tasks","workstream_id":"ws-1","task_ids":["task-1","task-2"],"objective":" "}"#,
                "objective",
            ),
            (
                r#"{"kind":"workstream.reassign_task","workstream_id":"ws-1","task_id":"task-1","agent":"default"}"#,
                "agent",
            ),
            (
                r#"{"kind":"workstream.reassign_task","workstream_id":"ws-1","task_id":"task-1","agent":"gpt"}"#,
                "agent",
            ),
            (
                r#"{"kind":"workstream.reassign_task","workstream_id":"ws-1","task_id":"task-1","agent":"codex","effort":"High"}"#,
                "effort",
            ),
            (
                r#"{"kind":"workstream.set_task_policy","workstream_id":"ws-1","task_id":"task-1"}"#,
                "changes",
            ),
            (
                r#"{"kind":"workstream.set_task_policy","workstream_id":"ws-1","task_id":"task-1","max_retries":11}"#,
                "max_retries",
            ),
            (
                r#"{"kind":"workstream.set_task_policy","workstream_id":"ws-1","task_id":"task-1","max_repairs":11}"#,
                "max_repairs",
            ),
        ];
        let scope = BlockScope::Workstream("ws-1");
        for (text, field) in refused {
            assert_eq!(
                sole_refusal(&block(text), scope),
                Err(BlockError::InvalidField(field)),
                "{text}"
            );
        }
    }

    #[test]
    fn a_queue_or_plan_action_names_only_its_own_workstream() {
        let own = BlockScope::Workstream("ws-1");
        for text in [
            r#"{"kind":"task.cancel_open","workstream_id":"ws-2"}"#,
            r#"{"kind":"workstream.split_task","workstream_id":"ws-2","task_id":"task-1","objectives":["a","b"]}"#,
            r#"{"kind":"workstream.combine_tasks","workstream_id":"ws-2","task_ids":["task-1","task-2"],"objective":"Fix."}"#,
            r#"{"kind":"workstream.remove_task","workstream_id":"ws-2","task_id":"task-1"}"#,
            r#"{"kind":"workstream.reassign_task","workstream_id":"ws-2","task_id":"task-1","agent":"codex"}"#,
            r#"{"kind":"workstream.set_task_policy","workstream_id":"ws-2","task_id":"task-1","max_retries":1}"#,
        ] {
            assert_eq!(
                sole_refusal(&block(text), own),
                Err(BlockError::OutOfScope),
                "{text}"
            );
        }
        // A task named by an interrupt, steer or recovery is checked against the store instead.
        for text in [
            r#"{"kind":"task.cancel_open","workstream_id":"ws-1"}"#,
            r#"{"kind":"task.cancel_open"}"#,
            r#"{"kind":"task.interrupt","task_id":"task-9"}"#,
            r#"{"kind":"task.steer","task_id":"task-9","text":"Use main."}"#,
            r#"{"kind":"task.recover","task_id":"task-9","text":"Resume."}"#,
            r#"{"kind":"workstream.split_task","workstream_id":"ws-1","task_id":"task-1","objectives":["a","b"]}"#,
        ] {
            assert_eq!(sole_refusal(&block(text), own), Ok(()), "{text}");
        }
        // A sub-workstream may split one of its own tasks: the depth cap stops only work that
        // creates or routes to another workstream.
        let sub = BlockScope::SubWorkstream("ws-1");
        let split = r#"{"kind":"workstream.split_task","workstream_id":"ws-1","task_id":"task-1","objectives":["a","b"]}"#;
        assert_eq!(sole_refusal(&block(split), sub), Ok(()));
    }

    #[test]
    fn a_turn_without_a_user_origin_may_run_the_queue_kinds_that_act_on_existing_work() {
        for text in [
            r#"{"kind":"task.cancel_open","workstream_id":"ws-1","states":["queued"]}"#,
            r#"{"kind":"task.interrupt","task_id":"task-1"}"#,
            r#"{"kind":"task.steer","task_id":"task-1","text":"Use main."}"#,
            r#"{"kind":"task.recover","task_id":"task-1","text":"Resume."}"#,
            r#"{"kind":"workstream.remove_task","workstream_id":"ws-1","task_id":"task-1"}"#,
            r#"{"kind":"workstream.reassign_task","workstream_id":"ws-1","task_id":"task-1","agent":"codex"}"#,
            r#"{"kind":"workstream.set_task_policy","workstream_id":"ws-1","task_id":"task-1","max_retries":1}"#,
        ] {
            assert_eq!(autonomy_check(&action(text), false, 0), Ok(()), "{text}");
        }
        // Splitting and combining reshape work, so a turn with no user origin leaves them as cards.
        for text in [
            r#"{"kind":"workstream.split_task","workstream_id":"ws-1","task_id":"task-1","objectives":["a","b"]}"#,
            r#"{"kind":"workstream.combine_tasks","workstream_id":"ws-1","task_ids":["task-1","task-2"],"objective":"Fix."}"#,
        ] {
            assert_eq!(
                autonomy_check(&action(text), false, 0),
                Err(AutonomyRefusal::NoUserOrigin),
                "{text}"
            );
        }
    }

    #[test]
    fn a_policy_change_to_a_pull_request_or_an_elevated_level_waits_for_the_user() {
        let pull_request = action(&set_policy(&[("delivery", json!("PullRequest"))]));
        let pull_allowed = UnattendedTaskPolicy {
            allow_pull_request: true,
            ..UnattendedTaskPolicy::default()
        };
        assert_eq!(
            autonomy_check(&pull_request, true, 0),
            Err(AutonomyRefusal::PullRequest)
        );
        assert_eq!(
            autonomy_check_with(&pull_request, true, 0, pull_allowed),
            Ok(())
        );

        let full = action(&set_policy(&[("permission", json!("full"))]));
        let full_allowed = UnattendedTaskPolicy {
            allow_full_permission: true,
            ..UnattendedTaskPolicy::default()
        };
        assert_eq!(
            autonomy_check(&full, true, 0),
            Err(AutonomyRefusal::ElevatedPermission)
        );
        assert_eq!(autonomy_check_with(&full, true, 0, full_allowed), Ok(()));

        // Extended is never unlocked, whatever the user allowed.
        let extended = action(&set_policy(&[("permission", json!("extended"))]));
        assert_eq!(
            autonomy_check_with(&extended, true, 0, full_allowed),
            Err(AutonomyRefusal::ElevatedPermission)
        );

        let auto = action(&set_policy(&[("permission", json!("auto"))]));
        assert_eq!(autonomy_check(&auto, true, 0), Ok(()));
    }

    #[test]
    fn the_pause_admits_the_stops_and_holds_the_resumes_and_new_plans() {
        for kind in [
            ActionKind::TaskCancelOpen,
            ActionKind::TaskInterrupt,
            ActionKind::TaskSteer,
            ActionKind::WorkstreamRemoveTask,
        ] {
            assert!(kind.allowed_while_work_paused(), "{kind:?}");
        }
        for kind in [
            ActionKind::TaskRecover,
            ActionKind::WorkstreamSplitTask,
            ActionKind::WorkstreamCombineTasks,
            ActionKind::WorkstreamReassignTask,
            ActionKind::WorkstreamSetTaskPolicy,
        ] {
            assert!(!kind.allowed_while_work_paused(), "{kind:?}");
        }
    }

    #[test]
    fn a_bulk_cancel_is_one_card_whatever_order_its_states_are_named_in() {
        let forward = action(
            r#"{"kind":"task.cancel_open","project":"p-3fa9c1d2","states":["queued","running"]}"#,
        )
        .canonical(None);
        let reversed = action(
            r#"{"kind":"task.cancel_open","project":"p-3fa9c1d2","states":["running","queued"]}"#,
        )
        .canonical(None);
        assert_eq!(
            forward.subject,
            "task.cancel_open:p-3fa9c1d2:*:queued,running"
        );
        assert_eq!(reversed.subject, forward.subject);
    }

    #[test]
    fn the_scope_check_reads_the_task_a_queue_action_names_and_every_task_of_a_combine() {
        let interrupt = action(r#"{"kind":"task.interrupt","task_id":"task-1"}"#);
        assert_eq!(interrupt.target_task(), Some("task-1"));
        let combine = action(
            r#"{"kind":"workstream.combine_tasks","workstream_id":"ws-1","task_ids":["task-1","task-2"],"objective":"Fix."}"#,
        );
        assert_eq!(combine.target_task(), None);
        let named: Vec<&str> = combine
            .combined_tasks()
            .iter()
            .map(String::as_str)
            .collect();
        assert_eq!(named, ["task-1", "task-2"]);
        assert!(action(r#"{"kind":"task.cancel_open"}"#)
            .combined_tasks()
            .is_empty());
    }
}

/// Coordinators (DPES-1108 phase 7): who may route work, who may report, and their fields.
#[cfg(test)]
mod coordinator_tests {
    use super::tests::sole_refusal;
    use super::*;

    fn block(actions: &str) -> String {
        format!("{ACTION_FENCE}\n{{\"mcao_actions\":1,\"actions\":[{actions}]}}\n```")
    }

    fn in_workstream(actions: &str) -> Result<ActionBlock, BlockError> {
        parse_block(&block(actions), BlockScope::Workstream("ws-1"))
    }

    const ROUTE: &str =
        r#"{"kind":"coordinator.route","workstream_id":"ws-1","work":"Fix the nightly export."}"#;
    const ANSWER: &str = r#"{"kind":"coordinator.report","verb":"answer","request":"r-0a1b2c","note":"The export runs again."}"#;
    const OWN_TASK: &str = r#"{"kind":"task.propose","project":"p-3fa9c1d2","objective":"Fix the export.","request":"r-0a1b2c"}"#;

    #[test]
    fn only_the_global_conversation_routes_and_only_a_coordinator_reports() {
        assert!(parse_block(&block(ROUTE), BlockScope::Global).is_ok());
        assert!(parse_block(&block(ROUTE), BlockScope::Workstream("ws-1")).is_ok());
        assert_eq!(
            sole_refusal(&block(ROUTE), BlockScope::SubWorkstream("ws-1")),
            Err(BlockError::DepthCapReached)
        );
        assert_eq!(
            sole_refusal(&block(ANSWER), BlockScope::Global),
            Err(BlockError::OutOfScope)
        );
        assert!(parse_block(&block(ANSWER), BlockScope::Workstream("ws-1")).is_ok());
        for scope in [BlockScope::Global, BlockScope::Workstream("ws-1")] {
            // Only a coordinator's task serves a routed request (workstream tasks must carry workstream_id).
            assert_eq!(
                sole_refusal(&block(OWN_TASK), scope),
                Err(BlockError::OutOfScope)
            );
        }
    }

    #[test]
    fn coordinator_fields_are_checked() {
        let refused = [
            (
                r#"{"kind":"coordinator.route","workstream_id":"ws 1","work":"X."}"#,
                "workstream_id",
            ),
            (
                r#"{"kind":"coordinator.route","workstream_id":"ws-1","work":" "}"#,
                "work",
            ),
            (
                r#"{"kind":"coordinator.report","verb":"answer","note":"Done."}"#,
                "request",
            ),
            (
                r#"{"kind":"coordinator.report","verb":"caveat","request":"R-1","note":"Done."}"#,
                "request",
            ),
            (
                r#"{"kind":"coordinator.report","verb":"caveat","note":""}"#,
                "note",
            ),
            (
                r#"{"kind":"coordinator.report","verb":"blocked","note":"Stuck.","key":"Bad Key"}"#,
                "key",
            ),
            (
                r#"{"kind":"task.propose","project":"p-3fa9c1d2","objective":"X.","request":"q-1"}"#,
                "request",
            ),
        ];
        for (action, field) in refused {
            let scope = if action.contains("route") {
                BlockScope::Global
            } else {
                BlockScope::Workstream("ws-1")
            };
            assert_eq!(
                sole_refusal(&block(action), scope).unwrap_err(),
                BlockError::InvalidField(field),
                "{action}"
            );
        }
        assert_eq!(
            parse_block(
                &block(r#"{"kind":"coordinator.report","verb":"later","note":"X."}"#),
                BlockScope::Workstream("ws-1")
            )
            .unwrap_err(),
            BlockError::Malformed
        );
        // A caveat or a blocker needs no request.
        assert!(in_workstream(
            r#"{"kind":"coordinator.report","verb":"caveat","note":"Slow CI.","key":"ci-slow"}"#
        )
        .is_ok());
    }

    #[test]
    fn an_answer_replaces_a_pending_answer_to_the_same_request() {
        let first = in_workstream(ANSWER).unwrap().actions()[0].canonical(None);
        let second = in_workstream(
            r#"{"kind":"coordinator.report","verb":"answer","request":"r-0a1b2c","note":"Fixed and merged."}"#,
        )
        .unwrap()
        .actions()[0]
            .canonical(None);
        assert_eq!(first.subject, "coordinator.report:answer:r-0a1b2c");
        assert_eq!(first.subject, second.subject);
        assert_ne!(first.digest, second.digest);
        let route = parse_block(&block(ROUTE), BlockScope::Global)
            .unwrap()
            .actions()[0]
            .canonical(None);
        assert!(route
            .subject
            .starts_with("coordinator.route:workstream:ws-1:"));
        assert!(route.json.contains(r#""work":"Fix the nightly export.""#));
        let ws_route = parse_block(
            &block(r#"{"kind":"coordinator.route","workstream_id":"ws-2","work":"Fix the nightly export."}"#),
            BlockScope::Global,
        )
        .unwrap()
        .actions()[0]
            .canonical(None);
        assert!(ws_route
            .subject
            .starts_with("coordinator.route:workstream:ws-2:"));
        assert_ne!(route.subject, ws_route.subject);
    }

    #[test]
    fn a_task_propose_without_a_request_keeps_its_old_digest() {
        let text =
            r#"{"kind":"task.propose","project":"p-3fa9c1d2","objective":"Fix the export."}"#;
        let canonical = parse_block(&block(text), BlockScope::Global)
            .unwrap()
            .actions()[0]
            .canonical(None);
        assert!(!canonical.json.contains("request"));
    }

    #[test]
    fn a_task_propose_title_is_validated_and_omitted_when_absent() {
        let without =
            r#"{"kind":"task.propose","project":"p-3fa9c1d2","objective":"Fix the export."}"#;
        let canonical_without = parse_block(&block(without), BlockScope::Global)
            .unwrap()
            .actions()[0]
            .canonical(None);
        assert!(!canonical_without.json.contains("\"title\""));

        let with_valid = r#"{"kind":"task.propose","project":"p-3fa9c1d2","title":"Fix nightly export failure","objective":"Fix the export."}"#;
        let canonical_with = parse_block(&block(with_valid), BlockScope::Global)
            .unwrap()
            .actions()[0]
            .canonical(None);
        assert!(canonical_with
            .json
            .contains(r#""title":"Fix nightly export failure""#));

        let too_long = r#"{"kind":"task.propose","project":"p-3fa9c1d2","title":"one two three four five six","objective":"Fix the export."}"#;
        assert_eq!(
            sole_refusal(&block(too_long), BlockScope::Global).unwrap_err(),
            BlockError::InvalidField("title")
        );
    }
}
