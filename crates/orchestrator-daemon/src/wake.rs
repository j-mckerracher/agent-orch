//! The wake scheduler (DPES-1105 phase 3c).
//!
//! Watches durable events and the running attempts, writes a deterministic notice for each
//! finding, and starts a Restricted model turn (a wake turn) only when interpretation is
//! needed. The notice is committed before any turn starts for its event, so a failed or skipped
//! turn never hides it. Limits, a 60 second debounce, user-turn precedence and the machine load
//! gate bound the rate. Work checks use the workload-scaled interval. Stall findings remain
//! deterministic notices; the separate work-check turn interprets the current snapshot.
//!
//! Every timer reads the injected [`Clock`], so a test moves time by hand and calls
//! [`WakeService::tick`] directly. The loop thread only calls `tick` every two seconds.
//!
//! Nothing here logs a path, a token or an environment value: log fields are counts and words.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use orchestrator_core::orchestrator_action::{Action, ActionKind};
use orchestrator_core::question::{holding_tier, tier_above, QuestionRouting};
use orchestrator_core::scheduler::StartGate;
use orchestrator_core::supervision::{
    admit, admits_heartbeat, advance_worktree, stalled, Activity, Admission, Clock, Debounce,
    MonitoringMode, PauseReason, Stall, WorktreeMark, DAY_MS, DEBOUNCE_MS, HOUR_MS,
    STALL_QUIET_FLOOR,
};
use orchestrator_core::task::TaskState;
use orchestrator_core::workstream::WorkstreamState;
use orchestrator_diagnostics::Diagnostics;
use orchestrator_git::Repository;
use orchestrator_store::{
    ActionDisposition, ActionProposal, ConversationError, ConversationTarget, CoordinatorFact,
    CoordinatorTarget, DecisionQuestion, DecisionRecord, GlobalOpenItem, NewCoordinatorFact,
    NewWakeRecord, OrchestratorSettings, QuestionError, Settle, SkipReason, SqliteStore, Store,
    StreamEvent, TaskWakeFacts, TurnState, WakeKind, WakeOutcome, WakeRecord, WakeState,
    WorkstreamStoreError,
};
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::conversation_runtime::{ConversationService, Evidence, WakeBrief, QUIET_TOKEN};
use super::load::LoadHandle;

/// The daemon's wall clock, in Unix milliseconds. Core defines the `Clock` trait and a manual clock
/// for tests but not this one: the daemon owns the one real clock. A clock set before 1970 reads 0.
pub(crate) struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| {
                u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
            })
    }
}
use super::actions::{project_code, project_name, ALWAYS_DECIDE_REFUSED, APPROVER};
use super::authority::{AUTONOMOUS_OFF_DETAIL, WEB_CONTENT_DETAIL, WORK_PAUSED_DETAIL};
use super::projects_defaults::listed_project_for_code;
use super::wake_events::{
    action_approved_notice, action_failed_notice, classify, coordinator_report_notice,
    open_item_line, open_work_notice, proposal_id_text, proposal_notice, quiet_check_notice,
    report_relay_failed_notice, routed_request_notice, stall_candidate, wait_digest_of,
    wait_note_digest, Approved, Candidate,
};
use crate::activity::ActivityBoard;
use crate::executor::{serving, StopGate};

const LOG: &str = "wake";
const GLOBAL_SCOPE: &str = "conversation:global";
const WORKSTREAM_PREFIX: &str = "conversation:workstream:";
/// Routed requests and coordinator reports turned into wake records per pass.
const COORDINATOR_PAGE: usize = 64;
/// Failed action proposals turned into wake records per pass.
const ACTION_FAILURE_PAGE: usize = 64;
/// Executed action proposals checked for an approval wake per pass.
const APPROVAL_PAGE: usize = 64;
/// Consecutive `ActionFailed` wake turns allowed per scope before stopping automatic retries.
const MAX_ACTION_FAILURE_WAKES: u32 = 2;
/// Most open items a global check lists, oldest first. Its brief and its notice both count them.
const GLOBAL_OPEN_ITEMS: usize = 16;
/// How often the loop thread runs a pass.
const TICK: Duration = Duration::from_secs(2);
/// Durable events read per pass.
const EVENT_PAGE: usize = 256;
/// A pending proposal this old gets a reminder notice.
const PROPOSAL_WAIT_MS: u64 = 30 * 60 * 1000;
/// Wake ledger rows older than this are pruned. Twice the longest window.
const LEDGER_KEEP_MS: u64 = 48 * HOUR_MS;
/// Bytes of a reply read to recognize the quiet token.
const QUIET_PROBE_BYTES: usize = 64;
/// A scout report or approved prerequisite gets one retry after a failed or quiet turn.
const HANDOFF_TRIES: u32 = 2;
/// Consecutive failed wake turns of the default agent that pause automatic updates.
const WAKE_FAIL_PAUSE_AFTER: u32 = 3;
/// How long a pause holds after the newest failed wake turn started, in seconds.
const WAKE_FAIL_PAUSE_SECS: u64 = 30 * 60;

/// How long a worker's question waits at an orchestrator tier, with no turn running there, before
/// it moves up one tier. The wait starts when the question reaches that tier.
const ORCHESTRATOR_QUESTION_ESCALATE_AFTER_MS: u64 = 15 * 60 * 1000;

/// The conversation id the wake tables use for a target.
pub(crate) fn scope_of(target: &ConversationTarget) -> String {
    match target {
        ConversationTarget::Global => GLOBAL_SCOPE.to_owned(),
        ConversationTarget::Workstream(id) => format!("{WORKSTREAM_PREFIX}{id}"),
    }
}

/// The target of a scope string, or `None` for a string that is not one.
pub(crate) fn target_of(scope: &str) -> Option<ConversationTarget> {
    if scope == GLOBAL_SCOPE {
        return Some(ConversationTarget::Global);
    }
    // A "conversation:project:<id>" scope belongs to a retired repository coordinator: it is
    // no target, and callers skip it.
    scope
        .strip_prefix(WORKSTREAM_PREFIX)
        .filter(|id| !id.is_empty())
        .map(|id| ConversationTarget::Workstream(id.to_owned()))
}

/// Where a wake turn runs. A session turn joins its conversation's live agent session at the
/// composer's selection, so the agent keeps its conversation. A one-shot turn is a fresh process
/// at the wake tier, and a turn that reads agent text runs at Restricted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WakeRoute {
    Session,
    OneShot,
}

/// The route of a wake of `kind`. A failure, a stall, a routed request and a coordinator report
/// join the session. A worker wait, a delivery, a scout report, a candidate and a routine check
/// run one-shot. A worker wait is never in a session batch: its note is agent text, which a turn
/// reads at Restricted only, so it would take the session from every other record in its batch.
/// A notice-only kind never starts a turn, so its route is unused. The match has no wildcard arm:
/// a new kind must choose its route here.
pub(crate) fn wake_route(kind: WakeKind) -> WakeRoute {
    match kind {
        WakeKind::TaskFailed
        | WakeKind::TaskStalled
        | WakeKind::ProposalWaiting
        | WakeKind::SignInNeeded
        | WakeKind::AgentFailing
        | WakeKind::RoutedRequest
        | WakeKind::CoordinatorReport
        | WakeKind::ActionFailed
        | WakeKind::ActionApproved => WakeRoute::Session,
        WakeKind::DeliveryWaiting
        | WakeKind::ScoutReportReady
        | WakeKind::CandidateReady
        | WakeKind::WorkerNeedsDecision
        | WakeKind::WorkerBlocked
        | WakeKind::WorkCheck
        | WakeKind::DaemonStart => WakeRoute::OneShot,
    }
}

/// The durable fact a coordinator's parent channel gets for one event of a task it owns
/// (DPES-1108 phase 7), from the same classification that drives the wake. A task that
/// succeeded has no wake of its own, so its transition is read here. `None` for an event that
/// is no fact: a stall, a sign-in, a delivery approval (its candidate was already reported).
fn coordinator_fact(
    event: &StreamEvent,
    candidate: Option<&Candidate>,
    facts: Option<&TaskWakeFacts>,
) -> Option<CoordinatorFact> {
    if let Some(candidate) = candidate {
        return match candidate.kind {
            WakeKind::TaskFailed => Some(CoordinatorFact::TaskFailed),
            WakeKind::CandidateReady => Some(CoordinatorFact::TaskReady),
            WakeKind::ScoutReportReady => Some(CoordinatorFact::ReportReady),
            // A question held for an orchestrator is not yet the user's: the fact is written when it
            // reaches the user (`orchestrator_escalate_question`), so the parent hears of it once.
            WakeKind::WorkerNeedsDecision => match facts.and_then(|facts| facts.question_routing) {
                Some(
                    QuestionRouting::DispatchingOrchestrator
                    | QuestionRouting::ParentWorkstream
                    | QuestionRouting::GlobalOrchestrator,
                ) => None,
                _ => Some(CoordinatorFact::QuestionRaised),
            },
            WakeKind::WorkerBlocked => Some(CoordinatorFact::WorkerBlocked),
            _ => None,
        };
    }
    let succeeded = event.kind == "task.transition"
        && event
            .payload
            .get("state")
            .and_then(serde_json::Value::as_str)
            == Some("Succeeded");
    succeeded.then_some(CoordinatorFact::TaskDone)
}

/// The owning coordinator target, when `facts` place a task in a workstream scope.
fn owning_target(facts: Option<&TaskWakeFacts>) -> Option<orchestrator_store::CoordinatorTarget> {
    let scope = &facts?.scope;
    scope
        .strip_prefix(WORKSTREAM_PREFIX)
        .filter(|id| !id.is_empty())
        .map(|id| orchestrator_store::CoordinatorTarget::Workstream(id.to_owned()))
}
/// Whether a coordinator report needs the global orchestrator's judgment now: the coordinator's
/// own report, a failure, or something that waits. Progress (ready, done, answered, merged) is a
/// notice, and the next turn reads it in the app state.
fn report_needs_model(author: &str, verb: &str) -> bool {
    author == "coordinator" || matches!(verb, "task_failed" | "question_raised" | "worker_blocked")
}

/// Who holds a question's tiers: the workstream that supervises its task, and the
/// workstream above a sub-workstream supervisor. A question with no task has neither.
pub(crate) struct QuestionHolders {
    pub(crate) supervisor: Option<CoordinatorTarget>,
    pub(crate) parent: Option<String>,
}

pub(crate) fn question_holders(
    store: &SqliteStore,
    question: &DecisionQuestion,
) -> Result<QuestionHolders, orchestrator_store::StoreError> {
    let Some(task_id) = question.task_id.as_deref() else {
        return Ok(QuestionHolders {
            supervisor: None,
            parent: None,
        });
    };
    let supervisor = store.task_supervisor(task_id)?.map(|(target, _)| target);
    let parent = match &supervisor {
        Some(CoordinatorTarget::Workstream(_)) => store
            .task_wake_facts(task_id)?
            .and_then(|facts| facts.parent_workstream),
        _ => None,
    };
    Ok(QuestionHolders { supervisor, parent })
}

/// The conversation that holds a question at `tier`, or `None` when no one does: the person's
/// queue, or a tier with no supervisor or parent.
pub(crate) fn holder_target(
    tier: QuestionRouting,
    holders: &QuestionHolders,
) -> Option<ConversationTarget> {
    match tier {
        QuestionRouting::DispatchingOrchestrator => {
            holders
                .supervisor
                .as_ref()
                .map(|supervisor| match supervisor {
                    CoordinatorTarget::Workstream(id) => ConversationTarget::Workstream(id.clone()),
                })
        }
        QuestionRouting::ParentWorkstream => {
            holders.parent.clone().map(ConversationTarget::Workstream)
        }
        QuestionRouting::GlobalOrchestrator => Some(ConversationTarget::Global),
        QuestionRouting::User => None,
    }
}

/// Whether a holder's state lets it act on a question: its wake turns run at all, and a workstream
/// is active, with the workstream above it too when it has one.
pub(crate) fn tier_state_admits(
    store: &SqliteStore,
    holder: &ConversationTarget,
    runs_wake_turns: bool,
) -> bool {
    if !runs_wake_turns {
        return false;
    }
    let ConversationTarget::Workstream(workstream_id) = holder else {
        return true;
    };
    let Ok(workstream) = store.get_workstream(workstream_id) else {
        return false;
    };
    if !matches!(workstream.state, WorkstreamState::Active) {
        return false;
    }
    workstream.parent_id.is_none_or(|parent| {
        store
            .get_workstream(&parent)
            .is_ok_and(|parent| matches!(parent.state, WorkstreamState::Active))
    })
}

/// The scope a candidate's wake is written to. A question held for a sub-workstream's parent wakes
/// that parent, and one held for Global wakes Global: a sub-workstream's task events write no Global
/// copy, so the holder is woken directly, not the task's own workstream.
fn candidate_scope(candidate: &Candidate, facts: &TaskWakeFacts) -> String {
    match (
        candidate.kind,
        facts.question_routing,
        facts.parent_workstream.as_deref(),
    ) {
        (WakeKind::WorkerNeedsDecision, Some(QuestionRouting::ParentWorkstream), Some(parent)) => {
            scope_of(&ConversationTarget::Workstream(parent.to_owned()))
        }
        (WakeKind::WorkerNeedsDecision, Some(QuestionRouting::GlobalOrchestrator), Some(_)) => {
            GLOBAL_SCOPE.to_owned()
        }
        _ => facts.scope.clone(),
    }
}

