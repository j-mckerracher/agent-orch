//! Action proposal resolution and execution (DPES-1105).
//!
//! `actions.resolve` is the only way a proposal leaves `pending`. Approval runs
//! the change the proposal names, a workstream write or a task action, under its
//! own idempotency key, with the idempotency gate held, so a clear or another
//! workstream write cannot land between approve and execute. Startup finishes any
//! approved proposal that a stopped process left behind.

use std::sync::MutexGuard;

use orchestrator_core::charter::ReportVerb;
use orchestrator_core::contract::CLOUD_HARNESSES;
use orchestrator_core::knowledge::{DocumentKind, KnowledgeOwner};
use orchestrator_core::memory::{self, MemoryKind, MemoryScope};
use orchestrator_core::orchestrator_action::{
    Action, ActionBlock, AutonomyRefusal, ProposeTask, RemoveKnowledge, ReviseTask, SetKnowledge,
    UnattendedTaskPolicy,
};
use orchestrator_core::task::AuditEvent;
use orchestrator_core::task_envelope::{
    check_task, Denial, CHAT_TASK_MAX_REPAIRS, CHAT_TASK_MAX_RETRIES,
};
use orchestrator_core::workstream::{WorkstreamRuleError, WorkstreamState};
use orchestrator_store::{
    ActionOutcome, ActionProposal, ArchiveError, AuthorityError, ConversationTarget,
    CoordinatorError, CoordinatorTarget, DecisionRecord, DocumentInput, DocumentWriteOutcome,
    DocumentWriter, GrantOutcome, HoldSubject, LineageError, LineageRelation, MemoryWriteOutcome,
    MemoryWriter, MessageAuthor, ProposalState, RemoveOutcome, ResolveError, TaskOverride,
    TaskRecord, WaitError, WorkstreamStoreError,
};

use super::authority::{is_autonomous_actor, WAKE_AUTONOMOUS_ACTOR};
use super::knowledge::knowledge_owner;
use super::project_root::{root_denial, task_root_detail, unusable_root_detail, ProjectRoots};
use super::projects_defaults::{envelope_for, grant_denial, listed_project_for_code};
use super::workstream_plan::{
    replacement_task_id, CombineTasksParams, ReassignTaskParams, RemoveTaskParams,
    SetTaskPolicyParams, SplitTaskParams,
};
use super::workstreams::{
    AddObjectiveParams, CreateParams, GateParams, LinkTaskParams, RepositoryParams,
    ReviseObjectiveParams, UpdateParams,
};
use super::*;

/// Event actor of every 1c transition: the approver the audit trail records.
pub(super) const APPROVER: &str = "user";
/// Most proposals one `conversations.get` page lists, and the most bytes they take.
const PROPOSAL_PAGE: usize = 100;
const PROPOSAL_BYTES: usize = 256 * 1024;
/// Longest task title a proposal's display facts carry.
const TARGET_TITLE_BYTES: usize = 80;
/// Failure code for a proposal the daemon will not run as stored.
const INVALID: &str = "invalid";
/// Failure code of a stored `coordinator.route` that names a repository. Routes go to workstreams
/// only (DPES-1108 E0), so such a proposal is refused and never runs.
const REPOSITORY_ROUTE_REFUSED: &str = "repository_route_refused";
/// What that refusal tells the user.
const REPOSITORY_ROUTE_DETAIL: &str = "Work is routed only to workstreams now. This request named a repository, so it did not run. Route it to a workstream instead.";
/// What Global's route to a sub-workstream is told: its parent routes down, so the parent stays in
/// the loop.
pub(super) const SUB_WORKSTREAM_DIRECT_ROUTE_DETAIL: &str = "Global routes only to a top-level workstream, so this route to a sub-workstream is refused. Route the work to its parent workstream, whose coordinator routes it down.";
/// The refusal of an orchestrator's `decision.ask` for an ordinary choice, or of a card the autonomy
/// pass would leave to the user, under "always decide and log" (DPES-1108 Section G).
pub(super) const ALWAYS_DECIDE_REFUSED: &str = "always_decide_refused";
/// What that refusal tells the orchestrator and the user.
const ALWAYS_DECIDE_DETAIL: &str = "Question stance is Always decide and log: decide choices yourself and record them in the decision log instead of calling decision.ask. Nothing escalates to Review & Decisions.";
/// A `memory.set` that would grow its document past the budget (DPES-1108 phase 6).
const OVER_BUDGET: &str = "over_budget";
/// The refusal of a workstream's write to a repository that it does not declare.
const REPOSITORY_NOT_DECLARED: &str = "repository_not_declared";
/// Failure codes of a proposal a grant approved but that did not start: the grant was revoked,
/// or had expired, by then.
pub(super) const GRANT_REVOKED: &str = "grant_revoked";
pub(super) const GRANT_EXPIRED: &str = "grant_expired";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ResolveParams {
    proposal_id: String,
    decision: Decision,
    /// Lowercase hex digest of the proposal the caller saw. A mismatch refuses the call,
    /// so an approval binds the exact parameters shown, not a later edit of them.
    digest: String,
    idempotency_key: String,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Decision {
    Approve,
    Reject,
}

/// Grant ids whose read fails on purpose, so a test can drive the read-error path.
#[cfg(test)]
pub(super) static FORCED_GRANT_READ_ERRORS: std::sync::Mutex<std::collections::BTreeSet<String>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());

/// Why one step of an execution failed: the typed workstream store error, or the
/// `RpcError` the matching task method would have answered with.
#[derive(Debug)]
pub(crate) enum ActionError {
    Store(WorkstreamStoreError),
    Rpc(RpcError),
    /// A write failed that the next start can repeat. The proposal stays `approved`.
    Retry,
    /// A refusal with its own stable code, such as `over_budget`.
    Code(&'static str),
    /// A refusal with its own code and the words that say why, such as `always_decide_refused`.
    Refused(&'static str, &'static str),
}

impl ActionError {
    /// The stable code a failed execution records.
    pub(super) fn code(&self) -> &'static str {
        match self {
            Self::Store(error) => error_code(error),
            Self::Rpc(error) => rpc_error_code(error),
            Self::Retry => "internal",
            Self::Code(code) => code,
            Self::Refused(code, _) => code,
        }
    }

    /// The words that say why the execution was refused, for the refusals that carry them. The
    /// stable code stays what it was; the detail is what the orchestrator and the user read.
    pub(super) fn detail(&self) -> Option<String> {
        match self {
            Self::Rpc(
                RpcError::InvalidParamsDetail(detail)
                | RpcError::InvalidParamsNewRequestId(detail)
                | RpcError::SteerRefused(detail),
            ) => Some(detail.clone()),
            Self::Refused(_, detail) => Some((*detail).to_owned()),
            // A transfer or hierarchy refusal names what blocks it, so the orchestrator can fix it.
            Self::Store(WorkstreamStoreError::Transfer(refusal)) => Some(refusal.to_string()),
            Self::Store(WorkstreamStoreError::Rule(rule)) if rule.code().is_some() => {
                Some(rule.to_string())
            }
            _ => None,
        }
    }
}

/// A refusal with a bare stable code, such as `invalid`, carries no detail.
impl From<&'static str> for ActionError {
    fn from(code: &'static str) -> Self {
        Self::Code(code)
    }
}

impl From<WorkstreamStoreError> for ActionError {
    fn from(error: WorkstreamStoreError) -> Self {
        Self::Store(error)
    }
}

impl From<RpcError> for ActionError {
    fn from(error: RpcError) -> Self {
        Self::Rpc(error)
    }
}

impl From<StoreError> for ActionError {
    fn from(error: StoreError) -> Self {
        Self::Rpc(map_store_error(error))
    }
}

/// What one execution stores under its key. A capacity refusal wrote nothing, so it is
/// returned as the typed refusal: the key is released and the proposal stays approved.
/// Any other failure is a terminal code.
fn settle(result: Result<String, ActionError>) -> Result<Value, RpcError> {
    match result {
        Ok(result_ref) => Ok(json!({"result_ref": result_ref})),
        Err(ActionError::Rpc(RpcError::CapacityExhausted)) => Err(RpcError::CapacityExhausted),
        Err(error) => Ok(failure_record(error.code(), error.detail())),
    }
}

/// What a failed execution stores under its key. The detail is kept with the code, so an
/// idempotent replay returns the same reason.
fn failure_record(code: &str, detail: Option<String>) -> Value {
    let detail = detail
        .as_deref()
        .and_then(orchestrator_store::stored_error_detail);
    json!({"error_code": code, "error_detail": detail})
}

/// The change an approved proposal stands for. Each variant holds the request the
/// matching public handler would take, keyed by the action.
enum Execution {
    Create(CreateParams),
    Update(UpdateParams),
    AddObjective(AddObjectiveParams),
    Revise(ReviseObjectiveParams),
    Propose(Box<ProposeExec>),
    Cancel(CancelParams),
    StopWatch(StopWatchParams),
    Retry(RetryParams),
    Link(LinkTaskParams),
    ReviseTask(Box<ReviseTaskExec>),
    RemoveProject(RemoveParams),
    RegisterProject(RegisterProjectParams),
    ArchiveTask(ArchiveTaskParams),
    DiscardTask(DiscardTaskParams),
    RemoveMemory(RemoveMemoryParams),
    UnlinkTask(UnlinkTaskExecParams),
    PrioritizeWorkstream(PrioritizeWorkstreamParams),
    HoldDecision(HoldParams),
    AskDecision(AskParams),
    AnswerDecision(AnswerDecisionParams),
    EscalateDecision(EscalateDecisionParams),
    MessageTask(MessageParams),
    SetMemory(MemoryParams),
    SetKnowledge(SetKnowledgeParams),
    RemoveKnowledge(RemoveKnowledgeParams),
    Route(RouteParams),
    Report(ReportParams),
    AddRepository(RepositoryParams),
    RemoveRepository(RepositoryParams),
    Transfer(TransferParams),
    CancelOpen(CancelOpenParams),
    Interrupt(TaskKeyParams),
    Steer(SteerParams),
    Recover(RecoverParams),
    SplitTask(PlanExec<SplitTaskParams>),
    CombineTasks(PlanExec<CombineTasksParams>),
    RemoveTask(RemoveTaskParams),
    ReassignTask(PlanExec<ReassignTaskParams>),
    SetTaskPolicy(PlanExec<SetTaskPolicyParams>),
}

/// A `task.propose`: the `tasks.submit` request it stands for, and the workstream
/// the new task joins, if any.
struct ProposeExec {
    submit: TaskSubmitParams,
    apply_dispatch_defaults: bool,
    link: Option<LinkTarget>,
    /// A task the global conversation proposes without a workstream joins the default
    /// "Global tasks" workstream, unless the user archived it. Never set with `link`.
    default_link: bool,
    /// The finished scout this task promotes to a task that ships. Only the lineage link
    /// carries it: the objective is the text the proposal wrote, never the scout's report.
    promote_from: Option<String>,
    /// What a task the orchestrator starts itself cites as its origin. Written before the task
    /// is admitted, so such a task never runs without it (DPES-1108 phase 5).
    origin: Option<TaskOriginPlan>,
    /// The user's departure from the project's default delivery for this one task, with the
    /// words of the user turn. `task_id` is filled in when the task exists.
    delivery_override: Option<TaskOverride>,
    /// The coordinator that owns the task (DPES-1108 phase 7): set for a task a coordinator
    /// proposes, and for a revise of a task one owns.
    owner: Option<Owner>,
    /// Whether no user approved the run (an autonomous or grant approval). Its commands' readiness is then
    /// enforced as for any unattended task (DPES-782).
    unattended: bool,
}

/// The origin [`ProposeExec`] writes for the task it makes: the user turn, the wake turn that made
/// it, or the open routed request a coordinator's task serves (DPES-1108 integration, phase 8).
#[derive(Clone)]
enum TaskOriginPlan {
    UserTurn {
        turn_id: String,
        proposal_id: String,
    },
    RoutedRequest {
        request_id: String,
        proposal_id: String,
    },
    WakeTurn {
        turn_id: String,
        proposal_id: String,
    },
}

/// A task's owning workstream coordinator and the routed request the task serves.
#[derive(Clone)]
struct Owner {
    target: CoordinatorTarget,
    request_id: Option<String>,
}
#[derive(Clone)]
struct LinkTarget {
    workstream_id: String,
    objective_id: Option<String>,
}

/// A `task.revise`: the task to stop, the instruction added to its objective, and the
/// new task that carries both. The new task is a `task.propose` in every respect but its
/// source: the daemon builds its contract from the old one and the fixed chat envelope.
struct ReviseTaskExec {
    old_task_id: String,
    added_intent: String,
    task: ProposeExec,
}

/// A `project.remove`: the project to archive. The archive hides it and keeps every row.
#[derive(Serialize)]
struct RemoveParams {
    project_id: String,
}

/// `project.register`: the `projects.register` request. The path is the card's, in full.
#[derive(Serialize)]
struct RegisterProjectParams {
    path: String,
}

/// `task.archive`: the `tasks.archive` request for one task.
#[derive(Serialize)]
struct ArchiveTaskParams {
    task_id: String,
    idempotency_key: String,
}

/// `task.discard`: the `tasks.discard` request for one task.
#[derive(Serialize)]
struct DiscardTaskParams {
    task_id: String,
    idempotency_key: String,
}

/// `memory.remove`: the `memory.remove` request. `document` is kept for the scope checks only.
#[derive(Serialize)]
struct RemoveMemoryParams {
    kind: &'static str,
    scope: String,
    key: String,
    #[serde(skip)]
    document: (MemoryKind, MemoryScope),
    idempotency_key: String,
}

/// `workstream.unlink_task`: the `workstreams.unlink_task` request.
#[derive(Serialize)]
struct UnlinkTaskExecParams {
    workstream_id: String,
    task_id: String,
    idempotency_key: String,
}

/// `workstream.prioritize`: the `workstreams.prioritize` request.
#[derive(Serialize)]
struct PrioritizeWorkstreamParams {
    workstream_id: String,
    idempotency_key: String,
}

/// A `decision.hold`. The key seeds the hold id, so a rerun finds the hold it made.
#[derive(Serialize)]
struct HoldParams {
    task_id: String,
    until: String,
    idempotency_key: String,
}

/// A `decision.ask`. The key seeds the question id, so a rerun finds the question it raised.
#[derive(Serialize)]
struct AskParams {
    task_id: Option<String>,
    scope: String,
    turn_id: String,
    question: String,
    options: Vec<orchestrator_core::question::QuestionOption>,
    recommended: Option<usize>,
    key: Option<String>,
    idempotency_key: String,
}

/// A `decision.answer`: orchestrator answers a worker question routed to it and logs the decision.
#[derive(Serialize)]
struct AnswerDecisionParams {
    question_id: String,
    answer: String,
    reason: String,
    scope: String,
    idempotency_key: String,
}

/// A `decision.escalate`: orchestrator escalates a worker question to the next tier.
#[derive(Serialize)]
struct EscalateDecisionParams {
    question_id: String,
    reason: String,
    scope: String,
    idempotency_key: String,
}

/// A `task.message` (DPES-1108 phase 4). The key names the queued message, so a rerun queues
/// nothing twice.
#[derive(Serialize)]
struct MessageParams {
    task_id: String,
    text: String,
    scope: String,
    idempotency_key: String,
}

/// A `memory.set` (DPES-1108 phase 6): the document the proposal's conversation reaches, and
/// the entry. The document is resolved from the proposal's scope when it runs, so the
/// read-only rule for the shared preferences holds at execution too.
#[derive(Serialize)]
struct MemoryParams {
    kind: &'static str,
    scope: String,
    key: String,
    text: String,
    #[serde(skip)]
    document: (MemoryKind, MemoryScope),
    idempotency_key: String,
}

/// A `knowledge.set`: the document one approved proposal writes, in the workstream or the repository
/// it names. Exactly one of the two ids is set.
#[derive(Serialize)]
struct SetKnowledgeParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    workstream_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    project_id: Option<String>,
    key: String,
    document: DocumentKind,
    title: String,
    summary: String,
    body: String,
    idempotency_key: String,
}

/// A `knowledge.remove`: the document one approved proposal archives, in the workstream or the
/// repository it names. Exactly one of the two ids is set.
#[derive(Serialize)]
struct RemoveKnowledgeParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    workstream_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    project_id: Option<String>,
    key: String,
    idempotency_key: String,
}

/// A `coordinator.route` (DPES-1108 phase 7). The request id, which is the correlation id,
/// derives from the execution key, so a rerun finds the request it made.
#[derive(Serialize)]
struct RouteParams {
    target_kind: &'static str,
    target_id: String,
    #[serde(skip)]
    target: CoordinatorTarget,
    work: String,
    request_id: String,
    origin_proposal_id: String,
}

/// A `workstream.transfer_work` (sub-workstreams, step I2). The source is the proposal's own
/// workstream conversation, never a field of the action.
#[derive(Serialize)]
struct TransferParams {
    from_workstream_id: String,
    to_workstream_id: String,
    objective_ids: Vec<String>,
    task_ids: Vec<String>,
    idempotency_key: String,
}

/// A `pr.stop_watch`: the task whose open pull request's watch stops, and the pull request the user named.
#[derive(Serialize)]
struct StopWatchParams {
    task_id: String,
    pr_number: u64,
    idempotency_key: String,
}

/// A `coordinator.report`. The target is the proposal's own conversation, never a field.
#[derive(Serialize)]
struct ReportParams {
    target_kind: &'static str,
    target_id: String,
    #[serde(skip)]
    target: CoordinatorTarget,
    verb: ReportVerb,
    request_id: Option<String>,
    key: Option<String>,
    note: String,
    report_id: String,
    origin_proposal_id: String,
}

/// `task.cancel_open`: the bulk cancel's filters. In a workstream conversation the workstream is the
/// proposal's own.
#[derive(Serialize)]
struct CancelOpenParams {
    project_id: Option<String>,
    workstream_id: Option<String>,
    states: Option<Vec<String>>,
    idempotency_key: String,
}

/// `task.steer`: the text for a task's running worker, with the conversation scope a conflict question
/// about it is raised in.
#[derive(Serialize)]
struct SteerParams {
    task_id: String,
    text: String,
    scope: String,
    idempotency_key: String,
}