/// The decision-log row of a move the daemon made on a question. Its key is the move itself, from
/// the moment the question reached `from`, so the same move writes one row and a question that
/// comes back to a tier and leaves it again writes another.
fn reroute_audit(
    question: &DecisionQuestion,
    from: QuestionRouting,
    to: QuestionRouting,
    reason: &str,
    holders: &QuestionHolders,
    now: u64,
) -> DecisionRecord {
    let (scope_kind, scope_id, workstream_id) = match holder_target(from, holders) {
        Some(ConversationTarget::Workstream(id)) => ("workstream", Some(id.clone()), Some(id)),
        Some(ConversationTarget::Global) | None => ("global", None, None),
    };
    DecisionRecord {
        id: crate::idempotency::stable_id(
            "decision",
            &format!(
                "reroute:{}:{}:{}:{}",
                question.id,
                from.as_str(),
                to.as_str(),
                question.routed_at_ms
            ),
        ),
        scope_kind: scope_kind.to_owned(),
        scope_id,
        task_id: question.task_id.clone(),
        workstream_id,
        actor: "daemon".to_owned(),
        decision: "escalated_question".to_owned(),
        reason: Some(format!(
            "question {}: to {}: {reason}",
            question.id,
            to.as_str()
        )),
        created_at_ms: now,
    }
}

/// The wake a question's new holder gets. Its key names the question and the tier, so a repeat of
/// the same move writes no second wake.
pub(crate) fn escalation_handoff(
    question: &DecisionQuestion,
    tier: QuestionRouting,
    holder: &ConversationTarget,
) -> NewWakeRecord {
    let task_id = question.task_id.clone().unwrap_or_default();
    let (word, who) = match tier {
        QuestionRouting::ParentWorkstream => ("parent", "its parent workstream"),
        _ => ("global", "the global orchestrator"),
    };
    let short_task: String = task_id.chars().take(64).collect();
    NewWakeRecord {
        scope: scope_of(holder),
        kind: WakeKind::WorkerNeedsDecision,
        subject: task_id.chars().take(128).collect(),
        dedupe_key: format!("escalated:{}:{word}", question.id),
        notice: format!(
            "Question {} of task {short_task} was escalated to {who}.",
            question.id
        ),
        needs_model: true,
        stalled_task_id: None,
        task_id: Some(task_id),
    }
}

/// The notice a parent gets for a stalled sub-workstream. It names the child by id, never a title.
fn child_stall_notice(child_id: &str) -> String {
    format!(
        "Sub-workstream {child_id} has an open request, no open task, no pending proposal and no \
         turn for a while. Nudge it, take its work back, or report it blocked."
    )
}

/// A stable id: the same prefix and seed always give the same value.
fn stable_id(prefix: &str, seed: &str) -> String {
    let digest = Sha256::digest(format!("{prefix}\n{seed}").as_bytes());
    let hex: String = digest
        .iter()
        .take(12)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("{prefix}-{hex}")
}

fn skip_reason(reason: PauseReason) -> SkipReason {
    match reason {
        PauseReason::Hourly => SkipReason::LimitHourly,
        PauseReason::Daily => SkipReason::LimitDaily,
        PauseReason::Tokens => SkipReason::LimitTokens,
    }
}

/// The transcript line of a work check. The instruction to the model lives in the wake block of
/// the prompt, so this line reads as a status the user can see, not as a request to answer.
fn work_check_notice(units: u32) -> String {
    let noun = if units == 1 { "unit" } else { "units" };
    format!("Checking on {units} active work {noun}.")
}

/// Detail recorded on a turn's `turn_cancelled` entry when the user stops it explicitly.
const USER_STOP_DETAIL: &str = "user_stop";
const APPROVAL_PROMPT_TOO_LARGE_NOTICE: &str =
    "The approval continuation request is too large for the selected agent. Choose another agent or send a shorter message to continue.";
const USER_STOPPED_APPROVAL_NOTICE: &str =
    "The automatic continuation was stopped. Send a message to continue it manually.";
const APPROVAL_PARSE_FAILED_NOTICE: &str =
    "The continuation proposed work but also contained unreadable action data. Review the conversation and send a message to continue.";

/// Formats a Unix millisecond timestamp as a fixed-width RFC 3339 UTC string for `defer_until`.
fn format_ms_utc(ms: u64) -> String {
    let millis = i64::try_from(ms).unwrap_or(i64::MAX);
    jiff::Timestamp::from_millisecond(millis)
        .unwrap_or(jiff::Timestamp::MAX)
        .strftime("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}

/// The settle for a wake turn the user stopped: its records wait the base check interval and spend
/// no attempt, so the stop holds across a restart and is not counted as a failure.
fn stopped_settle(settings: &OrchestratorSettings, now: u64) -> Settle {
    let interval_ms = u64::from(settings.supervision.base_interval_secs).saturating_mul(1_000);
    Settle::Requeue {
        count_attempt: false,
        defer_until: Some(format_ms_utc(now.saturating_add(interval_ms))),
    }
}

/// The global heartbeat's wait in ms: the open-work interval while anything is open, else the
/// idle one.
fn global_interval_ms(settings: &OrchestratorSettings, has_open: bool) -> u64 {
    let minutes = if has_open {
        settings.supervision.open_work_check_minutes
    } else {
        settings.supervision.idle_check_minutes
    };
    u64::from(minutes) * 60_000
}

/// Reasoning levels, lowest first. A wake turn runs at one of these, so no other level is chosen.
const EFFORT_LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// The effort tier wake turns run at: `AGENT_ORCH_WAKE_EFFORT` when it names a level, else
/// `medium`.
pub(crate) fn wake_effort_tier() -> &'static str {
    wake_effort_tier_from(std::env::var("AGENT_ORCH_WAKE_EFFORT").ok().as_deref())
}

fn wake_effort_tier_from(value: Option<&str>) -> &'static str {
    let value = value.map(|value| value.trim().to_ascii_lowercase());
    EFFORT_LEVELS
        .into_iter()
        .find(|level| Some(*level) == value.as_deref())
        .unwrap_or("medium")
}

/// The effort a wake turn runs at: the highest of the agent's `levels` within `tier`, else the
/// lowest below the composer's `composer` effort. `None` keeps the composer's effort, when it is
/// within the tier already or no level is known.
pub(crate) fn wake_effort(levels: &[String], composer: &str, tier: &str) -> Option<String> {
    let rank = |level: &str| EFFORT_LEVELS.iter().position(|known| *known == level);
    let (composer_rank, tier_rank) = (rank(composer)?, rank(tier)?);
    if composer_rank <= tier_rank {
        return None;
    }
    let known: Vec<(usize, &str)> = levels
        .iter()
        .filter_map(|level| Some((rank(level.as_str())?, level.as_str())))
        .collect();
    let within = known
        .iter()
        .filter(|(r, _)| *r <= tier_rank)
        .max_by_key(|(r, _)| *r);
    let lowest = known
        .iter()
        .filter(|(r, _)| *r < composer_rank)
        .min_by_key(|(r, _)| *r);
    within.or(lowest).map(|(_, level)| level.to_string())
}

/// The Global events a heartbeat never skips past: a stall, or a decision or failure the
/// orchestrator has not weighed yet.
const fn is_attention(kind: WakeKind) -> bool {
    matches!(
        kind,
        WakeKind::TaskStalled
            | WakeKind::TaskFailed
            | WakeKind::WorkerNeedsDecision
            | WakeKind::WorkerBlocked
            | WakeKind::ProposalWaiting
            | WakeKind::ActionFailed
            | WakeKind::RoutedRequest
            | WakeKind::CoordinatorReport
    )
}

/// A Global check turn in flight: the acknowledgement it promotes if it completes, and the
/// attention its launch took from `attention_pending`, which a turn that does not complete gives
/// back.
struct GlobalLaunch {
    turn_id: String,
    seen: BTreeSet<String>,
    attention: bool,
}

/// The key of one open item: its kind, id, state and reason. Its summary and age are left out, so
/// only a change in the work itself moves the key.
fn item_key(item: &GlobalOpenItem) -> String {
    format!("{:?} {} {} {}", item.kind, item.id, item.state, item.reason)
}

#[derive(Default)]
struct State {
    debounce: Debounce,
    last_check_ms: HashMap<String, u64>,
    last_prune_ms: u64,
    /// The failed wake turn whose pause was logged last, so each pause is logged once.
    agent_pause_announced: Option<String>,
    /// Set by a settings change: the next wake turn runs even inside a pause.
    agent_pause_lifted: bool,
    /// Each quiet task's worktree mark at its last due check; see `worktree_mark`.
    worktree_marks: HashMap<String, WorktreeMark>,
    /// Quiet tasks whose worktree read failed at their last check; the next tick reads again
    /// instead of waiting out an interval.
    unread_worktrees: BTreeSet<String>,
    /// Scopes whose current unavailable-agent episode has already posted a visible notice,
    /// keyed by scope -> episode counter; cleared when the scope's agent becomes usable again.
    unavailable_announced: HashMap<String, u64>,
    /// Per-scope episode counter incremented each time a scope transitions back to usable.
    unavailable_episode: HashMap<String, u64>,
    /// When the global heartbeat last came due. Its open-work and idle intervals count from it.
    last_global_heartbeat_ms: Option<u64>,
    /// The Global open work a completed check showed the model, as item keys (`open_keys`). A
    /// heartbeat that finds exactly these keys, with no attention pending, runs no turn. `None`
    /// until the first such turn completes, so the first heartbeat always reaches the model.
    global_seen: Option<BTreeSet<String>>,
    /// The Global check turn launched last, until it ends (`settle_global_launch`).
    global_launch: Option<GlobalLaunch>,
    /// Set when a stall or a decision is recorded in Global. The next heartbeat wakes the model.
    attention_pending: bool,
}

/// What one pass did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TickReport {
    pub recorded: usize,
    pub started: usize,
    pub skipped: usize,
    pub settled: usize,
}

/// A running task whose worktree held still while its session was quiet (design N10). Serializes
/// as `{"for_ms": ...}`, where `for_ms` is how long the task has had no session events.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct TaskStall {
    pub(crate) for_ms: u64,
}

/// The stall verdicts for running tasks. The supervision scan replaces them each tick; the API
/// reads them, so both must share one board.
#[derive(Default)]
pub(crate) struct StallBoard(Mutex<HashMap<String, TaskStall>>);

impl StallBoard {
    pub(crate) fn get(&self, task_id: &str) -> Option<TaskStall> {
        lock(&self.0).get(task_id).copied()
    }

    fn replace(&self, verdicts: HashMap<String, TaskStall>) {
        *lock(&self.0) = verdicts;
    }
}

pub(crate) struct WakeService {
    store: Arc<SqliteStore>,
    conversations: ConversationService,
    pulse: Arc<ActivityBoard>,
    clock: Arc<dyn Clock>,
    load: Arc<LoadHandle>,
    diagnostics: Diagnostics,
    stalls: Arc<StallBoard>,
    boot_ms: u64,
    state: Mutex<State>,
    stop: Arc<(Mutex<bool>, Condvar)>,
    thread: Mutex<Option<JoinHandle<()>>>,
    /// Closed by an accepted idle shutdown; the loop then skips its passes.
    stop_gate: StopGate,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

impl WakeService {
    pub(crate) fn new(
        store: Arc<SqliteStore>,
        conversations: ConversationService,
        pulse: Arc<ActivityBoard>,
        clock: Arc<dyn Clock>,
        load: Arc<LoadHandle>,
        diagnostics: Diagnostics,
        stalls: Arc<StallBoard>,
    ) -> Self {
        let boot_ms = clock.now_ms();
        Self {
            store,
            conversations,
            pulse,
            clock,
            load,
            diagnostics,
            stalls,
            boot_ms,
            state: Mutex::new(State::default()),
            stop: Arc::new((Mutex::new(false), Condvar::new())),
            thread: Mutex::new(None),
            stop_gate: StopGate::default(),
        }
    }

    /// Shares the daemon's idle-shutdown gate. Call before [`Self::start`].
    pub(crate) fn with_stop_gate(mut self, stop_gate: StopGate) -> Self {
        self.stop_gate = stop_gate;
        self
    }

    /// The injected clock's time, in Unix ms. `monitoring.get` reads pauses against it.
    pub(crate) fn now_ms(&self) -> u64 {
        self.clock.now_ms()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    /// Startup, before any request is served and after `ConversationService::recover` failed
    /// the turns a crash left open. A batch whose turn did not complete is tried once more
    /// under a new batch id, and failed when it already had its second try. The old turn id is
    /// never reused, so recovery cannot make a second turn for one record. Then the pending
    /// records join the debounce, and the first observation pass runs here so a catch-up
    /// notice belongs to the same batch.
    pub(crate) fn recover(&self) -> Result<(), String> {
        let recovered = self.recover_once();
        self.after_recover(recovered)
    }

    /// A store that cannot be read right now must not stop the daemon: one diagnostics line,
    /// then the pending records join the debounce and the loop observes again on its first
    /// pass.
    fn after_recover(&self, recovered: Result<(), String>) -> Result<(), String> {
        if recovered.is_err() {
            self.diagnostics.warn(LOG, "wake_recover_failed", &[]);
            if self.offer_eligible(self.boot_ms).is_err() {
                self.diagnostics.warn(LOG, "wake_pending_unread", &[]);
            }
        }
        Ok(())
    }

    /// Include records missed by a failed startup read. Offering an id already in the
    /// debounce window does not move its deadline.
    fn offer_eligible(&self, now: u64) -> Result<(), String> {
        let now_iso = format_ms_utc(now);
        let eligible = self
            .store
            .eligible_pending_wake_records(&now_iso)
            .map_err(|_| "cannot read wake records".to_owned())?;
        let mut state = self.state();
        for record in &eligible {
            state.debounce.offer(&record.scope, &record.id, now);
        }
        Ok(())
    }

    fn recover_once(&self) -> Result<(), String> {
        let now = self.boot_ms;
        let settings = self.settings()?;
        self.settle_running(&settings, now, true)?;
        self.offer_eligible(now)?;
        let recorded = self.observe(&settings, now)?;
        if recorded > 0 {
            let candidate = NewWakeRecord {
                scope: GLOBAL_SCOPE.to_owned(),
                kind: WakeKind::DaemonStart,
                subject: "daemon".to_owned(),
                dedupe_key: format!("start:{}", self.boot_ms),
                notice: "The daemon restarted. Checking what changed.".to_owned(),
                needs_model: true,
                stalled_task_id: None,
                task_id: None,
            };
            self.record(&settings, &[candidate], now)?;
        }
        Ok(())
    }

    /// One pass. A pure function of the store and the clock.
    pub(crate) fn tick(&self) -> Result<TickReport, String> {
        let now = self.clock.now_ms();
        let mut report = TickReport::default();
        self.conversations.deliver_question_revisions();
        let settings = self.settings()?;
        report.settled = self.settle_running(&settings, now, false)?;
        self.settle_global_launch()?;
        self.offer_eligible(now)?;
        report.recorded += self.observe(&settings, now)?;
        report.recorded += self.coordinator_scan(&settings, now)?;
        report.recorded += self.proposal_scan(&settings, now)?;
        report.recorded += self.question_scan(&settings, now)?;
        report.recorded += self.action_failure_scan(&settings, now)?;
        report.recorded += self.approval_scan(&settings, now)?;
        self.start_ready(now, &mut report)?;
        // Drain due batches before arming the next check. At the one-minute floor the
        // interval equals the debounce: checking first would skip every other wake.
        report.recorded += self.supervision_scan(&settings, now)?;
        self.prune(now);
        Ok(report)
    }

    /// Spawns the thread "wake-scheduler": tick, then sleep two seconds or until stopped. The
    /// thread holds only a weak reference, so a dropped service ends it.
    pub(crate) fn start(self: &Arc<Self>) {
        let weak: Weak<Self> = Arc::downgrade(self);
        let stop = self.stop.clone();
        let spawned = thread::Builder::new()
            .name("wake-scheduler".into())
            .spawn(move || loop {
                let Some(service) = weak.upgrade() else {
                    return;
                };
                if let Some(_serving) = serving(&service.stop_gate) {
                    let ticked =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| service.tick()));
                    match ticked {
                        Ok(Ok(_)) => {}
                        Ok(Err(reason)) => {
                            service.diagnostics.warn(
                                LOG,
                                "wake_tick_failed",
                                &[("reason", &reason)],
                            );
                        }
                        Err(_) => {
                            service.diagnostics.error(LOG, "wake_tick_panicked", &[]);
                        }
                    }
                }
                drop(service);
                let (flag, signal) = &*stop;
                let stopped = lock(flag);
                let (stopped, _) = signal
                    .wait_timeout_while(stopped, TICK, |stopped| !*stopped)
                    .unwrap_or_else(|error| error.into_inner());
                if *stopped {
                    return;
                }
            });
        match spawned {
            Ok(handle) => *lock(&self.thread) = Some(handle),
            Err(_) => self.diagnostics.error(LOG, "wake_thread_not_started", &[]),
        }
    }

    /// Stops the loop thread and waits for it.
    pub(crate) fn stop(&self) {
        let (flag, signal) = &*self.stop;
        *lock(flag) = true;
        signal.notify_all();
        if let Some(handle) = lock(&self.thread).take() {
            let _ = handle.join();
        }
    }

    /// Called by `monitoring.set` after a mode change was saved. To Off: skip the pending model
    /// records (ModeOff), forget the debounce windows and cancel the running wake turns; the
    /// next pass settles their records as skipped.
    pub(crate) fn mode_changed(&self, to: MonitoringMode) {
        if to.runs_wake_turns() {
            return;
        }
        if self
            .store
            .skip_pending_wake_records(SkipReason::ModeOff)
            .is_err()
        {
            self.diagnostics.warn(LOG, "mode_skip_failed", &[]);
        }
        self.state().debounce = Debounce::default();
        let Ok(running) = self.store.running_wake_records() else {
            return;
        };
        let scopes: BTreeSet<&str> = running.iter().map(|record| record.scope.as_str()).collect();
        for target in scopes.into_iter().filter_map(target_of) {
            if self.conversations.cancel_wake_turn(&target, None).is_err() {
                self.diagnostics.warn(LOG, "mode_cancel_failed", &[]);
            }
        }
    }

    /// Called by `settings.set` after the default agent may have changed. The next wake turn
    /// runs even inside a pause. A failure after it pauses again.
    pub(crate) fn settings_changed(&self) {
        self.state().agent_pause_lifted = true;
    }

    fn settings(&self) -> Result<OrchestratorSettings, String> {
        self.store
            .orchestrator_settings()
            .map_err(|_| "cannot read settings".to_owned())
    }

    fn settle(&self, batch_id: &str, settle: Settle) -> Result<usize, String> {
        match settle {
            Settle::Handled(WakeOutcome::Replied) => {
                let records = self
                    .store
                    .running_wake_records()
                    .map_err(|_| "cannot read wake records".to_owned())?;
                for record in records.iter().filter(|record| {
                    record.batch_id.as_deref() == Some(batch_id)
                        && record.kind == WakeKind::ScoutReportReady
                }) {
                    match self.store.mark_task_report_relayed(
                        &record.subject,
                        &super::report::utc_text(self.clock.now_ms()),
                    ) {
                        Ok(_) => {}
                        // The scout's worker asked the user something, so the report stays
                        // unrelayed until the question closes (DPES-1108 phase 3).
                        Err(error) if orchestrator_store::QuestionError::of(&error).is_some() => {}
                        Err(_) => return Err("cannot mark relayed report".to_owned()),
                    }
                }
                self.store
                    .settle_wake_batch(batch_id, settle)
                    .map_err(|_| "cannot settle wake batch".to_owned())
            }
            // A quiet reply answers heartbeats only; see `settle_partly`.
            Settle::Handled(WakeOutcome::Quiet) => self.settle_partly(
                batch_id,
                Settle::Handled(WakeOutcome::Quiet),
                Settle::Handled(WakeOutcome::Unanswered),
            ),
            // A failed turn fails everything except handoffs with a retry left.
            Settle::Failed => self.settle_partly(batch_id, Settle::Failed, Settle::Failed),
            other => self
                .store
                .settle_wake_batch(batch_id, other)
                .map_err(|_| "cannot settle wake batch".to_owned()),
        }
    }

    /// Settles a batch whose turn did not relay its reports. Heartbeats close with `heartbeats`,
    /// other records with `outcomes`, and a report or approval is retried or noticed. A quiet reply
    /// is passed as heartbeats only, so an outcome it does not answer stays visible.
    fn settle_partly(
        &self,
        batch_id: &str,
        heartbeats: Settle,
        outcomes: Settle,
    ) -> Result<usize, String> {
        let running = self
            .store
            .running_wake_records()
            .map_err(|_| "cannot read wake records".to_owned())?;
        let batch: Vec<&WakeRecord> = running
            .iter()
            .filter(|record| record.batch_id.as_deref() == Some(batch_id))
            .collect();
        let (handoffs, rest): (Vec<&WakeRecord>, Vec<&WakeRecord>) =
            batch.into_iter().partition(|record| {
                matches!(
                    record.kind,
                    WakeKind::ScoutReportReady | WakeKind::ActionApproved
                )
            });
        let (beats, others): (Vec<&WakeRecord>, Vec<&WakeRecord>) = rest
            .into_iter()
            .partition(|record| matches!(record.kind, WakeKind::WorkCheck | WakeKind::DaemonStart));
        let mut settled = self.settle_records(&beats, heartbeats)?;
        settled += self.settle_records(&others, outcomes)?;
        for record in handoffs {
            settled += self.retry_or_notice_handoff(record)?;
        }
        Ok(settled)
    }

    fn settle_records(&self, records: &[&WakeRecord], settle: Settle) -> Result<usize, String> {
        let ids: Vec<String> = records.iter().map(|record| record.id.clone()).collect();
        self.store
            .settle_wake_records(&ids, settle)
            .map_err(|_| "cannot settle wake batch".to_owned())
    }

    fn retry_or_notice_handoff(&self, record: &WakeRecord) -> Result<usize, String> {
        // `attempts` counts the tries that already ended, before this one.
        if record.attempts + 1 < HANDOFF_TRIES {
            let settled = self.settle_records(
                &[record],
                Settle::Requeue {
                    count_attempt: true,
                    defer_until: None,
                },
            )?;
            // The window restarts, as it does for any requeued batch.
            let now = self.clock.now_ms();
            self.state().debounce.offer(&record.scope, &record.id, now);
            return Ok(settled);
        }
        let notice = if record.kind == WakeKind::ActionApproved {
            "The automatic continuation failed twice. Check the conversation and send a message to continue.".to_owned()
        } else {
            report_relay_failed_notice(&record.subject)
        };
        self.store
            .fail_wake_records_with_notice(std::slice::from_ref(&record.id), &notice)
            .map_err(|_| "cannot fail wake record".to_owned())
    }

    fn completed_outcome(&self, turn_id: &str) -> Result<Settle, String> {
        let reply = self
            .store
            .turn_reply_text(turn_id, QUIET_PROBE_BYTES)
            .map_err(|_| "cannot read wake reply".to_owned())?;
        let trimmed = reply.trim();
        let outcome = if trimmed.is_empty() || trimmed == QUIET_TOKEN {
            WakeOutcome::Quiet
        } else {
            WakeOutcome::Replied
        };
        Ok(Settle::Handled(outcome))
    }

    /// Step 1: settle the running batches whose turns ended.
    fn settle_running(
        &self,
        settings: &OrchestratorSettings,
        now: u64,
        recovering: bool,
    ) -> Result<usize, String> {
        let running = self
            .store
            .running_wake_records()
            .map_err(|_| "cannot read wake records".to_owned())?;
        let mut settled = 0;
        for batch in batches(&running) {
            match self.settle_ended_batch(&batch, settings, now, recovering) {
                Ok(count) => settled += count,
                Err(reason) => {
                    self.diagnostics.warn(
                        LOG,
                        "wake_batch_settle_failed",
                        &[("batch_id", &batch.batch_id), ("reason", &reason)],
                    );
                }
            };
        }
        Ok(settled)
    }