/// `task.recover`: the text a running or waiting worker resumes with, queued under the key, with the
/// conversation scope a conflict question about it is raised in.
#[derive(Serialize)]
struct RecoverParams {
    task_id: String,
    text: String,
    scope: String,
    idempotency_key: String,
}

/// A plan change (`workstream.*`) with whether no user approved it, which its checks read.
struct PlanExec<T> {
    request: T,
    unattended: bool,
}

impl Execution {
    /// The method the execution key is claimed under.
    fn method(&self) -> &'static str {
        match self {
            Self::Create(_) => "workstreams.create",
            Self::Update(_) => "workstreams.update",
            Self::AddObjective(_) => "workstreams.add_objective",
            Self::Revise(_) => "workstreams.revise_objective",
            Self::Propose(_) => "tasks.submit",
            Self::Cancel(_) => "tasks.cancel",
            Self::StopWatch(_) => "pulls.stop_watch",
            Self::Retry(_) => "tasks.retry",
            Self::Link(_) => "workstreams.link_task",
            Self::ReviseTask(_) => "tasks.revise",
            Self::RemoveProject(_) => "projects.remove",
            Self::RegisterProject(_) => "projects.register",
            Self::ArchiveTask(_) => "tasks.archive",
            Self::DiscardTask(_) => "tasks.discard",
            Self::RemoveMemory(_) => "memory.remove",
            Self::UnlinkTask(_) => "workstreams.unlink_task",
            Self::PrioritizeWorkstream(_) => "workstreams.prioritize",
            Self::HoldDecision(_) => "holds.set",
            Self::AskDecision(_) => "decisions.ask",
            Self::AnswerDecision(_) => "decisions.answer_as_orchestrator",
            Self::EscalateDecision(_) => "decisions.escalate",
            Self::MessageTask(_) => "tasks.message",
            Self::SetMemory(_) => "memory.set",
            Self::SetKnowledge(_) => "knowledge.set",
            Self::RemoveKnowledge(_) => "knowledge.remove",
            Self::Route(_) => "coordinator.route",
            Self::Report(_) => "coordinator.report",
            Self::AddRepository(_) => "workstreams.add_repository",
            Self::RemoveRepository(_) => "workstreams.remove_repository",
            Self::Transfer(_) => "workstreams.transfer_work",
            Self::CancelOpen(_) => "tasks.cancel_open",
            Self::Interrupt(_) => "tasks.interrupt",
            Self::Steer(_) => "tasks.steer",
            Self::Recover(_) => "tasks.recover",
            Self::SplitTask(_) => "workstreams.split_task",
            Self::CombineTasks(_) => "workstreams.combine_tasks",
            Self::RemoveTask(_) => "workstreams.remove_task",
            Self::ReassignTask(_) => "workstreams.reassign_task",
            Self::SetTaskPolicy(_) => "workstreams.set_task_policy",
        }
    }

    fn params(&self) -> Result<Value, RpcError> {
        let value = match self {
            Self::Create(request) => serde_json::to_value(request),
            Self::Update(request) => serde_json::to_value(request),
            Self::AddObjective(request) => serde_json::to_value(request),
            Self::Revise(request) => serde_json::to_value(request),
            Self::Propose(exec) => serde_json::to_value(&exec.submit),
            Self::Cancel(request) => serde_json::to_value(request),
            Self::StopWatch(request) => serde_json::to_value(request),
            Self::Retry(request) => serde_json::to_value(request),
            Self::Link(request) => serde_json::to_value(request),
            Self::ReviseTask(exec) => {
                let submit =
                    serde_json::to_value(&exec.task.submit).map_err(|_| RpcError::Internal)?;
                Ok(json!({
                    "task_id": exec.old_task_id,
                    "added_intent": exec.added_intent,
                    "submit": submit,
                }))
            }
            Self::RemoveProject(request) => serde_json::to_value(request),
            Self::RegisterProject(request) => serde_json::to_value(request),
            Self::ArchiveTask(request) => serde_json::to_value(request),
            Self::DiscardTask(request) => serde_json::to_value(request),
            Self::RemoveMemory(request) => serde_json::to_value(request),
            Self::UnlinkTask(request) => serde_json::to_value(request),
            Self::PrioritizeWorkstream(request) => serde_json::to_value(request),
            Self::HoldDecision(request) => serde_json::to_value(request),
            Self::AskDecision(request) => serde_json::to_value(request),
            Self::AnswerDecision(request) => serde_json::to_value(request),
            Self::EscalateDecision(request) => serde_json::to_value(request),
            Self::MessageTask(request) => serde_json::to_value(request),
            Self::SetMemory(request) => serde_json::to_value(request),
            Self::SetKnowledge(request) => serde_json::to_value(request),
            Self::RemoveKnowledge(request) => serde_json::to_value(request),
            Self::Route(request) => serde_json::to_value(request),
            Self::Report(request) => serde_json::to_value(request),
            Self::AddRepository(request) | Self::RemoveRepository(request) => {
                serde_json::to_value(request)
            }
            Self::Transfer(request) => serde_json::to_value(request),
            Self::CancelOpen(request) => serde_json::to_value(request),
            Self::Interrupt(request) => serde_json::to_value(request),
            Self::Steer(request) => serde_json::to_value(request),
            Self::Recover(request) => serde_json::to_value(request),
            Self::SplitTask(exec) => serde_json::to_value(&exec.request),
            Self::CombineTasks(exec) => serde_json::to_value(&exec.request),
            Self::RemoveTask(request) => serde_json::to_value(request),
            Self::ReassignTask(exec) => serde_json::to_value(&exec.request),
            Self::SetTaskPolicy(exec) => serde_json::to_value(&exec.request),
        };
        value.map_err(|_| RpcError::Internal)
    }

    /// Makes the change and returns the id of the record it names as its result.
    fn run(&self, api: &DaemonApi, actor: &str) -> Result<String, ActionError> {
        match self {
            Self::Create(request) => api
                .create_inner(request, actor)
                .map(|workstream| workstream.id)
                .map_err(ActionError::from),
            Self::Update(request) => api
                .update_inner(request, actor)
                .map(|workstream| workstream.id)
                .map_err(ActionError::from),
            Self::AddRepository(request) => api
                .add_repository_inner(request, actor)
                .map(|workstream| workstream.id)
                .map_err(ActionError::from),
            Self::RemoveRepository(request) => api
                .remove_repository_inner(request, actor)
                .map(|workstream| workstream.id)
                .map_err(ActionError::from),
            // The store refuses with a code of its own and writes nothing, so it passes through.
            // The move holds the pause gate, as a link does: a task moved into a suspended
            // workstream must not start between the scheduler's check and its launch.
            Self::Transfer(request) => {
                let _pause = api
                    .config
                    .work_pause_gate
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                api.store
                    .transfer_work(
                        &request.from_workstream_id,
                        &request.to_workstream_id,
                        &request.objective_ids,
                        &request.task_ids,
                        actor,
                    )
                    .map(|_| request.to_workstream_id.clone())
                    .map_err(ActionError::from)
            }
            Self::AddObjective(request) => api
                .add_objective_inner(request, actor)
                .map(|objective| objective.id)
                .map_err(ActionError::from),
            Self::Revise(request) => api
                .revise_objective_inner(request, actor)
                .map(|objective| objective.id)
                .map_err(ActionError::from),
            Self::Propose(exec) => exec.run(api),
            Self::Cancel(request) => {
                api.cancel_task_inner(&request.task_id)?;
                Ok(request.task_id.clone())
            }
            Self::StopWatch(request) => {
                api.stop_pr_watch_for_user(
                    &request.task_id,
                    request.pr_number,
                    crate::executor::unix_now_ms(),
                )?;
                Ok(request.task_id.clone())
            }
            Self::Retry(request) => {
                api.retry_task_inner(&request.task_id)?;
                Ok(request.task_id.clone())
            }
            Self::Link(request) => api
                .link_task_inner(request)
                .map(|link| link.task_id)
                .map_err(ActionError::from),
            Self::ReviseTask(exec) => exec.run(api),
            // Each arm calls a helper that does not take the idempotency gate: this approval holds it
            // (`resolve_as`), and taking it again would wait on itself forever.
            Self::RegisterProject(request) => {
                let root = api.register_repository(&request.path)?;
                Ok(project_code(&root))
            }
            Self::ArchiveTask(request) => {
                let archived = api.archive_tasks_locked(std::slice::from_ref(&request.task_id))?;
                api.release_task_slots(&archived);
                Ok(request.task_id.clone())
            }
            Self::DiscardTask(request) => {
                api.discard_task_locked(&request.task_id)?;
                Ok(request.task_id.clone())
            }
            Self::RemoveMemory(request) => {
                let (kind, scope) = &request.document;
                api.remove_memory_entry_locked(*kind, scope, &request.key)?;
                Ok(format!("{}:{}", request.kind, request.key))
            }
            Self::UnlinkTask(request) => {
                api.unlink_task_locked(&request.workstream_id, &request.task_id)?;
                Ok(request.task_id.clone())
            }
            Self::PrioritizeWorkstream(request) => {
                api.prioritize_workstream_locked(&request.workstream_id)?;
                Ok(request.workstream_id.clone())
            }
            Self::RemoveProject(request) => {
                match api.store.archive_project(&request.project_id) {
                    Ok(_) => Ok(project_code(&request.project_id)),
                    Err(error) => Err(match ArchiveError::of(&error) {
                        // The project has live work. The proposal ends failed, never retried.
                        Some(_) => RpcError::Conflict.into(),
                        None => error.into(),
                    }),
                }
            }
            Self::HoldDecision(request) => api
                .set_hold_inner(
                    HoldSubject::Approval,
                    &request.task_id,
                    &request.until,
                    &hold_id(&request.idempotency_key),
                )
                .map(|hold| format!("hold:{}", hold.id))
                .map_err(ActionError::from),
            Self::AskDecision(request) => api
                .ask_inner(
                    &question_id(&request.idempotency_key),
                    request.task_id.as_deref(),
                    Some(&request.scope),
                    Some(&request.turn_id),
                    &request.question,
                    &request.options,
                    request.recommended,
                    request.key.as_deref(),
                )
                .map(|question| format!("question:{}", question.id))
                .map_err(ActionError::from),
            Self::AnswerDecision(request) => api.orchestrator_answer_question(
                &request.question_id,
                &request.answer,
                &request.reason,
                &request.scope,
                &request.idempotency_key,
            ),
            Self::EscalateDecision(request) => api.orchestrator_escalate_question(
                &request.question_id,
                &request.reason,
                &request.scope,
                &request.idempotency_key,
            ),
            Self::MessageTask(request) => {
                let task = api.store.get(&request.task_id)?;
                let run_agent = task
                    .sessions
                    .last()
                    .map_or(task.contract.agent.as_str(), |session| {
                        session.adapter.as_str()
                    });
                if task.state == TaskState::Running
                    && orchestrator_agents::resume_refusal(run_agent, task.contract.permission)
                        .is_some()
                {
                    return Err(RpcError::Conflict.into());
                }
                if let Some(question) = api.order_conflict(
                    &task,
                    &request.idempotency_key,
                    &request.text,
                    &request.scope,
                )? {
                    return Ok(format!("question:{question}"));
                }
                match api.store.queue_task_message(
                    &request.task_id,
                    &request.idempotency_key,
                    &request.text,
                    MessageAuthor::Orchestrator,
                ) {
                    Ok(()) => {
                        if task.state == TaskState::Running {
                            if let Some(executor) = &api.executor {
                                if let Err(error) =
                                    executor.steer_task(&request.task_id, request.text.clone())
                                {
                                    let err_str = format!("{error:?}");
                                    api.config.diagnostics.warn(
                                        "api",
                                        "task_message_steer_failed",
                                        &[("task_id", &request.task_id), ("error", &err_str)],
                                    );
                                }
                            }
                        }
                        api.wake_resumes();
                        Ok(format!("message:{}", request.task_id))
                    }
                    // Only a waiting/running task takes a message, and only a few at a time.
                    Err(error) => Err(match WaitError::of(&error) {
                        Some(_) => RpcError::Conflict.into(),
                        None => error.into(),
                    }),
                }
            }
            Self::SetMemory(request) => {
                let (kind, scope) = &request.document;
                match api.store.set_memory_entry(
                    *kind,
                    scope,
                    &request.key,
                    &request.text,
                    MemoryWriter::Orchestrator,
                    crate::executor::unix_now_ms(),
                )? {
                    MemoryWriteOutcome::OverBudget(_) => Err(ActionError::Code(OVER_BUDGET)),
                    _ => Ok(memory_result(*kind, &request.key)),
                }
            }
            Self::SetKnowledge(request) => {
                let owner = knowledge_owner(
                    request.workstream_id.as_deref(),
                    request.project_id.as_deref(),
                )?;
                let outcome = api.store.set_document(
                    &owner,
                    DocumentInput {
                        key: request.key.clone(),
                        kind: request.document,
                        title: request.title.clone(),
                        summary: request.summary.clone(),
                        body: request.body.clone(),
                    },
                    DocumentWriter::Orchestrator,
                    crate::executor::unix_now_ms(),
                )?;
                match outcome {
                    DocumentWriteOutcome::Refused(refusal) => {
                        Err(ActionError::Code(refusal.code()))
                    }
                    _ => Ok(knowledge_result(&request.key)),
                }
            }
            Self::RemoveKnowledge(request) => {
                let owner = knowledge_owner(
                    request.workstream_id.as_deref(),
                    request.project_id.as_deref(),
                )?;
                match api.store.remove_document(
                    &owner,
                    &request.key,
                    DocumentWriter::Orchestrator,
                    crate::executor::unix_now_ms(),
                )? {
                    // An absent key means the removal already holds, so a recovery rerun of a
                    // committed removal succeeds.
                    RemoveOutcome::Removed | RemoveOutcome::NotFound => {
                        Ok(knowledge_result(&request.key))
                    }
                    RemoveOutcome::Refused(refusal) => Err(ActionError::Code(refusal.code())),
                }
            }
            Self::Route(request) => api
                .store
                .create_routed_request_for_target(
                    &request.request_id,
                    &request.target,
                    &request.work,
                    &request.origin_proposal_id,
                )
                .map(|routed| format!("request:{}", routed.id))
                .map_err(coordinator_error),
            Self::CancelOpen(request) => api
                .cancel_open_tasks_inner(
                    request.project_id.as_deref(),
                    request.workstream_id.as_deref(),
                    request.states.as_deref(),
                    &request.idempotency_key,
                )
                .map_err(ActionError::from),
            Self::Interrupt(request) => api
                .interrupt_task_inner(&request.task_id)
                .map(|_| request.task_id.clone())
                .map_err(ActionError::from),
            // The orchestrator's words reach the worker attributed to it, not to the user. A pending user
            // order holds them back, as it holds a task message back (`order_conflict`).
            Self::Steer(request) => {
                let task = api.store.get(&request.task_id)?;
                if let Some(question) = api.order_conflict(
                    &task,
                    &request.idempotency_key,
                    &request.text,
                    &request.scope,
                )? {
                    return Ok(format!("question:{question}"));
                }
                api.steer_task_inner(
                    &request.task_id,
                    &request.idempotency_key,
                    &request.text,
                    MessageAuthor::Orchestrator,
                )
                .map(|_| request.task_id.clone())
                .map_err(ActionError::from)
            }
            Self::Recover(request) => {
                let task = api.store.get(&request.task_id)?;
                if let Some(question) = api.order_conflict(
                    &task,
                    &request.idempotency_key,
                    &request.text,
                    &request.scope,
                )? {
                    return Ok(format!("question:{question}"));
                }
                api.recover_task_inner(
                    &request.task_id,
                    &request.idempotency_key,
                    &request.text,
                    MessageAuthor::Orchestrator,
                )
                .map(|_| request.task_id.clone())
                .map_err(ActionError::from)
            }
            Self::SplitTask(exec) => {
                replacement_result(api.split_task_locked(&exec.request, exec.unattended))
            }
            Self::CombineTasks(exec) => {
                replacement_result(api.combine_tasks_locked(&exec.request, exec.unattended))
            }
            Self::RemoveTask(request) => api
                .remove_task_locked(request)
                .map(|_| request.task_id.clone())
                .map_err(ActionError::from),
            Self::ReassignTask(exec) => {
                replacement_result(api.reassign_task_locked(&exec.request, exec.unattended))
            }
            Self::SetTaskPolicy(exec) => {
                replacement_result(api.set_task_policy_locked(&exec.request, exec.unattended))
            }
            Self::Report(request) => api
                .store
                .record_coordinator_report_for_target(
                    &request.report_id,
                    &request.target,
                    request.verb,
                    request.request_id.as_deref(),
                    request.key.as_deref(),
                    &request.note,
                    &request.origin_proposal_id,
                )
                .map(|report| format!("report:{}", report.id))
                .map_err(coordinator_error),
        }
    }

    /// The id of a change already committed, found from the record it
    /// would have stored. Used only when a stopped process left its claim open.
    fn effect_exists(&self, api: &DaemonApi, actor: &str) -> Result<Option<String>, ActionError> {
        let found = match self {
            Self::Create(request) => api
                .store
                .get_workstream(&idempotency::stable_id(
                    "workstream",
                    &request.idempotency_key,
                ))
                .map(|workstream| workstream.id),
            Self::AddObjective(request) => api
                .store
                .get_objective(&idempotency::stable_id(
                    "objective",
                    &request.idempotency_key,
                ))
                .map(|objective| objective.id),
            Self::Update(request) => {
                return revised_by(
                    api,
                    "workstream",
                    &request.workstream_id,
                    request.expected_revision,
                    actor,
                )
                .map_err(ActionError::from)
            }
            Self::AddRepository(request) | Self::RemoveRepository(request) => {
                return revised_by(
                    api,
                    "workstream",
                    &request.workstream_id,
                    request.expected_revision,
                    actor,
                )
                .map_err(ActionError::from)
            }
            Self::Revise(request) => {
                return revised_by(
                    api,
                    "objective",
                    &request.objective_id,
                    request.expected_revision,
                    actor,
                )
                .map_err(ActionError::from)
            }
            Self::Propose(exec) => return exec.effect_exists(api),
            Self::Transfer(request) => return transfer_effect(api, request, actor),
            Self::Cancel(request) => return cancel_effect(api, &request.task_id),
            Self::StopWatch(request) => return stop_watch_effect(api, request),
            Self::Retry(request) => return retry_effect(api, &request.task_id),
            Self::Link(request) => return link_effect(api, request),
            Self::ReviseTask(exec) => return exec.effect_exists(api),
            Self::RegisterProject(request) => return register_effect(api, &request.path),
            // These RPCs carry an idempotency key, so a rerun replays the stored reply.
            Self::ArchiveTask(_)
            | Self::DiscardTask(_)
            | Self::RemoveMemory(_)
            | Self::UnlinkTask(_)
            | Self::PrioritizeWorkstream(_) => return Ok(None),
            // A knowledge write stores no reply, so a rerun writes it again. The store confirms the
            // same content and renews its time, and a removal of an absent key holds.
            Self::SetKnowledge(_) | Self::RemoveKnowledge(_) => return Ok(None),
            Self::RemoveProject(request) => {
                return match api.store.project_is_archived(&request.project_id) {
                    Ok(true) => Ok(Some(project_code(&request.project_id))),
                    Ok(false) | Err(StoreError::RecordNotFound { .. }) => Ok(None),
                    Err(error) => Err(error.into()),
                }
            }
            Self::HoldDecision(request) => {
                let id = hold_id(&request.idempotency_key);
                return Ok(api
                    .store
                    .decision_hold(&id)?
                    .map(|hold| format!("hold:{}", hold.id)));
            }
            Self::AskDecision(request) => {
                let id = question_id(&request.idempotency_key);
                return Ok(api
                    .store
                    .decision_question(&id)?
                    .map(|question| format!("question:{}", question.id)));
            }
            // The change and its decision-log row commit together, so the row says the action ran.
            Self::AnswerDecision(request) => {
                return api.routed_decision_result(
                    &request.question_id,
                    "answered_question",
                    &request.idempotency_key,
                );
            }
            Self::EscalateDecision(request) => {
                return api.routed_decision_result(
                    &request.question_id,
                    "escalated_question",
                    &request.idempotency_key,
                );
            }
            Self::MessageTask(request) => {
                return Ok(api
                    .store
                    .task_message_queued(&request.idempotency_key)?
                    .then(|| format!("message:{}", request.task_id)));
            }
            // The write is done when the entry holds this text.
            Self::SetMemory(request) => {
                let (kind, scope) = &request.document;
                let entries = api.store.memory_entries(*kind, scope)?;
                return Ok(entries
                    .iter()
                    .any(|entry| entry.key == request.key && entry.text == request.text)
                    .then(|| memory_result(*kind, &request.key)));
            }
            Self::Route(request) => {
                return Ok(api
                    .store
                    .routed_request(&request.request_id)?
                    .map(|routed| format!("request:{}", routed.id)));
            }
            // A bulk cancel that stopped mid-way is rerun: it cancels what is still open under the
            // filters the user approved, and each finished task is skipped.
            Self::CancelOpen(_) => return Ok(None),
            // The worker is no longer running, which is what the interrupt is for.
            Self::Interrupt(request) => {
                return Ok(find_task(api, &request.task_id)?
                    .filter(|task| task.state != TaskState::Running)
                    .map(|_| request.task_id.clone()));
            }
            // A text is queued under the execution key, so the queue shows whether it went in.
            Self::Steer(request) => {
                return Ok(api
                    .store
                    .task_message_queued(&request.idempotency_key)?
                    .then(|| request.task_id.clone()));
            }
            Self::Recover(request) => {
                return Ok(api
                    .store
                    .task_message_queued(&request.idempotency_key)?
                    .then(|| request.task_id.clone()));
            }
            Self::SplitTask(exec) => {
                return replacement_effect(
                    api,
                    "workstreams.split_task",
                    &exec.request.idempotency_key,
                )
            }
            Self::CombineTasks(exec) => {
                return replacement_effect(
                    api,
                    "workstreams.combine_tasks",
                    &exec.request.idempotency_key,
                )
            }
            Self::ReassignTask(exec) => {
                return replacement_effect(
                    api,
                    "workstreams.reassign_task",
                    &exec.request.idempotency_key,
                )
            }
            Self::SetTaskPolicy(exec) => {
                return replacement_effect(
                    api,
                    "workstreams.set_task_policy",
                    &exec.request.idempotency_key,
                )
            }
            // Gone from the workstream: unlinked, or linked to no workstream of this one.
            Self::RemoveTask(request) => {
                return Ok(api
                    .store
                    .workstream_task_link(&request.task_id)?
                    .is_none_or(|link| link.workstream_id != request.workstream_id)
                    .then(|| request.task_id.clone()));
            }
            Self::Report(request) => {
                return Ok(api
                    .store
                    .coordinator_report(&request.report_id)?
                    .map(|report| format!("report:{}", report.id)));
            }
        };
        match found {
            Ok(id) => Ok(Some(id)),
            Err(WorkstreamStoreError::NotFound { .. }) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }
}