    fn settle_ended_batch(
        &self,
        batch: &Batch,
        settings: &OrchestratorSettings,
        now: u64,
        recovering: bool,
    ) -> Result<usize, String> {
        let turn = self
            .store
            .conversation_turn(&batch.turn_id)
            .map_err(|_| "cannot read wake turn".to_owned())?;
        let mut settle = match turn.as_ref().map(|turn| turn.state) {
            Some(TurnState::Running) => return Ok(0),
            Some(TurnState::Completed) => self.completed_outcome(&batch.turn_id)?,
            Some(TurnState::Cancelled) if !recovering && !settings.mode.runs_wake_turns() => {
                Settle::Skipped(SkipReason::ModeOff)
            }
            Some(TurnState::Cancelled)
                if turn.as_ref().and_then(|turn| turn.detail.as_deref())
                    == Some(USER_STOP_DETAIL) =>
            {
                stopped_settle(settings, now)
            }
            Some(TurnState::Failed)
                if !recovering
                    && turn.as_ref().and_then(|turn| turn.error_code.as_deref())
                        != Some(orchestrator_store::INTERRUPTED_BY_RESTART) =>
            {
                Settle::Failed
            }
            Some(TurnState::Cancelled) if !recovering => Settle::Requeue {
                count_attempt: false,
                defer_until: None,
            },
            // Only this loop starts wakes. A claim with no turn left at the start of a
            // pass never launched, including when its first recovery write failed.
            _ if batch.records[0].attempts >= 1 => Settle::Failed,
            _ => Settle::Requeue {
                count_attempt: true,
                defer_until: None,
            },
        };
        // A valid action may have no prose. Conversely, prose above a broken action
        // block is not a successful handoff. Never replay an in-turn side effect.
        if batch.records[0].kind == WakeKind::ActionApproved
            && !matches!(settle, Settle::Skipped(_))
        {
            if let Some(turn) = &turn {
                if turn.state == TurnState::Failed
                    && turn.error_code.as_deref() == Some("approval_prompt_too_large")
                {
                    let ids: Vec<_> = batch
                        .records
                        .iter()
                        .map(|record| record.id.clone())
                        .collect();
                    return self
                        .store
                        .fail_wake_records_with_notice(&ids, APPROVAL_PROMPT_TOO_LARGE_NOTICE)
                        .map_err(|_| "cannot settle oversized approval continuation".to_owned());
                }
                if turn.state == TurnState::Cancelled
                    && turn.detail.as_deref() == Some(USER_STOP_DETAIL)
                {
                    let ids: Vec<_> = batch
                        .records
                        .iter()
                        .map(|record| record.id.clone())
                        .collect();
                    return self
                        .store
                        .fail_wake_records_with_notice(&ids, USER_STOPPED_APPROVAL_NOTICE)
                        .map_err(|_| "cannot stop approval continuation".to_owned());
                }
                let outcomes = self
                    .store
                    .turn_action_outcomes(turn)
                    .map_err(|_| "cannot read continuation actions".to_owned())?;
                let committed = outcomes.iter().any(|outcome| outcome.proposal_id.is_some());
                let parse_failed = outcomes
                    .iter()
                    .any(|o| o.disposition == ActionDisposition::ParseFailed);
                if parse_failed {
                    settle = Settle::Failed;
                } else if turn.state == TurnState::Completed && committed {
                    settle = Settle::Handled(WakeOutcome::Replied);
                }
                if parse_failed && committed {
                    let ids: Vec<_> = batch
                        .records
                        .iter()
                        .map(|record| record.id.clone())
                        .collect();
                    return self
                        .store
                        .fail_wake_records_with_notice(&ids, APPROVAL_PARSE_FAILED_NOTICE)
                        .map_err(|_| {
                            "cannot settle parse-failed approval continuation".to_owned()
                        });
                }
                if !matches!(settle, Settle::Handled(WakeOutcome::Replied))
                    && (committed
                        || self
                            .store
                            .turn_read_web(&turn.id)
                            .map_err(|_| "cannot read continuation trust".to_owned())?)
                {
                    let notice = if committed {
                        "The continuation ended after proposing work. Check its actions in the conversation before continuing."
                    } else {
                        "The continuation read external content. Review the conversation and send a message to continue."
                    };
                    let ids: Vec<_> = batch
                        .records
                        .iter()
                        .map(|record| record.id.clone())
                        .collect();
                    return self
                        .store
                        .fail_wake_records_with_notice(&ids, notice)
                        .map_err(|_| "cannot fail continuation".to_owned());
                }
            }
        }
        let offer_now = matches!(
            settle,
            Settle::Requeue {
                defer_until: None,
                ..
            }
        );
        let settled = self.settle(&batch.batch_id, settle)?;
        if offer_now {
            let mut state = self.state();
            for record in &batch.records {
                state.debounce.offer(&record.scope, &record.id, now);
            }
        }
        Ok(settled)
    }

    /// Persists wake records for an action's handoff (a question escalated to Global) and offers
    /// them to the debounce, so the turn actually runs. The records' dedupe keys make a repeat
    /// write nothing, so a caller that failed part way retries with the same records.
    pub(crate) fn enqueue(&self, records: &[NewWakeRecord]) -> Result<usize, String> {
        let settings = self
            .store
            .orchestrator_settings()
            .map_err(|_| "cannot read settings".to_owned())?;
        self.record(&settings, records, self.now_ms())
    }

    /// Writes candidates and offers the new pending records to the debounce.
    fn record(
        &self,
        settings: &OrchestratorSettings,
        records: &[NewWakeRecord],
        now: u64,
    ) -> Result<usize, String> {
        let cursor = self
            .store
            .wake_cursor()
            .map_err(|_| "cannot read wake cursor".to_owned())?;
        self.record_at(settings, records, cursor, now)
    }

    fn record_at(
        &self,
        settings: &OrchestratorSettings,
        records: &[NewWakeRecord],
        cursor: i64,
        now: u64,
    ) -> Result<usize, String> {
        let inserted = self
            .store
            .record_wake_events(records, settings.mode, cursor)
            .map_err(|_| "cannot record wake events".to_owned())?;
        let mut state = self.state();
        if inserted
            .iter()
            .any(|record| record.scope == GLOBAL_SCOPE && is_attention(record.kind))
        {
            state.attention_pending = true;
        }
        for record in inserted.iter().filter(|r| r.state == WakeState::Pending) {
            state.debounce.offer(&record.scope, &record.id, now);
        }
        Ok(inserted.len())
    }

    /// Task events are interpreted in their workstream with a notice in Global. Reports relay in
    /// their owning workstream, where its coordinator can act on the findings.
    fn expand(
        candidate: Candidate,
        scope: &str,
        notify_global: bool,
        out: &mut Vec<NewWakeRecord>,
    ) {
        out.push(NewWakeRecord {
            scope: scope.to_owned(),
            kind: candidate.kind,
            subject: candidate.subject.clone(),
            dedupe_key: candidate.dedupe_key.clone(),
            notice: candidate.notice.clone(),
            needs_model: candidate.kind.needs_model(),
            stalled_task_id: candidate.stalled_task_id,
            task_id: candidate.raw_task_id.clone(),
        });
        if scope != GLOBAL_SCOPE && notify_global {
            out.push(NewWakeRecord {
                scope: GLOBAL_SCOPE.to_owned(),
                kind: candidate.kind,
                subject: candidate.subject,
                dedupe_key: format!("up:{}", candidate.dedupe_key),
                notice: candidate.notice,
                needs_model: false,
                // The workstream record journals the stall; this copy is a notice only.
                stalled_task_id: None,
                task_id: candidate.raw_task_id,
            });
        }
    }

    /// Step 2: classify the durable events after the wake cursor. The cursor moves in the same
    /// transaction as the records, so a crash between them replays the events and loses none.
    fn observe(&self, settings: &OrchestratorSettings, now: u64) -> Result<usize, String> {
        let cursor = self
            .store
            .wake_cursor()
            .map_err(|_| "cannot read wake cursor".to_owned())?;
        let events = self
            .store
            .stream_events_after(cursor, EVENT_PAGE)
            .map_err(|_| "cannot read events".to_owned())?;
        let Some(last) = events.last().map(|event| event.sequence) else {
            return Ok(0);
        };
        let mut records = Vec::new();
        let mut coordinator_facts = Vec::new();
        for event in &events {
            if event.kind == "task.report_ready"
                && self
                    .store
                    .task_report(&event.task_id)
                    .map_err(|_| "cannot read task report".to_owned())?
                    .is_none_or(|report| report.relayed_at.is_some())
            {
                continue;
            }
            let facts = if event.task_id.is_empty() {
                None
            } else {
                self.store
                    .task_wake_facts(&event.task_id)
                    .map_err(|_| "cannot read task facts".to_owned())?
            };
            // Only a delivery approval for a task that succeeded is a delivery notice.
            if event.kind == "approval.requested"
                && !self
                    .store
                    .get(&event.task_id)
                    .is_ok_and(|task| task.state == TaskState::Succeeded)
            {
                continue;
            }
            let candidate = classify(event, facts.as_ref());
            // A coordinator's task leaves a durable fact on its parent channel, from the same
            // event that wakes the coordinator. Its id derives from the event, so a replay
            // after a crash writes it once.
            if let Some(target) = owning_target(facts.as_ref()) {
                if let Some(fact) = coordinator_fact(event, candidate.as_ref(), facts.as_ref()) {
                    coordinator_facts.push(NewCoordinatorFact {
                        id: stable_id("fact", &format!("{}:{}", event.sequence, fact.as_str())),
                        target,
                        fact,
                        task_id: event.task_id.clone(),
                        key: None,
                        source_transition: matches!(
                            fact,
                            CoordinatorFact::TaskFailed | CoordinatorFact::WorkerBlocked
                        )
                        .then_some(event.sequence),
                        detail: if matches!(
                            fact,
                            CoordinatorFact::TaskFailed | CoordinatorFact::WorkerBlocked
                        ) {
                            self.store
                                .coordinator_event_detail(event)
                                .map_err(|_| "cannot read coordinator event detail".to_owned())?
                        } else {
                            None
                        },
                    });
                }
            }
            if let Some(candidate) = candidate {
                if matches!(
                    candidate.kind,
                    WakeKind::TaskFailed | WakeKind::WorkerNeedsDecision | WakeKind::WorkerBlocked
                ) && facts.as_ref().and_then(|facts| facts.attention_transition)
                    != Some(event.sequence)
                {
                    continue;
                }
                let scope = match facts.as_ref() {
                    Some(facts) => candidate_scope(&candidate, facts),
                    None => GLOBAL_SCOPE.to_owned(),
                };
                let notify_global = facts
                    .as_ref()
                    .is_none_or(|facts| facts.parent_workstream.is_none());
                Self::expand(candidate, &scope, notify_global, &mut records);
            }
        }
        // Facts first: the cursor moves with the wake records, so a crash before that replays
        // these events, and the facts are already there.
        if !coordinator_facts.is_empty() {
            self.store
                .record_coordinator_facts(&coordinator_facts)
                .map_err(|_| "cannot record coordinator facts".to_owned())?;
        }
        self.record_at(settings, &records, last, now)
    }

    /// The parent channel's wakes (DPES-1108 phase 7): a routed request wakes its coordinator,
    /// and a coordinator report wakes the global orchestrator. Each row is marked once its wake
    /// record is written; the record is keyed on the row, so a crash between the two writes it
    /// once, and a history clear of either conversation never wakes it again.
    fn coordinator_scan(&self, settings: &OrchestratorSettings, now: u64) -> Result<usize, String> {
        let requests = self
            .store
            .unwoken_routed_requests(COORDINATOR_PAGE)
            .map_err(|_| "cannot read routed requests".to_owned())?;
        let reports = self
            .store
            .unwoken_coordinator_reports(COORDINATOR_PAGE)
            .map_err(|_| "cannot read coordinator reports".to_owned())?;
        if requests.is_empty() && reports.is_empty() {
            return Ok(0);
        }
        let mut records: Vec<NewWakeRecord> = requests
            .iter()
            .map(|request| NewWakeRecord {
                scope: scope_of(&request.target.conversation_target()),
                kind: WakeKind::RoutedRequest,
                subject: request.id.clone(),
                dedupe_key: format!("routed:{}", request.id),
                notice: routed_request_notice(&request.id),
                needs_model: !request.answered,
                stalled_task_id: None,
                task_id: None,
            })
            .collect();
        for report in &reports {
            let label = match &report.target {
                orchestrator_store::CoordinatorTarget::Workstream(workstream_id) => {
                    format!("workstream {workstream_id}")
                }
            };
            let current = match (report.source_transition, report.task_id.as_deref()) {
                (Some(sequence), Some(task_id)) => {
                    self.store
                        .task_wake_facts(task_id)
                        .map_err(|_| "cannot read coordinator task facts".to_owned())?
                        .and_then(|facts| facts.attention_transition)
                        == Some(sequence)
                }
                _ => true,
            };
            if !current {
                continue;
            }
            records.push(NewWakeRecord {
                scope: self.report_scope(&report.target)?,
                kind: WakeKind::CoordinatorReport,
                subject: report.id.clone(),
                dedupe_key: format!("coordinator_report:{}", report.id),
                notice: coordinator_report_notice(&label, report),
                needs_model: report_needs_model(&report.author, &report.verb),
                stalled_task_id: None,
                task_id: report.task_id.clone(),
            });
        }
        let recorded = self.record(settings, &records, now)?;
        let report_ids: Vec<String> = reports.into_iter().map(|report| report.id).collect();
        let request_ids: Vec<String> = requests.into_iter().map(|request| request.id).collect();
        self.store
            .mark_coordinator_wakes_written(&report_ids, &request_ids)
            .map_err(|_| "cannot mark coordinator wakes".to_owned())?;
        Ok(recorded)
    }

    /// Section D: the global conversation's heartbeat over the open work across the fleet. A due
    /// heartbeat is consumed even when it records nothing, as a scope's check is. It wakes the
    /// model only when the open work differs from what a completed Global check showed it, or a
    /// stall or a decision is pending. Otherwise, if the hourly cap admits it, it records a
    /// noticed check, which runs no turn.
    fn global_heartbeat(
        &self,
        settings: &OrchestratorSettings,
        now: u64,
        pending: bool,
    ) -> Result<Option<NewWakeRecord>, String> {
        if settings.work_paused || !settings.mode.runs_wake_turns() {
            return Ok(None);
        }
        // The timer starts on the first pass, as a scope's `last_check_ms` does.
        let previous = *self.state().last_global_heartbeat_ms.get_or_insert(now);
        let shortest = global_interval_ms(settings, true).min(global_interval_ms(settings, false));
        if now < previous.saturating_add(shortest) {
            return Ok(None);
        }
        // A running Global turn has the open work, so the heartbeat waits for it, unconsumed,
        // before any read of that work.
        if self
            .store
            .running_conversation_turn(&ConversationTarget::Global)
            .map_err(|_| "cannot read running turn".to_owned())?
            .is_some()
        {
            return Ok(None);
        }
        let has_open = !self
            .store
            .global_open_items(now, 1)
            .map_err(|_| "cannot read open work".to_owned())?
            .is_empty();
        if !self
            .next_global_check_ms(settings, has_open)
            .is_some_and(|due| now >= due)
        {
            return Ok(None);
        }
        self.state().last_global_heartbeat_ms = Some(now);
        if pending {
            return Ok(None);
        }
        // A usage read that fails skips this check only, as a scope's check does. A quiet check is
        // capped too.
        let admitted = self
            .store
            .wake_usage(GLOBAL_SCOPE, now)
            .is_ok_and(|usage| admits_heartbeat(&settings.wake_limits, &usage));
        if !admitted {
            return Ok(None);
        }
        let mut open = self
            .store
            .global_open_items(now, usize::MAX)
            .map_err(|_| "cannot read open work".to_owned())?;
        let keys = self.open_keys(&open)?;
        let subject = String::from(if open.is_empty() { "idle" } else { "open_work" });
        let (seen, attention) = {
            let state = self.state();
            (state.global_seen.as_ref() == Some(&keys), state.attention_pending)
        };
        if seen && !attention {
            return Ok(Some(NewWakeRecord {
                scope: GLOBAL_SCOPE.to_owned(),
                kind: WakeKind::WorkCheck,
                subject,
                dedupe_key: format!("heartbeat:{now}"),
                notice: quiet_check_notice(open.len()),
                needs_model: false,
                stalled_task_id: None,
                task_id: None,
            }));
        }
        open.truncate(GLOBAL_OPEN_ITEMS);
        Ok(Some(NewWakeRecord {
            scope: GLOBAL_SCOPE.to_owned(),
            kind: WakeKind::WorkCheck,
            subject,
            dedupe_key: format!("heartbeat:{now}"),
            notice: open_work_notice(&open, GLOBAL_OPEN_ITEMS),
            needs_model: true,
            stalled_task_id: None,
            task_id: None,
        }))
    }

    /// Settles the Global check turn launched last, once it has ended. A completed turn was shown
    /// the work its launch acknowledged, so that acknowledgement is promoted. Any other end gives
    /// back the attention the launch took, so the next heartbeat wakes the model again.
    fn settle_global_launch(&self) -> Result<(), String> {
        let Some(turn_id) = self
            .state()
            .global_launch
            .as_ref()
            .map(|launch| launch.turn_id.clone())
        else {
            return Ok(());
        };
        let turn = self
            .store
            .conversation_turn(&turn_id)
            .map_err(|_| "cannot read turn".to_owned())?;
        if turn.as_ref().is_some_and(|turn| turn.state == TurnState::Running) {
            return Ok(());
        }
        let completed = turn.is_some_and(|turn| turn.state == TurnState::Completed);
        let mut state = self.state();
        let Some(launch) = state.global_launch.take() else {
            return Ok(());
        };
        if completed {
            state.global_seen = Some(launch.seen);
        } else {
            state.attention_pending |= launch.attention;
        }
        Ok(())
    }

    /// Holds a launched Global check's acknowledgement until its turn completes. The attention the
    /// launch takes is given back by `settle_global_launch` if the turn does not complete.
    fn record_global_launch(&self, turn_id: &str, seen: BTreeSet<String>) {
        let mut state = self.state();
        let attention = std::mem::take(&mut state.attention_pending);
        state.global_launch = Some(GlobalLaunch {
            turn_id: turn_id.to_owned(),
            seen,
            attention,
        });
    }

    /// The keys a Global check compares: each open item (`item_key`), each pending approval, and
    /// each unrelayed coordinator report. Equal keys show the model the same work.
    fn open_keys(&self, open: &[GlobalOpenItem]) -> Result<BTreeSet<String>, String> {
        let approvals = self
            .store
            .pending_approvals()
            .map_err(|_| "cannot read approvals".to_owned())?;
        let reports = self
            .store
            .unwoken_coordinator_reports(usize::MAX)
            .map_err(|_| "cannot read coordinator reports".to_owned())?;
        let mut keys: BTreeSet<String> = open.iter().map(item_key).collect();
        keys.extend(
            approvals
                .iter()
                .map(|approval| format!("approval {}", approval.id)),
        );
        keys.extend(reports.iter().map(|report| format!("report {}", report.id)));
        Ok(keys)
    }

    /// When the global heartbeat is next due, in Unix ms: its last run plus the interval for what
    /// is open now. `None` before the first pass, and while work is paused or wake turns are off.
    pub(crate) fn next_global_check_ms(
        &self,
        settings: &OrchestratorSettings,
        has_open: bool,
    ) -> Option<u64> {
        if settings.work_paused || !settings.mode.runs_wake_turns() {
            return None;
        }
        let last = self.state().last_global_heartbeat_ms?;
        Some(last.saturating_add(global_interval_ms(settings, has_open)))
    }

    /// The open work a global check's turn is shown, read now: one line each for up to
    /// `GLOBAL_OPEN_ITEMS` items, oldest first. Items the model has not been shown go first, so a
    /// new item is always among the lines. Also returns the keys the turn acknowledges if it
    /// completes: every current key except the items it is not shown, which the next heartbeat
    /// still finds.
    fn global_check_input(&self, now: u64) -> Result<(Vec<String>, BTreeSet<String>), String> {
        let open = self
            .store
            .global_open_items(now, usize::MAX)
            .map_err(|_| "cannot read open work".to_owned())?;
        let seen = self.state().global_seen.clone().unwrap_or_default();
        let is_seen = |item: &GlobalOpenItem| seen.contains(&item_key(item));
        let mut shown: Vec<usize> = (0..open.len())
            .filter(|&index| !is_seen(&open[index]))
            .take(GLOBAL_OPEN_ITEMS)
            .collect();
        let room = GLOBAL_OPEN_ITEMS - shown.len();
        shown.extend(
            (0..open.len())
                .filter(|&index| is_seen(&open[index]))
                .take(room),
        );
        shown.sort_unstable();
        let lines: Vec<String> = shown
            .iter()
            .map(|&index| open_item_line(&open[index], now))
            .collect();
        let withheld: BTreeSet<String> = (0..open.len())
            .filter(|index| !shown.contains(index) && !is_seen(&open[*index]))
            .map(|index| item_key(&open[index]))
            .collect();
        let mut acknowledged = self.open_keys(&open)?;
        acknowledged.retain(|key| !withheld.contains(key));
        Ok((lines, acknowledged))
    }

    /// Adaptive work checks and deterministic stall notices.
    fn supervision_scan(&self, settings: &OrchestratorSettings, now: u64) -> Result<usize, String> {
        let loads = self
            .store
            .supervision_load()
            .map_err(|_| "cannot read supervision load".to_owned())?;
        let running = self
            .store
            .running_attempts()
            .map_err(|_| "cannot read running attempts".to_owned())?;
        let policy = settings.interval_policy();
        let wall = Duration::from_secs(u64::from(settings.supervision.attempt_wall_minutes) * 60);
        let mut found: Vec<(String, String, String, Stall)> = Vec::new();
        let mut records = Vec::new();
        let outstanding: BTreeSet<String> = self
            .store
            .pending_wake_records()
            .map_err(|_| "cannot read outstanding work checks".to_owned())?
            .into_iter()
            .filter(|record| record.kind == WakeKind::WorkCheck)
            .map(|record| record.scope)
            .collect();

        // Each scope holding work: its stall window, and whether its check is due now.
        let mut windows: HashMap<String, Duration> = HashMap::new();
        let mut due: BTreeSet<String> = BTreeSet::new();
        {
            let mut state = self.state();
            state
                .last_check_ms
                .retain(|scope, _| loads.iter().any(|l| &l.scope == scope && l.work_units >= 1));
            for load in loads.iter().filter(|load| load.work_units >= 1) {
                let previous = *state.last_check_ms.entry(load.scope.clone()).or_insert(now);
                let (Some(due_ms), Some(interval)) = (
                    policy.due_ms(previous, load.work_units),
                    policy.interval(load.work_units),
                ) else {
                    continue;
                };
                windows.insert(load.scope.clone(), interval.max(STALL_QUIET_FLOOR));
                if now < due_ms {
                    continue;
                }
                due.insert(load.scope.clone());
                state.last_check_ms.insert(load.scope.clone(), now);
                // A work check past its share of the caps is not recorded at all, so it leaves
                // no skipped line behind; the next one is an interval later (DPES-1108 phase 8).
                // A usage read that fails skips this check only; the stall check below still runs.
                if settings.mode.runs_wake_turns()
                    && !settings.work_paused
                    && !outstanding.contains(&load.scope)
                    && self
                        .store
                        .wake_usage(&load.scope, now)
                        .is_ok_and(|usage| admits_heartbeat(&settings.wake_limits, &usage))
                {
                    records.push(NewWakeRecord {
                        scope: load.scope.clone(),
                        kind: WakeKind::WorkCheck,
                        subject: "work".to_owned(),
                        dedupe_key: format!("check:{now}"),
                        notice: work_check_notice(load.work_units),
                        needs_model: true,
                        stalled_task_id: None,
                        task_id: None,
                    });
                }
            }
        }

        // Section D: the global heartbeat, after the per-scope checks, so it sees whether one of
        // them recorded a global check this pass.
        let pending = outstanding.contains(GLOBAL_SCOPE)
            || records
                .iter()
                .any(|record| record.scope == GLOBAL_SCOPE && record.kind == WakeKind::WorkCheck);
        records.extend(self.global_heartbeat(settings, now, pending)?);

        // The board holds each quiet task whose worktree held still (design N10), whether or not
        // it is also past its wall time. Each stall is journaled once per attempt: the store
        // dedupes on the stall's dedupe key.
        let (previous, retry) = {
            let mut state = self.state();
            (
                std::mem::take(&mut state.worktree_marks),
                std::mem::take(&mut state.unread_worktrees),
            )
        };
        let mut marks = HashMap::new();
        let mut unread = BTreeSet::new();
        let mut board = HashMap::new();
        for attempt in &running {
            let activity = self.activity(attempt);
            let window = windows
                .get(&attempt.scope)
                .copied()
                .unwrap_or(Duration::MAX);
            let mut stalls = Vec::new();
            stalls.extend(
                stalled(&activity, now, window, wall)
                    .filter(|stall| matches!(stall, Stall::OverWallTime { .. })),
            );
            if let Some(quiet @ Stall::NoEvents { quiet_ms }) =
                stalled(&activity, now, window, Duration::MAX)
            {
                let check_now = due.contains(&attempt.scope) || retry.contains(&attempt.task_id);
                let (mark, checked) =
                    advance_worktree(previous.get(&attempt.task_id).copied(), check_now, || {
                        self.worktree_fingerprint(&attempt.task_id)
                    });
                if check_now && !checked {
                    unread.insert(attempt.task_id.clone());
                }
                if let Some(mark) = mark {
                    marks.insert(attempt.task_id.clone(), mark);
                    if mark.held_still {
                        board.insert(attempt.task_id.clone(), TaskStall { for_ms: quiet_ms });
                        if checked {
                            stalls.push(quiet);
                        }
                    }
                }
            }
            for stall in stalls {
                found.push((
                    attempt.scope.clone(),
                    attempt.task_id.clone(),
                    attempt.attempt_id.clone(),
                    stall,
                ));
            }
        }
        self.state().unread_worktrees = unread;
        self.state().worktree_marks = marks;
        self.stalls.replace(board);

        for (scope, task_id, attempt_id, stall) in found {
            let facts = self
                .store
                .task_wake_facts(&task_id)
                .map_err(|_| "cannot read task facts".to_owned())?;
            let notify_global = facts
                .as_ref()
                .is_none_or(|facts| facts.parent_workstream.is_none());
            let candidate = stall_candidate(&task_id, &attempt_id, stall, facts.as_ref());
            Self::expand(candidate, &scope, notify_global, &mut records);
        }
        records.extend(self.child_stall_records(settings, now)?);
        if records.is_empty() {
            return Ok(0);
        }
        self.record(settings, &records, now)
    }

    /// Where a coordinator's report wakes: a sub-workstream's to its parent, which summarises it
    /// upward, and every other report's to Global.
    fn report_scope(&self, target: &CoordinatorTarget) -> Result<String, String> {
        let CoordinatorTarget::Workstream(workstream_id) = target;
        let workstream = self
            .store
            .get_workstream(workstream_id)
            .map_err(|_| "cannot read workstream".to_owned())?;
        Ok(workstream.parent_id.map_or_else(
            || GLOBAL_SCOPE.to_owned(),
            |parent| scope_of(&ConversationTarget::Workstream(parent)),
        ))
    }