impl ProposeExec {
    /// The task this proposal makes. It derives from the execution key, so a rerun
    /// after a stop finds the task the first run made.
    fn task_id(&self) -> String {
        idempotency::stable_id("task", &self.submit.idempotency_key)
    }

    /// The cloud guard a task passes before it is written or admitted: authority, protocol, then a queue
    /// slot (DPES-882). A local task passes.
    fn cloud_guard(api: &DaemonApi, contract: &TaskContract) -> Result<(), RpcError> {
        if contract.execution_target != Some(ExecutionTarget::Cloud) {
            return Ok(());
        }
        api.cloud_admission(
            &contract.project_id,
            contract.kind,
            &contract.agent,
            contract.model_selection.as_ref(),
        )
    }

    /// Makes the task, admits it, links it and wakes the executor. Every step is safe
    /// to repeat, so a rerun after a stop only does what is still missing.
    fn run(&self, api: &DaemonApi) -> Result<String, ActionError> {
        let task_id = self.task_id();
        let link = self.link_target(api)?;
        // A stopped run may have created the task and never admitted it. Either way a cloud task passes
        // the cloud guard before it is written or admitted (DPES-882).
        let (created, target) = match find_task(api, &task_id)? {
            Some(task) => {
                let pending = task.state == TaskState::Created;
                if pending {
                    Self::cloud_guard(api, &task.contract)?;
                }
                (pending, task.contract.execution_target)
            }
            None => {
                Self::preflight(api, link.as_ref())?;
                self.preflight_owner(api)?;
                let submit = TaskSubmitParams {
                    idempotency_key: self.submit.idempotency_key.clone(),
                    contract: if self.apply_dispatch_defaults {
                        api.resolve_dispatch_defaults(&self.submit.contract)?
                    } else {
                        self.submit.contract.clone()
                    },
                };
                // Actions run under the mutation gate: do not probe a CLI here. These
                // defaults were checked on save; the executor rechecks before launching.
                let checked = api.checked_contract_without_catalog(
                    &submit,
                    &submit.idempotency_key,
                    self.unattended,
                )?;
                Self::cloud_guard(api, &checked.contract)?;
                api.store
                    .create_from_orchestrator(&checked.contract, &checked.assignment)?;
                (true, checked.contract.execution_target)
            }
        };
        if let Some(link) = &link {
            api.link_task_inner(&LinkTaskParams {
                workstream_id: link.workstream_id.clone(),
                task_id: task_id.clone(),
                objective_id: link.objective_id.clone(),
                idempotency_key: self.submit.idempotency_key.clone(),
            })?;
        }
        // The owner is written before the task is admitted, so no event of a coordinator's task
        // is ever read as the global orchestrator's (DPES-1108 phase 7).
        if let Some(owner) = &self.owner {
            match &owner.target {
                CoordinatorTarget::Workstream(workstream_id) => {
                    if let Some(request_id) = owner.request_id.as_deref() {
                        api.store
                            .set_task_workstream_request(&task_id, workstream_id, request_id)
                            .map_err(coordinator_error)?;
                    }
                }
            }
        }
        // Then its origin, then admitted: a task the orchestrator starts itself is never queued
        // without the user turn or routed request it cites (DPES-1108 phase 5). A routed origin
        // is checked against the owner just written.
        if created {
            self.record_origin(api, &task_id)?;
            api.admit_written(&task_id, target)?;
        }
        if let Some(record) = &self.delivery_override {
            api.store
                .record_task_override(&TaskOverride {
                    task_id: task_id.clone(),
                    ..record.clone()
                })
                .map_err(authority_error)?;
        }
        // Written once, right after the task exists. A rerun finds the same link and
        // changes nothing.
        if let Some(source) = &self.promote_from {
            api.store
                .add_task_lineage(&task_id, source, LineageRelation::PromotedFrom, None)
                .map_err(lineage_error)?;
        }
        api.wake_executor();
        Ok(task_id)
    }

    /// Writes the origin of a task the orchestrator starts itself. The store refuses an origin
    /// that is not a user turn, or a routed request the task does not serve or that is answered;
    /// the task then stays `Created` and never runs.
    fn record_origin(&self, api: &DaemonApi, task_id: &str) -> Result<(), ActionError> {
        let recorded = match &self.origin {
            None => return Ok(()),
            Some(TaskOriginPlan::UserTurn {
                turn_id,
                proposal_id,
            }) => api.store.record_task_origin(task_id, turn_id, proposal_id),
            Some(TaskOriginPlan::RoutedRequest {
                request_id,
                proposal_id,
            }) => api
                .store
                .record_task_routed_origin(task_id, request_id, proposal_id),
            Some(TaskOriginPlan::WakeTurn {
                turn_id,
                proposal_id,
            }) => api
                .store
                .record_task_wake_origin(task_id, turn_id, proposal_id),
        };
        recorded.map(|_| ()).map_err(authority_error)
    }

    /// Refuses, before the task exists, a request the task could not serve: unknown, of
    /// another project, or already answered. No task is made that cannot be owned.
    fn preflight_owner(&self, api: &DaemonApi) -> Result<(), ActionError> {
        let Some(Owner {
            target,
            request_id: Some(request_id),
        }) = &self.owner
        else {
            return Ok(());
        };
        let open = api
            .store
            .routed_request(request_id)?
            .is_some_and(|request| request.target == *target && !request.answered);
        if open {
            Ok(())
        } else {
            Err(RpcError::Conflict.into())
        }
    }

    /// The workstream the task joins: the one the proposal named, or the default
    /// workstream, made on first use. An archived default leaves the task unlinked.
    fn link_target(&self, api: &DaemonApi) -> Result<Option<LinkTarget>, ActionError> {
        if self.link.is_some() || !self.default_link {
            return Ok(self.link.clone());
        }
        let workstream = api.global_tasks_workstream()?;
        Ok(
            (workstream.state != WorkstreamState::Archived).then_some(LinkTarget {
                workstream_id: workstream.id,
                objective_id: None,
            }),
        )
    }

    /// Whether the task exists, which means a stopped run got that far. The steps it
    /// did not reach run now, so the proposal ends with the task admitted and linked.
    fn effect_exists(&self, api: &DaemonApi) -> Result<Option<String>, ActionError> {
        match find_task(api, &self.task_id())? {
            Some(_) => self.run(api).map(Some),
            None => Ok(None),
        }
    }

    /// Refuses a link the store would refuse before the task exists, so no task is
    /// made that cannot be linked. Every workstream writer takes the gate the caller
    /// holds, so the answer cannot change before the link is made.
    fn preflight(api: &DaemonApi, link: Option<&LinkTarget>) -> Result<(), ActionError> {
        let Some(link) = link else {
            return Ok(());
        };
        if api.store.get_workstream(&link.workstream_id)?.state == WorkstreamState::Archived {
            return Err(WorkstreamStoreError::Rule(WorkstreamRuleError::WorkstreamArchived).into());
        }
        if let Some(objective_id) = &link.objective_id {
            let objective = api.store.get_objective(objective_id)?;
            if objective.workstream_id != link.workstream_id {
                return Err(WorkstreamStoreError::ObjectiveMismatch {
                    objective_id: objective_id.clone(),
                    workstream_id: link.workstream_id.clone(),
                }
                .into());
            }
        }
        Ok(())
    }
}

impl ReviseTaskExec {
    /// Admits the new task, then asks the old one to stop, then links the two. Every step
    /// is safe to repeat and the new task id derives from the execution key, so a rerun
    /// after a stop only does what is still missing and never makes a second task.
    fn run(&self, api: &DaemonApi) -> Result<String, ActionError> {
        if find_task(api, &self.task.task_id())?.is_none() {
            self.preflight(api)?;
        }
        let new_task_id = self.task.run(api)?;
        if let Err(error) = self.stop_old(api) {
            // The proposal fails, so the new task must not be left queued beside a running
            // old one. A cancel that fails too leaves the proposal approved to try again.
            return match api.cancel_task_inner(&new_task_id) {
                Ok(_) => Err(error),
                Err(_) => Err(ActionError::Retry),
            };
        }
        api.store
            .add_task_lineage(
                &new_task_id,
                &self.old_task_id,
                LineageRelation::RevisedFrom,
                Some(&self.added_intent),
            )
            .map_err(lineage_write_error)?;
        Ok(new_task_id)
    }

    /// Whether the new task exists, which means a stopped run got that far. The steps it
    /// did not reach run now.
    fn effect_exists(&self, api: &DaemonApi) -> Result<Option<String>, ActionError> {
        match find_task(api, &self.task.task_id())? {
            Some(_) => self.run(api).map(Some),
            None => Ok(None),
        }
    }

    /// Refuses a revise that could not stop the old task, before anything is made. Only a
    /// queued, waiting or verifying task, or a running one whose owner is alive, can be asked
    /// to stop.
    /// A finished task is not revised: `task.retry` and `task.propose` start new work.
    fn preflight(&self, api: &DaemonApi) -> Result<(), ActionError> {
        let old = find_task(api, &self.old_task_id)?.ok_or(RpcError::NotFound)?;
        match old.state {
            TaskState::Queued | TaskState::Verifying | TaskState::Waiting => {}
            TaskState::Running => {
                api.require_live_cancellation_owner(&self.old_task_id)?;
                // No owner at all passes the check above and leaves nothing to take the request.
                let owned = api
                    .store
                    .open_cancellation_owners()?
                    .iter()
                    .any(|owner| owner.task_id == self.old_task_id);
                if !owned {
                    return Err(RpcError::Conflict.into());
                }
            }
            _ => return Err(RpcError::Conflict.into()),
        }
        if api.store.project_is_archived(&old.contract.project_id)? {
            return Err(RpcError::Conflict.into());
        }
        Ok(())
    }

    /// Asks the old task to stop, through the path `task.cancel` uses. Already asked, or
    /// already finished while the new task was made, counts as done. The old worktree and
    /// branch are never touched from here.
    fn stop_old(&self, api: &DaemonApi) -> Result<(), ActionError> {
        if cancel_effect(api, &self.old_task_id)?.is_some() {
            return Ok(());
        }
        let old = find_task(api, &self.old_task_id)?.ok_or(RpcError::NotFound)?;
        if matches!(
            old.state,
            TaskState::Queued | TaskState::Running | TaskState::Verifying
        ) {
            api.cancel_task_inner(&self.old_task_id)?;
        }
        Ok(())
    }
}

/// The contract refusal a `task.propose` meets, as the sink and the approval check it. A
/// project with no usable root is refused first, because nothing else about the task can run
/// there. A dependency that names no task is refused: the scheduler would wait on it forever. A
/// `promote_from` whose source is not a finished scout of the same project with a relayed report
/// is refused too. Any other proposal is not refused. An unreadable store refuses, so nothing
/// passes on a guess.
pub(super) fn task_denial(
    store: &SqliteStore,
    roots: &dyn ProjectRoots,
    propose: &ProposeTask,
) -> Option<Denial> {
    if let Some(denial) = root_denial(store, roots, &propose.project) {
        return Some(denial);
    }
    if dependency_missing(store, &propose.dependencies) {
        return Some(orchestrator_core::task_envelope::Denial::Contract);
    }
    // A cloud run is judged by the cloud protocol, not by the local task mappings (DPES-882).
    let cloud = propose.execution_target == Some(ExecutionTarget::Cloud);
    if cloud && cloud_harness_refused(propose) {
        return Some(orchestrator_core::task_envelope::Denial::Contract);
    }
    // A level the agent has no task mapping for is refused now, so the orchestrator hears of it in
    // its next snapshot rather than when the user approves a card that cannot run.
    // The settings agent has no task mapping of its own: its agent is chosen when the task runs, and checked then.
    if let Some(level) = propose
        .permission
        .filter(|_| !cloud && propose.agent != "default")
    {
        if orchestrator_agents::permission::task_profile(&propose.agent, level).is_none() {
            return Some(orchestrator_core::task_envelope::Denial::Contract);
        }
    }
    let source = propose.promote_from.as_deref()?;
    let scout_project = promotable_scout(store, source).ok().flatten();
    let same_project = scout_project
        .zip(super::projects_defaults::project_id_for_code(
            store,
            &propose.project,
        ))
        .is_some_and(|(scout, own)| scout == own);
    (!same_project || propose.task_kind != TaskKind::Implement)
        .then_some(orchestrator_core::task_envelope::Denial::Contract)
}

/// The block with the saved default level written into each `task.propose` that names none. The card then
/// shows, and its digest binds, the level the task will run at; a later change of the default leaves the card
/// as it is. An unreadable setting leaves the block as it is.
pub(super) fn with_default_task_permission(store: &SqliteStore, block: ActionBlock) -> ActionBlock {
    match store.orchestrator_settings() {
        Ok(settings) => block.with_task_permission(settings.default_task_permission),
        Err(_) => block,
    }
}

/// Whether the cloud protocol refuses a cloud proposal's harness, the list cloud admission checks at
/// execution. The model and effort are not judged here: a dispatch default may still fill them (DPES-882).
fn cloud_harness_refused(propose: &ProposeTask) -> bool {
    propose.agent != "default" && !CLOUD_HARNESSES.contains(&propose.agent.as_str())
}