    /// One notice to the parent of each sub-workstream whose open request has gone quiet. Its key
    /// names the request, so the parent hears of each stall once, and no turn runs on the child.
    fn child_stall_records(
        &self,
        settings: &OrchestratorSettings,
        now: u64,
    ) -> Result<Vec<NewWakeRecord>, String> {
        let quiet_ms = u64::from(settings.supervision.base_interval_secs) * 2 * 1000;
        let stalled = self
            .store
            .stalled_child_requests(now, quiet_ms)
            .map_err(|_| "cannot read sub-workstream requests".to_owned())?;
        Ok(stalled
            .into_iter()
            .map(|child| NewWakeRecord {
                scope: scope_of(&ConversationTarget::Workstream(child.parent_id)),
                kind: WakeKind::CoordinatorReport,
                subject: child.child_id.clone(),
                dedupe_key: format!("child_stall:{}", child.request_id),
                notice: child_stall_notice(&child.child_id),
                needs_model: true,
                stalled_task_id: None,
                task_id: None,
            })
            .collect())
    }

    /// Moves each open orchestrator question to the tier that can act on it: up past a tier that
    /// cannot, and one tier up once it has waited `ORCHESTRATOR_QUESTION_ESCALATE_AFTER_MS` with no
    /// turn running at its tier. A move is a compare-and-set on the tier it was read at, so a
    /// question moves once however often this runs, including after a restart.
    fn question_scan(&self, settings: &OrchestratorSettings, now: u64) -> Result<usize, String> {
        let mut recorded = 0;
        for tier in [
            QuestionRouting::DispatchingOrchestrator,
            QuestionRouting::ParentWorkstream,
            QuestionRouting::GlobalOrchestrator,
        ] {
            let questions = self
                .store
                .open_questions_for_routing(tier)
                .map_err(|_| "cannot read open questions".to_owned())?;
            for question in questions
                .iter()
                .filter(|question| question.task_id.is_some())
            {
                recorded += self.move_question(settings, question, now)?;
            }
        }
        Ok(recorded)
    }

    /// Moves one question if its tier cannot act on it, or it has waited too long at its tier.
    /// Returns how many wake records its new holder got.
    fn move_question(
        &self,
        settings: &OrchestratorSettings,
        question: &DecisionQuestion,
        now: u64,
    ) -> Result<usize, String> {
        let holders = question_holders(&self.store, question)
            .map_err(|_| "cannot read question holders".to_owned())?;
        let stored = question.routing;
        let has_parent = holders.parent.is_some();
        let held = holding_tier(stored, has_parent, |tier| {
            holder_target(tier, &holders)
                .is_some_and(|holder| self.tier_available(&holder, settings, now))
        });
        let (to, reason) = if held != stored {
            (held, "unavailable")
        } else if self.idle_at(question, held, &holders, now) {
            (tier_above(held, has_parent), "idle")
        } else {
            return Ok(0);
        };
        // The new holder's wake is written before the move, so a question never moves without one.
        let woken = match holder_target(to, &holders) {
            Some(holder) => {
                self.record(settings, &[escalation_handoff(question, to, &holder)], now)?
            }
            None => 0,
        };
        let audit = reroute_audit(question, stored, to, reason, &holders, now);
        match self
            .store
            .escalate_question(&question.id, stored, to, &audit)
        {
            Ok(_) => {}
            // Another move or an answer got there first, and it wrote its own wake.
            Err(error) if matches!(QuestionError::of(&error), Some(QuestionError::Closed)) => {
                return Ok(0)
            }
            Err(_) => return Err("cannot move a question".to_owned()),
        }
        if to == QuestionRouting::User {
            self.record_user_fact(question, &holders)?;
        }
        Ok(woken)
    }

    /// Whether a question has waited past the limit at an orchestrator tier with no turn running
    /// there. Global ends the automatic chain, so a question never ages from it into the person's
    /// queue.
    fn idle_at(
        &self,
        question: &DecisionQuestion,
        tier: QuestionRouting,
        holders: &QuestionHolders,
        now: u64,
    ) -> bool {
        let waited = now.saturating_sub(u64::try_from(question.routed_at_ms).unwrap_or(0));
        matches!(
            tier,
            QuestionRouting::DispatchingOrchestrator | QuestionRouting::ParentWorkstream
        ) && waited >= ORCHESTRATOR_QUESTION_ESCALATE_AFTER_MS
            && holder_target(tier, holders).is_some_and(|holder| {
                matches!(self.store.running_conversation_turn(&holder), Ok(None))
            })
    }

    /// Whether an orchestrator tier can act on a question now: its state admits it, its wake
    /// turns are not held by the limits, and its agent is not in a failure pause.
    fn tier_available(
        &self,
        holder: &ConversationTarget,
        settings: &OrchestratorSettings,
        now: u64,
    ) -> bool {
        if !tier_state_admits(&self.store, holder, settings.mode.runs_wake_turns()) {
            return false;
        }
        // A turn already running here claimed its slot against the caps, and may be answering.
        if matches!(self.store.running_conversation_turn(holder), Ok(Some(_))) {
            return true;
        }
        let within_limits = self
            .store
            .wake_usage(&scope_of(holder), now)
            .is_ok_and(|usage| admit(&settings.wake_limits, &usage) == Admission::Go);
        within_limits && self.agent_runs(holder, now)
    }

    /// Whether the agent of `holder`'s selected runtime can take a turn now.
    fn agent_runs(&self, holder: &ConversationTarget, now: u64) -> bool {
        let Ok((choice, mode)) = self.conversations.wake_composer_selection(holder) else {
            return false;
        };
        if self
            .conversations
            .selection_unavailable(choice.as_ref(), &mode)
            .is_some()
        {
            return false;
        }
        let runtime = self.conversations.runtime_name(choice.as_ref());
        matches!(self.agent_pause_for(&runtime, now), Ok(None))
    }

    /// The parent-channel fact a question writes once it reaches the person. Its id is the one an
    /// orchestrator's escalation to the person writes, so it is written once.
    fn record_user_fact(
        &self,
        question: &DecisionQuestion,
        holders: &QuestionHolders,
    ) -> Result<(), String> {
        let task_id = question.task_id.as_deref();
        let owner = holders.supervisor.clone();
        let (Some(task_id), Some(owner)) = (task_id, owner) else {
            return Ok(());
        };
        self.store
            .record_coordinator_facts(&[NewCoordinatorFact {
                source_transition: None,
                id: crate::idempotency::stable_id(
                    "fact",
                    &format!(
                        "{}:{}",
                        question.id,
                        CoordinatorFact::QuestionRaised.as_str()
                    ),
                ),
                target: owner,
                fact: CoordinatorFact::QuestionRaised,
                task_id: task_id.to_owned(),
                key: question.key.clone(),
                detail: None,
            }])
            .map(|_| ())
            .map_err(|_| "cannot record a question fact".to_owned())
    }

    fn activity(&self, attempt: &orchestrator_store::RunningAttempt) -> Activity {
        Activity {
            task_id: attempt.task_id.clone(),
            attempt_id: attempt.attempt_id.clone(),
            session_id: attempt.session_id.clone(),
            started_ms: attempt.started_ms,
            // No entry (a restart) counts the start as the last sign of life.
            last_event_ms: self
                .pulse
                .last_event_ms(&attempt.session_id)
                .unwrap_or(attempt.started_ms),
        }
    }

    /// The fingerprint of the task's running worktree, its newest workspace, or `None` when the
    /// task has no workspace: its stall then rests on events alone. A worktree that exists but
    /// cannot be read is an error, not a stall, so the caller keeps the task's last mark.
    fn worktree_fingerprint(&self, task_id: &str) -> Result<Option<u64>, String> {
        let workspace = self
            .store
            .latest_workspace_for_task(task_id)
            .map_err(|_| "cannot read task workspace".to_owned())?;
        let Some(workspace) = workspace else {
            return Ok(None);
        };
        Repository::new(Path::new(&workspace.path))
            .and_then(|repository| repository.worktree_fingerprint())
            .map(Some)
            .map_err(|_| "cannot read task worktree".to_owned())
    }

    /// A reminder for each proposal that has waited too long.
    fn proposal_scan(&self, settings: &OrchestratorSettings, now: u64) -> Result<usize, String> {
        let stale = self
            .store
            .stale_pending_proposals(now.saturating_sub(PROPOSAL_WAIT_MS))
            .map_err(|_| "cannot read proposals".to_owned())?;
        if stale.is_empty() {
            return Ok(0);
        }
        let records: Vec<NewWakeRecord> = stale
            .into_iter()
            .map(|proposal| NewWakeRecord {
                scope: proposal.scope,
                kind: WakeKind::ProposalWaiting,
                subject: "proposal".to_owned(),
                dedupe_key: format!("proposal:{}", proposal.id),
                notice: proposal_notice(&proposal.kind),
                needs_model: false,
                stalled_task_id: None,
                task_id: None,
            })
            .collect();
        self.record(settings, &records, now)
    }

    /// Wakes an orchestrator when an action proposal it issued failed, so it can fix and retry
    /// without waiting for the user. Caps consecutive `ActionFailed` wake turns per scope at
    /// `MAX_ACTION_FAILURE_WAKES` to prevent retry loops.
    fn action_failure_scan(
        &self,
        settings: &OrchestratorSettings,
        now: u64,
    ) -> Result<usize, String> {
        let failed = self
            .store
            .unwoken_failed_proposals(ACTION_FAILURE_PAGE)
            .map_err(|_| "cannot read failed proposals".to_owned())?;
        if failed.is_empty() {
            return Ok(0);
        }
        let mut consecutive_by_scope: HashMap<String, u32> = HashMap::new();
        let mut records = Vec::new();
        let mut proposal_ids = Vec::with_capacity(failed.len());
        for proposal in failed {
            proposal_ids.push(proposal.id.clone());
            if !should_wake_for_failed_action(&proposal) {
                continue;
            }
            let consecutive = if let Some(&count) = consecutive_by_scope.get(&proposal.scope) {
                count
            } else {
                let count = self
                    .store
                    .consecutive_action_failed_wakes(&proposal.scope, MAX_ACTION_FAILURE_WAKES)
                    .map_err(|_| "cannot read action failure wake count".to_owned())?;
                consecutive_by_scope.insert(proposal.scope.clone(), count);
                count
            };
            let exhausted = consecutive >= MAX_ACTION_FAILURE_WAKES;
            let id = proposal_id_text(&proposal.id);
            records.push(NewWakeRecord {
                scope: proposal.scope,
                kind: WakeKind::ActionFailed,
                subject: id.clone(),
                dedupe_key: format!("action_failed:{id}"),
                notice: action_failed_notice(
                    &proposal.kind,
                    &proposal.error_code,
                    proposal.denial.as_deref(),
                    proposal.error_detail.as_deref(),
                    exhausted,
                ),
                needs_model: !exhausted,
                stalled_task_id: None,
                task_id: None,
            });
        }
        let recorded = if records.is_empty() {
            0
        } else {
            self.record(settings, &records, now)?
        };
        self.store
            .mark_action_failure_wakes_written(&proposal_ids)
            .map_err(|_| "cannot mark action failure wakes".to_owned())?;
        Ok(recorded)
    }

    /// An executed card is evidence of a past write, not of continued access.
    fn approved_project(&self, proposal: &ActionProposal) -> Result<Option<String>, String> {
        let (code, workstream) = match serde_json::from_str::<Action>(&proposal.params_json) {
            Ok(Action::ProjectRegister(_)) => (proposal.result_ref.clone(), None),
            Ok(Action::WorkstreamAddRepository(add)) => {
                (Some(add.project), Some(add.workstream_id))
            }
            _ => return Ok(None),
        };
        let Some(code) = code else {
            return Ok(None);
        };
        let Some(id) = listed_project_for_code(&self.store, &code)
            .map_err(|_| "cannot read approved project".to_owned())?
        else {
            return Ok(None);
        };
        if let Some(workstream) = workstream {
            match self.store.get_workstream(&workstream) {
                Ok(ws)
                    if ws.repositories.contains(&id) && ws.state != WorkstreamState::Archived => {}
                Ok(_) | Err(WorkstreamStoreError::NotFound { .. }) => return Ok(None),
                Err(_) => return Err("cannot read declared repositories".to_owned()),
            }
        }
        Ok(Some(id))
    }

    fn task_started(&self, proposal: &ActionProposal, project: &str) -> Result<bool, String> {
        self.store
            .turn_started_task_in(&proposal.turn_id, project)
            .map_err(|_| "cannot read tasks of the proposing turn".to_owned())
    }