/// The refusal a grant-approved proposal meets when it must stay a card, or `None`. Only a task proposal or
/// a plan change can meet one. A grant never starts what the matcher would not have approved.
fn card_only_code(
    api: &DaemonApi,
    proposal: &ActionProposal,
    policy: UnattendedTaskPolicy,
) -> Result<Option<&'static str>, RpcError> {
    let Ok(action) = serde_json::from_str::<Action>(&proposal.params_json) else {
        return Ok(None);
    };
    match &action {
        Action::TaskPropose(propose) => Ok(propose
            .card_only_refusal_with(policy)
            .map(AutonomyRefusal::code)),
        Action::WorkstreamSplitTask(_)
        | Action::WorkstreamCombineTasks(_)
        | Action::WorkstreamReassignTask(_)
        | Action::WorkstreamSetTaskPolicy(_) => api
            .plan_refusal(&action, policy)
            .map(|refusal| refusal.map(AutonomyRefusal::code))
            .map_err(|()| RpcError::Internal),
        _ => Ok(None),
    }
}

/// Whether some dependency names no stored task. An unreadable store counts as missing, so a
/// proposal is refused on a guess rather than admitted.
fn dependency_missing(store: &SqliteStore, dependencies: &[String]) -> bool {
    dependencies
        .iter()
        .any(|dependency| store.get(dependency).is_err())
}

/// The project of `task_id` when it is a scout that succeeded and whose report the user has
/// had relayed: the one condition a promotion asks of its source. `None` for a task that is
/// gone, is not a scout, has not succeeded, or has a report nobody relayed.
fn promotable_scout(store: &SqliteStore, task_id: &str) -> Result<Option<String>, StoreError> {
    let task = match store.get(task_id) {
        Ok(task) => task,
        Err(StoreError::NotFound(_)) => return Ok(None),
        Err(error) => return Err(error),
    };
    if task.contract.kind != TaskKind::Investigate || task.state != TaskState::Succeeded {
        return Ok(None);
    }
    let relayed = store
        .task_report(task_id)?
        .is_some_and(|report| report.relayed_at.is_some());
    Ok(relayed.then_some(task.contract.project_id))
}

/// The id of the hold an execution under `key` makes.
/// The result a `memory.set` names: the kind and key it wrote.
fn memory_result(kind: MemoryKind, key: &str) -> String {
    format!("{}:{key}", kind.as_str())
}

/// The result a `knowledge.set` or a `knowledge.remove` names: the key it wrote or removed.
fn knowledge_result(key: &str) -> String {
    format!("knowledge:{key}")
}

/// The workstream a proposal names, or the one its `workstream_ref` resolves to: the create it
/// joins, which has executed by the time the proposal runs.
fn workstream_of(
    workstream_id: Option<String>,
    parent: Option<&ActionProposal>,
) -> Result<String, ActionError> {
    match (workstream_id, parent) {
        (Some(workstream_id), _) => Ok(workstream_id),
        (None, Some(parent)) => parent.result_ref.clone().ok_or(INVALID.into()),
        (None, None) => Err(INVALID.into()),
    }
}

/// The document scope of the conversation a proposal came from: `conversation:global`,
/// `conversation:workstream:<id>` or `conversation:project:<id>`.
pub(super) fn proposal_memory_scope(
    proposal: &ActionProposal,
) -> Result<MemoryScope, &'static str> {
    proposal
        .scope
        .strip_prefix("conversation:")
        .and_then(MemoryScope::parse)
        .ok_or(INVALID)
}

/// The decision log's scope of a conversation scope: its kind and, for a workstream or a project,
/// its id.
pub(super) fn decision_scope(scope: &MemoryScope) -> (&'static str, Option<&str>) {
    match scope {
        MemoryScope::Global => ("global", None),
        MemoryScope::Workstream(id) => ("workstream", Some(id.as_str())),
        MemoryScope::Project(id) => ("project", Some(id.as_str())),
    }
}

fn hold_id(key: &str) -> String {
    idempotency::stable_id("hold", key)
}

fn question_id(key: &str) -> String {
    idempotency::stable_id("question", key)
}

/// An authority refusal (an origin that is not a user turn, a conflicting record) is a conflict.
/// Any other store failure is internal.
fn authority_error(error: StoreError) -> ActionError {
    match AuthorityError::of(&error) {
        Some(_) => RpcError::Conflict.into(),
        None => error.into(),
    }
}

/// The id of the routed request an execution under `key` makes: `r-` and 16 hex digits, the
/// correlation id the coordinator and its reports name.
pub(super) fn request_id(key: &str) -> String {
    let full = idempotency::stable_id("r", key);
    full.chars().take(18).collect()
}

/// A coordinator refusal is a conflict, or not found for a coordinator that is not active. Any
/// other store failure is internal.
fn coordinator_error(error: StoreError) -> ActionError {
    match CoordinatorError::of(&error) {
        Some(CoordinatorError::NotActive) => RpcError::NotFound.into(),
        Some(CoordinatorError::RouteRequestStillOpen) => ActionError::Refused(
            "route_request_still_open",
            "The workstream already has an unanswered request. Wait for its coordinator's answer.",
        ),
        Some(CoordinatorError::SubWorkstreamDirectRoute) => ActionError::Refused(
            "sub_workstream_direct_route_refused",
            SUB_WORKSTREAM_DIRECT_ROUTE_DETAIL,
        ),
        Some(_) => RpcError::Conflict.into(),
        None => error.into(),
    }
}

/// A lineage refusal is a conflict, whatever its cause. Any other store failure is internal.
fn lineage_error(error: StoreError) -> ActionError {
    match LineageError::of(&error) {
        Some(_) => RpcError::Conflict.into(),
        None => error.into(),
    }
}

/// The objective of the task a `task.revise` makes: the old one, a fixed heading and the
/// added instruction.
pub(super) fn revised_objective(old: &str, added_intent: &str) -> String {
    format!("{old}\n\nAdded instruction from the user:\n{added_intent}")
}

/// A refused lineage link is a conflict. Any other failure to write the link of a revise
/// is retried: the old task is already stopped, and a rerun finds the new task by its id
/// and writes the same link.
pub(super) fn lineage_write_error(error: StoreError) -> ActionError {
    match LineageError::of(&error) {
        Some(_) => RpcError::Conflict.into(),
        None => ActionError::Retry,
    }
}