    /// Only an executed, user-approved prerequisite can resume its request. Mark the
    /// proposals after recording: a crash in between replays the same dedupe keys.
    fn approval_scan(&self, settings: &OrchestratorSettings, now: u64) -> Result<usize, String> {
        let executed = self
            .store
            .unwoken_executed_proposals(APPROVAL_PAGE)
            .map_err(|_| "cannot read executed proposals".to_owned())?;
        if executed.is_empty() {
            return Ok(0);
        }
        let mut records = Vec::new();
        let mut checked = Vec::with_capacity(executed.len());
        for proposal in executed {
            checked.push(proposal.id.clone());
            if !proposal.kind.resumes_on_approval()
                || self
                    .store
                    .proposal_approver(&proposal.id)
                    .map_err(|_| "cannot read proposal approval".to_owned())?
                    .as_deref()
                    != Some(APPROVER)
            {
                continue;
            }
            let project = self.approved_project(&proposal)?;
            let resumes = project.is_some()
                && settings.mode.runs_wake_turns()
                && self
                    .store
                    .approval_request_turn(&proposal.id)
                    .map_err(|_| "cannot read approval origin".to_owned())?
                    .is_some();
            let notice = if let Some(project) = project {
                if self.task_started(&proposal, &project)? {
                    continue;
                }
                let name = project_name(&project).unwrap_or_default();
                let code = project_code(&project);
                let approved = match proposal.kind {
                    ActionKind::ProjectRegister => Approved::Repository { name, code: &code },
                    _ => Approved::Declared { name, code: &code },
                };
                action_approved_notice(&approved, resumes)
            } else {
                super::wake_events::APPROVAL_NO_LONGER_CURRENT.to_owned()
            };
            let id = proposal_id_text(&proposal.id);
            records.push(NewWakeRecord {
                scope: proposal.scope,
                kind: WakeKind::ActionApproved,
                subject: id.clone(),
                dedupe_key: format!("action_approved:{id}"),
                notice,
                needs_model: resumes,
                stalled_task_id: None,
                task_id: None,
            });
        }
        let recorded = if records.is_empty() {
            0
        } else {
            self.record(settings, &records, now)?
        };
        self.store
            .mark_approval_wakes_written(&checked)
            .map_err(|_| "cannot mark approval wakes".to_owned())?;
        Ok(recorded)
    }

    /// One complete user request per continuation. Keep unrelated events out of the batch:
    /// neither a retry nor a successful reply for this request can settle another one.
    fn approval_batch<'a>(
        &self,
        queued: Vec<&'a WakeRecord>,
        deferred: &mut Vec<String>,
    ) -> Result<(Vec<&'a WakeRecord>, Option<String>), String> {
        if !queued.iter().any(|r| r.kind == WakeKind::ActionApproved) {
            return Ok((queued, None));
        }
        let resuming = queued
            .first()
            .is_some_and(|r| r.kind == WakeKind::ActionApproved);
        let mut origin = None;
        let mut request = None;
        let mut records = Vec::new();
        for record in queued {
            if (record.kind == WakeKind::ActionApproved) != resuming {
                deferred.push(record.id.clone());
                continue;
            }
            if resuming {
                let turn = self
                    .store
                    .approval_request_turn(&record.subject)
                    .map_err(|_| "cannot read approval origin".to_owned())?;
                if origin.is_some() && origin != turn {
                    deferred.push(record.id.clone());
                    continue;
                }
                let proposal = self
                    .store
                    .action_proposal(&record.subject)
                    .map_err(|_| "cannot read approved proposal".to_owned())?;
                let current = match proposal {
                    Some(card) => match self.approved_project(&card)? {
                        Some(project) => !self.task_started(&card, &project)?,
                        None => false,
                    },
                    None => false,
                };
                if current && request.is_none() {
                    if let Some(id) = &turn {
                        request = self
                            .store
                            .turn_user_words(id)
                            .map_err(|_| "cannot read the waiting request".to_owned())?
                            .filter(|text| !text.trim().is_empty());
                    }
                }
                if !current || request.is_none() {
                    self.store
                        .retire_pending_approval(&record.id)
                        .map_err(|_| "cannot retire stale approval".to_owned())?;
                    continue;
                }
                origin = turn;
            }
            records.push(record);
        }
        Ok((records, request))
    }

    /// The summary block of the batch's first candidate, when no record holds the text slot. A
    /// candidate's notice always goes in; its summary is the turn's text only when nothing else is.
    fn candidate_evidence(&self, records: &[&WakeRecord]) -> Result<Option<Evidence>, String> {
        let Some(record) = records
            .iter()
            .find(|record| record.kind == WakeKind::CandidateReady)
        else {
            return Ok(None);
        };
        let facts = self
            .store
            .task_wake_facts(&record.subject)
            .map_err(|_| "cannot read task facts".to_owned())?;
        Ok(facts.map(|facts| Evidence {
            block: super::report::candidate_block(
                &record.subject,
                facts.changed_files,
                facts.summary.as_deref(),
            ),
            is_report: false,
        }))
    }

    /// The relay block of a task's report, for the turn's one text slot.
    fn report_evidence(&self, task_id: &str) -> Result<Evidence, String> {
        let report = self
            .store
            .task_report(task_id)
            .map_err(|_| "cannot read task report".to_owned())?
            .ok_or_else(|| "wake report is missing".to_owned())?;
        Ok(Evidence {
            block: super::report::relay_block(&report.task_id, &report.body, report.truncated),
            is_report: true,
        })
    }

    /// The full note of a waiting worker, when the task still quotes the note its notice was
    /// written from. A newer note is a newer question with its own wait, so this record gets no
    /// evidence rather than that note.
    fn wait_evidence_of(&self, record: &WakeRecord) -> Result<Option<Evidence>, String> {
        let facts = self
            .store
            .task_wake_facts(&record.subject)
            .map_err(|_| "cannot read task facts".to_owned())?;
        let Some(note) = facts
            .as_ref()
            .and_then(|facts| facts.wait_note.as_deref())
            .filter(|note| !note.trim().is_empty())
        else {
            return Ok(None);
        };
        if wait_digest_of(&record.dedupe_key) != Some(wait_note_digest(note).as_str()) {
            return Ok(None);
        }
        Ok(Some(Evidence {
            block: super::report::wait_note_block(&record.subject, note),
            is_report: false,
        }))
    }

    /// The evidence of each queued worker wait whose note the task still quotes, by record id.
    fn usable_wait_evidence(
        &self,
        queued: &[&WakeRecord],
    ) -> Result<HashMap<String, Evidence>, String> {
        let mut usable = HashMap::new();
        for record in queued.iter().copied().filter(|record| {
            matches!(
                record.kind,
                WakeKind::WorkerNeedsDecision | WakeKind::WorkerBlocked
            )
        }) {
            if let Some(evidence) = self.wait_evidence_of(record)? {
                usable.insert(record.id.clone(), evidence);
            }
        }
        Ok(usable)
    }

    /// Start the batches whose window is due. The settings are read again for each
    /// batch, just before the claim, so a mode set to Off or a lowered cap after the top of the
    /// pass is honored.
    fn start_ready(&self, now: u64, report: &mut TickReport) -> Result<(), String> {
        let due = self.state().debounce.due(now);
        if due.is_empty() {
            return Ok(());
        }
        // The machine load gate: a wake turn starts an agent process, so it waits like a task
        // worker. Nothing is claimed, no ledger row is written and no cap is spent. The notices
        // already stand, and the windows stay due for the first tick after the gate opens.
        if matches!(self.load.start_gate(Instant::now()), StartGate::Closed(_)) {
            return Ok(());
        }
        let now_iso = format_ms_utc(now);
        let pending: HashMap<String, WakeRecord> = self
            .store
            .eligible_pending_wake_records(&now_iso)
            .map_err(|_| "cannot read wake records".to_owned())?
            .into_iter()
            .map(|record| (record.id.clone(), record))
            .collect();
        for scope in due {
            let Some(target) = target_of(&scope) else {
                self.state().debounce.forget(&scope);
                continue;
            };
            // One wake turn per scope, and a wake waits while a user turn runs.
            match self.store.running_conversation_turn(&target) {
                Ok(None) => {}
                Ok(Some(_)) | Err(_) => continue,
            }
            // Resolve and prepare the scope's composer selection once and carry it through
            // availability checks, failure-pause checks, and turn launch.
            let resolved = self.conversations.wake_composer_selection(&target);
            if let Ok((choice, _)) = &resolved {
                if self.conversations.prepare(choice.as_ref()).is_err() {
                    continue;
                }
            }
            let ids = self.state().debounce.take(&scope);
            let queued: Vec<&WakeRecord> = ids.iter().filter_map(|id| pending.get(id)).collect();
            let mut deferred = Vec::new();
            let (queued, waiting_request) = self.or_offer(
                self.approval_batch(queued, &mut deferred),
                &scope,
                &ids,
                now,
            )?;
            self.offer_due(&scope, &deferred, now);
            // A turn runs one route: the first queued record's. Records of the other route wait
            // for a window of their own, so no turn carries both kinds of work.
            let Some(route) = queued.first().map(|record| wake_route(record.kind)) else {
                continue;
            };
            // One block of agent text per turn keeps the prompt bound: a scout report's relay, or a
            // worker's note that the task still quotes. The first queued record of the route that
            // has text holds the slot, and its evidence is read now, once, so the block the turn
            // gets is the one that reserved the slot. Other such records stay pending rather than
            // being marked handled without their text reaching the model. A wait without such a
            // note stays in the batch as its notice. Candidates are not deferred.
            let mut texts = self.or_offer(self.usable_wait_evidence(&queued), &scope, &ids, now)?;
            let holder = queued
                .iter()
                .find(|record| {
                    wake_route(record.kind) == route
                        && (record.kind == WakeKind::ScoutReportReady
                            || texts.contains_key(&record.id))
                })
                .map(|record| (record.id.clone(), record.subject.clone(), record.kind));
            let mut deferred = Vec::new();
            let mut routed_request_seen = false;
            let records: Vec<&WakeRecord> = queued
                .into_iter()
                .filter(|record| {
                    if wake_route(record.kind) != route {
                        deferred.push(record.id.clone());
                        return false;
                    }
                    let gives_text =
                        record.kind == WakeKind::ScoutReportReady || texts.contains_key(&record.id);
                    if gives_text && holder.as_ref().map(|(id, _, _)| id) != Some(&record.id) {
                        deferred.push(record.id.clone());
                        return false;
                    }
                    // A routed request can fill half the snapshot on its own. Never settle a
                    // second request in this turn without giving it a snapshot of its own.
                    if record.kind == WakeKind::RoutedRequest {
                        if routed_request_seen {
                            deferred.push(record.id.clone());
                            return false;
                        }
                        routed_request_seen = true;
                    }
                    true
                })
                .collect();
            self.offer_due(&scope, &deferred, now);
            if records.is_empty() {
                continue;
            }
            let mut ids: Vec<String> = records.iter().map(|record| record.id.clone()).collect();
            // From here to the claim, an error puts the records back in a window.
            let settings = self.or_offer(self.settings(), &scope, &ids, now)?;
            if !settings.mode.runs_wake_turns() {
                report.skipped +=
                    self.or_offer(self.skip(&ids, SkipReason::ModeOff), &scope, &ids, now)?;
                continue;
            }
            if settings.work_paused && waiting_request.is_some() {
                self.offer_again(&scope, &ids, now);
                continue;
            }
            // Recheck the consecutive action-failure cap at start time so a burst larger than
            // `MAX_BATCH` cannot launch extra retries once earlier batches exhaust the streak.
            let records = if records
                .iter()
                .any(|record| record.kind == WakeKind::ActionFailed)
            {
                let consecutive = self.or_offer(
                    self.store
                        .consecutive_action_failed_wakes(&scope, MAX_ACTION_FAILURE_WAKES)
                        .map_err(|_| "cannot read action failure wake count".to_owned()),
                    &scope,
                    &ids,
                    now,
                )?;
                if consecutive >= MAX_ACTION_FAILURE_WAKES {
                    let (exhausted, kept): (Vec<_>, Vec<_>) = records
                        .into_iter()
                        .partition(|record| record.kind == WakeKind::ActionFailed);
                    let exhausted_ids: Vec<String> =
                        exhausted.iter().map(|record| record.id.clone()).collect();
                    if let Some(first_exhausted) = exhausted.first() {
                        let notice = NewWakeRecord {
                            scope: scope.clone(),
                            kind: WakeKind::ActionFailed,
                            subject: first_exhausted.subject.clone(),
                            dedupe_key: format!("action_failed_exhausted:{}", first_exhausted.id),
                            notice: format!(
                                "{} Automatic retry limit reached; open the conversation to review.",
                                first_exhausted.notice
                            ),
                            needs_model: false,
                            stalled_task_id: None,
                            task_id: None,
                        };
                        self.or_offer(self.record(&settings, &[notice], now), &scope, &ids, now)?;
                    }
                    report.skipped += self.or_offer(
                        self.skip(&exhausted_ids, SkipReason::AgentFailing),
                        &scope,
                        &ids,
                        now,
                    )?;
                    if kept.is_empty() {
                        continue;
                    }
                    ids = kept.iter().map(|record| record.id.clone()).collect();
                    kept
                } else {
                    records
                }
            } else {
                records
            };
            let first = records[0];
            let usage = self.or_offer(
                self.store
                    .wake_usage(&scope, now)
                    .map_err(|_| "cannot read wake usage".to_owned()),
                &scope,
                &ids,
                now,
            )?;
            if let Admission::Paused { reason, until_ms } = admit(&settings.wake_limits, &usage) {
                // A token window has no exact expiry in WakeUsage. Recheck periodically.
                let retry = until_ms.unwrap_or_else(|| {
                    now.saturating_add(if reason == PauseReason::Tokens {
                        5 * DEBOUNCE_MS
                    } else {
                        DAY_MS
                    })
                });
                report.skipped += self.or_offer(
                    self.pause_records(&records, skip_reason(reason), retry),
                    &scope,
                    &ids,
                    now,
                )?;
                continue;
            }
            // Never substitute another agent or permission level.
            let available = resolved.and_then(|(choice, mode)| {
                match self
                    .conversations
                    .selection_unavailable(choice.as_ref(), &mode)
                {
                    Some(reason) => Err(reason),
                    None => Ok((choice, mode)),
                }
            });
            let (choice, mode) = match available {
                Ok(selection) => selection,
                Err(reason) => {
                    self.announce_unavailable(&settings, &scope, &ids, &reason, now)?;
                    report.skipped += self.or_offer(
                        self.pause_records(
                            &records,
                            SkipReason::AgentUnavailable,
                            now.saturating_add(DEBOUNCE_MS),
                        ),
                        &scope,
                        &ids,
                        now,
                    )?;
                    continue;
                }
            };
            // The selected agent is usable: end any prior unavailability episode so a future
            // outage posts a fresh notice.
            {
                let mut state = self.state();
                if state.unavailable_announced.remove(&scope).is_some() {
                    *state.unavailable_episode.entry(scope.clone()).or_insert(0) += 1;
                }
            }
            // Repeated failures of this scope's selected runtime hold this scope's pending records.
            let runtime = self.conversations.runtime_name(choice.as_ref());
            if let Some(pause) =
                self.or_offer(self.agent_pause_for(&runtime, now), &scope, &ids, now)?
            {
                self.announce_pause(&settings, &scope, &ids, &pause, now)?;
                report.skipped += self.or_offer(
                    self.pause_records(
                        &records,
                        SkipReason::AgentFailing,
                        now.saturating_add(DEBOUNCE_MS),
                    ),
                    &scope,
                    &ids,
                    now,
                )?;
                continue;
            }
            // The turn's evidence is the slot holder's: its report or its note, read when it took
            // the slot. A batch without a holder gets its first candidate's summary, if any.
            let evidence = match holder {
                Some((_, subject, WakeKind::ScoutReportReady)) => {
                    Some(self.or_offer(self.report_evidence(&subject), &scope, &ids, now)?)
                }
                Some((id, _, _)) => texts.remove(&id),
                None => self.or_offer(self.candidate_evidence(&records), &scope, &ids, now)?,
            };
            // A global check is shown the open items as they stand now, with the acknowledgement
            // the turn makes if it completes. Both are read before the batch is claimed, so a
            // failed read leaves the records as they were.
            let global_check = scope == GLOBAL_SCOPE
                && records
                    .iter()
                    .any(|record| record.kind == WakeKind::WorkCheck);
            let (open_items, acknowledged) = if global_check {
                self.or_offer(self.global_check_input(now), &scope, &ids, now)?
            } else {
                (Vec::new(), BTreeSet::new())
            };
            // The record's claim count joins the seed. Each claim raises it, so a batch that a user
            // or a stop cancelled and requeued unchanged still gets a new turn id. Unlike the
            // rolling ledger count, it never falls back to a value an earlier claim used.
            let batch_id = stable_id(
                "wake-batch",
                &format!("{}:{}:{}", first.id, first.attempts, first.claims),
            );
            let turn_id = stable_id("wake-turn", &batch_id);
            let claimed = self.or_offer(
                self.store
                    .claim_wake_batch(
                        &scope,
                        &ids,
                        &batch_id,
                        &turn_id,
                        settings.mode.notifies(),
                        now,
                    )
                    .map_err(|_| "cannot claim wake batch".to_owned()),
                &scope,
                &ids,
                now,
            )?;
            if claimed.is_empty() {
                self.offer_again(&scope, &ids, now);
                continue;
            }
            let brief = WakeBrief {
                events: claimed.iter().map(|record| record.notice.clone()).collect(),
                kinds: claimed.iter().map(|record| record.kind).collect(),
                routed_request_ids: claimed
                    .iter()
                    .filter(|record| record.kind == WakeKind::RoutedRequest)
                    .map(|record| record.subject.clone())
                    .collect(),
                may_be_quiet: claimed.iter().all(|record| {
                    matches!(record.kind, WakeKind::WorkCheck | WakeKind::DaemonStart)
                }),
                open_items,
                waiting_request,
            };
            match self.conversations.start_wake_with(
                &target,
                &turn_id,
                &brief,
                evidence.as_ref(),
                route,
                choice.as_ref(),
                mode,
            ) {
                Ok(begun) => {
                    report.started += 1;
                    self.state().agent_pause_lifted = false;
                    if global_check && begun.created {
                        self.record_global_launch(&turn_id, acknowledged);
                    }
                }
                Err(ConversationError::TurnRunning { .. }) => {
                    // A user turn slipped in: the records go back, no attempt is spent.
                    self.settle(
                        &batch_id,
                        Settle::Requeue {
                            count_attempt: false,
                            defer_until: None,
                        },
                    )?;
                    self.offer_again(&scope, &ids, now);
                }
                Err(_) => {
                    self.settle(&batch_id, Settle::Failed)?;
                    self.diagnostics.warn(LOG, "wake_turn_not_started", &[]);
                }
            }
        }
        Ok(())
    }

    /// The pause that holds wake turns for `runtime`: that agent failed `WAKE_FAIL_PAUSE_AFTER`
    /// wake turns in a row, and the newest one started less than `WAKE_FAIL_PAUSE_SECS` ago.
    fn agent_pause_for(&self, runtime: &str, now: u64) -> Result<Option<AgentPause>, String> {
        if self.state().agent_pause_lifted {
            return Ok(None);
        }
        let (count, newest) = self
            .store
            .consecutive_failed_wake_turns(runtime)
            .map_err(|_| "cannot read wake failures".to_owned())?;
        let Some(newest) = newest else {
            return Ok(None);
        };
        let recent = newest
            .started_ms
            .is_some_and(|started| now.saturating_sub(started) < WAKE_FAIL_PAUSE_SECS * 1000);
        if count < WAKE_FAIL_PAUSE_AFTER || !recent {
            return Ok(None);
        }
        Ok(Some(AgentPause {
            runtime: runtime.to_owned(),
            count,
            code: newest.error_code,
            turn_id: newest.turn_id,
        }))
    }

    /// Periodic checks can be replaced. For a handoff there is no later event to put
    /// it back in the queue. Wait without claiming a turn or spending an attempt.
    fn pause_records(
        &self,
        records: &[&WakeRecord],
        reason: SkipReason,
        retry: u64,
    ) -> Result<usize, String> {
        let (mut handoffs, mut replaceable) = (Vec::new(), Vec::new());
        for record in records {
            if matches!(
                record.kind,
                WakeKind::ScoutReportReady
                    | WakeKind::RoutedRequest
                    | WakeKind::CoordinatorReport
                    | WakeKind::ActionApproved
            ) {
                handoffs.push(record.id.clone());
            } else {
                replaceable.push(record.id.clone());
            }
        }
        if !handoffs.is_empty() {
            self.store
                .defer_pending_wake_records(&handoffs, &format_ms_utc(retry))
                .map_err(|_| "cannot defer handoff".to_owned())?;
        }
        self.skip(&replaceable, reason)
    }

    /// Announce the unavailable selection once per episode for `scope`.
    fn announce_unavailable(
        &self,
        settings: &OrchestratorSettings,
        scope: &str,
        ids: &[String],
        reason: &str,
        now: u64,
    ) -> Result<(), String> {
        let episode = {
            let mut state = self.state();
            let ep = *state.unavailable_episode.get(scope).unwrap_or(&0);
            if state.unavailable_announced.get(scope) == Some(&ep) {
                None
            } else {
                state.unavailable_announced.insert(scope.to_owned(), ep);
                Some(ep)
            }
        };
        if let Some(ep) = episode {
            let notice = NewWakeRecord {
                scope: scope.to_owned(),
                kind: WakeKind::AgentFailing,
                subject: "agent".to_owned(),
                dedupe_key: format!("agent_unavailable:{ep}"),
                notice: format!("Skipped automatic check: {reason}"),
                needs_model: false,
                stalled_task_id: None,
                task_id: None,
            };
            self.or_offer(self.record(settings, &[notice], now), scope, ids, now)?;
        }
        Ok(())
    }

    /// Log a pause once per failure and write one notice for `scope`.
    fn announce_pause(
        &self,
        settings: &OrchestratorSettings,
        scope: &str,
        ids: &[String],
        pause: &AgentPause,
        now: u64,
    ) -> Result<(), String> {
        let announce = {
            let mut state = self.state();
            let fresh = state.agent_pause_announced.as_deref() != Some(pause.turn_id.as_str());
            if fresh {
                state.agent_pause_announced = Some(pause.turn_id.clone());
            }
            fresh
        };
        if announce {
            self.diagnostics.warn(
                LOG,
                "wake_paused_agent_failing",
                &[
                    ("agent", pause.runtime.as_str()),
                    ("code", pause.code.as_str()),
                ],
            );
        }
        let notice = NewWakeRecord {
            scope: scope.to_owned(),
            kind: WakeKind::AgentFailing,
            subject: "agent".to_owned(),
            dedupe_key: format!("agent_failing:{}:{}", pause.runtime, pause.turn_id),
            notice: pause_notice(pause),
            needs_model: false,
            stalled_task_id: None,
            task_id: None,
        };
        self.or_offer(self.record(settings, &[notice], now), scope, ids, now)?;
        Ok(())
    }

    /// Passes `result` through, and on an error offers the records to the debounce again so
    /// they are not stranded until a restart.
    fn or_offer<T>(
        &self,
        result: Result<T, String>,
        scope: &str,
        ids: &[String],
        now: u64,
    ) -> Result<T, String> {
        if result.is_err() {
            self.offer_again(scope, ids, now);
        }
        result
    }

    fn skip(&self, ids: &[String], reason: SkipReason) -> Result<usize, String> {
        self.store
            .skip_wake_records(ids, reason)
            .map_err(|_| "cannot skip wake records".to_owned())
    }

    fn offer_again(&self, scope: &str, ids: &[String], now: u64) {
        let mut state = self.state();
        for id in ids {
            state.debounce.offer(scope, id, now);
        }
    }

    /// Offers deferred records again as already due. Each was debounced when it arrived, so it runs
    /// as soon as the turn before it ends instead of after another window.
    fn offer_due(&self, scope: &str, ids: &[String], now: u64) {
        let mut state = self.state();
        for id in ids {
            state
                .debounce
                .offer(scope, id, now.saturating_sub(DEBOUNCE_MS));
        }
    }

    /// Step 6: hourly, forget ledger rows older than two days.
    fn prune(&self, now: u64) {
        {
            let mut state = self.state();
            if now.saturating_sub(state.last_prune_ms) < HOUR_MS {
                return;
            }
            state.last_prune_ms = now;
        }
        if self
            .store
            .prune_wake_ledger(now.saturating_sub(LEDGER_KEEP_MS))
            .is_err()
        {
            self.diagnostics.warn(LOG, "wake_prune_failed", &[]);
        }
    }
}

/// A paused default agent: the failure streak that paused it and its newest failure.
struct AgentPause {
    runtime: String,
    count: u32,
    code: String,
    turn_id: String,
}

/// The notice that names the paused agent. It is far under the notice limit.
fn pause_notice(pause: &AgentPause) -> String {
    format!(
        "Automatic updates are paused: {} failed {} times in a row ({}). Fix the agent or change the default agent in Settings.",
        agent_display_name(&pause.runtime),
        pause.count,
        pause.code
    )
}

fn agent_display_name(runtime: &str) -> &str {
    match runtime {
        "claude-code" => "Claude Code",
        "codex" => "Codex",
        "github-copilot" => "GitHub Copilot",
        other => other,
    }
}

/// The records of one running batch.
struct Batch {
    batch_id: String,
    turn_id: String,
    records: Vec<WakeRecord>,
}

fn batches(running: &[WakeRecord]) -> Vec<Batch> {
    let mut out: Vec<Batch> = Vec::new();
    for record in running {
        let (Some(batch_id), Some(turn_id)) = (&record.batch_id, &record.turn_id) else {
            continue;
        };
        match out.iter_mut().find(|batch| &batch.batch_id == batch_id) {
            Some(batch) => batch.records.push(record.clone()),
            None => out.push(Batch {
                batch_id: batch_id.clone(),
                turn_id: turn_id.clone(),
                records: vec![record.clone()],
            }),
        }
    }
    out
}

/// Whether a failed action proposal should wake its orchestrator. Proposals from web-marked
/// turns are excluded so unattended retries never restore authority over untrusted context;
/// dependency cascades ride on their parent's failure, and `always_decide_refused` denials
/// caused by user-level pause, autonomy-off, or web-content guards cannot be fixed by retry.
fn should_wake_for_failed_action(proposal: &orchestrator_store::FailedProposalWake) -> bool {
    if proposal.origin_read_web {
        return false;
    }
    if proposal.error_code == orchestrator_store::DEPENDENCY_NOT_EXECUTED {
        return false;
    }
    if proposal.denial.as_deref() == Some(ALWAYS_DECIDE_REFUSED)
        && matches!(
            proposal.error_detail.as_deref(),
            Some(WORK_PAUSED_DETAIL | AUTONOMOUS_OFF_DETAIL | WEB_CONTENT_DETAIL)
        )
    {
        return false;
    }
    true
}

#[cfg(test)]
#[path = "wake_tests.rs"]
mod tests;