/// The task, or `None` when no such task exists.
fn find_task(api: &DaemonApi, task_id: &str) -> Result<Option<TaskRecord>, ActionError> {
    match api.store.get(task_id) {
        Ok(task) => Ok(Some(task)),
        Err(StoreError::NotFound(_)) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Whether `path` is missing or is not a directory. Other metadata failures do not
/// decide the result; Git or a later store check preserves their own error behavior.
fn registration_path_state(path: &str) -> bool {
    match std::fs::metadata(path) {
        Ok(metadata) => !metadata.is_dir(),
        Err(error) => matches!(
            error.kind(),
            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
        ),
    }
}

/// Whether the repository at `path` is already registered and not removed: the project's code.
pub(super) fn register_effect(api: &DaemonApi, path: &str) -> Result<Option<String>, ActionError> {
    if registration_path_state(path) {
        return Ok(None);
    }
    let root = match DaemonApi::registration_root(path) {
        Ok(root) => root,
        Err(RpcError::InvalidParams | RpcError::InvalidParamsDetail(_)) => return Ok(None),
        Err(error) => {
            // Git can race with removal after the first metadata check. Recheck only
            // for a missing/non-directory path; otherwise preserve the Git error.
            if registration_path_state(path) {
                return Ok(None);
            }
            return Err(ActionError::Rpc(error));
        }
    };
    // A claim may have committed before the project write. Only a missing row is
    // evidence that it is safe to repeat the write. Other store errors must retry.
    match api.store.get_project(&root) {
        Ok(project) if project.root_path == root => {
            Ok((!api.store.project_is_archived(&root)?).then(|| project_code(&root)))
        }
        Ok(_) | Err(StoreError::RecordNotFound { .. }) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// A cancel's effect is in place when the task is cancelled, or when its owner has a
/// cancellation request open. The task itself stops later, when the owner confirms.
fn cancel_effect(api: &DaemonApi, task_id: &str) -> Result<Option<String>, ActionError> {
    let Some(task) = find_task(api, task_id)? else {
        return Ok(None);
    };
    let requested = match task.state {
        TaskState::Cancelled => true,
        TaskState::Running => matches!(
            api.store.cancellation_status_for_task(task_id)?,
            Some(CancellationStatus::Pending | CancellationStatus::Confirmed)
        ),
        _ => false,
    };
    Ok(requested.then(|| task_id.to_owned()))
}

/// The effect of `pr.stop_watch` is in place once the watch of the task's open pull request stopped at
/// the user's word. A rerun then replays the stored result rather than stopping again.
fn stop_watch_effect(
    api: &DaemonApi,
    request: &StopWatchParams,
) -> Result<Option<String>, ActionError> {
    let Some(pr) = api.store.pull_request(&request.task_id)? else {
        return Ok(None);
    };
    if pr.number != request.pr_number {
        return Ok(None);
    }
    let stopped = api
        .store
        .pull_request_watch(&request.task_id)?
        .is_some_and(|watch| {
            watch.watch_state == orchestrator_store::WatchState::Stopped
                && watch.stopped_reason.as_deref() == Some(super::pr_watch::USER_STOPPED)
        });
    Ok(stopped.then(|| request.task_id.clone()))
}

/// A retry's effect is in place when the task left `Failed` or `VerificationFailed`
/// and its journal records a retry. Only a retry leaves either state, but a task that
/// never failed has no retry to find, so it is rerun and refused.
fn retry_effect(api: &DaemonApi, task_id: &str) -> Result<Option<String>, ActionError> {
    let Some(task) = find_task(api, task_id)? else {
        return Ok(None);
    };
    let retried = match task.state {
        TaskState::Failed | TaskState::VerificationFailed => false,
        _ => task.events.contains(&AuditEvent::RetryScheduled),
    };
    Ok(retried.then(|| task_id.to_owned()))
}

/// A plan change that replaces tasks is in place once its first replacement exists: the store writes
/// every replacement and every cancel of one change in one transaction.
fn replacement_effect(
    api: &DaemonApi,
    method: &str,
    key: &str,
) -> Result<Option<String>, ActionError> {
    Ok(find_task(api, &replacement_task_id(method, key))?.map(|task| task.contract.id))
}

/// The result of a plan change that replaces tasks: the first task it made. Every change makes one.
fn replacement_result(reply: Result<Value, RpcError>) -> Result<String, ActionError> {
    reply?["created"][0]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| ActionError::from(RpcError::Internal))
}

/// Whether every task it names is linked to `workstream`.
fn tasks_in_workstream(
    api: &DaemonApi,
    task_ids: &[String],
    workstream: &str,
) -> Result<bool, ActionError> {
    for task_id in task_ids {
        if !api.task_in_workstream(task_id, workstream)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// A link's effect is in place when the task already serves the requested target.
/// The destination, when this proposal's own transfer committed: the destination's history holds a
/// revision the proposal's actor wrote, and every objective and task it names is in the
/// destination. Work that only happens to be there, moved by another proposal, is no effect of this
/// one. A stopped process that moved the work is not made to move it twice.
fn transfer_effect(
    api: &DaemonApi,
    request: &TransferParams,
    actor: &str,
) -> Result<Option<String>, ActionError> {
    let moved_by_this = api
        .store
        .workstream_revisions("workstream", &request.to_workstream_id)?
        .iter()
        .any(|revision| revision.actor == actor);
    if !moved_by_this {
        return Ok(None);
    }
    for objective_id in &request.objective_ids {
        match api.store.get_objective(objective_id) {
            Ok(objective) if objective.workstream_id == request.to_workstream_id => {}
            Ok(_) | Err(WorkstreamStoreError::NotFound { .. }) => return Ok(None),
            Err(error) => return Err(error.into()),
        }
    }
    for task_id in &request.task_ids {
        let link = api.store.workstream_task_link(task_id)?;
        if link.is_none_or(|link| link.workstream_id != request.to_workstream_id) {
            return Ok(None);
        }
    }
    Ok(Some(request.to_workstream_id.clone()))
}

fn link_effect(api: &DaemonApi, request: &LinkTaskParams) -> Result<Option<String>, ActionError> {
    let link = api.store.workstream_task_link(&request.task_id)?;
    Ok(link
        .filter(|link| {
            link.workstream_id == request.workstream_id && link.objective_id == request.objective_id
        })
        .map(|link| link.task_id))
}

impl DaemonApi {
    /// The contract refusal a pending proposal meets on approve: a promotion whose scout moved on, a
    /// dependency that is gone, or a plan change whose replacement the chat envelope does not grant.
    /// Local reads only. `None` for any other proposal.
    pub(super) fn recheck_proposal_contract(
        &self,
        proposal: &ActionProposal,
    ) -> Result<Option<orchestrator_core::task_envelope::Denial>, RpcError> {
        let Ok(action) = serde_json::from_str::<Action>(&proposal.params_json) else {
            return Ok(None);
        };
        match &action {
            Action::TaskPropose(propose) => Ok(task_denial(
                &self.store,
                self.project_roots.as_ref(),
                propose,
            )),
            Action::WorkstreamSplitTask(_)
            | Action::WorkstreamCombineTasks(_)
            | Action::WorkstreamReassignTask(_)
            | Action::WorkstreamSetTaskPolicy(_) => self.plan_envelope_denial(&action),
            _ => Ok(None),
        }
    }

    /// The envelope's refusal of the replacement a plan change makes: its delivery and execution target must
    /// be granted for the project of the task it replaces.
    fn plan_envelope_denial(
        &self,
        action: &Action,
    ) -> Result<Option<orchestrator_core::task_envelope::Denial>, RpcError> {
        let Some(shape) = self.plan_shape(action).map_err(map_store_error)? else {
            return Ok(None);
        };
        let envelope = envelope_for(&self.store, Some(&shape.project_id), shape.kind)
            .map_err(map_store_error)?;
        Ok(grant_denial(
            &envelope,
            shape.delivery,
            shape.execution_target,
        ))
    }

    /// The pending-order check a task message makes before its text queues (firstmate cutover step 3). When an
    /// undelivered user order already waits on the task, the text is not queued: a live worker is interrupted,
    /// and a conflict question quoting both orders is raised for the user. Returns the question's id, or `None`
    /// when the text may queue. `task.message`, `task.steer` and `task.recover` all meet it.
    fn order_conflict(
        &self,
        task: &TaskRecord,
        key: &str,
        text: &str,
        scope: &str,
    ) -> Result<Option<String>, ActionError> {
        if self.store.task_message_queued(key)? {
            return Ok(None);
        }
        let pending = self.store.pending_replies(&task.contract.id)?;
        let Some(existing) = pending
            .iter()
            .find(|reply| matches!(reply.kind, orchestrator_store::ReplyKind::UserMessage))
        else {
            return Ok(None);
        };
        if task.state == TaskState::Running {
            if let Some(executor) = &self.executor {
                executor.interrupt_task(&task.contract.id)?;
            }
        }
        let qid = question_id(&format!("conflict:{key}"));
        let existing_excerpt: String = conflict_order_label(&existing.text)
            .chars()
            .take(120)
            .collect();
        let incoming_excerpt: String = text.chars().take(120).collect();
        let conflict_options = vec![
            orchestrator_core::question::QuestionOption::simple(conflict_order_label(
                &existing.text,
            )),
            orchestrator_core::question::QuestionOption::simple(text.to_owned()),
        ];
        let raised = self
            .ask_inner(
                &qid,
                Some(&task.contract.id),
                Some(scope),
                None,
                &format!(
                    "Conflicting orders for task {} (from {}): existing \"{}\" vs incoming \"{}\". Reply with the instruction to apply.",
                    task.contract.id, scope, existing_excerpt, incoming_excerpt
                ),
                &conflict_options,
                None,
                Some("order-conflict"),
            )
            .map_err(ActionError::from)?;
        Ok(Some(raised.id))
    }

    /// Writes the decision-log row of one resolution of a proposal: what was decided, by whom and
    /// why, in the proposal's conversation scope, with the task it is about and the workstream when
    /// the scope is one. The choice already stands when this runs, so a row that cannot be written
    /// is reported, not returned as a failure of the choice.
    pub(super) fn record_decision(
        &self,
        proposal: &ActionProposal,
        decision: &str,
        actor: &str,
        reason: Option<&str>,
    ) {
        let Ok(scope) = proposal_memory_scope(proposal) else {
            self.config
                .diagnostics
                .warn("api", "decision_not_recorded", &[("reason", "scope")]);
            return;
        };
        let (scope_kind, scope_id) = decision_scope(&scope);
        let parsed = serde_json::from_str::<Action>(&proposal.params_json).ok();
        let task_id = parsed
            .as_ref()
            .and_then(|action| action.target_task().map(str::to_owned));
        let workstream_id = match &scope {
            MemoryScope::Workstream(id) => Some(id.clone()),
            _ => None,
        };
        let summary = parsed
            .as_ref()
            .map(action_decision_summary)
            .unwrap_or_else(|| proposal.kind.as_str().to_owned());
        let reason = Some(match reason {
            Some(extra) if !extra.is_empty() => format!("{summary} ({extra})"),
            _ => summary,
        });
        let record = DecisionRecord {
            id: decision_id(&proposal.id, decision),
            scope_kind: scope_kind.to_owned(),
            scope_id: scope_id.map(str::to_owned),
            task_id,
            workstream_id,
            actor: actor.to_owned(),
            decision: decision.to_owned(),
            reason,
            created_at_ms: crate::executor::unix_now_ms(),
        };
        if self.store.record_decision(&record).is_err() {
            self.config
                .diagnostics
                .warn("api", "decision_not_recorded", &[]);
        }
    }

    /// `actions.resolve`. Any session that negotiated `orchestrator_actions` may
    /// call it; `resolve_as` decides whether the caller may approve.
    pub(super) fn actions_resolve(&self, params: Value) -> Result<Value, RpcError> {
        self.resolve_as(&self.approval_actor, params)
    }

    /// Approves or rejects one proposal and, when approved, runs it. The gate is
    /// held throughout, so no clear or workstream write lands between the two.
    pub(super) fn resolve_as(&self, actor: &Actor, params: Value) -> Result<Value, RpcError> {
        let request: ResolveParams = parse_params(params)?;
        if !self.approval_allowlist.allows(actor) {
            return Err(RpcError::Forbidden);
        }
        let held = self
            .idempotency_gate
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        idempotency::run_locked(
            &held,
            &self.store,
            "actions.resolve",
            &request.idempotency_key,
            &request,
            || {
                let current = self.proposal(&request.proposal_id)?;
                if current.digest != request.digest {
                    return Err(RpcError::ProposalInvalid);
                }
                // Defense in depth: a proposal may come from any level that may propose actions,
                // including merge cards (DPES-1105).
                let turn = self
                    .store
                    .conversation_turn(&current.turn_id)
                    .map_err(|error| internal("actions", &format!("{error:?}")))?;
                let level = turn.and_then(|turn| turn.permission_level);
                let allowed =
                    level.is_some_and(super::conversation_runtime::level_may_propose_actions);
                if !allowed {
                    return Err(RpcError::ProposalInvalid);
                }
                // Defense in depth and a changed setting: an approval of a pending task
                // proposal re-checks the envelope as it stands now (the project's current
                // defaults and `chat_pr_delivery`). A refusal moves the card to `failed` with
                // `action_denied` in one transaction and approves nothing, so lowering a
                // setting between propose and approve denies the card. A reject is never
                // re-checked.
                if matches!(request.decision, Decision::Approve) {
                    let denial = match self.recheck_task_denial(&current)? {
                        Some(denial) => Some(denial),
                        None => match self.recheck_proposal_contract(&current)? {
                            Some(denial) => Some(denial),
                            // A merge card re-reads the stored pull request: a head that moved, a
                            // check that went red or a project that went local-only denies it.
                            None => self.recheck_merge(&current)?,
                        },
                    };
                    if let Some(denial) = denial {
                        let detail = self.refusal_detail(&current, denial);
                        let denied = self
                            .store
                            .deny_action_proposal(
                                &request.proposal_id,
                                denial.as_str(),
                                detail.as_deref(),
                                APPROVER,
                            )
                            .map_err(map_resolve_error)?;
                        self.log_action_failed(&denied, denial.as_str(), detail.as_deref());
                        self.record_decision(&denied, "denied", APPROVER, Some(denial.as_str()));
                        return Ok(json!({"proposal_id": denied.id, "denied": denial.as_str()}));
                    }
                }
                let decided = match request.decision {
                    Decision::Approve => self
                        .store
                        .approve_action_proposal(&request.proposal_id, APPROVER),
                    Decision::Reject => self
                        .store
                        .reject_action_proposal(&request.proposal_id, APPROVER),
                };
                let proposal = decided.map_err(map_resolve_error)?;
                let word = match request.decision {
                    Decision::Approve => "approved",
                    Decision::Reject => "rejected",
                };
                self.record_decision(&proposal, word, APPROVER, None);
                Ok(json!({"proposal_id": proposal.id}))
            },
        )?;
        // A replayed key finds the proposal already approved, so this also finishes
        // an execution whose first attempt failed after the approval committed.
        let proposal = self.proposal(&request.proposal_id)?;
        if proposal.state == ProposalState::Approved {
            self.execute_locked(&held, &proposal)?;
        }
        let proposal = self.proposal(&request.proposal_id)?;
        Ok(json!({"proposal": self.proposal_wire(&proposal)}))
    }

    /// `actions.pending`: the pending proposals of every conversation, newest first, so
    /// the app can count and list them without opening each conversation. At most one
    /// page and one byte budget of them; `more` says whether any were left out.
    pub(super) fn actions_pending(&self, params: Value) -> Result<Value, RpcError> {
        require_empty_params(&params)?;
        // One row past the page tells whether a pending proposal is left out.
        let proposals = self
            .store
            .pending_action_proposals(PROPOSAL_PAGE + 1)
            .map_err(map_store_error)?;
        let mut more = proposals.len() > PROPOSAL_PAGE;
        let mut bytes = 0;
        let mut wire = Vec::new();
        for proposal in proposals.iter().take(PROPOSAL_PAGE) {
            let mut value = self.proposal_wire(proposal);
            if let Value::Object(fields) = &mut value {
                fields.insert("scope".to_owned(), scope_wire(proposal));
            }
            let size = value.to_string().len();
            if bytes + size > PROPOSAL_BYTES {
                more = true;
                break;
            }
            bytes += size;
            wire.push(value);
        }
        Ok(json!({"proposals": wire, "more": more}))
    }

    /// Finishes every approved proposal before the daemon serves a request. Runs
    /// once per start, with the data directory lock held by the caller. A proposal
    /// that fails stays `approved` and is retried by the next start; the failure is
    /// logged and never stops the daemon from starting.
    pub(super) fn reconcile_actions(&self) {
        let held = self
            .idempotency_gate
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let approved = match self.store.approved_action_proposals() {
            Ok(approved) => approved,
            Err(error) => {
                self.config.diagnostics.error(
                    "api",
                    "action_reconcile_failed",
                    &[("cause", &error.to_string())],
                );
                return;
            }
        };
        for proposal in approved {
            if let Err(error) = self.execute_locked(&held, &proposal) {
                self.config.diagnostics.error(
                    "api",
                    "action_reconcile_failed",
                    &[("cause", &format!("{error:?}"))],
                );
            }
        }
    }

    /// Proposals of one conversation for `conversations.get`. Every pending proposal
    /// is listed. Settled ones (executed, failed, rejected, superseded) are the
    /// newest that fit the count and byte limits, and `more` says whether any settled
    /// proposal was left out.
    pub(super) fn proposals_page(
        &self,
        target: &ConversationTarget,
    ) -> Result<(Vec<Value>, bool), RpcError> {
        let proposals = self
            .store
            .action_proposals(target, usize::MAX)
            .map_err(map_store_error)?;
        let mut more = false;
        let mut settled = 0;
        let mut bytes = 0;
        let mut wire = Vec::new();
        for proposal in &proposals {
            if proposal.state == ProposalState::Pending {
                wire.push(self.proposal_wire(proposal));
                continue;
            }
            // The count limit is known before the wire is built, which reads the store.
            if settled == PROPOSAL_PAGE {
                more = true;
                continue;
            }
            let value = self.proposal_wire(proposal);
            let size = value.to_string().len();
            if bytes + size > PROPOSAL_BYTES {
                more = true;
                continue;
            }
            settled += 1;
            bytes += size;
            wire.push(value);
        }
        Ok((wire, more))
    }

    fn proposal(&self, id: &str) -> Result<ActionProposal, RpcError> {
        self.store
            .action_proposal(id)
            .map_err(map_store_error)?
            .ok_or(RpcError::ProposalNotFound)
    }

    /// Runs one approved proposal once and records its outcome. Called with the
    /// gate held, so the proposal cannot change state underneath it.
    fn execute_locked(
        &self,
        held: &MutexGuard<'_, ()>,
        proposal: &ActionProposal,
    ) -> Result<(), RpcError> {
        self.execute_locked_at(held, proposal, crate::executor::unix_now_ms())
    }

    /// [`Self::execute_locked`] at the clock reading `now_ms`. The event actor is whoever
    /// approved the proposal: `user`, or `grant:<id>`. A proposal a grant approved first
    /// checks the grant: revoked or expired, it does not start and ends `failed`. The use
    /// was spent when the grant approved, and the token budget blocks new uses only, so
    /// neither stops a use that already exists.
    pub(super) fn execute_locked_at(
        &self,
        held: &MutexGuard<'_, ()>,
        proposal: &ActionProposal,
        now_ms: u64,
    ) -> Result<(), RpcError> {
        // A merge is not run here: it calls the host, which must never happen under the gate.
        // The proposal stays `approved` and the landing thread runs it (DPES-1105 phase 4c).
        if proposal.kind == orchestrator_core::orchestrator_action::ActionKind::DeliveryMerge {
            self.poke_landing();
            return Ok(());
        }
        let approver = self
            .store
            .proposal_approver(&proposal.id)
            .map_err(map_store_error)?
            .unwrap_or_else(|| APPROVER.to_owned());
        // A route stored before routes went to workstreams names a repository and no longer parses.
        // Refuse it before any check reads it as an action, unless an earlier build already made
        // its request and stopped before recording that: then it ran, and the record says so.
        if proposal.kind == orchestrator_core::orchestrator_action::ActionKind::CoordinatorRoute
            && serde_json::from_str::<Value>(&proposal.params_json)
                .is_ok_and(|params| params.get("project").is_some())
        {
            let key = idempotency::stable_id("action", &proposal.id);
            if let Some(routed) = self
                .store
                .routed_request(&request_id(&key))
                .map_err(map_store_error)?
            {
                let result_ref = format!("request:{}", routed.id);
                return self
                    .store
                    .record_action_outcome(
                        &proposal.id,
                        ActionOutcome::Executed {
                            result_ref: &result_ref,
                        },
                        &approver,
                    )
                    .map(|_| ())
                    .map_err(map_resolve_error);
            }
            return self.record_failed(
                proposal,
                REPOSITORY_ROUTE_REFUSED,
                Some(REPOSITORY_ROUTE_DETAIL),
                &approver,
            );
        }
        let grant_id = approver.strip_prefix("grant:");
        let stop = match grant_id {
            Some(id) => match self.grant_stop_code(id, now_ms)? {
                Some(code) => Some(code),
                None => match self.grant_scope_stop_code(id, proposal)? {
                    Some(code) => Some(code),
                    None => card_only_code(self, proposal, self.unattended_policy()?)?,
                },
            },
            None => None,
        };
        if let Some(code) = stop {
            if let Some(id) = grant_id {
                self.record_grant_outcome(id, proposal, GrantOutcome::Stopped { code }, now_ms)?;
            }
            self.record_failed(proposal, code, None, &approver)?;
            return Ok(());
        }
        // A proposal the orchestrator approved itself is checked again here, so a restart that
        // finishes it applies the same bounds as the live pass (DPES-1108 phase 5).
        let autonomous = is_autonomous_actor(&approver);
        // No user watched a grant's or the orchestrator's own approval: it runs unattended.
        let unattended = autonomous || grant_id.is_some();
        if unattended
            && !proposal.kind.allowed_while_work_paused()
            && self
                .store
                .orchestrator_settings()
                .map_err(map_store_error)?
                .work_paused
        {
            // Paused work defers this unattended run. The kinds that stop or hold work run anyway.
            return Ok(());
        }
        // A claimed key means the execution began before. It is finished, not started anew, so the
        // authority check, which is for a new execution only, does not apply to it.
        let claimed = self
            .store
            .idempotency_claimed(&idempotency::stable_id("action", &proposal.id))
            .map_err(map_store_error)?;
        if autonomous && !claimed {
            if let Some(code) = self.autonomous_refusal(proposal)? {
                let failed = self.record_failed(proposal, code, None, &approver);
                // A depth or breadth refusal found only now is counted once, after the card failed.
                if failed.is_ok() {
                    self.record_cap_hit_after_failure(proposal, code);
                }
                return failed;
            }
        }
        let parent = match &proposal.depends_on {
            Some(parent) => self
                .store
                .action_proposal(parent)
                .map_err(map_store_error)?,
            None => None,
        };
        let key = idempotency::stable_id("action", &proposal.id);
        let actor = format!("action:{}", proposal.id);
        let stored =
            match self.checked_execution(proposal, parent.as_ref(), &key, autonomous, unattended) {
                Ok(execution) => self.run_once(held, &execution, &key, &actor, &approver)?,
                Err(error) => failure_record(error.code(), error.detail()),
            };
        let outcome = match (stored["result_ref"].as_str(), stored["error_code"].as_str()) {
            (Some(result_ref), _) => ActionOutcome::Executed { result_ref },
            (None, Some(error_code)) => ActionOutcome::Failed {
                error_code,
                error_detail: stored["error_detail"].as_str(),
            },
            (None, None) => return Err(RpcError::Internal),
        };
        // The grant's audit row first: a stop between the two writes leaves the proposal
        // approved, and the rerun finds the key's outcome and closes it.
        if let Some(id) = grant_id {
            let closed = match outcome {
                ActionOutcome::Executed { result_ref } => GrantOutcome::Executed {
                    task_id: matches!(proposal.kind.as_str(), "task.propose" | "task.retry")
                        .then_some(result_ref),
                },
                ActionOutcome::Failed { error_code, .. } => {
                    GrantOutcome::Stopped { code: error_code }
                }
            };
            self.record_grant_outcome(id, proposal, closed, now_ms)?;
        }
        match outcome {
            ActionOutcome::Executed { .. } => {
                self.store
                    .record_action_outcome(&proposal.id, outcome, &approver)
                    .map_err(map_resolve_error)?;
            }
            ActionOutcome::Failed {
                error_code,
                error_detail,
            } => self.record_failed(proposal, error_code, error_detail, &approver)?,
        }
        if let ActionOutcome::Executed { result_ref } = outcome {
            if proposal.kind == orchestrator_core::orchestrator_action::ActionKind::TaskPropose {
                let id = decision_id(&proposal.id, "approved");
                if self.store.attach_decision_task(&id, result_ref).is_err() {
                    self.config
                        .diagnostics
                        .warn("api", "decision_task_not_linked", &[]);
                }
            }
        }
        Ok(())
    }

    /// Records how an approved proposal failed, and logs the failure once. Every failure site
    /// goes through here, so no failed action leaves the store without its reason.
    pub(super) fn record_failed(
        &self,
        proposal: &ActionProposal,
        code: &str,
        detail: Option<&str>,
        actor: &str,
    ) -> Result<(), RpcError> {
        let failed = ActionOutcome::Failed {
            error_code: code,
            error_detail: detail,
        };
        self.store
            .record_action_outcome(&proposal.id, failed, actor)
            .map_err(map_resolve_error)?;
        self.log_action_failed(proposal, code, detail);
        Ok(())
    }

    /// The one line a failed action logs. The detail is redacted here, because the log leaves
    /// the process; the store redacts its own copy.
    pub(super) fn log_action_failed(
        &self,
        proposal: &ActionProposal,
        code: &str,
        detail: Option<&str>,
    ) {
        let detail = detail
            .map(orchestrator_diagnostics::redact)
            .unwrap_or_default();
        self.config.diagnostics.warn(
            "api",
            "action_failed",
            &[
                ("proposal", proposal.id.as_str()),
                ("kind", proposal.kind.as_str()),
                ("code", code),
                ("detail", detail.as_str()),
            ],
        );
    }

    /// The words that say why a pending proposal is refused, for the refusals that name a project.
    /// Any other refusal is its key alone, which the orchestrator already reads.
    pub(super) fn refusal_detail(
        &self,
        proposal: &ActionProposal,
        denial: Denial,
    ) -> Option<String> {
        if denial != Denial::ProjectUnavailable {
            return None;
        }
        match serde_json::from_str::<Action>(&proposal.params_json) {
            Ok(Action::TaskPropose(propose)) => {
                task_root_detail(&self.store, self.project_roots.as_ref(), &propose.project)
            }
            _ => None,
        }
    }

    /// Why a grant no longer lets an approved proposal start, or `None` while it does. A grant
    /// that cannot be read is an error, not a revoke: the proposal stays `approved` and the
    /// next reconcile pass checks again.
    pub(super) fn grant_stop_code(
        &self,
        grant_id: &str,
        now_ms: u64,
    ) -> Result<Option<&'static str>, RpcError> {
        #[cfg(test)]
        {
            let forced = FORCED_GRANT_READ_ERRORS
                .lock()
                .is_ok_and(|forced| forced.contains(grant_id));
            if forced {
                return Err(RpcError::Internal);
            }
        }
        match self.store.standing_grant(grant_id) {
            Ok(Some(grant)) if grant.revoked_at_ms.is_some() => Ok(Some(GRANT_REVOKED)),
            Ok(Some(grant)) if now_ms >= grant.expires_at_ms => Ok(Some(GRANT_EXPIRED)),
            Ok(Some(_)) => Ok(None),
            // A grant row that does not exist fails closed, as a revoked one.
            Ok(None) => Ok(Some(GRANT_REVOKED)),
            Err(error) => Err(internal("grants", &error)),
        }
    }

    /// Stops a deferred grant approval whose workstream no longer declares a repository the action
    /// touches. A store read error returns `Err` so the next reconcile pass checks again.
    fn grant_scope_stop_code(
        &self,
        grant_id: &str,
        proposal: &ActionProposal,
    ) -> Result<Option<&'static str>, RpcError> {
        let grant = match self.store.standing_grant(grant_id) {
            Ok(Some(grant)) => grant,
            Ok(None) => return Ok(Some(GRANT_REVOKED)),
            Err(error) => return Err(internal("grants", &error)),
        };
        match self.grant_covers_current_scope(&grant, proposal) {
            Ok(true) => Ok(None),
            Ok(false) => Ok(Some(
                orchestrator_core::orchestrator_action::AutonomyRefusal::UndeclaredRepository
                    .code(),
            )),
            Err(()) => Err(RpcError::Internal),
        }
    }

    pub(super) fn record_grant_outcome(
        &self,
        grant_id: &str,
        proposal: &ActionProposal,
        outcome: GrantOutcome<'_>,
        now_ms: u64,
    ) -> Result<(), RpcError> {
        self.store
            .record_grant_outcome(grant_id, &proposal.id, &proposal.digest, outcome, now_ms)
            .map_err(|error| internal("grants", &error))
    }

    /// Builds the execution, then refuses one that reaches outside the workstream
    /// the proposal's conversation is scoped to. The block was checked at parse
    /// time; the store state may have changed since, so it is checked again here.
    fn checked_execution(
        &self,
        proposal: &ActionProposal,
        parent: Option<&ActionProposal>,
        key: &str,
        autonomous: bool,
        unattended: bool,
    ) -> Result<Execution, ActionError> {
        let execution = self.build_execution(proposal, parent, key, autonomous, unattended)?;
        if self.within_scope(proposal, &execution)? {
            Ok(execution)
        } else {
            Err(INVALID.into())
        }
    }

    fn within_scope(
        &self,
        proposal: &ActionProposal,
        execution: &Execution,
    ) -> Result<bool, ActionError> {
        // A retired repository conversation's proposal names no target, so nothing runs for it.
        if proposal.scope_project().is_some() {
            return Ok(false);
        }
        let Some(workstream) = proposal.scope_workstream() else {
            // The global conversation routes; only a coordinator reports, and only a workstream
            // moves work.
            return Ok(!matches!(
                execution,
                Execution::Report(_) | Execution::Transfer(_)
            ));
        };
        Ok(match execution {
            // A workstream creates only its own sub-workstream.
            Execution::Create(request) => request.parent_id.as_deref() == Some(workstream),
            Execution::Transfer(request) => request.from_workstream_id == workstream,
            Execution::Update(request) => request.workstream_id == workstream,
            Execution::AddRepository(request) | Execution::RemoveRepository(request) => {
                request.workstream_id == workstream
            }
            Execution::AddObjective(request) => request.workstream_id == workstream,
            Execution::Revise(request) => {
                self.store
                    .get_objective(&request.objective_id)?
                    .workstream_id
                    == workstream
            }
            // A task proposed in a workstream conversation always joins that workstream.
            Execution::Propose(exec) => exec
                .link
                .as_ref()
                .is_some_and(|link| link.workstream_id == workstream),
            Execution::Cancel(request) => self.task_in_workstream(&request.task_id, workstream)?,
            Execution::StopWatch(request) => {
                self.task_in_workstream(&request.task_id, workstream)?
            }
            Execution::Retry(request) => self.task_in_workstream(&request.task_id, workstream)?,
            Execution::Link(request) => request.workstream_id == workstream,
            Execution::ReviseTask(exec) => {
                self.task_in_workstream(&exec.old_task_id, workstream)?
            }
            Execution::HoldDecision(request) => {
                self.task_in_workstream(&request.task_id, workstream)?
            }
            Execution::AskDecision(request) => match request.task_id.as_deref() {
                Some(task_id) => self.task_in_workstream(task_id, workstream)?,
                None => request.scope == format!("conversation:workstream:{workstream}"),
            },
            // The owning orchestrator tier of a routed question is checked against the store when it runs.
            Execution::AnswerDecision(_) | Execution::EscalateDecision(_) => true,
            Execution::MessageTask(request) => {
                self.task_in_workstream(&request.task_id, workstream)?
            }
            // A workstream conversation writes only its own documents; the shared ones were
            // refused when the execution was built.
            Execution::SetMemory(request) => {
                request.document.1 == MemoryScope::Workstream(workstream.to_owned())
            }
            // Removing a project reaches outside any one workstream, and a workstream neither
            // routes nor reports.
            Execution::ArchiveTask(request) => {
                self.task_in_workstream(&request.task_id, workstream)?
            }
            Execution::DiscardTask(request) => {
                self.task_in_workstream(&request.task_id, workstream)?
            }
            Execution::RemoveMemory(request) => {
                request.document.1 == MemoryScope::Workstream(workstream.to_owned())
            }
            Execution::UnlinkTask(request) => request.workstream_id == workstream,
            Execution::PrioritizeWorkstream(request) => request.workstream_id == workstream,
            Execution::Report(request) => {
                request.target == CoordinatorTarget::Workstream(workstream.to_owned())
            }
            Execution::CancelOpen(request) => request.workstream_id.as_deref() == Some(workstream),
            Execution::Interrupt(request) => {
                self.task_in_workstream(&request.task_id, workstream)?
            }
            Execution::Steer(request) => self.task_in_workstream(&request.task_id, workstream)?,
            Execution::Recover(request) => self.task_in_workstream(&request.task_id, workstream)?,
            Execution::SplitTask(exec) => exec.request.workstream_id == workstream,
            Execution::CombineTasks(exec) => {
                exec.request.workstream_id == workstream
                    && tasks_in_workstream(self, &exec.request.task_ids, workstream)?
            }
            Execution::RemoveTask(request) => request.workstream_id == workstream,
            Execution::ReassignTask(exec) => exec.request.workstream_id == workstream,
            Execution::SetTaskPolicy(exec) => exec.request.workstream_id == workstream,
            Execution::RegisterProject(_) => false,
            Execution::SetKnowledge(request) => self.knowledge_in_workstream(
                workstream,
                request.workstream_id.as_deref(),
                request.project_id.as_deref(),
            )?,
            Execution::RemoveKnowledge(request) => self.knowledge_in_workstream(
                workstream,
                request.workstream_id.as_deref(),
                request.project_id.as_deref(),
            )?,
            Execution::RemoveProject(_) => false,
            // A workstream routes only to one of its own sub-workstreams.
            Execution::Route(request) => match &request.target {
                CoordinatorTarget::Workstream(target) => {
                    self.store.get_workstream(target)?.parent_id.as_deref() == Some(workstream)
                }
            },
        })
    }

    fn task_in_workstream(&self, task_id: &str, workstream: &str) -> Result<bool, ActionError> {
        let link = self.store.workstream_task_link(task_id)?;
        Ok(link.is_some_and(|link| link.workstream_id == workstream))
    }

    /// The owner a knowledge action names: the repository its project code names, or else the
    /// workstream it names or joins by ref. Exactly one of the two ids comes back set.
    fn knowledge_target(
        &self,
        project: Option<String>,
        workstream_id: Option<String>,
        parent: Option<&ActionProposal>,
    ) -> Result<(Option<String>, Option<String>), ActionError> {
        match project {
            Some(code) => Ok((None, Some(self.resolve_project(&code)?))),
            None => Ok((Some(workstream_of(workstream_id, parent)?), None)),
        }
    }

    /// Whether a workstream may write the owner's documents: its own, and a repository only where it
    /// declares one. An undeclared repository is refused as `repository_not_declared`.
    fn knowledge_in_workstream(
        &self,
        workstream: &str,
        workstream_id: Option<&str>,
        project_id: Option<&str>,
    ) -> Result<bool, ActionError> {
        match knowledge_owner(workstream_id, project_id)? {
            KnowledgeOwner::Workstream(id) => Ok(id == workstream),
            KnowledgeOwner::Repository(project_id) => {
                if self
                    .store
                    .get_workstream(workstream)?
                    .repositories
                    .contains(&project_id)
                {
                    Ok(true)
                } else {
                    Err(ActionError::Code(REPOSITORY_NOT_DECLARED))
                }
            }
        }
    }

    /// Runs the execution under its own key. A replay returns the stored outcome,
    /// so nothing runs twice. An open claim means a stopped process was mid-run;
    /// that only happens at startup, where the effect is checked before rerunning.
    fn run_once(
        &self,
        held: &MutexGuard<'_, ()>,
        execution: &Execution,
        key: &str,
        actor: &str,
        approver: &str,
    ) -> Result<Value, RpcError> {
        if let Execution::ReviseTask(exec) = execution {
            // Every step of a revise is safe to repeat, so it runs outside the idempotency
            // record, which would keep a retryable failure for good. The proposal outcome
            // is the record: only an approved proposal runs.
            return match exec.run(self) {
                Err(ActionError::Retry) => Err(RpcError::Internal),
                result => settle(result),
            };
        }
        let method = execution.method();
        let params = execution.params()?;
        if approver == WAKE_AUTONOMOUS_ACTOR
            && matches!(execution, Execution::Route(_))
            && !self
                .store
                .idempotency_claimed(key)
                .map_err(map_store_error)?
        {
            if let Some(refusal) = self.wake_route_refusal(execution, approver)? {
                return Ok(refusal);
            }
        }
        match idempotency::run_locked(held, &self.store, method, key, &params, || {
            self.outcome(execution, actor)
        }) {
            Err(RpcError::IdempotencyInProgress) => {
                // A failed read proves nothing either way, and the write may already
                // have committed, so the claim stays open and the next start retries.
                let found = execution
                    .effect_exists(self, actor)
                    .map_err(|error| match error {
                        ActionError::Rpc(RpcError::CapacityExhausted) => {
                            RpcError::CapacityExhausted
                        }
                        error => internal("actions", &format!("{error:?}")),
                    })?;
                let reply = match found {
                    Some(result_ref) => json!({"result_ref": result_ref}),
                    None => match self.wake_route_refusal(execution, approver)? {
                        Some(refusal) => refusal,
                        None => self.outcome(execution, actor)?,
                    },
                };
                idempotency::complete_interrupted_locked(
                    held,
                    &self.store,
                    method,
                    key,
                    &params,
                    Ok(reply),
                )
            }
            other => other,
        }
    }

    /// Recheck a wake route before an unstarted or interrupted execution, but never block
    /// recording an effect already made or replaying a completed result.
    fn wake_route_refusal(
        &self,
        execution: &Execution,
        approver: &str,
    ) -> Result<Option<Value>, RpcError> {
        if let Execution::Route(route) = execution {
            if approver == WAKE_AUTONOMOUS_ACTOR
                && self
                    .store
                    .routed_request(&route.request_id)
                    .map_err(map_store_error)?
                    .is_none()
            {
                if let Some(detail) = self
                    .open_route_refusal_for_workstream(route.target.id())
                    .map_err(|_| RpcError::Internal)?
                {
                    return Ok(Some(failure_record(
                        "route_request_still_open",
                        Some(detail),
                    )));
                }
            }
        }
        Ok(None)
    }

    /// What one run stores under its key: the record it made, or the code it failed with. A capacity
    /// refusal is returned instead: it wrote nothing, so the key is released and the proposal stays approved.
    fn outcome(&self, execution: &Execution, actor: &str) -> Result<Value, RpcError> {
        settle(execution.run(self, actor))
    }

    /// Turns one proposal into the change it names. `parent` is the proposal an `objective.add`,
    /// `task.propose` or `coordinator.route` by ref joins, which has executed by the time this
    /// runs. `autonomous` is true when the orchestrator approved it itself: a task it makes must
    /// then cite the user turn as its origin.
    fn build_execution(
        &self,
        proposal: &ActionProposal,
        parent: Option<&ActionProposal>,
        key: &str,
        autonomous: bool,
        unattended: bool,
    ) -> Result<Execution, ActionError> {
        let action: Action = serde_json::from_str(&proposal.params_json).map_err(|_| INVALID)?;
        let key = key.to_owned();
        Ok(match action {
            Action::WorkstreamCreate(create) => Execution::Create(CreateParams {
                title: create.title,
                summary: create.summary,
                repositories: self.resolve_projects(&create.repositories)?,
                parent_id: create.parent_workstream_id,
                idempotency_key: key,
            }),
            Action::WorkstreamUpdate(update) => {
                if update.title.is_none() && update.summary.is_none() && update.state.is_none() {
                    return Err(INVALID.into());
                }
                Execution::Update(UpdateParams {
                    workstream_id: update.workstream_id,
                    expected_revision: update.expected_revision,
                    title: update.title,
                    summary: update.summary,
                    state: update.state,
                    idempotency_key: key,
                })
            }
            Action::WorkstreamAddRepository(add) => Execution::AddRepository(RepositoryParams {
                workstream_id: add.workstream_id,
                project_id: self.resolve_project(&add.project)?,
                expected_revision: add.expected_revision,
                idempotency_key: key,
            }),
            Action::WorkstreamRemoveRepository(remove) => {
                Execution::RemoveRepository(RepositoryParams {
                    workstream_id: remove.workstream_id,
                    project_id: self.resolve_project(&remove.project)?,
                    expected_revision: remove.expected_revision,
                    idempotency_key: key,
                })
            }
            Action::ObjectiveAdd(add) => {
                let workstream_id = workstream_of(add.workstream_id, parent)?;
                Execution::AddObjective(AddObjectiveParams {
                    workstream_id,
                    title: add.title,
                    description: add.description,
                    gates: gate_params(add.gates),
                    idempotency_key: key,
                })
            }
            Action::ObjectiveRevise(revise) => {
                if revise.title.is_none()
                    && revise.description.is_none()
                    && revise.add_gates.is_empty()
                {
                    return Err(INVALID.into());
                }
                Execution::Revise(ReviseObjectiveParams {
                    objective_id: revise.objective_id,
                    expected_revision: revise.expected_revision,
                    title: revise.title,
                    description: revise.description,
                    add_gates: gate_params(revise.add_gates),
                    idempotency_key: key,
                })
            }
            Action::TaskPropose(propose) => {
                let request_id = propose.request.clone();
                let coordinator_target = proposal
                    .scope_workstream()
                    .map(|id| CoordinatorTarget::Workstream(id.to_owned()));
                // Only a workstream coordinator's task serves a routed request.
                if request_id.is_some() && coordinator_target.is_none() {
                    return Err(INVALID.into());
                }
                let mut exec = self.propose_execution(*propose, parent, key, unattended)?;
                // A coordinator's task is its own, never a member of "Global tasks".
                exec.default_link = exec.link.is_none() && proposal.scope_workstream().is_none();
                let words = self
                    .user_words(&proposal.turn_id)
                    .map_err(|()| "internal")?;
                if autonomous {
                    // The origin a task the orchestrator starts itself cites: the open routed
                    // request a coordinator's task serves, else the user turn, else the wake turn
                    // that made it. No origin, no task.
                    exec.origin = Some(match (&request_id, &words) {
                        (Some(request_id), _) => TaskOriginPlan::RoutedRequest {
                            request_id: request_id.clone(),
                            proposal_id: proposal.id.clone(),
                        },
                        (None, Some(_)) => TaskOriginPlan::UserTurn {
                            turn_id: proposal.turn_id.clone(),
                            proposal_id: proposal.id.clone(),
                        },
                        (None, None) if self.wake_has_authority(&proposal.turn_id) => {
                            TaskOriginPlan::WakeTurn {
                                turn_id: proposal.turn_id.clone(),
                                proposal_id: proposal.id.clone(),
                            }
                        }
                        (None, None) => return Err(AutonomyRefusal::NoUserOrigin.code().into()),
                    });
                }
                if let Some(words) = words {
                    exec.delivery_override =
                        self.delivery_override(&exec.submit.contract, &words, &proposal.turn_id);
                }
                exec.owner = coordinator_target.map(|target| Owner { target, request_id });
                Execution::Propose(Box::new(exec))
            }
            Action::TaskCancel(cancel) => Execution::Cancel(CancelParams {
                task_id: cancel.task_id,
                idempotency_key: key,
            }),
            Action::PullRequestStopWatch(stop) => Execution::StopWatch(StopWatchParams {
                task_id: stop.task_id,
                pr_number: stop.pr_number,
                idempotency_key: key,
            }),
            Action::TaskRetry(retry) => Execution::Retry(RetryParams {
                task_id: retry.task_id,
                idempotency_key: key,
            }),
            Action::WorkstreamLinkTask(link) => Execution::Link(LinkTaskParams {
                workstream_id: link.workstream_id,
                task_id: link.task_id,
                objective_id: link.objective_id,
                idempotency_key: key,
            }),
            Action::TaskRevise(revise) => {
                Execution::ReviseTask(Box::new(self.revise_execution(revise, key, unattended)?))
            }
            // Never built here: a merge runs on the landing thread, outside the gate.
            Action::DeliveryMerge(_) => return Err(INVALID.into()),
            Action::ProjectRegister(register) => {
                Execution::RegisterProject(RegisterProjectParams {
                    path: register.path,
                })
            }
            Action::TaskArchive(archive) => Execution::ArchiveTask(ArchiveTaskParams {
                task_id: archive.task_id,
                idempotency_key: key,
            }),
            Action::TaskDiscard(discard) => Execution::DiscardTask(DiscardTaskParams {
                task_id: discard.task_id,
                idempotency_key: key,
            }),
            Action::MemoryRemove(remove) => {
                let (kind, scope) =
                    memory::resolve(remove.document, &proposal_memory_scope(proposal)?)
                        .map_err(|denial| denial.as_str())?;
                Execution::RemoveMemory(RemoveMemoryParams {
                    kind: kind.as_str(),
                    scope: scope.as_string(),
                    key: remove.key,
                    document: (kind, scope),
                    idempotency_key: key,
                })
            }
            Action::WorkstreamUnlinkTask(unlink) => Execution::UnlinkTask(UnlinkTaskExecParams {
                workstream_id: unlink.workstream_id,
                task_id: unlink.task_id,
                idempotency_key: key,
            }),
            Action::WorkstreamPrioritize(prioritize) => {
                Execution::PrioritizeWorkstream(PrioritizeWorkstreamParams {
                    workstream_id: prioritize.workstream_id,
                    idempotency_key: key,
                })
            }
            Action::ProjectRemove(remove) => Execution::RemoveProject(RemoveParams {
                project_id: self.resolve_project(&remove.project)?,
            }),
            Action::DecisionHold(hold) => Execution::HoldDecision(HoldParams {
                task_id: hold.task_id,
                until: hold.until,
                idempotency_key: key,
            }),
            Action::DecisionAsk(ask) => {
                // Under "always decide and log", orchestrators never escalate questions to Review
                // & Decisions (DPES-1108 Section G).
                let stance = self
                    .store
                    .orchestrator_settings()
                    .map_err(|_| "internal")?
                    .question_stance;
                if stance == orchestrator_core::question::QuestionStance::AlwaysDecide {
                    return Err(ActionError::Refused(
                        ALWAYS_DECIDE_REFUSED,
                        ALWAYS_DECIDE_DETAIL,
                    ));
                }
                Execution::AskDecision(AskParams {
                    task_id: ask.task_id,
                    scope: proposal.scope.clone(),
                    turn_id: proposal.turn_id.clone(),
                    question: ask.question,
                    options: ask.options,
                    recommended: ask.recommended,
                    key: ask.key,
                    idempotency_key: key,
                })
            }
            Action::DecisionAnswer(answer) => Execution::AnswerDecision(AnswerDecisionParams {
                question_id: answer.question_id,
                answer: answer.answer,
                reason: answer.reason,
                scope: proposal.scope.clone(),
                idempotency_key: key,
            }),
            Action::DecisionEscalate(escalate) => {
                Execution::EscalateDecision(EscalateDecisionParams {
                    question_id: escalate.question_id,
                    reason: escalate.reason,
                    scope: proposal.scope.clone(),
                    idempotency_key: key,
                })
            }
            Action::TaskMessage(message) => Execution::MessageTask(MessageParams {
                task_id: message.task_id,
                text: message.text,
                scope: proposal.scope.clone(),
                idempotency_key: key,
            }),
            Action::MemorySet(set) => {
                let (kind, scope) =
                    memory::resolve(set.document, &proposal_memory_scope(proposal)?)
                        .map_err(|denial| denial.as_str())?;
                Execution::SetMemory(MemoryParams {
                    kind: kind.as_str(),
                    scope: scope.as_string(),
                    key: set.key,
                    text: set.text,
                    document: (kind, scope),
                    idempotency_key: key,
                })
            }
            Action::KnowledgeSet(set) => {
                let (workstream_id, project_id) =
                    self.knowledge_target(set.project, set.workstream_id, parent)?;
                Execution::SetKnowledge(SetKnowledgeParams {
                    workstream_id,
                    project_id,
                    key: set.key,
                    document: set.document,
                    title: set.title,
                    summary: set.summary,
                    body: set.body,
                    idempotency_key: key,
                })
            }
            Action::KnowledgeRemove(remove) => {
                let (workstream_id, project_id) =
                    self.knowledge_target(remove.project, remove.workstream_id, parent)?;
                Execution::RemoveKnowledge(RemoveKnowledgeParams {
                    workstream_id,
                    project_id,
                    key: remove.key,
                    idempotency_key: key,
                })
            }
            Action::WorkstreamTransferWork(transfer) => {
                // The source is the conversation that wrote the action, never a field of it.
                let from_workstream_id = proposal.scope_workstream().ok_or(INVALID)?.to_owned();
                Execution::Transfer(TransferParams {
                    from_workstream_id,
                    to_workstream_id: workstream_of(transfer.target_workstream_id, parent)?,
                    objective_ids: transfer.objective_ids,
                    task_ids: transfer.task_ids,
                    idempotency_key: key,
                })
            }
            Action::CoordinatorRoute(route) => {
                let workstream_id = match (route.workstream_id, parent) {
                    (Some(workstream_id), _) => workstream_id,
                    (None, Some(parent)) => parent.result_ref.clone().ok_or(INVALID)?,
                    (None, None) => return Err(INVALID.into()),
                };
                let target = CoordinatorTarget::Workstream(workstream_id);
                Execution::Route(RouteParams {
                    target_kind: target.kind(),
                    target_id: target.id().to_owned(),
                    target,
                    work: route.work,
                    request_id: request_id(&key),
                    origin_proposal_id: proposal.id.clone(),
                })
            }
            Action::TaskCancelOpen(cancel) => Execution::CancelOpen(CancelOpenParams {
                project_id: cancel
                    .project
                    .as_deref()
                    .map(|code| self.resolve_project(code))
                    .transpose()?,
                // A workstream conversation cancels only its own tasks, whatever it named.
                workstream_id: proposal
                    .scope_workstream()
                    .map(str::to_owned)
                    .or(cancel.workstream_id),
                states: cancel.states,
                idempotency_key: key,
            }),
            Action::TaskInterrupt(interrupt) => Execution::Interrupt(TaskKeyParams {
                task_id: interrupt.task_id,
                idempotency_key: key,
            }),
            Action::TaskSteer(steer) => Execution::Steer(SteerParams {
                task_id: steer.task_id,
                text: steer.text,
                scope: proposal.scope.clone(),
                idempotency_key: key,
            }),
            Action::TaskRecover(recover) => Execution::Recover(RecoverParams {
                task_id: recover.task_id,
                text: recover.text,
                scope: proposal.scope.clone(),
                idempotency_key: key,
            }),
            Action::WorkstreamSplitTask(split) => Execution::SplitTask(PlanExec {
                request: SplitTaskParams {
                    workstream_id: split.workstream_id,
                    task_id: split.task_id,
                    objectives: split.objectives,
                    idempotency_key: key,
                },
                unattended,
            }),
            Action::WorkstreamCombineTasks(combine) => Execution::CombineTasks(PlanExec {
                request: CombineTasksParams {
                    workstream_id: combine.workstream_id,
                    task_ids: combine.task_ids,
                    objective: combine.objective,
                    idempotency_key: key,
                },
                unattended,
            }),
            Action::WorkstreamRemoveTask(remove) => Execution::RemoveTask(RemoveTaskParams {
                workstream_id: remove.workstream_id,
                task_id: remove.task_id,
                idempotency_key: key,
            }),
            Action::WorkstreamReassignTask(reassign) => Execution::ReassignTask(PlanExec {
                request: ReassignTaskParams {
                    workstream_id: reassign.workstream_id,
                    task_id: reassign.task_id,
                    agent: reassign.agent,
                    // A model or effort the proposal names selects it, as `ProposeTask::selection` does.
                    model_selection: (reassign.model.is_some() || reassign.effort.is_some()).then(
                        || ModelSelection {
                            model: reassign.model,
                            effort: reassign.effort,
                        },
                    ),
                    idempotency_key: key,
                },
                unattended,
            }),
            Action::WorkstreamSetTaskPolicy(set) => Execution::SetTaskPolicy(PlanExec {
                request: SetTaskPolicyParams {
                    workstream_id: set.workstream_id,
                    task_id: set.task_id,
                    permission: set.permission,
                    // The autonomy is left as it is: a proposal never changes it.
                    autonomy: None,
                    delivery: set.delivery,
                    max_retries: set.max_retries,
                    max_repairs: set.max_repairs,
                    idempotency_key: key,
                },
                unattended,
            }),
            Action::CoordinatorReport(report) => {
                let target = proposal
                    .scope_workstream()
                    .map(|id| CoordinatorTarget::Workstream(id.to_owned()))
                    .ok_or(INVALID)?;
                Execution::Report(ReportParams {
                    target_kind: target.kind(),
                    target_id: target.id().to_owned(),
                    target,
                    verb: report.verb,
                    request_id: report.request,
                    key: report.key,
                    note: report.note,
                    report_id: idempotency::stable_id("coordinator-report", &key),
                    origin_proposal_id: proposal.id.clone(),
                })
            }
        })
    }

    /// The new task a `task.revise` stands for. Agent, kind, delivery and dependencies
    /// copy from the old contract, and so does the level. Autonomy and verification come
    /// from the fixed chat envelope, never the chat turn's level. The new objective is the old
    /// one, a blank line, a fixed heading and the added instruction. It joins the old
    /// task's workstream and objective. The old task may be finished by now, so its state
    /// is not read here: `ReviseTaskExec::preflight` reads it when nothing is made yet.
    fn revise_execution(
        &self,
        revise: ReviseTask,
        key: String,
        unattended: bool,
    ) -> Result<ReviseTaskExec, ActionError> {
        let old = match self.store.get(&revise.task_id) {
            Ok(old) => old,
            Err(StoreError::NotFound(_)) => return Err("not_found".into()),
            Err(error) => {
                internal("actions", &error);
                return Err("internal".into());
            }
        };
        let envelope = envelope_for(
            &self.store,
            Some(&old.contract.project_id),
            old.contract.kind,
        )
        .map_err(|error| {
            internal("actions", &error);
            "internal"
        })?;
        if !envelope.delivery_grants(old.contract.delivery) {
            return Err("action_denied".into());
        }
        let objective = revised_objective(&old.contract.objective, &revise.added_intent);
        if objective.len() > orchestrator_core::contract::limits::MAX_OBJECTIVE_BYTES {
            return Err(INVALID.into());
        }
        let link = self
            .store
            .workstream_task_link(&revise.task_id)
            .map_err(|error| ActionError::from(error).code())?
            .map(|link| LinkTarget {
                workstream_id: link.workstream_id,
                objective_id: link.objective_id,
            });
        // The new task stays with the coordinator that owns the old one, and keeps serving its
        // request while that request is open.
        let owner = self.revised_owner(&revise.task_id).map_err(|error| {
            internal("actions", &error);
            "internal"
        })?;
        Ok(ReviseTaskExec {
            old_task_id: revise.task_id,
            added_intent: revise.added_intent,
            task: ProposeExec {
                apply_dispatch_defaults: false,
                submit: TaskSubmitParams {
                    idempotency_key: key,
                    contract: TaskSubmission {
                        agent_source: Default::default(),
                        execution_target: old.contract.execution_target,
                        profile: Some(profile_for_copy(old.assignment.as_ref())),
                        project_id: old.contract.project_id,
                        parent_id: old.contract.parent_id,
                        objective,
                        title: old.contract.title,
                        kind: old.contract.kind,
                        agent: old.contract.agent,
                        dependencies: old.contract.dependencies,
                        verification: Some(envelope.verification),
                        delivery: Some(old.contract.delivery),
                        autonomy: envelope.autonomy,
                        max_retries: old.contract.max_retries,
                        max_repairs: old.contract.max_repairs,
                        model_selection: old.contract.model_selection,
                        permission: Some(old.contract.permission),
                        work_item: None,
                        work_class: None,
                    },
                },
                link,
                default_link: false,
                promote_from: None,
                origin: None,
                delivery_override: None,
                owner,
                unattended,
            },
        })
    }

    /// The owner a revise of `task_id` inherits: its coordinator, with its request while that
    /// request has no answer.
    fn revised_owner(&self, task_id: &str) -> Result<Option<Owner>, StoreError> {
        let Some((target, request_id)) = self.store.task_supervisor(task_id)? else {
            return Ok(None);
        };
        let request_id = match request_id {
            Some(id) => self
                .store
                .routed_request(&id)?
                .filter(|request| !request.answered)
                .map(|request| request.id),
            None => None,
        };
        Ok(Some(Owner { target, request_id }))
    }

    /// The open routed request a task serves, as `revised_owner` keeps it: `None` for a task that serves none,
    /// or whose request is answered.
    pub(super) fn open_request_of(&self, task_id: &str) -> Result<Option<String>, StoreError> {
        Ok(self
            .revised_owner(task_id)?
            .and_then(|owner| owner.request_id))
    }

    /// The `tasks.submit` request a `task.propose` stands for. Autonomy and verification
    /// come from the project's envelope (the fixed chat envelope unless the project has a
    /// pull-request mode). Dependencies, attempt limits and the level are the proposal's own,
    /// and default to the chat limits and the task default.
    /// `parent` is the `workstream.create` a `workstream_ref` names.
    fn propose_execution(
        &self,
        propose: ProposeTask,
        parent: Option<&ActionProposal>,
        key: String,
        unattended: bool,
    ) -> Result<ProposeExec, ActionError> {
        let project = self.resolve_project(&propose.project);
        let envelope = envelope_for(&self.store, project.as_deref().ok(), propose.task_kind)
            .map_err(|error| {
                internal("actions", &error);
                "internal"
            })?;
        // Defense in depth: the block was checked against this envelope when it was stored,
        // and again when it was approved. A block stored unchecked must still not run what
        // the envelope refuses.
        if check_task(&propose, &envelope).is_err() {
            return Err(INVALID.into());
        }
        let agent = if propose.agent == "default" {
            String::new()
        } else {
            canonical_agent_id(&propose.agent)
                .ok_or(INVALID)?
                .to_owned()
        };
        let project_id = project?;
        // The card was refused at its making if the folder was already gone. This catches one that
        // went missing since, before a base is chosen from it.
        if let Some(detail) =
            unusable_root_detail(&self.store, self.project_roots.as_ref(), &project_id)
        {
            return Err(RpcError::InvalidParamsDetail(detail).into());
        }
        let model_selection = propose.selection();
        // A promotion is checked again here, at execution: the scout and its report are
        // read as they are now.
        if let Some(source) = &propose.promote_from {
            if propose.task_kind != TaskKind::Implement {
                return Err(INVALID.into());
            }
            match promotable_scout(&self.store, source) {
                Ok(Some(scout_project)) if scout_project == project_id => {}
                Ok(_) => return Err(INVALID.into()),
                Err(error) => {
                    internal("actions", &error);
                    return Err("internal".into());
                }
            }
        }
        let workstream_id = match (propose.workstream_id, propose.workstream_ref, parent) {
            (Some(workstream_id), None, _) => Some(workstream_id),
            (None, Some(_), Some(parent)) => Some(parent.result_ref.clone().ok_or(INVALID)?),
            (None, None, _) => None,
            _ => return Err(INVALID.into()),
        };
        let link = match (workstream_id, propose.objective_id) {
            (Some(workstream_id), objective_id) => Some(LinkTarget {
                workstream_id,
                objective_id,
            }),
            (None, None) => None,
            (None, Some(_)) => return Err(INVALID.into()),
        };
        let permission = match propose.permission {
            Some(level) => level,
            None => self.default_task_permission().map_err(|_| "internal")?,
        };
        Ok(ProposeExec {
            apply_dispatch_defaults: true,
            submit: TaskSubmitParams {
                idempotency_key: key,
                contract: TaskSubmission {
                    agent_source: Default::default(),
                    execution_target: propose.execution_target,
                    project_id,
                    parent_id: propose.parent_id,
                    objective: propose.objective,
                    title: propose.title,
                    kind: propose.task_kind,
                    agent,
                    dependencies: propose.dependencies,
                    verification: Some(envelope.verification),
                    delivery: Some(propose.delivery),
                    autonomy: envelope.autonomy,
                    max_retries: propose.max_retries.unwrap_or(CHAT_TASK_MAX_RETRIES),
                    max_repairs: propose.max_repairs.unwrap_or(CHAT_TASK_MAX_REPAIRS),
                    model_selection,
                    permission: Some(permission),
                    work_item: propose.work_item.map(|item| item.confirmed()),
                    work_class: propose.work_class,
                    profile: Some(propose.profile.unwrap_or(AssignmentProfile::Standard)),
                },
            },
            link,
            default_link: false,
            promote_from: propose.promote_from,
            origin: None,
            delivery_override: None,
            owner: None,
            unattended,
        })
    }

    /// What a `project.remove` card shows: the project's folder name, how many of its tasks
    /// stay in history and how many are still queued, running or verifying (the proposal
    /// fails closed while that is above zero). Never the path.
    fn remove_target(&self, code: &str) -> Value {
        let Ok(project_id) = self.resolve_project(code) else {
            return Value::Null;
        };
        let Ok(tasks) = self.store.list() else {
            return Value::Null;
        };
        let own = tasks
            .iter()
            .filter(|task| task.contract.project_id == project_id);
        let kept = own.clone().count();
        let active = own
            .filter(|task| {
                matches!(
                    task.state,
                    TaskState::Queued | TaskState::Running | TaskState::Verifying
                )
            })
            .count();
        json!({
            "project_name": project_name(&project_id),
            "task_count": kept,
            "running_tasks": active,
        })
    }

    /// What a card that adds a repository shows (DPES-1106, P02 pair 3): the folder name of the
    /// project it registered once it ran, else of the folder it asks to add, so a receipt never
    /// names nothing. Once it ran, `registered` says whether that repository is in the repository
    /// list now, so the card cannot claim a repository that Repositories does not show.
    fn register_target(&self, proposal: &ActionProposal, path: &str) -> Value {
        let mut target = json!({"project_name": project_name(path)});
        if let (ProposalState::Executed, Some(code)) = (proposal.state, &proposal.result_ref) {
            match listed_project_for_code(&self.store, code) {
                Ok(Some(id)) => {
                    target["project_name"] = json!(project_name(&id));
                    target["registered"] = json!(true);
                }
                Ok(None) => target["registered"] = json!(false),
                Err(error) => {
                    internal("actions", &error);
                }
            }
        }
        target
    }

    /// What a repository card shows: the folder name of the project it names, never its path.
    fn repository_target(&self, code: &str) -> Value {
        match self.resolve_project(code) {
            Ok(project_id) => json!({"project_name": project_name(&project_id)}),
            Err(_) => Value::Null,
        }
    }

    /// The folder name of each repository code a create card declares, in the order given. A code
    /// that names no registered project shows as the code itself, never as a path.
    fn repository_names(&self, codes: &[String]) -> Vec<String> {
        codes
            .iter()
            .map(|code| match self.resolve_project(code) {
                Ok(project_id) => project_name(&project_id)
                    .unwrap_or(code.as_str())
                    .to_owned(),
                Err(_) => code.clone(),
            })
            .collect()
    }

    /// What a `coordinator.route` card shows: the workstream's title and whether it takes work now
    /// (a route to an archived one is refused). A ref shows its workstream once the create it
    /// names has run.
    fn route_target(&self, route: &orchestrator_core::orchestrator_action::RouteWork) -> Value {
        let workstream_id = match (&route.workstream_id, &route.workstream_ref) {
            (Some(workstream_id), _) => workstream_id.clone(),
            (None, Some(create)) => {
                let created = self.store.action_proposal(create).ok().flatten();
                match created.and_then(|proposal| proposal.result_ref) {
                    Some(workstream_id) => workstream_id,
                    None => return Value::Null,
                }
            }
            (None, None) => return Value::Null,
        };
        let Ok(ws) = self.store.get_workstream(&workstream_id) else {
            return Value::Null;
        };
        let active = ws.state != orchestrator_core::workstream::WorkstreamState::Archived;
        json!({
            "workstream_id": ws.id,
            "workstream_title": cut_at_char(&ws.title, TARGET_TITLE_BYTES),
            "coordinator_active": active,
        })
    }

    /// The registered project whose code is `token`. `Err("not_found")` for none,
    /// `Err("conflict")` for two, and `Err("internal")` when the projects cannot be read.
    fn resolve_project(&self, token: &str) -> Result<String, &'static str> {
        let projects = self.store.list_projects().map_err(|error| {
            internal("actions", &error);
            "internal"
        })?;
        let mut matches = projects
            .into_iter()
            .filter(|project| project_code(&project.id) == token);
        match (matches.next(), matches.next()) {
            (Some(project), None) => Ok(project.id),
            (Some(_), Some(_)) => Err("conflict"),
            (None, _) => Err("not_found"),
        }
    }

    /// Each code's registered project, in order. One unknown code fails the whole list.
    fn resolve_projects(&self, tokens: &[String]) -> Result<Vec<String>, &'static str> {
        tokens
            .iter()
            .map(|token| self.resolve_project(token))
            .collect()
    }

    /// A proposal as the wire shows it. `params` is the canonical action the digest binds.
    /// `target` holds what a card needs to name the project or task, read now.
    fn proposal_wire(&self, proposal: &ActionProposal) -> Value {
        let approved_by = self.proposal_approved_by(proposal);
        let undeclared = match serde_json::from_str::<Action>(&proposal.params_json) {
            Ok(action) if proposal.state == ProposalState::Pending => self
                .undeclared_repository_bound(proposal, &action)
                .ok()
                .flatten(),
            _ => None,
        };
        let card_reason_code = undeclared
            .as_ref()
            .map(|_| AutonomyRefusal::UndeclaredRepository.code());
        let undeclared_repository = undeclared.map(|found| {
            json!({
                "workstream_id": found.workstream_id,
                "workstream_title": found.workstream_title,
                "workstream_revision": found.workstream_revision,
                "project_code": found.project_code,
                "project_name": found.project_name,
            })
        });
        json!({
            "id": proposal.id,
            "turn_id": proposal.turn_id,
            "index": proposal.idx,
            "kind": proposal.kind.as_str(),
            "params": serde_json::from_str::<Value>(&proposal.params_json).unwrap_or(Value::Null),
            "digest": proposal.digest,
            "depends_on": proposal.depends_on,
            "state": proposal.state.as_str(),
            "result_ref": proposal.result_ref,
            "error_code": proposal.error_code,
            "denial": proposal.denial,
            "error_detail": proposal.error_detail,
            "why": proposal.why,
            "grant_id": approved_by
                .as_deref()
                .and_then(|actor| actor.strip_prefix("grant:"))
                .map_or(Value::Null, |id| Value::String(id.to_owned())),
            // Who approved it. `autonomous` means the orchestrator or a wake ran it on its own
            // (DPES-1108 phases 5 and 8); the card's turn is its origin.
            "approved_by": approved_by,
            "autonomous": approved_by.as_deref().is_some_and(is_autonomous_actor),
            "overrides": self.proposal_overrides(proposal),
            "target": self.proposal_target(proposal),
            // Why the card waits for the user: its workstream does not declare the repository.
            "card_reason_code": card_reason_code,
            "undeclared_repository": undeclared_repository,
            // Whether the turn that made the proposal was handed a scout report.
            "after_report": self.store.turn_read_report(&proposal.turn_id).unwrap_or(false),
            // Whether the turn started a web fetch or search, so it cannot act on its own (part 3b).
            "after_web": self.store.turn_read_web(&proposal.turn_id).unwrap_or(false),
            "created_at": proposal.created_at,
            "updated_at": proposal.updated_at,
        })
    }

    /// The one-task overrides of the task an executed `task.propose` made: each field that departs
    /// from its project's default, with both values. The user's words are the card's own turn,
    /// so they are not repeated. Empty for every other card, and when the store cannot be read.
    fn proposal_overrides(&self, proposal: &ActionProposal) -> Value {
        let task_id = match (proposal.kind, proposal.state, &proposal.result_ref) {
            (
                orchestrator_core::orchestrator_action::ActionKind::TaskPropose,
                ProposalState::Executed,
                Some(task_id),
            ) => task_id,
            _ => return json!([]),
        };
        let overrides = self.store.task_overrides(task_id).unwrap_or_default();
        Value::Array(
            overrides
                .into_iter()
                .map(|record| {
                    json!({
                        "field": record.field,
                        "project_default": record.project_default,
                        "chosen": record.chosen,
                    })
                })
                .collect(),
        )
    }

    /// Who approved a proposal: `user`, `grant:<id>` or `agent`. `None` for one no one approved.
    /// An unreadable store shows none.
    fn proposal_approved_by(&self, proposal: &ActionProposal) -> Option<String> {
        if matches!(
            proposal.state,
            ProposalState::Pending | ProposalState::Superseded
        ) {
            return None;
        }
        self.store.proposal_approver(&proposal.id).ok().flatten()
    }

    /// What the app needs to name a task proposal's subject, read now: the project's
    /// folder name and whether the machine is busy for `task.propose`, or the task's title and state for the kinds that
    /// name a task, and a create that declares repositories names them. Null for the other kinds,
    /// and for a task that no longer exists. Never a path, and no id beyond what the proposal's
    /// parameters already hold.
    fn proposal_target(&self, proposal: &ActionProposal) -> Value {
        let Ok(action) = serde_json::from_str::<Action>(&proposal.params_json) else {
            return Value::Null;
        };
        let task_id = match &action {
            Action::TaskPropose(propose) => {
                let name = self
                    .resolve_project(&propose.project)
                    .ok()
                    .and_then(|id| project_name(&id).map(str::to_owned));
                // A promotion shows the scout it comes from, by title.
                let promoted_from_title = propose.promote_from.as_deref().and_then(|source| {
                    self.store.get(source).ok().map(|task| {
                        cut_at_char(task.contract.display_title(), TARGET_TITLE_BYTES).to_owned()
                    })
                });
                // Advisory: the gate as it is now, which can change before the user decides.
                let machine_busy = self
                    .config
                    .load
                    .status(std::time::Instant::now())
                    .hold
                    .is_some();
                let mut target = json!({"project_name": name, "machine_busy": machine_busy});
                if let Some(title) = promoted_from_title {
                    target["promoted_from_title"] = json!(title);
                }
                // Only a project in a pull-request mode can be below its default.
                if let Some(mode) = self.below_project_default(propose) {
                    target["below_project_default"] = json!(true);
                    target["project_mode"] = json!(mode.as_str());
                }
                return target;
            }
            Action::TaskCancelOpen(cancel) => {
                // The bulk cancel acts in the proposal's own workstream, or the one it names.
                let workstream_id = proposal
                    .scope_workstream()
                    .or(cancel.workstream_id.as_deref());
                let workstream_title = workstream_id
                    .and_then(|id| self.store.get_workstream(id).ok())
                    .map(|workstream| {
                        cut_at_char(&workstream.title, TARGET_TITLE_BYTES).to_owned()
                    });
                let project = cancel
                    .project
                    .as_deref()
                    .and_then(|code| self.resolve_project(code).ok())
                    .and_then(|id| project_name(&id).map(str::to_owned));
                return json!({
                    "workstream_id": workstream_id,
                    "workstream_title": workstream_title,
                    "project_name": project,
                });
            }
            Action::ProjectRemove(remove) => return self.remove_target(&remove.project),
            Action::ProjectRegister(register) => {
                return self.register_target(proposal, &register.path)
            }
            Action::WorkstreamAddRepository(add) => return self.repository_target(&add.project),
            Action::KnowledgeSet(SetKnowledge {
                project: Some(project),
                ..
            })
            | Action::KnowledgeRemove(RemoveKnowledge {
                project: Some(project),
                ..
            }) => return self.repository_target(project),
            Action::WorkstreamRemoveRepository(remove) => {
                return self.repository_target(&remove.project)
            }
            Action::WorkstreamCreate(create) if !create.repositories.is_empty() => {
                return json!({"repository_names": self.repository_names(&create.repositories)});
            }
            Action::CoordinatorRoute(route) => return self.route_target(route),
            Action::CoordinatorReport(report) => {
                return report
                    .request
                    .as_deref()
                    .and_then(|id| self.store.routed_request(id).ok().flatten())
                    .map_or(Value::Null, |request| {
                        json!({
                            "request_work": cut_at_char(&request.work, TARGET_TITLE_BYTES),
                            "request_answered": request.answered,
                        })
                    });
            }
            Action::DeliveryMerge(merge) => return self.merge_target(merge),
            Action::TaskCancel(cancel) => &cancel.task_id,
            Action::PullRequestStopWatch(stop) => &stop.task_id,
            Action::TaskRetry(retry) => &retry.task_id,
            Action::TaskRevise(revise) => &revise.task_id,
            Action::DecisionHold(hold) => &hold.task_id,
            Action::DecisionAsk(ask) => match ask.task_id.as_deref() {
                Some(task_id) => task_id,
                None => return Value::Null,
            },
            Action::TaskMessage(message) => &message.task_id,
            Action::WorkstreamLinkTask(link) => &link.task_id,
            Action::TaskArchive(archive) => &archive.task_id,
            Action::TaskDiscard(discard) => &discard.task_id,
            Action::TaskInterrupt(interrupt) => &interrupt.task_id,
            Action::TaskSteer(steer) => &steer.task_id,
            Action::TaskRecover(recover) => &recover.task_id,
            Action::WorkstreamSplitTask(split) => &split.task_id,
            Action::WorkstreamRemoveTask(remove) => &remove.task_id,
            Action::WorkstreamReassignTask(reassign) => &reassign.task_id,
            Action::WorkstreamSetTaskPolicy(set) => &set.task_id,
            _ => return Value::Null,
        };
        match self.store.get(task_id) {
            Ok(task) => json!({
                "task_title": cut_at_char(task.contract.display_title(), TARGET_TITLE_BYTES),
                "task_state": serde_json::to_value(task.state).unwrap_or(Value::Null),
            }),
            Err(_) => Value::Null,
        }
    }
}

/// The short code a snapshot shows after a project's folder name, and a `task.propose`
/// names its project by: `p-` and the first four bytes of the SHA-256 of the project id,
/// in lowercase hex, such as `p-3fa9c1d2`. The id is the repository path, which the code
/// never reveals.
pub(crate) fn project_code(project_id: &str) -> String {
    let hash = Sha256::digest(project_id.as_bytes());
    let short: String = hash[..4].iter().map(|byte| format!("{byte:02x}")).collect();
    format!("p-{short}")
}

/// The last path component of a project id, which is its folder name.
pub(super) fn project_name(project_id: &str) -> Option<&str> {
    project_id.rsplit(['/', '\\']).find(|part| !part.is_empty())
}

/// `text` cut to at most `limit` bytes, at a character boundary.
pub(super) fn cut_at_char(text: &str, limit: usize) -> &str {
    if text.len() <= limit {
        return text;
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// The conversation a pending proposal belongs to, as `actions.pending` lists it.
fn scope_wire(proposal: &ActionProposal) -> Value {
    if let Some(project_id) = proposal.scope_project() {
        return json!({"kind": "project", "project_id": project_id});
    }
    match proposal.scope_workstream() {
        Some(workstream_id) => json!({"kind": "workstream", "workstream_id": workstream_id}),
        None => json!({"kind": "global"}),
    }
}

fn gate_params(descriptions: Vec<String>) -> Vec<GateParams> {
    descriptions
        .into_iter()
        .map(|description| GateParams { description })
        .collect()
}

/// Whether the revision the action would have written is stored, written by the
/// action itself. Returns the entity id when it is.
fn revised_by(
    api: &DaemonApi,
    kind: &str,
    id: &str,
    expected_revision: i64,
    actor: &str,
) -> Result<Option<String>, WorkstreamStoreError> {
    let revisions = api.store.workstream_revisions(kind, id)?;
    let found = revisions
        .iter()
        .any(|revision| revision.revision == expected_revision + 1 && revision.actor == actor);
    Ok(found.then(|| id.to_owned()))
}

/// The stable code a failed execution records. Store failures are `internal`:
/// the proposal fails rather than staying approved forever (DPES-1105).
fn error_code(error: &WorkstreamStoreError) -> &'static str {
    // A hierarchy rule and a transfer refusal each have a stable code of their own.
    match error {
        WorkstreamStoreError::Rule(rule) if rule.code().is_some() => {
            return rule.code().unwrap_or(INVALID)
        }
        WorkstreamStoreError::Transfer(refusal) => return refusal.code(),
        _ => {}
    }
    match error {
        WorkstreamStoreError::Stale { .. } => "stale_revision",
        WorkstreamStoreError::NotFound { .. }
        | WorkstreamStoreError::Rule(WorkstreamRuleError::UnknownGate(_)) => "not_found",
        WorkstreamStoreError::AlreadyExists { .. }
        | WorkstreamStoreError::TaskAlreadyLinked { .. }
        | WorkstreamStoreError::TaskIsGateEvidence { .. }
        | WorkstreamStoreError::Rule(
            WorkstreamRuleError::IllegalWorkstreamTransition { .. }
            | WorkstreamRuleError::IllegalGateTransition { .. }
            | WorkstreamRuleError::WorkstreamArchived
            | WorkstreamRuleError::RepositoryAlreadyDeclared(_)
            | WorkstreamRuleError::RepositoryNotDeclared(_)
            | WorkstreamRuleError::RepositoryNotInParent(_)
            | WorkstreamRuleError::RepositoryInUseByChild { .. }
            | WorkstreamRuleError::ParentUnavailable(_)
            | WorkstreamRuleError::DepthCapReached { .. }
            | WorkstreamRuleError::ChildCapReached { .. },
        ) => "conflict",
        WorkstreamStoreError::Store(_) => "internal",
        _ => INVALID,
    }
}

/// The stable code for an error a task method answered with. Anything unlisted is
/// `internal`.
fn rpc_error_code(error: &RpcError) -> &'static str {
    match error {
        RpcError::InvalidParams
        | RpcError::InvalidParamsDetail(_)
        | RpcError::InvalidParamsNewRequestId(_) => INVALID,
        RpcError::NotFound | RpcError::ParentNotFound => "not_found",
        RpcError::Conflict | RpcError::ConflictDetail(_) => "conflict",
        RpcError::Forbidden => "forbidden",
        _ => "internal",
    }
}

pub(super) fn map_resolve_error(error: ResolveError) -> RpcError {
    match error {
        ResolveError::NotFound => RpcError::ProposalNotFound,
        ResolveError::NotPending(_) => RpcError::ProposalNotPending,
        ResolveError::ParentNotExecuted => RpcError::ProposalInvalid,
        ResolveError::Store(error) => internal("actions", &error),
    }
}

fn decision_id(proposal_id: &str, decision: &str) -> String {
    idempotency::stable_id("decision", &format!("{proposal_id}:{decision}"))
}

const DECISION_SUMMARY_BYTES: usize = 120;

/// Bounded, redacted `kind: subject` summary stored on `decision_log.reason` so rebuilt sessions
/// know what was approved, rejected, or denied after transcript pruning.
fn action_decision_summary(action: &Action) -> String {
    let kind = action.kind().as_str();
    let subject = match action {
        Action::WorkstreamCreate(a) => a.title.clone(),
        Action::WorkstreamUpdate(a) => a.workstream_id.clone(),
        Action::ObjectiveAdd(a) => a.title.clone(),
        Action::ObjectiveRevise(a) => a.objective_id.clone(),
        Action::TaskPropose(a) => format!(
            "{} {}",
            a.project,
            a.title.as_deref().unwrap_or(a.objective.as_str())
        ),
        Action::TaskCancel(a) => a.task_id.clone(),
        Action::PullRequestStopWatch(a) => format!("{} #{}", a.task_id, a.pr_number),
        Action::TaskRetry(a) => a.task_id.clone(),
        Action::WorkstreamLinkTask(a) => format!("{} -> {}", a.task_id, a.workstream_id),
        Action::TaskRevise(a) => a.task_id.clone(),
        Action::DeliveryMerge(a) => format!("{} #{}", a.task_id, a.pr_number),
        Action::ProjectRemove(a) => a.project.clone(),
        Action::ProjectRegister(a) => a.path.clone(),
        Action::TaskArchive(a) => a.task_id.clone(),
        Action::TaskDiscard(a) => a.task_id.clone(),
        Action::MemoryRemove(a) => format!("{} {}", a.document.as_str(), a.key),
        Action::WorkstreamUnlinkTask(a) => format!("{} <- {}", a.task_id, a.workstream_id),
        Action::WorkstreamPrioritize(a) => a.workstream_id.clone(),
        Action::WorkstreamAddRepository(a) => format!("{} {}", a.workstream_id, a.project),
        Action::WorkstreamRemoveRepository(a) => format!("{} {}", a.workstream_id, a.project),
        Action::WorkstreamTransferWork(a) => format!(
            "{} ({} objectives, {} tasks)",
            a.target_workstream_id
                .as_deref()
                .or(a.target_workstream_ref.as_deref())
                .unwrap_or_default(),
            a.objective_ids.len(),
            a.task_ids.len()
        ),
        Action::DecisionHold(a) => format!("{} until {}", a.task_id, a.until),
        Action::DecisionAsk(a) => match a.task_id.as_deref() {
            Some(task_id) => format!("{task_id} {}", a.question),
            None => a.question.clone(),
        },
        Action::DecisionAnswer(a) => format!("{} {}", a.question_id, a.answer),
        Action::DecisionEscalate(a) => format!("{} {}", a.question_id, a.reason),
        Action::TaskMessage(a) => a.task_id.clone(),
        Action::MemorySet(a) => format!("{} {}", a.document.as_str(), a.key),
        Action::KnowledgeSet(a) => format!("{} {}", a.document.as_str(), a.key),
        Action::KnowledgeRemove(a) => a.key.clone(),
        Action::CoordinatorRoute(a) => format!(
            "{} {}",
            a.workstream_id
                .as_deref()
                .or(a.workstream_ref.as_deref())
                .unwrap_or_default(),
            a.work
        ),
        Action::TaskCancelOpen(a) => a
            .project
            .as_deref()
            .or(a.workstream_id.as_deref())
            .unwrap_or("all open tasks")
            .to_owned(),
        Action::TaskInterrupt(a) => a.task_id.clone(),
        Action::TaskSteer(a) => a.task_id.clone(),
        Action::TaskRecover(a) => a.task_id.clone(),
        Action::WorkstreamSplitTask(a) => format!("{} {}", a.workstream_id, a.task_id),
        Action::WorkstreamCombineTasks(a) => {
            format!("{} ({} tasks)", a.workstream_id, a.task_ids.len())
        }
        Action::WorkstreamRemoveTask(a) => format!("{} {}", a.task_id, a.workstream_id),
        Action::WorkstreamReassignTask(a) => format!("{} to {}", a.task_id, a.agent),
        Action::WorkstreamSetTaskPolicy(a) => a.task_id.clone(),
        Action::CoordinatorReport(a) => format!("{} {}", a.verb.as_str(), a.note),
    };
    let clean = super::wake_events::redact(&subject);
    let flat: String = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut full = format!("{kind}: {flat}");
    if full.len() > DECISION_SUMMARY_BYTES {
        let mut end = DECISION_SUMMARY_BYTES;
        while !full.is_char_boundary(end) {
            end -= 1;
        }
        full.truncate(end);
        full.push('…');
    }
    full
}

/// The words a conflict question shows for an order. A picture-only order has no text, so it is named for its
/// pictures: an option needs a nonempty label.
fn conflict_order_label(text: &str) -> String {
    if text.trim().is_empty() {
        "the pictures sent earlier (no text)".to_owned()
    } else {
        text.to_owned()
    }
}
