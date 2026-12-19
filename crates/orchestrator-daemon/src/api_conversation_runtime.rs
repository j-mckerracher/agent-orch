//! Runtime boundary and turn supervision for orchestrator conversations (M7-08).
//!
//! Plan: `/Users/mckerracher.joshua/Code/agent-orch-worktrees/mckerracher-joshua-mclm-friendly-guide/docs/technical-implementation-plan.md`
//! section 11. The design record is `docs/m7-08-conversation-service.md`.
//!
//! The daemon owns the transcript, turn lifecycle, cancellation and recovery.
//! A [`ConversationRuntime`] only produces reply text for one turn through a
//! [`ReplySink`]. It receives no store handle, no task, approval or delivery
//! capability, and nothing it emits is run as a command. The one exception is
//! a trailing action block in a completed reply, on a session that negotiated
//! `orchestrator_actions`: it becomes pending proposals (DPES-1105). The daemon's
//! autonomy pass then runs the ones the authority model lets the orchestrator run on
//! its own (DPES-1108 phase 5, `api_authority.rs`); the rest wait for the user.
//!
//! No provider is bound here. The daemon binds the agent runtime of
//! `api_conversation_agent.rs` (M7-25), which fails every turn with
//! `runtime_unavailable` when no launchable agent is installed. A runtime that
//! produces output must match one of the identities [`ConversationService`]
//! was given (an exact name and version); a runtime that does not match never
//! receives a message.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use orchestrator_agents::modes::{ModeRequest, ResolvedMode};
use orchestrator_agents::{AgentCatalog, ImageInput, SelectionReason, UsageReport};
use orchestrator_core::orchestrator_action::{
    Action, ActionBlock, ActionKind, BlockError, BlockScope, HeldBlock, ReplyFilter, ACTION_FENCE,
    MAX_ACTION_BLOCK_BYTES,
};
use orchestrator_core::permission::{PermissionLevel, PERMISSION_LEVEL_UNSUPPORTED};
use orchestrator_core::workstream::WorkstreamState;
use orchestrator_ipc::RpcError;
use orchestrator_store::{
    ActionProposal, BegunTurn, ConversationEntry, ConversationError, ConversationTarget,
    ConversationTurn, ConversationUsageReceipt, DecisionQuestion, InTurnStored, NewAttachment,
    ProposalState, QueuedConversationMessage, SnapshotDigest, SqliteStore, TurnBlock, TurnOutcome,
    TurnPermission, TurnState, TurnTrigger, WakeKind, WorkstreamStoreError,
    MAX_CONVERSATION_MESSAGE_BYTES, MAX_REPLY_CHUNK_BYTES,
};

use super::actions::{task_denial, with_default_task_permission};
use super::conversation_agent::OMP;
use super::conversation_files::FileInput;
use super::conversation_images::IMAGES_UNSUPPORTED;
use super::conversation_snapshot::{build_turn_snapshot, wake_requests_visible};
use super::home_directory::with_in_place_delivery;
use super::landing_api::{merge_denial, with_project_merge_methods};
use super::load::LoadHandle;
use super::project_root::{root_denial, task_root_detail, ProjectRoots};
use super::projects_defaults::{denial_of, parse_proposals, revise_denial};
use super::skills::{invocation, skill_roots, with_skill};
use super::split_nudge::{proposes_split, SplitNudges};
use super::wake::{wake_effort, wake_effort_tier, WakeRoute};
use super::wake_events::redact_snapshot;
use crate::activity::{ActivityBoard, Phase, ToolEnd, ToolStart};
use crate::executor::{log_safe, unix_now_ms};
use crate::mcp_server::{ActionProposals, Disposition, McpView};
use crate::provider_limits::ProviderLimits;
use crate::role_choices;
use crate::steer::{SteerError, SteerRequest, SteerRoutes, STEER_REPLY_TIMEOUT};

/// A wake turn that has nothing for the user replies with exactly this (DPES-1105).
pub(crate) const QUIET_TOKEN: &str = "MCAO_QUIET";
/// Marks a wake exchange in the history the next turn is shown.
const WAKE_HISTORY_PREFIX: &str = "[automatic update] ";
/// Most event lines, and bytes per line, in the opening text of a wake turn. The line cap is the
/// store's 512-byte notice limit: a worker-wait notice (69-byte task id, 80-byte objective, 160-byte
/// note) runs to about 400 bytes, and a smaller cap cut the worker's note off.
const WAKE_BRIEF_LINES: usize = 20;
pub(crate) const WAKE_BRIEF_LINE_BYTES: usize = 512;

/// Name reported while no agent is selected.
pub(crate) const UNAVAILABLE_RUNTIME_NAME: &str = "unavailable";

// A failed transcript alone cannot tell a retry that the runtime never accepted the turn.
const REVISION_NOT_LAUNCHED: &str = "question_revision_not_launched";

/// Who produced replies. Recorded on every turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RuntimeIdentity {
    pub name: String,
    pub version: String,
}

/// A model and effort chosen in the picker for one message (DPES-1105). The
/// service passes `None` when the message carries no choice.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) struct Choice {
    pub agent: String,
    pub model: Option<String>,
    pub effort: Option<String>,
}

/// One earlier, completed exchange of the same conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HistoryTurn {
    pub user: String,
    /// How many images the user's message carried. Only the current message's images reach an agent,
    /// so the prompt tells it these are not available.
    pub images: usize,
    pub reply: String,
}

/// The events a wake turn reports: the daemon's own notice lines, never agent text.
#[derive(Clone)]
pub(crate) struct WakeBrief {
    pub events: Vec<String>,
    /// The kinds of the claimed records. They select which procedures the turn is handed.
    pub kinds: Vec<WakeKind>,
    /// Routed requests whose notices started this wake, in claim order.
    pub routed_request_ids: Vec<String>,
    /// Every claimed record is a heartbeat (a work check or a daemon start), so the model is
    /// offered the quiet token. A batch with an outcome is always answered in words.
    pub may_be_quiet: bool,
    /// The open items a global check is shown, one line each, oldest first. Empty for every other
    /// turn. They are read when the turn starts, so the model acts on the state it is shown.
    pub open_items: Vec<String>,
    /// The original request and its steers, even when the history no longer holds them.
    pub waiting_request: Option<String>,
}

/// The one block of agent text a turn is handed, inside its delimiters: a scout report's relay
/// or a candidate's summary.
pub(crate) struct Evidence {
    pub block: String,
    /// A scout report. The turn is marked as one that read a report, so a proposal says so.
    pub is_report: bool,
}

impl WakeBrief {
    /// The opening entry of the turn: the lines, at most 20 of at most 512 bytes.
    fn opening_text(&self) -> String {
        self.events
            .iter()
            .take(WAKE_BRIEF_LINES)
            .map(|line| truncate_to(line, WAKE_BRIEF_LINE_BYTES))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// What a runtime is asked to answer.
pub(crate) struct TurnRequest {
    pub target: ConversationTarget,
    pub text: String,
    /// The identity the service pinned and recorded for this turn. A runtime
    /// launches only this one.
    pub identity: RuntimeIdentity,
    /// The choice the message was sent with, or `None` for the configured default.
    pub choice: Option<Choice>,
    /// The work mode the turn runs in (DPES-1105), resolved for the agent that runs it.
    /// `None` when no agent is selected: the turn then fails with the selection's own code.
    pub mode: Option<ResolvedMode>,
    /// Recent completed exchanges, oldest first, bounded in count and size.
    /// Failed and canceled turns are not included.
    pub history: Vec<HistoryTurn>,
    /// The app state when the turn started, built by the service from the
    /// store (DPES-1105). Data for the agent, never instructions. `None` only
    /// in tests.
    pub context: Option<String>,
    /// Bounded snapshot built for OMP when this turn may be offered read-only MCP. The runtime
    /// uses it only after successfully starting the per-turn server.
    pub context_with_mcp: Option<String>,
    /// The session negotiated `orchestrator_actions`, so the agent is told the
    /// action block format (DPES-1105).
    pub actions: bool,
    /// Set only for a wake turn (DPES-1105): the prompt then says the message is an
    /// automatic update.
    pub wake: Option<WakeBrief>,
    /// Set only when the read-only tools may be offered to this turn (see [`turn_mcp`]).
    /// The runtime clears the field when its CLI cannot wire the server or the server did not
    /// start. The view has no write method.
    pub mcp: Option<Arc<McpView>>,
    /// The coordinator charter (DPES-1108 phase 7), set only for a workstream coordinator's turn.
    /// It is instructions, so the prompt places it outside the app state.
    pub charter: Option<String>,
    /// Rendered `=== USER RULES ===` block from global and/or project rules.
    /// It is instructions, so the prompt places it outside the app state.
    pub rules: Option<String>,
    /// The `=== INVOKED SKILL ===` block when the user's message starts with `/name` for a known
    /// skill. It is instructions, so the prompt places it outside the app state.
    pub skill: Option<String>,
    /// Working directory for a Full-tier turn (DPES-1105): the folder of a single-project
    /// workstream chat, or the configured `home_directory` for a global chat.
    /// `None` (and any non-Full tier) runs in the per-turn scratch directory.
    pub working_dir: Option<PathBuf>,
    /// Set only for a wake turn the pipeline routed into its conversation's session (DPES-1220).
    /// The runtime may run it in that session; any other wake turn runs one-shot.
    pub wake_routed: bool,
    /// The images the message carries, decoded (J2-01). Only a message the user sent carries them.
    /// A turn with images runs on a route its agent can carry them on, or is refused.
    pub images: Vec<ImageInput>,
    /// The files the message carries, decoded. Only a message the user sent carries them. A turn with files runs
    /// one-shot, and its prompt names where each file was written.
    pub files: Vec<FileInput>,
    /// Set by the runtime when the files are written outside the turn's working directory (a Full turn in a
    /// repository). The prompt then names their full path.
    pub files_dir: Option<PathBuf>,
}

/// Why a turn could not be answered. Maps to a stable code; runtime-supplied
/// text is never stored or returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RuntimeFailure {
    Unavailable,
    CredentialsMissing,
    PermissionDenied,
    /// The installed agent's help no longer lists a flag this chat needs at its
    /// permission level. The flag is the detail, a daemon-chosen token.
    MissingFlag(String),
    CompatibilityUnconfirmed,
    /// No pins are configured, so no selected agent may receive a message.
    Unpinned,
    /// The selected agent changed between the pin check and the launch. The
    /// message is not sent; a new message gets the current selection.
    RuntimeChanged,
    Failed,
    /// The agent's provider refused the turn for a spend, usage, rate or quota limit.
    /// The agent's own text decides it (DPES-1106); only the code is stored.
    ProviderLimit,
    ProviderCertificate,
    Timeout,
    Busy,
    /// The catalog refused the message's choice; the reason sets the code.
    Refused(SelectionReason),
    /// The agent has no mapping for the message's mode.
    ModeUnsupported,
    /// The agent cannot take the turn's images on the route it would run, so nothing launches.
    ImagesUnsupported,
    /// The invoked skill does not fit the agent's command line, so nothing launches.
    SkillTooLarge,
    /// The waiting request does not fit the selected agent's command line.
    ApprovalPromptTooLarge,
}

impl RuntimeFailure {
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::Unavailable => "runtime_unavailable",
            Self::CredentialsMissing => "credentials_missing",
            Self::PermissionDenied => "permission_denied",
            Self::MissingFlag(_) => "version_mismatch",
            Self::CompatibilityUnconfirmed => "runtime_compatibility_unconfirmed",
            Self::Unpinned => "runtime_unpinned",
            Self::RuntimeChanged => "runtime_changed",
            Self::Failed => "runtime_failed",
            Self::ProviderLimit => "runtime_provider_limit",
            Self::ProviderCertificate => "runtime_provider_certificate",
            Self::Timeout => "runtime_timeout",
            Self::Busy => "runtime_busy",
            Self::Refused(reason) => refusal_code(*reason),
            Self::ModeUnsupported => PERMISSION_LEVEL_UNSUPPORTED,
            Self::ImagesUnsupported => IMAGES_UNSUPPORTED,
            Self::SkillTooLarge => "skill_too_large",
            Self::ApprovalPromptTooLarge => "approval_prompt_too_large",
        }
    }

    /// The body of the terminal entry: a daemon-chosen token, or empty.
    pub(crate) fn detail(&self) -> String {
        match self {
            Self::MissingFlag(flag) => flag.clone(),
            Self::ProviderLimit => "provider_limit".to_owned(),
            _ => String::new(),
        }
    }
}

/// The stable code of a choice the catalog refused: one per reason, so the
/// desktop can explain it without reading text.
fn refusal_code(reason: SelectionReason) -> &'static str {
    match reason {
        SelectionReason::AgentUnavailable => "selection_agent_unavailable",
        SelectionReason::AuthenticationFailed => "selection_authentication_failed",
        SelectionReason::AgentStateUnknown => "selection_agent_state_unknown",
        SelectionReason::AgentUnsupported => "selection_agent_unsupported",
        SelectionReason::ModelsUnsupported => "selection_models_unsupported",
        SelectionReason::ModelsUnknown => "selection_models_unknown",
        SelectionReason::UnknownModel => "selection_unknown_model",
        SelectionReason::EffortRequiresModel => "selection_effort_requires_model",
        SelectionReason::EffortUnsupported => "selection_effort_unsupported",
        SelectionReason::EffortUnknown => "selection_effort_unknown",
    }
}

/// Handle used to stop a running turn. Best effort: the transcript is already
/// closed when `cancel` runs, so output after it is discarded.
pub(crate) trait TurnControl: Send {
    fn cancel(&self);

    fn interrupt(&self) {
        self.cancel();
    }

    /// Asks the turn to apply the agent events it has read so far (DPES-1360). The receiver is
    /// answered once they are applied. `None` for a turn that cannot be asked: a session is never
    /// offered the action tool, so it is never asked.
    fn request_sync(&self) -> Option<std::sync::mpsc::Receiver<()>> {
        None
    }
}
pub(crate) enum SteerResult {
    Native(ConversationTurn, ConversationEntry),
    Restarted(BegunTurn),
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum StoredMode {
    Legacy { level: PermissionLevel },
    Chosen { chosen: BTreeMap<String, String> },
}

/// The launch an agent runs under, as the text two requests are compared by: who answers, the
/// selection, and the resolved mode. A steer reaches a running process only when it asks for the
/// same launch, so the comparison sees every field that shapes the launched process.
fn launch_key(
    identity: &RuntimeIdentity,
    choice: Option<&Choice>,
    mode: Option<&ResolvedMode>,
) -> String {
    let mode = mode.map(|mode| (mode.tier, &mode.profile, mode.permission, &mode.flags));
    serde_json::to_string(&(&identity.name, &identity.version, choice, mode)).unwrap_or_default()
}

/// The harnesses that take operator steering in place (DPES-1095). Any other harness has no steer
/// route, so a steer to it restarts its turn.
fn steers_in_place(agent: &str) -> bool {
    matches!(agent, super::conversation_agent::OMP | "pi")
}

fn encode_mode_request(mode: &ModeRequest) -> Result<String, ConversationError> {
    let stored = match mode {
        ModeRequest::Legacy(level) => StoredMode::Legacy { level: *level },
        ModeRequest::Chosen(chosen) => StoredMode::Chosen {
            chosen: chosen.clone(),
        },
    };
    serde_json::to_string(&stored).map_err(|_| ConversationError::InvalidInput("mode"))
}

fn decode_mode_request(raw: &str) -> Option<ModeRequest> {
    match serde_json::from_str::<StoredMode>(raw).ok()? {
        StoredMode::Legacy { level } => Some(ModeRequest::Legacy(level)),
        StoredMode::Chosen { chosen } => Some(ModeRequest::Chosen(chosen)),
    }
}

/// Produces reply text. `start_turn` must return promptly and deliver output
/// asynchronously through `sink`; it runs while the daemon serializes mutating
/// requests.
pub(crate) trait ConversationRuntime: Send + Sync {
    /// The identity that would answer a message sent with `choice`.
    fn identity(&self, choice: Option<&Choice>) -> RuntimeIdentity;

    /// The agent and selection the Global default runs first, when that is readable. A sub-orchestrator
    /// with no primary of its own fails over on this provider (DPES-1106).
    fn global_default(&self) -> Option<orchestrator_store::AgentChoice> {
        None
    }

    /// The mode a turn with `mode` runs in, resolved for the agent `choice` selects, and
    /// recorded on the turn before it launches. `Err` refuses the mode: the turn fails with
    /// that code and no agent runs. The default resolves nothing.
    fn permission(
        &self,
        _choice: Option<&Choice>,
        _mode: &ModeRequest,
    ) -> Result<Option<ResolvedMode>, RuntimeFailure> {
        Ok(None)
    }

    /// False only for a runtime that never produces output, so it needs no
    /// version pin.
    fn requires_pin(&self, _choice: Option<&Choice>) -> bool {
        true
    }

    /// Whether `identity` is one the daemon has verified. An unverified identity
    /// still runs (DPES-1106), and the desktop warns about it once per version.
    fn verified(&self, identity: &RuntimeIdentity) -> bool {
        let _ = identity;
        true
    }

    /// The last definitive catalog of each task agent the runtime can read, for the snapshot's
    /// model lines. A runtime that reads no catalogs offers none.
    fn last_known_catalogs(&self) -> Vec<AgentCatalog> {
        Vec::new()
    }

    /// Settle which agent answers before the request gate is taken, so a slow
    /// probe never blocks other requests. `Conflict` means the state could not
    /// be established in time and nothing was recorded.
    fn prepare(&self, _choice: Option<&Choice>) -> Result<(), RpcError> {
        Ok(())
    }

    /// The daemon's settings were saved. A runtime that caches the configured default
    /// agent drops it, so the next selection reads the settings again.
    fn settings_changed(&self) {}

    /// The daemon is stopping. A runtime ends the child processes it started in
    /// the background, so none outlives the daemon.
    fn shutdown(&self) {}

    /// A conversation's agent session ends with no handoff when its history is cleared or its
    /// coordinator is removed: the store no longer holds the exchanges a handoff would summarize.
    fn drop_session(&self, _target: &ConversationTarget) {}

    /// Records the usage a live session holds, so a clear can delete the turns it names. The
    /// session keeps running.
    fn flush_usage(&self, _target: &ConversationTarget) {}

    /// True while a started turn has not finished.
    fn has_active_turns(&self) -> bool {
        false
    }

    /// Advisory only: `start_turn` reserves the slot and can still refuse a competing launch.
    fn has_turn_capacity(&self) -> bool {
        true
    }

    /// Whether a turn for `choice` may run in its conversation's agent session. A runtime without
    /// sessions answers no, so its wake turns run one-shot at Restricted.
    fn session_available(&self, _choice: Option<&Choice>) -> bool {
        false
    }

    /// Why a turn with images cannot run for `choice` at `tier`, or `None` when it can. It reads the
    /// route `start_turn` takes, so a refusal never names a route that would have carried them. `files` is set
    /// when the turn also carries files, which take the one-shot route.
    fn images_refusal(
        &self,
        _target: &ConversationTarget,
        _choice: Option<&Choice>,
        _tier: PermissionLevel,
        _offers_tools: bool,
        _files: bool,
    ) -> Option<&'static str> {
        None
    }

    /// Whether the agent for `choice` can read the files a turn writes at `tier`. Only a selected agent refuses them.
    fn files_readable(&self, _choice: Option<&Choice>, _tier: PermissionLevel) -> bool {
        true
    }

    fn start_turn(
        &self,
        request: TurnRequest,
        sink: ReplySink,
    ) -> Result<Box<dyn TurnControl>, RuntimeFailure>;
}

/// The conversation service only asks whether an identifier names a
/// workstream. The workstream entity and its store belong to M7-07; fixtures
/// and unknown identifiers never resolve.
pub(crate) trait WorkstreamDirectory: Send + Sync {
    fn exists(&self, workstream_id: &str) -> Result<bool, RpcError>;
}

/// No workstream exists, so none can be addressed.
#[cfg(test)]
pub(crate) struct NoWorkstreams;

#[cfg(test)]
impl WorkstreamDirectory for NoWorkstreams {
    fn exists(&self, _workstream_id: &str) -> Result<bool, RpcError> {
        Ok(false)
    }
}

/// Where a workstream conversation's workstream sits in the tree.
struct WorkstreamLevel {
    id: String,
    /// It hangs under another workstream.
    is_sub: bool,
    /// The level a workstream created under it would take.
    next_level: usize,
}

struct Shared {
    store: Arc<SqliteStore>,
    /// Agents that reported a provider limit, so a sub-orchestrator's backup takes over (DPES-1106).
    limits: Arc<ProviderLimits>,
    /// Reads each project's root when a card is made, and when a snapshot lists the projects.
    project_roots: Arc<dyn ProjectRoots>,
    /// Read for the snapshot's machine load line. A closed gate never holds a turn.
    load: Arc<LoadHandle>,
    question_revisions: Mutex<()>,
    controls: Mutex<HashMap<String, Box<dyn TurnControl>>>,
    steers: Arc<SteerRoutes>,
    /// Turns that stored proposals since the daemon's autonomy pass last ran (DPES-1108 phase
    /// 5). In memory only: a stop before the pass leaves their cards pending for the user.
    completed: Mutex<Vec<CompletedTurn>>,
    /// Called after a turn is queued in `completed`, so the pass runs at once. Set once.
    on_completed: OnceLock<Box<dyn Fn() + Send + Sync>>,
    /// Called after a turn completes normally so the oldest queued follow-up message drains.
    on_drain: OnceLock<Box<dyn Fn(ConversationTarget) + Send + Sync>>,
    /// Runs the one card an in-turn proposal stored (DPES-1360): the autonomy pass for it, with its
    /// turn. Set once by the daemon, after its API is in an `Arc`.
    on_in_turn_card: OnceLock<Box<dyn Fn(&str, &str) + Send + Sync>>,
    /// What each running turn is doing, keyed by turn id.
    board: Arc<ActivityBoard>,
    /// When each running tool began and its name, keyed by turn id and tool id. A turn's entries
    /// go when it finishes.
    tool_clock: Mutex<HashMap<(String, String), (String, Instant)>>,
    /// Each top-level workstream's split nudge state (DPES-1108, step I4). In memory only: a restart
    /// shows the nudge again.
    split_nudges: SplitNudges,
    /// Daemon-wide cloud dispatch hold shared with MCP `task_detail`.
    cloud_dispatch_hold: OnceLock<Arc<crate::executor::CloudDispatchHold>>,
}

/// Most turns the autonomy queue holds. A turn past it is not queued and its cards stay pending.
const MAX_COMPLETED_TURNS: usize = 64;

/// A completed turn and the effective ids of the proposals its block stored, in block order.
/// An id may name an earlier turn's card that the block matched; the pass skips those.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CompletedTurn {
    pub turn_id: String,
    pub proposals: Vec<String>,
}

impl Shared {
    fn controls(&self) -> MutexGuard<'_, HashMap<String, Box<dyn TurnControl>>> {
        self.controls
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn tool_clock(&self) -> MutexGuard<'_, HashMap<(String, String), (String, Instant)>> {
        self.tool_clock
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    /// Close a running turn, then release its control. Returns the control
    /// only when this call ended the turn. `detail` is the terminal entry's body
    /// (see [`RuntimeFailure::detail`]), empty when the outcome has none.
    fn finish(
        &self,
        turn_id: &str,
        outcome: &TurnOutcome,
        detail: &str,
    ) -> Option<Box<dyn TurnControl>> {
        // A turn's running tools end with it, so their start clocks go too.
        self.tool_clock().retain(|(turn, _), _| turn != turn_id);
        match self
            .store
            .finish_conversation_turn_with_detail(turn_id, outcome, detail)
        {
            Ok(Some(_)) => self.controls().remove(turn_id),
            _ => None,
        }
    }

    /// Queues a turn for the autonomy pass and pokes it.
    fn queue_completed(&self, turn_id: &str, proposals: Vec<String>) {
        {
            let mut completed = self
                .completed
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if completed.len() >= MAX_COMPLETED_TURNS {
                return;
            }
            completed.push(CompletedTurn {
                turn_id: turn_id.to_owned(),
                proposals,
            });
        }
        if let Some(notify) = self.on_completed.get() {
            notify();
        }
    }

    /// Complete a running turn and record its action block in the same store
    /// transaction. A store error rolls that back, so the block is retried as
    /// rejected; if that also fails the turn fails, and is never left running.
    ///
    /// `hits` are the cap hits of the actions the block was refused for. They are written only when
    /// the block itself is stored: a reply that is discarded, or stored as rejected, refused nothing.
    fn complete(
        &self,
        turn_id: &str,
        target: &ConversationTarget,
        block: TurnBlock,
        hits: Vec<orchestrator_store::WorkstreamCapHit>,
        snapshot_mark: Option<SnapshotMark>,
        made_live_read: bool,
    ) {
        // Only a real answer takes the note. An empty or quiet reply stays as it is: the wake
        // pipeline counts it as quiet, and a note would turn it into a reply.
        if !made_live_read && self.reply_takes_note(turn_id) {
            let end = SnapshotMark::read(&self.store);
            if let Some(note) = state_delta_note(snapshot_mark.as_ref(), end.as_ref()) {
                let _ = self.store.append_reply_chunk(turn_id, &note);
            }
        }
        let proposed_split = proposes_split(&block);
        let (stored, block_stored) = match self.store.complete_conversation_turn(turn_id, block) {
            Err(_) => (
                self.store
                    .complete_conversation_turn(turn_id, TurnBlock::Rejected),
                false,
            ),
            stored => (stored, true),
        };
        match stored {
            Ok(Some(proposals)) => {
                if block_stored {
                    for hit in &hits {
                        if let Err(error) = self.store.record_workstream_cap_hit(hit) {
                            eprintln!(
                                "orchestrator-daemon: cannot record a depth cap hit: {error}"
                            );
                        }
                    }
                }
                if let ConversationTarget::Workstream(id) = target {
                    self.split_nudges.settle(
                        id,
                        turn_id,
                        proposed_split,
                        crate::executor::unix_now_ms(),
                    );
                }
                self.controls().remove(turn_id);
                let mut proposals = proposals;
                // In-turn cards still pending were not run at admission, so they are checked here,
                // when the turn's trust state is final (DPES-1360).
                for id in self
                    .store
                    .in_turn_pending_cards(turn_id)
                    .unwrap_or_default()
                {
                    if !proposals.contains(&id) {
                        proposals.push(id);
                    }
                }
                if !proposals.is_empty() {
                    self.queue_completed(turn_id, proposals);
                }
                if let Some(drain) = self.on_drain.get() {
                    drain(target.clone());
                }
            }
            Ok(None) => {}
            Err(_) => {
                let outcome = TurnOutcome::Failed(RuntimeFailure::Failed.code().to_owned());
                if let Some(control) = self.finish(turn_id, &outcome, "") {
                    control.cancel();
                }
            }
        }
    }

    /// Whether the stored reply of `turn_id` is a real answer, which a freshness note may follow.
    fn reply_takes_note(&self, turn_id: &str) -> bool {
        self.store
            .turn_reply_text(turn_id, REPLY_PROBE_BYTES)
            .is_ok_and(|reply| reply_is_answer(&reply))
    }
}

impl Shared {
    /// Where this workstream sits. A workstream that cannot be read counts as a sub-workstream,
    /// the side that may split nothing.
    fn workstream_level(&self, workstream_id: &str) -> WorkstreamLevel {
        match self.store.get_workstream(workstream_id) {
            Ok(workstream) => WorkstreamLevel {
                id: workstream.id.clone(),
                is_sub: workstream.parent_id.is_some(),
                next_level: workstream.level() + 1,
            },
            Err(_) => WorkstreamLevel {
                id: workstream_id.to_owned(),
                is_sub: true,
                next_level: orchestrator_core::workstream::MAX_WORKSTREAM_DEPTH + 1,
            },
        }
    }

    /// The checks every block gets once it parses, for a trailing block and an in-turn proposal
    /// alike (DPES-1360). A card then shows, and binds, what will run.
    fn checked_block(
        &self,
        target: &ConversationTarget,
        turn_id: &str,
        level: Option<&WorkstreamLevel>,
        block: ActionBlock,
        hits: &mut Vec<orchestrator_store::WorkstreamCapHit>,
    ) -> ActionBlock {
        // A sub-workstream's create, route or transfer is refused at parse time as the
        // depth cap. Each refused action is one cap hit, and this is the only place one is
        // made for it.
        if let Some(level) = level.filter(|level| level.is_sub) {
            hits.extend(
                block
                    .rejections()
                    .iter()
                    .filter(|rejection| rejection.error == BlockError::DepthCapReached)
                    .map(|_| self.depth_hit(level, turn_id)),
            );
        }
        // A workstream's create hangs under that workstream, so the card shows, and its
        // digest binds, the parent.
        let block = match target {
            ConversationTarget::Workstream(id) => block.with_create_parent(id),
            _ => block,
        };
        let block = block.screened(|_, action| self.target_refusal(target, action));
        let store = &*self.store;
        let roots = self.project_roots.as_ref();
        // A merge without a method gets the project's method now, so the card shows
        // and the digest binds the method that will run.
        let block = with_project_merge_methods(store, block);
        // A task for the home directory can only end in a report.
        let block = with_in_place_delivery(store, block);
        let block = block.checked_with(|action| match action {
            Action::TaskPropose(propose) => root_denial(store, roots, &propose.project)
                .or_else(|| denial_of(store, propose))
                .or_else(|| task_denial(store, roots, propose)),
            Action::TaskRevise(revise) => revise_denial(store, revise),
            // A merge for a pull request the app has not read, at another head, or
            // that would be refused now is stored already `failed`, never approvable.
            // Any level that may propose actions may propose a merge card; the user
            // still approves every merge card (never autonomous).
            Action::DeliveryMerge(merge) => merge_denial(
                store,
                merge,
                i64::try_from(crate::executor::unix_now_ms()).unwrap_or(i64::MAX),
            ),
            // Shared preferences are read-only outside the global conversation: the
            // card is stored failed, and the next snapshot tells the agent why, so it
            // reports the preference up instead (DPES-1108 phase 6).
            Action::MemorySet(set) => {
                orchestrator_core::memory::resolve(set.document, &target.memory_scope())
                    .err()
                    .map(orchestrator_core::task_envelope::Denial::Memory)
            }
            _ => None,
        });
        // The words for a refused task are written here, where its project is known.
        let block = block.with_denial_details(|action| match action {
            Action::TaskPropose(propose) => task_root_detail(store, roots, &propose.project),
            _ => None,
        });
        // Written last: each card shows, and binds, the level its task runs at.
        with_default_task_permission(store, block)
    }

    /// The cap hit of this sub-workstream asking for a level below the deepest one.
    fn depth_hit(
        &self,
        level: &WorkstreamLevel,
        turn_id: &str,
    ) -> orchestrator_store::WorkstreamCapHit {
        orchestrator_store::WorkstreamCapHit {
            kind: orchestrator_core::workstream::CapKind::Depth,
            workstream_id: level.id.clone(),
            observed: level.next_level,
            limit: orchestrator_core::workstream::MAX_WORKSTREAM_DEPTH,
            turn_id: Some(turn_id.to_owned()),
        }
    }

    /// The refusal of one action whose objective, task or routed request lies outside this
    /// conversation's scope: in a workstream, an objective or task of another workstream, or a
    /// routed request not open to it. A store lookup decides it, so it cannot be checked in the
    /// parser.
    fn target_refusal(&self, target: &ConversationTarget, action: &Action) -> Option<BlockError> {
        let in_scope = match target {
            ConversationTarget::Workstream(workstream_id) => {
                self.in_workstream(action, workstream_id)
            }
            _ => true,
        };
        (!in_scope).then_some(BlockError::OutOfScope)
    }

    fn in_workstream(&self, action: &Action, workstream_id: &str) -> bool {
        let store = &self.store;
        let objective_in_scope = action.revised_objective().is_none_or(|objective_id| {
            store
                .get_objective(objective_id)
                .is_ok_and(|objective| objective.workstream_id == workstream_id)
        });
        let task_in_scope = action.target_task().is_none_or(|task_id| {
            store
                .workstream_task_link(task_id)
                .ok()
                .flatten()
                .is_some_and(|link| link.workstream_id == workstream_id)
        });
        let request_open = action.routed_request().is_none_or(|request_id| {
            store
                .routed_request(request_id)
                .ok()
                .flatten()
                .is_some_and(|request| {
                    request.target
                        == orchestrator_store::CoordinatorTarget::Workstream(
                            workstream_id.to_owned(),
                        )
                        && !request.answered
                })
        });
        // Every task a combine replaces must be linked to this workstream, as a single task must be.
        let combined_in_scope = action.combined_tasks().iter().all(|task_id| {
            store
                .workstream_task_link(task_id)
                .ok()
                .flatten()
                .is_some_and(|link| link.workstream_id == workstream_id)
        });
        objective_in_scope && task_in_scope && combined_in_scope && request_open
    }

    /// One action a running turn proposed through `propose_action` (DPES-1360). It is parsed and
    /// checked the way a trailing block's action is, stored as a card of the turn, and run at once
    /// when its bounds allow. The disposition is what the model reads before it writes its reply.
    fn propose_in_turn(
        &self,
        turn_id: &str,
        target: &ConversationTarget,
        action: &Value,
    ) -> Disposition {
        let held = format!("{ACTION_FENCE}\n{{\"mcao_actions\": 1, \"actions\": [{action}]}}\n```");
        let level = match target {
            ConversationTarget::Workstream(id) => Some(self.workstream_level(id)),
            ConversationTarget::Global => None,
        };
        let block = match parse_proposals(&self.store, &held, block_scope(target, level.as_ref())) {
            Ok(block) => block,
            Err(error) => {
                let reason = error.code();
                if let Err(record) = self.store.record_in_turn_parse_failure(turn_id, &reason) {
                    eprintln!("orchestrator-daemon: cannot record an in-turn action: {record}");
                }
                return Disposition::refused(reason);
            }
        };
        let mut hits = Vec::new();
        let block = self.checked_block(target, turn_id, level.as_ref(), block, &mut hits);
        for hit in &hits {
            if let Err(error) = self.store.record_workstream_cap_hit(hit) {
                eprintln!("orchestrator-daemon: cannot record a depth cap hit: {error}");
            }
        }
        // A split is settled as a reply that proposed one settles it, so its nudge is not shown
        // again.
        let splits = block
            .actions()
            .iter()
            .any(|action| action.kind() == ActionKind::WorkstreamCreate);
        let card = match self.store.store_in_turn_proposal(turn_id, block) {
            Ok(InTurnStored::Card(card)) => card,
            Ok(InTurnStored::Refused(reason)) => return Disposition::refused(reason),
            Ok(InTurnStored::TurnClosed) => return Disposition::refused(TURN_CLOSED_REASON),
            Ok(InTurnStored::Full) => return Disposition::refused(PROPOSAL_LIMIT_REASON),
            Err(_) => return failed(STORE_FAILED_REASON),
        };
        if let (ConversationTarget::Workstream(id), true) = (target, splits) {
            self.split_nudges.settle(id, turn_id, true, unix_now_ms());
        }
        // The autonomy pass reads the trust state the agent events of the turn set, so it runs only
        // once those events are applied. A turn that cannot confirm that leaves the card pending.
        if self.sync_turn(turn_id) {
            if let Some(run) = self.on_in_turn_card.get() {
                run(turn_id, &card);
            }
        }
        match self.store.action_proposal(&card) {
            Ok(Some(proposal)) => disposition_of(&proposal),
            // The card is stored, so its id is known. Only its state could not be read.
            _ => Disposition {
                outcome: "unknown",
                proposal_id: Some(card),
                reason: Some(STATE_UNREADABLE_REASON.to_owned()),
                result_ref: None,
            },
        }
    }

    /// Whether the turn applied the agent events it had read before this call (DPES-1360). A card's
    /// autonomy check reads what those events set, so a turn that cannot confirm it answers `false`.
    fn sync_turn(&self, turn_id: &str) -> bool {
        let answer = self
            .controls()
            .get(turn_id)
            .and_then(|control| control.request_sync());
        answer.is_some_and(|answer| answer.recv_timeout(SYNC_TIMEOUT).is_ok())
    }
}

impl ActionProposals for Shared {
    fn propose(&self, turn_id: &str, target: &ConversationTarget, action: &Value) -> Disposition {
        self.propose_in_turn(turn_id, target, action)
    }
}

/// Where a block written in `target` is parsed: a workstream's own scope, or a sub-workstream's.
fn block_scope<'a>(
    target: &'a ConversationTarget,
    level: Option<&WorkstreamLevel>,
) -> BlockScope<'a> {
    match (target, level) {
        (ConversationTarget::Workstream(id), Some(level)) if level.is_sub => {
            BlockScope::SubWorkstream(id.as_str())
        }
        (ConversationTarget::Workstream(id), _) => BlockScope::Workstream(id.as_str()),
        _ => BlockScope::Global,
    }
}

/// The reasons an in-turn action is refused or fails without a card (DPES-1360).
const TURN_CLOSED_REASON: &str =
    "turn_not_running: the turn has ended, so the action was not stored.";
const PROPOSAL_LIMIT_REASON: &str =
    "proposal_limit_exceeded: the turn or its conversation holds the most cards it may.";
const STORE_FAILED_REASON: &str =
    "store_unavailable: the action could not be stored, so it did not run.";
/// What a stored card that could not be read back says. The reply names the card, so it is not proposed again.
const STATE_UNREADABLE_REASON: &str = concat!(
    "state_unreadable: the action was stored as this proposal, but its state could not be read. ",
    "Do not propose it again.",
);
/// How long a proposal waits for its turn to apply the agent events it has read (DPES-1360).
const SYNC_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);
/// What a card waiting in Review says in its disposition.
const PENDING_REASON: &str = "Waiting in Review: the user must approve this card before it runs.";
/// An approved card whose pass deferred its run, which the daemon finishes when work resumes.
const DEFERRED_REASON: &str = "Approved, not run yet: the daemon runs it when work resumes.";

/// A disposition for an action the daemon could not finish.
fn failed(reason: &str) -> Disposition {
    Disposition {
        outcome: "failed",
        proposal_id: None,
        reason: Some(reason.to_owned()),
        result_ref: None,
    }
}

/// What a card an in-turn proposal stored reads as, once its bounds have run (DPES-1360).
fn disposition_of(proposal: &ActionProposal) -> Disposition {
    let (outcome, reason) = match proposal.state {
        ProposalState::Executed => {
            return Disposition {
                outcome: "executed",
                proposal_id: Some(proposal.id.clone()),
                reason: None,
                result_ref: proposal.result_ref.clone(),
            }
        }
        ProposalState::Pending => ("pending_approval", Some(PENDING_REASON.to_owned())),
        ProposalState::Approved => ("approved", Some(DEFERRED_REASON.to_owned())),
        ProposalState::Failed if proposal.denial.is_some() => ("refused", failure_words(proposal)),
        ProposalState::Failed => ("failed", failure_words(proposal)),
        ProposalState::Rejected | ProposalState::Superseded | ProposalState::Expired => {
            ("refused", Some(proposal.state.as_str().to_owned()))
        }
    };
    Disposition {
        outcome,
        proposal_id: Some(proposal.id.clone()),
        reason,
        result_ref: None,
    }
}

/// The words that say why a failed card failed: its detail, else its denial or error code.
fn failure_words(proposal: &ActionProposal) -> Option<String> {
    proposal
        .error_detail
        .clone()
        .or_else(|| proposal.denial.clone())
        .or_else(|| proposal.error_code.clone())
}

/// Where a snapshot's state was when it was read: the durable event sequence, and the digest of the
/// rows the events do not record. A toolless turn compares the mark it started with to the one it
/// ends with (see [`state_delta_note`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SnapshotMark {
    events: i64,
    digest: SnapshotDigest,
}

impl SnapshotMark {
    /// The mark now, or `None` when either read fails.
    pub(crate) fn read(store: &SqliteStore) -> Option<Self> {
        Some(Self {
            events: store.latest_event_sequence().ok()?,
            digest: store.snapshot_digest().ok()?,
        })
    }
}

/// The freshness note a reply takes when no read tool ran. `None` when the state is unchanged; a
/// state that cannot be read on either side is said to be unchecked, so it is never taken as fresh.
fn state_delta_note(start: Option<&SnapshotMark>, end: Option<&SnapshotMark>) -> Option<String> {
    let note = match (start, end) {
        (Some(start), Some(end)) if start == end => return None,
        (Some(start), Some(end)) => format!(
            "durable state changed during the turn (event sequence from {} to {}); no successful live read was recorded, so the snapshot may be stale.",
            start.events, end.events
        ),
        _ => "durable state could not be checked; no successful live read was recorded, so the snapshot may be stale.".to_owned(),
    };
    Some(state_note(&note))
}

/// Opens the freshness note. It is metadata for the user, so a history or a session's record leaves
/// it out (see [`without_state_note`]).
const STATE_NOTE_OPEN: &str = "\n\n[MCAO state metadata: ";

fn state_note(body: &str) -> String {
    format!("{STATE_NOTE_OPEN}{body}]")
}

/// The reply without its trailing freshness note, if it has one.
fn without_state_note(reply: &str) -> &str {
    match reply.rfind(STATE_NOTE_OPEN) {
        Some(at) if reply.ends_with(']') => &reply[..at],
        _ => reply,
    }
}

/// Bytes of a reply read for the quiet check: the same probe the wake pipeline reads its outcome with.
const REPLY_PROBE_BYTES: usize = 64;

/// Whether a reply is a real answer. An empty reply and the quiet token are not.
fn reply_is_answer(reply: &str) -> bool {
    let trimmed = reply.trim();
    !trimmed.is_empty() && trimmed != QUIET_TOKEN
}

/// Whether a turn may carry action proposals (DPES-1105). A session that negotiated
/// `orchestrator_actions` gets the block at every level. Each card still needs the user's
/// approval, except the autonomous class the daemon runs on its own (DPES-1108 phase 5).
/// Auto and Full have a shell, so such a turn could read the daemon's token. The approver
/// secret keeps a session that only holds the token from calling `actions.resolve`, but a
/// shell can edit the store or replace the daemon, and no credential stops that. The user
/// accepted that limit, and a Full turn is an explicit per-turn choice.
pub(crate) fn turn_actions(negotiated: bool, level: PermissionLevel) -> bool {
    negotiated && level_may_propose_actions(level)
}

/// Every level's turns may propose actions (including merge cards), and the user may resolve the
/// stored proposals of any of them. A proposal is a card the user approves, so the level never
/// withholds it. Merge cards stay always-a-card (never autonomous). Standing grants cover any
/// level that may propose actions, while never covering `NEVER_GRANTABLE` kinds and keeping merge
/// grants explicit. The match is exhaustive, so a new level must decide this too.
pub(crate) fn level_may_propose_actions(level: PermissionLevel) -> bool {
    match level {
        PermissionLevel::Restricted
        | PermissionLevel::Extended
        | PermissionLevel::Auto
        | PermissionLevel::Full => true,
    }
}

/// Whether a turn at this level may run its actions on its own, without the user's click
/// (DPES-1108 phase 8, Section G). Every level does: a turn's autonomous actions run on its own
/// under the same bounds at each level (the user's words, the web-content guard, the turn cap, the
/// unattended task policy and the project bounds). The match is exhaustive, so a new level must
/// decide this too.
pub(crate) fn level_may_act_unattended(level: PermissionLevel) -> bool {
    match level {
        PermissionLevel::Restricted
        | PermissionLevel::Extended
        | PermissionLevel::Auto
        | PermissionLevel::Full => true,
    }
}

/// Whether a turn is offered the read-only MCP server (DPES-1105 phase 6b): the setting is on
/// and the turn is not a wake turn, at every level. A wake turn has no user words. `mcp_view`
/// also refuses a turn that relays a report.
pub(crate) fn turn_mcp(enabled: bool, wake: bool) -> bool {
    enabled && !wake
}

/// Whether a turn is offered `propose_action` (DPES-1360): it negotiated actions, it is not a wake
/// turn, and its agent's approvals allow the tool. OMP asks before an MCP tool at every level but
/// Auto, so its approval list names the tool only there, and no level is widened for it.
pub(crate) fn offers_action_tool(
    actions: bool,
    wake: bool,
    omp: bool,
    tier: PermissionLevel,
) -> bool {
    actions && !wake && (!omp || tier == PermissionLevel::Auto)
}

/// Working directory for a Full-tier chat turn (DPES-1105):
/// - Workstream chat: if its linked tasks all belong to one project, that project's folder;
///   otherwise `None` (falls back to the per-turn scratch directory).
/// - Global chat: the configured `home_directory`, if set and present on disk.
/// Missing directories fall back to `None` (scratch) so a removed path never breaks chat.
pub(crate) fn full_turn_working_dir(
    store: &SqliteStore,
    target: &ConversationTarget,
) -> Option<PathBuf> {
    let candidate = match target {
        ConversationTarget::Workstream(workstream_id) => {
            let tasks = store.list_workstream_tasks(workstream_id).ok()?;
            let projects: BTreeSet<&str> = tasks.iter().map(|t| t.project_id.as_str()).collect();
            if projects.len() == 1 {
                projects.into_iter().next().map(PathBuf::from)
            } else {
                None
            }
        }
        ConversationTarget::Global => store
            .orchestrator_settings()
            .ok()
            .and_then(|settings| settings.home_directory)
            .map(PathBuf::from),
    };
    candidate.filter(|path| path.is_dir())
}

/// Resolves and renders user-defined rules (global + relevant project rules + user-written
/// standing directives) for one turn (firstmate cutover step 4).
pub(crate) fn turn_rules(
    store: &SqliteStore,
    target: &ConversationTarget,
) -> Result<Option<String>, orchestrator_store::StoreError> {
    let global = store
        .orchestrator_settings()
        .ok()
        .and_then(|settings| settings.orchestrator_rules);
    let projects: Vec<(String, String)> = match target {
        ConversationTarget::Workstream(workstream_id) => {
            let tasks = store
                .list_workstream_tasks(workstream_id)
                .unwrap_or_default();
            let project_ids: BTreeSet<&str> = tasks.iter().map(|t| t.project_id.as_str()).collect();
            project_ids
                .into_iter()
                .filter_map(|project_id| {
                    store
                        .project_defaults(project_id)
                        .ok()
                        .flatten()
                        .and_then(|defaults| defaults.rules)
                        .map(|rules| {
                            (
                                super::conversation_snapshot::project_label(project_id),
                                rules,
                            )
                        })
                })
                .collect()
        }
        ConversationTarget::Global => Vec::new(),
    };
    // Include user-written standing preferences (shared + local scope) so explicit user
    // directives are always enforced outside APP STATE on every relevant turn, while
    // orchestrator-written preferences remain data in APP STATE. Propagate read errors
    // so a turn never launches silently without standing constraints.
    let mem = store.conversation_memory(target)?;
    let directives: Vec<(String, String)> = mem
        .shared
        .into_iter()
        .chain(mem.local)
        .filter(|entry| entry.written_by == orchestrator_store::MemoryWriter::User)
        .map(|entry| (entry.key, entry.text))
        .collect();
    let project_refs: Vec<(&str, &str)> = projects
        .iter()
        .map(|(label, rules)| (label.as_str(), rules.as_str()))
        .collect();
    let directive_refs: Vec<(&str, &str)> = directives
        .iter()
        .map(|(key, text)| (key.as_str(), text.as_str()))
        .collect();
    Ok(orchestrator_core::rules::render_all(
        global.as_deref(),
        &project_refs,
        &directive_refs,
    ))
}

/// The reply channel for one turn. Cloneable and safe to use from any thread.
#[derive(Clone)]
pub(crate) struct ReplySink {
    shared: Arc<Shared>,
    turn_id: String,
    target: ConversationTarget,
    /// The session negotiated `orchestrator_actions`. Without it a held block is
    /// stripped, never parsed.
    actions: bool,
    /// The level the turn ran at.
    #[allow(dead_code)]
    level: PermissionLevel,
    trigger: TurnTrigger,
    /// Where the turn's snapshot state was read, for the freshness note at its end.
    snapshot_mark: Option<SnapshotMark>,
    mcp_read_calls: Arc<Mutex<Option<Arc<AtomicUsize>>>>,
    /// The launch the turn's agent runs under, as [`launch_key`] names it. A steer reaches the agent
    /// only when it asks for this same launch.
    launch: String,
    /// Holds back an action block as it streams in. Shared by clones, so the
    /// order of output is the order of the lock.
    filter: Arc<Mutex<ReplyFilter>>,
}

/// The turn no longer accepts output; the runtime should stop.
#[derive(Debug)]
pub(crate) struct SinkClosed;

pub(crate) struct ConversationSteerRoute {
    routes: Arc<SteerRoutes>,
    turn_id: String,
    pub(crate) inbox: std::sync::mpsc::Receiver<SteerRequest>,
}

impl Drop for ConversationSteerRoute {
    fn drop(&mut self) {
        self.routes.close(&self.turn_id, &self.inbox);
    }
}

impl ReplySink {
    /// The user side of this turn's exchange, as a later turn is shown it.
    pub(crate) fn user_messages(&self) -> Option<String> {
        let entries = self
            .shared
            .store
            .conversation_history_by_trigger(&self.target, self.trigger, 1)
            .ok()?;
        let messages: Vec<_> = entries
            .iter()
            .filter(|entry| entry.turn_id == self.turn_id && entry.kind == "user_message")
            .map(|entry| entry.body.as_str())
            .collect();
        (!messages.is_empty()).then(|| SqliteStore::joined_user_words(messages))
    }

    /// A route to steer this turn in place, or `None` when it cannot be steered that way: the agent takes
    /// no operator input, or the turn was opened by a wake, whose steer keeps the restart path.
    pub(crate) fn steer_route(&self, agent: &str, accepts: bool) -> Option<ConversationSteerRoute> {
        if !accepts || self.trigger != TurnTrigger::User {
            return None;
        }
        let routes = self.shared.steers.clone();
        let inbox = routes.register_launch(&self.turn_id, agent, true, self.launch.clone());
        if !matches!(routes.attach(&self.turn_id, 0), Ok(true)) {
            routes.forget(&self.turn_id);
            return None;
        }
        Some(ConversationSteerRoute {
            routes,
            turn_id: self.turn_id.clone(),
            inbox,
        })
    }

    /// Ends the reply a steer interrupted. Its tail is shown. A held action block belongs to a reply the
    /// steer superseded, so it is dropped rather than proposed. The reply after the steer starts with a
    /// fresh filter, so its own block is the one that counts (DPES-1358).
    pub(crate) fn end_reply(&self) {
        let end = std::mem::take(&mut *self.filter()).finish();
        if !end.tail.is_empty() {
            let _ = self.append(&end.tail);
        }
    }

    /// Records that the agent of a failed turn reported a provider limit (DPES-1106).
    pub(crate) fn report_provider_limit(&self, agent: &str) {
        self.shared.limits.report(agent, Instant::now());
    }

    /// Append reply text. Fails once the turn is canceled, failed, completed
    /// or too large. Text that may be an action block is held back until the
    /// turn completes (DPES-1105).
    pub(crate) fn delta(&self, text: &str) -> Result<(), SinkClosed> {
        let mut filter = self.filter();
        let shown = filter.push(text);
        if shown.is_empty() {
            return Ok(());
        }
        self.append(&shown)
    }

    /// Appends thinking text, outside the reply budget and the reply filter. Returns
    /// false once thinking can no longer be stored; the turn itself is never affected.
    pub(crate) fn thinking(&self, text: &str) -> bool {
        chunks(text).all(|piece| {
            self.shared
                .store
                .append_thinking_chunk(&self.turn_id, piece)
                .is_ok()
        })
    }

    /// Opens the turn's slot on the activity board.
    pub(crate) fn activity_begin(&self) {
        self.shared.board.begin(&self.turn_id);
    }

    /// Removes the turn's slot. The turn is over, whatever way it ended.
    pub(crate) fn activity_end(&self) {
        self.shared.board.forget(&self.turn_id);
    }

    /// Notes the agent produced an event, and what it is doing now.
    pub(crate) fn phase(&self, phase: Phase) {
        self.shared.board.set_phase(&self.turn_id, phase);
    }

    pub(crate) fn touch(&self) {
        self.shared.board.touch(&self.turn_id);
    }

    /// Marks the turn as one that started a web fetch or search (DPES-1105 part 3b). `Err` when the
    /// mark cannot be stored: the caller fails the turn, since an unmarked web read may act.
    pub(crate) fn mark_web_read(&self) -> Result<(), ()> {
        self.shared
            .store
            .mark_turn_read_web(&self.turn_id)
            .map_err(|_| ())
    }

    /// Stores a tool call that began and shows it as the running tool. Best effort.
    pub(crate) fn tool_started(&self, tool: ToolStart) {
        let _ = self.shared.store.append_tool_started(
            &self.turn_id,
            &tool.id,
            &tool.name,
            &tool.summary,
        );
        self.shared.tool_clock().insert(
            (self.turn_id.clone(), tool.id.clone()),
            (tool.name.clone(), Instant::now()),
        );
        self.shared.board.tool_started(&self.turn_id, tool);
    }

    /// Stores a tool result when its start was stored. Best effort.
    pub(crate) fn tool_finished(&self, end: ToolEnd) {
        let _ =
            self.shared
                .store
                .append_tool_finished(&self.turn_id, &end.id, end.ok, &end.summary);
        self.shared.board.tool_finished(&self.turn_id, &end.id);
        // Only the name, outcome and duration are journaled, and only for a call this run began.
        let started = self
            .shared
            .tool_clock()
            .remove(&(self.turn_id.clone(), end.id.clone()));
        if let Some((name, began)) = started {
            let duration_ms = u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX);
            let outcome = self
                .shared
                .store
                .record_tool_call_outcome(&name, end.ok, duration_ms);
            if let Err(error) = outcome {
                eprintln!(
                    "orchestrator-daemon: cannot record tool call outcome for turn {}: {error}",
                    self.turn_id
                );
            }
        }
    }

    /// Stores already shown text as reply chunks. Held text never reaches here.
    fn append(&self, text: &str) -> Result<(), SinkClosed> {
        for piece in chunks(text) {
            match self.shared.store.append_reply_chunk(&self.turn_id, piece) {
                Ok(_) => {}
                Err(ConversationError::ReplyTooLarge) => {
                    let outcome = TurnOutcome::Failed("reply_too_large".to_owned());
                    if let Some(control) = self.shared.finish(&self.turn_id, &outcome, "") {
                        control.cancel();
                    }
                    return Err(SinkClosed);
                }
                Err(_) => return Err(SinkClosed),
            }
        }
        Ok(())
    }

    /// Records provider-reported usage for this turn. A failure is logged and never
    /// fails or delays the turn. Works after the turn closed, since the tokens were spent.
    pub(crate) fn usage(&self, reports: Vec<UsageReport>) {
        for report in reports {
            let receipt = ConversationUsageReceipt {
                conversation_id: super::wake::scope_of(&self.target),
                turn_id: self.turn_id.clone(),
                trigger: self.trigger,
                receipt_key: report.receipt_key,
                reported_at_ms: unix_now_ms(),
                input_tokens: report.input_tokens,
                cache_read_tokens: report.cache_read_tokens,
                cache_write_tokens: report.cache_write_tokens,
                output_tokens: report.output_tokens,
                reasoning_tokens: report.reasoning_tokens,
                cost: report.cost.map(|cost| (cost.nanos, cost.currency)),
                model: report.model,
            };
            if let Err(error) = self.shared.store.record_conversation_usage(&receipt) {
                eprintln!("orchestrator-daemon: cannot record chat usage: {error}");
            }
        }
    }

    fn filter(&self) -> MutexGuard<'_, ReplyFilter> {
        self.filter
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    /// Ends the turn as completed. The held block, if any, is parsed here and
    /// recorded with the turn; a block that does not pass is rejected, and the
    /// reply text is kept either way. A completion on a turn that is already
    /// terminal records nothing.
    pub(crate) fn complete(&self) {
        let end = std::mem::take(&mut *self.filter()).finish();
        // A failed tail append means the turn is already terminal, or the store
        // is failing; the turn still completes.
        if !end.tail.is_empty() {
            let _ = self.append(&end.tail);
        }
        let mut hits = Vec::new();
        let block = self.block(end.block, &mut hits);
        let made_live_read = self
            .mcp_read_calls
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            .is_some_and(|calls| calls.load(Ordering::Relaxed) > 0);
        self.shared.complete(
            &self.turn_id,
            &self.target,
            block,
            hits,
            self.snapshot_mark.clone(),
            made_live_read,
        );
    }

    pub(crate) fn track_mcp_reads(&self, calls: Arc<AtomicUsize>) {
        *self
            .mcp_read_calls
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(calls);
    }

    /// Decides what the held block, if any, does to the turn. An accepted block has each
    /// `task.propose` checked against the chat envelope: a refused task is stored as a failed card,
    /// never a pending one.
    ///
    /// `hits` gets the depth cap hit of each action a sub-workstream's reply was refused for. They
    /// are recorded only if the reply is stored (`Shared::complete`), so a cancelled turn's
    /// discarded reply leaves none.
    fn block(
        &self,
        held: Option<HeldBlock>,
        hits: &mut Vec<orchestrator_store::WorkstreamCapHit>,
    ) -> TurnBlock {
        let text = match held {
            None => return TurnBlock::None,
            Some(_) if !self.actions => return TurnBlock::Stripped,
            Some(HeldBlock::Overflow) => {
                return TurnBlock::RejectedWithReason(format!(
                    "action_block_overflow: exceeded {MAX_ACTION_BLOCK_BYTES} bytes"
                ))
            }
            Some(HeldBlock::Text(text)) => text,
        };
        let level = match &self.target {
            ConversationTarget::Workstream(id) => Some(self.shared.workstream_level(id)),
            _ => None,
        };
        match parse_proposals(
            &self.shared.store,
            &text,
            block_scope(&self.target, level.as_ref()),
        ) {
            // Each `task.propose` is checked against its own project's envelope as it is
            // now. `resolve_as` checks a task again on approve, because the project's mode
            // or `chat_pr_delivery` may change before the user decides (DPES-1105).
            Ok(block) => TurnBlock::Accepted(self.shared.checked_block(
                &self.target,
                &self.turn_id,
                level.as_ref(),
                block,
                hits,
            )),
            // Some agents end every reply with a block, empty when there is nothing to do.
            Err(BlockError::Empty) => TurnBlock::None,
            Err(error) => {
                TurnBlock::RejectedWithReason(format!("action_block_parse_error: {}", error.code()))
            }
        }
    }

    pub(crate) fn fail(&self, failure: RuntimeFailure) {
        let outcome = TurnOutcome::Failed(failure.code().to_owned());
        self.shared
            .finish(&self.turn_id, &outcome, &failure.detail());
    }

    /// The turn this sink writes to.
    pub(crate) fn turn_id(&self) -> &str {
        &self.turn_id
    }
}

/// The charter of a workstream coordinator, substituting scope and permitted repositories.
fn workstream_charter(store: &SqliteStore, workstream_id: &str) -> String {
    let (label, scope, is_sub, declared) = match store.get_workstream(workstream_id) {
        Ok(ws) => {
            let is_sub = ws.parent_id.is_some();
            let scope = (!ws.summary.trim().is_empty()).then_some(ws.summary);
            (
                format!("{} ({})", ws.title, ws.id),
                scope,
                is_sub,
                ws.repositories,
            )
        }
        // A workstream that cannot be read is told the stricter rule, with nothing declared.
        Err(_) => (workstream_id.to_owned(), None, true, Vec::new()),
    };
    // Only the repositories the workstream declares: a registered one it does not is never named.
    let repositories: Vec<String> = declared
        .iter()
        .map(|id| super::conversation_snapshot::project_label(id))
        .collect();
    orchestrator_core::charter::render_workstream(&label, scope.as_deref(), &repositories, is_sub)
}

#[cfg(test)]
pub(crate) fn workstream_charter_for_test(store: &SqliteStore, workstream_id: &str) -> String {
    workstream_charter(store, workstream_id)
}
fn truncate_to(text: &str, max: usize) -> String {
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

fn chunks(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = text;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let mut end = rest.len().min(MAX_REPLY_CHUNK_BYTES);
        while !rest.is_char_boundary(end) {
            end -= 1;
        }
        let (head, tail) = rest.split_at(end);
        rest = tail;
        Some(head)
    })
}

/// Completed exchanges a runtime is told about: the newest user exchanges and the newest wake
/// exchanges. Each trigger is read in a window of its own, so a run of wake turns never pushes an
/// older user exchange out (DPES-1220).
const MAX_HISTORY_TURNS: usize = 6;
const MAX_WAKE_HISTORY_TURNS: usize = 3;
const MAX_HISTORY_REPLY_BYTES: usize = 4 * 1024;
/// Kept well under the Windows 32,767-character command line, with room for the snapshot, the
/// instructions and an 8 KiB message. Over it, wake exchanges go first.
const MAX_HISTORY_BYTES: usize = 10 * 1024;
/// Turns read per trigger, newest first: more than the exchanges kept, because a turn that
/// failed, was cancelled or said nothing does not count.
const HISTORY_USER_SCAN: usize = 12;
const HISTORY_WAKE_SCAN: usize = 6;

/// A turn's entries as the store returns them, before the turn is judged an exchange.
#[derive(Default)]
struct PendingTurn {
    /// The sequence of the turn's first entry.
    sequence: i64,
    turn_id: String,
    /// The bodies of the turn's user messages, in the order sent: the opening message, then each steer.
    users: Vec<String>,
    /// The id of the turn's opening `user_message` entry, which owns the message's images.
    user_entry: String,
    reply: String,
    completed: bool,
}

/// One completed exchange of a conversation, as a prompt's history carries it.
struct Exchange {
    /// The sequence of the exchange's first entry, which orders the exchanges of both triggers.
    sequence: i64,
    wake: bool,
    turn: HistoryTurn,
}

impl Exchange {
    fn bytes(&self) -> usize {
        self.turn.user.len() + self.turn.reply.len()
    }
}

/// The newest `keep` completed exchanges among `entries`, which hold one trigger's turns oldest
/// first. A turn still running, the current turn and a turn with no reply are not exchanges. A
/// quiet wake turn is not one either, so the next turn is not shown it. `images` counts the images
/// of each message by its entry id. The user side is every message the turn took, joined as the
/// store joins them, so a steer is shown with the message it steered.
fn exchanges(
    entries: &[ConversationEntry],
    images: &HashMap<String, usize>,
    wake: bool,
    current_turn: &str,
    keep: usize,
) -> Vec<Exchange> {
    let mut pending: Vec<PendingTurn> = Vec::new();
    for entry in entries {
        let index = pending
            .iter()
            .position(|turn| turn.turn_id == entry.turn_id);
        let index = index.unwrap_or_else(|| {
            pending.push(PendingTurn {
                sequence: entry.sequence,
                turn_id: entry.turn_id.clone(),
                ..PendingTurn::default()
            });
            pending.len() - 1
        });
        let turn = &mut pending[index];
        match entry.kind.as_str() {
            "user_message" => {
                if turn.users.is_empty() {
                    turn.user_entry.clone_from(&entry.id);
                }
                turn.users.push(entry.body.clone());
            }
            "reply_chunk" => turn.reply.push_str(&entry.body),
            "turn_completed" => turn.completed = true,
            _ => {}
        }
    }
    let mut kept: Vec<Exchange> = pending
        .into_iter()
        .filter_map(|turn| {
            let completed =
                turn.completed && turn.turn_id != current_turn && !turn.reply.is_empty();
            if !completed || turn.users.is_empty() {
                return None;
            }
            if wake && turn.reply.trim() == QUIET_TOKEN {
                return None;
            }
            let user = SqliteStore::joined_user_words(turn.users.iter().map(String::as_str));
            let user = if wake {
                format!("{WAKE_HISTORY_PREFIX}{user}")
            } else {
                user
            };
            Some(Exchange {
                sequence: turn.sequence,
                wake,
                turn: HistoryTurn {
                    user,
                    images: images.get(&turn.user_entry).copied().unwrap_or(0),
                    reply: truncate_to(without_state_note(&turn.reply), MAX_HISTORY_REPLY_BYTES),
                },
            })
        })
        .collect();
    let surplus = kept.len().saturating_sub(keep);
    kept.drain(..surplus);
    kept
}

/// Starts, tracks and cancels turns for both conversation scopes. Cloning shares the
/// running-turn registry, so the wake service drives the same turns the API does.
#[derive(Clone)]
pub(crate) struct ConversationService {
    shared: Arc<Shared>,
    runtime: Arc<dyn ConversationRuntime>,
    workstreams: Arc<dyn WorkstreamDirectory>,
    /// Whether the daemon has any pin at all. Without one no agent may answer.
    /// Which versions are verified is decided by the runtime, not here.
    pinned: bool,
}

impl ConversationService {
    pub(crate) fn new(
        store: Arc<SqliteStore>,
        project_roots: Arc<dyn ProjectRoots>,
        runtime: Arc<dyn ConversationRuntime>,
        workstreams: Arc<dyn WorkstreamDirectory>,
        pinned: bool,
        load: Arc<LoadHandle>,
        limits: Arc<ProviderLimits>,
    ) -> Self {
        let shared = Arc::new(Shared {
            store,
            project_roots,
            load,
            limits,
            question_revisions: Mutex::new(()),
            controls: Mutex::new(HashMap::new()),
            steers: Arc::default(),
            completed: Mutex::new(Vec::new()),
            on_completed: OnceLock::new(),
            on_drain: OnceLock::new(),
            on_in_turn_card: OnceLock::new(),
            board: Arc::default(),
            tool_clock: Mutex::default(),
            split_nudges: SplitNudges::default(),
            cloud_dispatch_hold: OnceLock::new(),
        });
        let service = Self {
            shared: shared.clone(),
            runtime,
            workstreams,
            pinned,
        };
        let drain_service = service.clone();
        let _ = shared.on_drain.set(Box::new(move |target| {
            let service = drain_service.clone();
            let _ = std::thread::Builder::new()
                .name("conversation-queue-drain".into())
                .spawn(move || {
                    service.drain_next_queued(&target);
                });
        }));
        service
    }

    /// Shares the daemon's cloud dispatch hold with MCP `task_detail`.
    pub(crate) fn with_cloud_dispatch_hold(
        self,
        hold: Arc<crate::executor::CloudDispatchHold>,
    ) -> Self {
        let _ = self.shared.cloud_dispatch_hold.set(hold);
        self
    }

    /// The live activity of running turns; the executor's sessions share it.
    pub(crate) fn board(&self) -> Arc<ActivityBoard> {
        self.shared.board.clone()
    }

    /// Fail turns a previous process left running. Call once at startup,
    /// before any request is served. The daemon owns this: a turn left open
    /// can never complete. A runtime child can outlive a killed daemon; the
    /// runtime reaps those at startup (see `api_conversation_orphans`).
    pub(crate) fn recover(&self) -> Result<(), String> {
        self.shared
            .store
            .interrupt_open_conversation_turns()
            .map(|_| ())
            .map_err(|_| "cannot recover conversations".to_owned())
    }

    pub(crate) fn lock_question_revisions(&self) -> MutexGuard<'_, ()> {
        self.shared
            .question_revisions
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    /// A decision can reach global chat or an existing, non-archived workstream.
    pub(crate) fn question_revision_target(
        &self,
        question: &DecisionQuestion,
    ) -> Result<Option<ConversationTarget>, RpcError> {
        if question.task_id.is_some() {
            return Ok(None);
        }
        let target = question.scope.as_deref().and_then(super::wake::target_of);
        if let Some(ConversationTarget::Workstream(id)) = &target {
            match self.shared.store.get_workstream(id) {
                Ok(workstream) if workstream.state != WorkstreamState::Archived => {}
                Ok(_) | Err(WorkstreamStoreError::NotFound { .. }) => return Ok(None),
                Err(error) => return Err(super::internal("decisions", &error)),
            }
        }
        Ok(target)
    }

    /// Queue processing and user revisions share this lock with history clearing so a superseded
    /// answer or pre-clear message cannot start a new turn after the corresponding user action.
    pub(crate) fn deliver_question_revisions(&self) {
        self.deliver_question_revisions_scoped(None);
    }

    /// Delivers pending revisions for a single conversation so an interactive `decisions.*` RPC
    /// never waits on cold probes for unrelated conversations.
    pub(crate) fn deliver_question_revisions_for(&self, target: &ConversationTarget) {
        self.deliver_question_revisions_scoped(Some(target));
    }

    fn deliver_question_revisions_scoped(&self, only_target: Option<&ConversationTarget>) {
        const PAGE_SIZE: u32 = 50;
        let store = &self.shared.store;
        if !self.runtime.has_turn_capacity() {
            return;
        }
        // Collect targets in the store's idle-first order outside the revision lock so cold CLI
        // probes never hold a writer lock and idle conversations are always served first.
        let targets: Vec<ConversationTarget> = match only_target {
            Some(target) => vec![target.clone()],
            None => {
                let mut targets = Vec::new();
                let mut cursor = (false, 0i64);
                loop {
                    let (next, page) = match store.pending_conversation_question_revisions_page(
                        None,
                        cursor.0,
                        cursor.1,
                        PAGE_SIZE,
                    ) {
                        Ok(result) => result,
                        Err(error) => {
                            super::internal("decisions", &error);
                            return;
                        }
                    };
                    let count = page.len();
                    for question in &page {
                        let Ok(Some(target)) = self.question_revision_target(question) else {
                            continue;
                        };
                        if !targets.contains(&target) {
                            targets.push(target);
                        }
                    }
                    match next {
                        Some(next) if count == PAGE_SIZE as usize => cursor = next,
                        _ => break,
                    }
                }
                targets
            }
        };
        let mut failed_choices = Vec::new();
        for target in targets {
            if !self.runtime.has_turn_capacity() {
                return;
            }
            let Ok((prepared_choice, _)) = self.wake_composer_selection(&target) else {
                continue;
            };
            if failed_choices.contains(&prepared_choice) {
                continue;
            }
            if self.prepare(prepared_choice.as_ref()).is_err() {
                failed_choices.push(prepared_choice);
                continue;
            }
            let subject_id = super::wake::scope_of(&target);
            let _delivery = self.lock_question_revisions();
            let (choice, mode) = match self.wake_composer_selection(&target) {
                Ok(selection) => selection,
                Err(error) => {
                    super::internal("decisions", &error);
                    continue;
                }
            };
            if choice != prepared_choice
                || self.pin_failure(choice.as_ref()).is_some()
                || self.selection_unavailable(choice.as_ref(), &mode).is_some()
            {
                continue;
            }
            let mut cursor = (false, 0i64);
            'target_pages: loop {
                let (next, revisions) = match store.pending_conversation_question_revisions_page(
                    Some(&subject_id),
                    cursor.0,
                    cursor.1,
                    PAGE_SIZE,
                ) {
                    Ok(result) => result,
                    Err(error) => {
                        super::internal("decisions", &error);
                        return;
                    }
                };
                let count = revisions.len();
                for question in revisions {
                    if !self.runtime.has_turn_capacity() {
                        return;
                    }
                    let Some(record_id) = question.revision_record_id else {
                        continue;
                    };
                    let title = &question.question;
                    let allow_actions = question.closing.is_some();
                    let text = match question.closing {
                        Some(closing) if closing.amended => {
                            format!("Amended decision for \"{title}\": {}", closing.text)
                        }
                        Some(closing) => format!(
                            "Decision for \"{title}\": {}\nUse this answer instead of any earlier answer to this question.",
                            closing.text
                        ),
                        None => format!(
                            "The person retracted their decision for \"{title}\". Do not act on the earlier answer. \
                             The question is open again in Review. Actions already taken are not undone."
                        ),
                    };
                    let mut end = text.len().min(MAX_CONVERSATION_MESSAGE_BYTES);
                    while !text.is_char_boundary(end) {
                        end -= 1;
                    }
                    match self.start_question_revision(
                        &target,
                        record_id,
                        &text[..end],
                        choice.as_ref(),
                        mode.clone(),
                        allow_actions,
                    ) {
                        Ok(()) => {}
                        Err(ConversationError::TurnRunning { .. }) => break 'target_pages,
                        Err(error) => {
                            super::internal("decisions", &error);
                        }
                    }
                }
                match next {
                    Some(next) if count == PAGE_SIZE as usize => cursor = next,
                    _ => break,
                }
            }
        }
    }

    fn start_question_revision(
        &self,
        target: &ConversationTarget,
        record_id: i64,
        text: &str,
        choice: Option<&Choice>,
        mode: ModeRequest,
        allow_actions: bool,
    ) -> Result<(), ConversationError> {
        for attempt in 0u64.. {
            let attempt_key = if attempt == 0 {
                format!("question-revision:{record_id}")
            } else {
                format!("question-revision:{record_id}:{attempt}")
            };
            let turn_id = super::idempotency::stable_id("conversation-turn", &attempt_key);
            match self.shared.store.conversation_turn(&turn_id)? {
                None => {
                    self.start_as(
                        target,
                        &turn_id,
                        text,
                        choice,
                        mode,
                        allow_actions,
                        None,
                        None,
                        false,
                        Vec::new(),
                        Vec::new(),
                        Some(record_id),
                    )?;
                    break;
                }
                Some(turn) if turn.detail.as_deref() == Some(REVISION_NOT_LAUNCHED) => continue,
                Some(turn) if turn.state == TurnState::Completed => {
                    // The runtime completed, but the outbox acknowledgement may have failed.
                    self.ack_question_revision(record_id);
                    break;
                }
                Some(turn) => {
                    if turn.state != TurnState::Running {
                        super::internal("decisions", &"cannot confirm revision launch; still pending");
                    }
                    break;
                }
            }
        }
        Ok(())
    }

    fn ack_question_revision(&self, record_id: i64) {
        if let Err(error) = self
            .shared
            .store
            .mark_conversation_question_revision_delivered(record_id)
        {
            super::internal("decisions", &error);
        }
    }

    /// Takes the turns queued for the autonomy pass, oldest first (DPES-1108 phase 5).
    pub(crate) fn take_completed_turns(&self) -> Vec<CompletedTurn> {
        std::mem::take(
            &mut *self
                .shared
                .completed
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
        )
    }

    /// Sets what a completed turn with proposals calls, once. A second call is ignored. Every
    /// clone of the service shares it, the wake service's included.
    pub(crate) fn on_turn_completed(&self, notify: Box<dyn Fn() + Send + Sync>) {
        let _ = self.shared.on_completed.set(notify);
    }

    /// Sets what an in-turn card calls, once: the daemon's autonomy pass for that card. A second
    /// call is ignored.
    pub(crate) fn on_in_turn_card(&self, run: Box<dyn Fn(&str, &str) + Send + Sync>) {
        let _ = self.shared.on_in_turn_card.set(run);
    }

    /// The handle a turn offered `propose_action` calls to propose its actions (DPES-1360).
    pub(crate) fn action_proposals(&self) -> Arc<dyn ActionProposals> {
        self.shared.clone()
    }

    /// Registers `control` as the running turn's control, as a launch does, so a test can answer the
    /// sync requests of that turn's in-turn proposals (DPES-1360).
    #[cfg(test)]
    pub(crate) fn register_turn_control_for_tests(
        &self,
        turn_id: &str,
        control: Box<dyn TurnControl>,
    ) {
        self.shared.controls().insert(turn_id.to_owned(), control);
    }

    /// See [`ConversationRuntime::prepare`].
    pub(crate) fn prepare(&self, choice: Option<&Choice>) -> Result<(), RpcError> {
        self.runtime.prepare(choice)
    }

    /// See [`ConversationRuntime::shutdown`]. Every running turn is cancelled first, so its
    /// agent is ended before the runtime sweeps what it started.
    pub(crate) fn shutdown(&self) {
        for control in self.shared.controls().values() {
            control.cancel();
        }
        self.runtime.shutdown();
    }

    /// See [`ConversationRuntime::drop_session`].
    pub(crate) fn drop_session(&self, target: &ConversationTarget) {
        self.runtime.drop_session(target);
    }

    /// See [`ConversationRuntime::flush_usage`].
    pub(crate) fn flush_usage(&self, target: &ConversationTarget) {
        self.runtime.flush_usage(target);
    }

    /// See [`ConversationRuntime::has_active_turns`].
    pub(crate) fn has_active_turns(&self) -> bool {
        self.runtime.has_active_turns()
    }

    /// See [`ConversationRuntime::settings_changed`]. Called after the daemon's settings are
    /// saved, so the configured default agent is read again on the next selection.
    pub(crate) fn settings_changed(&self) {
        self.runtime.settings_changed();
    }

    /// Whether a turn that recorded `identity` ran a verified version. Read when a
    /// turn is shown, so the desktop can warn about an unverified one (DPES-1106).
    pub(crate) fn verified(&self, identity: &RuntimeIdentity) -> bool {
        self.runtime.verified(identity)
    }

    pub(crate) fn require_target(&self, target: &ConversationTarget) -> Result<(), RpcError> {
        match target {
            ConversationTarget::Global => Ok(()),
            ConversationTarget::Workstream(id) => {
                if self.workstreams.exists(id)? {
                    Ok(())
                } else {
                    Err(RpcError::NotFound)
                }
            }
        }
    }

    /// Persist a message and hand it to the runtime. A runtime that cannot
    /// answer fails the turn, not the call: the message stays in the transcript.
    /// A mode the agent refuses fails the turn with its code and no agent runs.
    /// The mode is recorded on the turn only once the agent has started, so a
    /// turn that never launched records none. `actions` is the session's
    /// negotiated `orchestrator_actions`; it counts only at `Restricted`
    /// (`turn_actions`).
    ///
    /// A user message that meets a running wake turn cancels that turn first, so the
    /// user's turn always wins (DPES-1105). Any other running turn still refuses it.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start(
        &self,
        target: &ConversationTarget,
        turn_id: &str,
        text: &str,
        choice: Option<&Choice>,
        mode: ModeRequest,
        negotiated: bool,
        images: Vec<ImageInput>,
        files: Vec<FileInput>,
    ) -> Result<BegunTurn, ConversationError> {
        self.start_as(
            target, turn_id, text, choice, mode, negotiated, None, None, false, images, files, None,
        )
    }

    /// The support pre-check of a message with attachments (J2-01 images, and files). It reads only: a send runs
    /// it under the gate before the idempotency key is claimed, and `start_as` runs it again before the turn is
    /// written. A mode the agent refuses, or a selection that is not ready, is left to the turn to fail with its own
    /// code; no agent runs in either case.
    pub(crate) fn check_attachments(
        &self,
        target: &ConversationTarget,
        choice: Option<&Choice>,
        mode: &ModeRequest,
        images: bool,
        files: bool,
    ) -> Result<(), ConversationError> {
        let Ok(resolved) = self.runtime.permission(choice, mode) else {
            return Ok(());
        };
        // A runtime that resolves no mode runs at the default tier, as `launch` does.
        let tier = resolved.map_or(PermissionLevel::Restricted, |resolved| resolved.tier);
        if files && !self.runtime.files_readable(choice, tier) {
            return Err(ConversationError::FilesUnsupported {
                agent: self.runtime.identity(choice).name,
            });
        }
        if !images {
            return Ok(());
        }
        match self.runtime.images_refusal(
            target,
            choice,
            tier,
            self.mcp_offered(false, false),
            files,
        ) {
            None => Ok(()),
            Some(reason) => Err(ConversationError::ImagesUnsupported {
                agent: self.runtime.identity(choice).name,
                detail: reason.to_owned(),
            }),
        }
    }

    /// The copies of a message's images the store keeps: each one's declared type and its bytes.
    fn new_attachments(images: &[ImageInput]) -> Vec<NewAttachment> {
        images
            .iter()
            .map(|image| NewAttachment {
                mime_type: image.mime_type.clone(),
                bytes: image.data.clone(),
            })
            .collect()
    }

    /// Starts a wake turn at the conversation's composer selection (`wake_composer_selection`),
    /// with actions allowed. A session route joins the conversation's live session when this
    /// runtime keeps one for the selected agent; otherwise the turn runs one-shot. A turn that
    /// reads agent text (`evidence`) runs one-shot at Restricted with the default agent. A block
    /// becomes pending proposals; the autonomy pass runs on its own only those that act on
    /// existing work (retry, message, ask), because a wake turn has no user words to cite, and
    /// the rest wait for the user (DPES-1108 phase 5). `turn_id` is stable per batch, so a second
    /// call returns the stored turn (`created == false`). A turn already running in the
    /// conversation is an error, never cancelled: a wake never takes a turn from the user.
    #[cfg(test)]
    pub(crate) fn start_wake(
        &self,
        target: &ConversationTarget,
        turn_id: &str,
        brief: &WakeBrief,
        evidence: Option<&Evidence>,
        route: WakeRoute,
    ) -> Result<BegunTurn, ConversationError> {
        let (choice, mode) = self.wake_composer_selection(target).map_err(|_| {
            ConversationError::InvalidInput("stored composer selection is unreadable")
        })?;
        self.start_wake_with(
            target,
            turn_id,
            brief,
            evidence,
            route,
            choice.as_ref(),
            mode,
        )
    }

    /// Starts a wake turn with an already-resolved and prepared `(choice, mode)` so a concurrent
    /// dropdown change between `prepare` and launch cannot run a different selection.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start_wake_with(
        &self,
        target: &ConversationTarget,
        turn_id: &str,
        brief: &WakeBrief,
        evidence: Option<&Evidence>,
        route: WakeRoute,
        choice: Option<&Choice>,
        mode: ModeRequest,
    ) -> Result<BegunTurn, ConversationError> {
        let text = brief.opening_text();
        let routed = match route {
            WakeRoute::OneShot => false,
            WakeRoute::Session => self.runtime.session_available(choice),
        };
        // A one-shot turn takes the wake tier. A session turn keeps the composer's effort:
        // a lower one is another session key, and it would replace the user's live session.
        let wake = if !routed || evidence.is_some() {
            self.wake_choice(choice, &mode)
        } else {
            None
        };
        self.start_as(
            target,
            turn_id,
            &text,
            wake.as_ref().or(choice),
            mode,
            true,
            Some(brief),
            evidence,
            routed,
            Vec::new(),
            Vec::new(),
            None,
        )
    }

    /// The choice a one-shot wake runs at: the composer's, with its effort lowered to the tier.
    /// The runtime keeps one selection per choice, so the lowered choice is prepared like the
    /// composer's. When it does not prepare or run, the composer's choice, already prepared, runs.
    fn wake_choice(&self, choice: Option<&Choice>, mode: &ModeRequest) -> Option<Choice> {
        let lowered = self.lowered_choice(choice)?;
        let ready = self.prepare(Some(&lowered)).is_ok()
            && self.selection_unavailable(Some(&lowered), mode).is_none();
        ready.then_some(lowered)
    }

    /// The composer's choice with its effort lowered to the wake tier, when the agent's catalog
    /// offers a lower level for the model. With no composer choice, the configured default is
    /// lowered only while it is the agent that answers. A composer with no effort keeps the
    /// model's default, when the catalog reports one.
    fn lowered_choice(&self, choice: Option<&Choice>) -> Option<Choice> {
        let choice = match choice {
            Some(choice) => choice.clone(),
            None => {
                let default = self.runtime.global_default()?;
                if self.runtime.identity(None).name != default.agent {
                    return None;
                }
                Choice {
                    agent: default.agent,
                    model: default.selection.model,
                    effort: default.selection.effort,
                }
            }
        };
        let catalog = self
            .runtime
            .last_known_catalogs()
            .into_iter()
            .find(|catalog| catalog.agent == choice.agent)?;
        let option = choice.model.as_deref().and_then(|model| {
            catalog
                .models
                .items
                .iter()
                .find(|option| option.id == model)
        });
        let levels = match option {
            Some(option) if !option.efforts.is_empty() => option.efforts.clone(),
            _ => catalog.efforts.items.clone(),
        };
        let composer = choice
            .effort
            .clone()
            .or_else(|| option.and_then(|option| option.default_effort.clone()))?;
        let effort = wake_effort(&levels, &composer, wake_effort_tier())?;
        Some(Choice {
            effort: Some(effort),
            ..choice
        })
    }

    /// The agent, model and effort, and the mode, a wake of `target` runs at: the conversation's
    /// stored composer selection. Only when no row is stored (`Ok(None)`) does it fall back to the
    /// level of the newest user message, then Restricted. A store read or decode failure returns
    /// `Err` rather than silently falling back to a potentially higher historical level.
    fn stored_composer_selection(
        &self,
        target: &ConversationTarget,
    ) -> Result<(Option<Choice>, ModeRequest), String> {
        let store = &self.shared.store;
        match store.composer_selection(target) {
            Ok(Some(row)) => {
                let choice = row
                    .selection_json
                    .as_deref()
                    .map(serde_json::from_str::<Choice>)
                    .transpose()
                    .map_err(|_| "stored composer agent selection could not be read".to_owned())?;
                let mode = decode_mode_request(&row.mode_json)
                    .ok_or_else(|| "stored composer mode could not be read".to_owned())?;
                return Ok((choice, mode));
            }
            Ok(None) => {}
            Err(_) => {
                return Err("stored composer selection could not be read from the store".to_owned());
            }
        }
        let level = store
            .conversation_history_by_trigger(target, TurnTrigger::User, 1)
            .ok()
            .and_then(|entries| {
                let turn_id = entries
                    .iter()
                    .rev()
                    .find(|entry| entry.kind == "user_message")?
                    .turn_id
                    .clone();
                store.conversation_turn(&turn_id).ok()??.permission_level
            });
        Ok((
            None,
            ModeRequest::Legacy(level.unwrap_or(PermissionLevel::Restricted)),
        ))
    }

    /// The agent, model and effort, and the mode, a wake of `target` runs at: the stored composer
    /// selection, or the sub-orchestrator choice when it names none (DPES-1106).
    pub(crate) fn wake_composer_selection(
        &self,
        target: &ConversationTarget,
    ) -> Result<(Option<Choice>, ModeRequest), String> {
        let (choice, mode) = self.stored_composer_selection(target)?;
        let choice = self
            .turn_choice(target, choice)
            .map_err(|_| "the sub-orchestrator selection could not be read".to_owned())?;
        Ok((choice, mode))
    }

    /// The choice a turn of `target` runs with. A choice the message or composer names stands. A
    /// workstream turn that names none runs its sub-orchestrator choice. The Global
    /// orchestrator, and a sub-orchestrator with no choice of its own, run the Global default.
    pub(crate) fn turn_choice(
        &self,
        target: &ConversationTarget,
        choice: Option<Choice>,
    ) -> Result<Option<Choice>, ConversationError> {
        if choice.is_some() || matches!(target, ConversationTarget::Global) {
            return Ok(choice);
        }
        let defaults = self
            .shared
            .store
            .orchestrator_settings()
            .map_err(ConversationError::Store)?
            .dispatch_defaults;
        let global = self.global_default();
        let Some(picked) = role_choices::sub_orchestrator_choice(
            &defaults,
            global.as_ref(),
            &self.shared.limits,
            Instant::now(),
        ) else {
            return Ok(None);
        };
        let primary = defaults
            .sub_orchestrator
            .primary
            .as_ref()
            .map(|primary| primary.agent.as_str())
            .or(defaults.default_agent.as_deref());
        if let Some(from) = primary.filter(|from| *from != picked.agent) {
            eprintln!(
                "orchestrator-daemon: sub-orchestrator turn runs on backup {} while {} is out of usage",
                log_safe(&picked.agent),
                log_safe(from)
            );
        }
        Ok(Some(Choice {
            agent: picked.agent,
            model: picked.selection.model,
            effort: picked.selection.effort,
        }))
    }

    /// The agent and selection the Global default runs first, when it is readable (DPES-1106).
    pub(crate) fn global_default(&self) -> Option<orchestrator_store::AgentChoice> {
        self.runtime.global_default()
    }

    /// Stores the composer selection of `target`: the agent, model and effort (`None` for the
    /// default agent) and the mode a wake of the conversation runs at.
    pub(crate) fn set_composer(
        &self,
        target: &ConversationTarget,
        choice: Option<&Choice>,
        mode: &ModeRequest,
    ) -> Result<(), ConversationError> {
        let selection_json = choice
            .map(serde_json::to_string)
            .transpose()
            .map_err(|_| ConversationError::InvalidInput("selection"))?;
        let mode_json = encode_mode_request(mode)?;
        self.shared
            .store
            .set_composer_selection(target, selection_json.as_deref(), &mode_json)?;
        Ok(())
    }

    /// Why the prepared `(choice, mode)` cannot run a wake turn, or `None` when it can.
    pub(crate) fn selection_unavailable(
        &self,
        choice: Option<&Choice>,
        mode: &ModeRequest,
    ) -> Option<String> {
        const MISSING: &str = "the selected agent is not available. Install or sign in to it, or \
            choose another agent for this conversation.";
        if self.runtime.identity(choice).name == UNAVAILABLE_RUNTIME_NAME {
            return Some(MISSING.to_owned());
        }
        match self.runtime.permission(choice, mode) {
            Ok(Some(_)) => None,
            Ok(None) => Some(MISSING.to_owned()),
            Err(failure) => Some(format!(
                "the selected agent cannot run this turn ({})",
                failure.code()
            )),
        }
    }

    /// The runtime name that would answer a turn for `choice`.
    pub(crate) fn runtime_name(&self, choice: Option<&Choice>) -> String {
        self.runtime.identity(choice).name
    }

    /// Starts the turn of a user's relay of a scout report (DPES-1105 phase 4a): Restricted
    /// always, on the target's inherited choice (`turn_choice`), so
    /// the turn can only propose. `block` is the report inside its delimiters, handed to this
    /// one turn as data in its context; the stored opening text is `text`, written by the
    /// daemon, never the report. The turn is marked as one that read a report, so a proposal
    /// it makes says so. `turn_id` is stable per request, so a second call returns the stored
    /// turn (`created == false`). Like a user message it cancels a running wake turn.
    pub(crate) fn start_relay(
        &self,
        target: &ConversationTarget,
        turn_id: &str,
        text: &str,
        block: &str,
        negotiated: bool,
    ) -> Result<BegunTurn, ConversationError> {
        let evidence = Evidence {
            block: block.to_owned(),
            is_report: true,
        };
        self.start_as(
            target,
            turn_id,
            text,
            None,
            ModeRequest::Legacy(PermissionLevel::Restricted),
            negotiated,
            None,
            Some(&evidence),
            false,
            Vec::new(),
            Vec::new(),
            None,
        )
    }

    /// The one start path. A `wake` brief makes the turn a wake turn and keeps the caller's
    /// composer selection and mode. A user relay of agent text (`evidence.is_some() && wake.is_none()`)
    /// forces Restricted and takes the target's inherited choice in place of the caller's. Any turn
    /// with evidence runs one-shot outside the conversation's live session.
    #[allow(clippy::too_many_arguments)]
    fn start_as(
        &self,
        target: &ConversationTarget,
        turn_id: &str,
        text: &str,
        choice: Option<&Choice>,
        mode: ModeRequest,
        negotiated: bool,
        wake: Option<&WakeBrief>,
        evidence: Option<&Evidence>,
        routed: bool,
        images: Vec<ImageInput>,
        files: Vec<FileInput>,
        mut question_revision: Option<i64>,
    ) -> Result<BegunTurn, ConversationError> {
        // A user relay of agent text runs at Restricted on the target's inherited choice, never the
        // caller's. A wake turn always runs at the conversation's composer selection and mode, even
        // when its input includes agent text, though evidence still keeps the turn one-shot rather
        // than in a live session.
        let routed = routed && evidence.is_none();
        let force_restricted = evidence.is_some() && wake.is_none();
        let mode = if force_restricted {
            ModeRequest::Legacy(PermissionLevel::Restricted)
        } else {
            mode
        };
        let relayed;
        let choice = if force_restricted {
            relayed = self.turn_choice(target, None)?;
            relayed.as_ref()
        } else {
            choice
        };
        let trigger = wake.map_or(TurnTrigger::User, |_| TurnTrigger::Wake);
        let identity = self.runtime.identity(choice);
        let store = &self.shared.store;
        let resolved = self.runtime.permission(choice, &mode);
        // Only a turn that launches can carry actions, and only a resolved mode launches.
        let actions = match &resolved {
            Ok(Some(resolved)) => turn_actions(negotiated, resolved.tier),
            _ => false,
        };
        let record = match &resolved {
            Ok(Some(resolved)) => Some(TurnPermission {
                level: resolved.tier,
                profile: resolved.profile.clone(),
            }),
            _ => None,
        };
        // The support pre-check runs before anything is written, so a refused message leaves no turn.
        if !images.is_empty() || !files.is_empty() {
            self.check_attachments(target, choice, &mode, !images.is_empty(), !files.is_empty())?;
        }
        let begin = |attachments: Vec<NewAttachment>| {
            store.begin_conversation_turn_as(
                target,
                turn_id,
                text,
                &identity.name,
                &identity.version,
                trigger,
                attachments,
            )
        };
        let begun = match begin(Self::new_attachments(&images)) {
            Err(ConversationError::TurnRunning { turn_id: running })
                if trigger == TurnTrigger::User =>
            {
                if !self.cancel_wake_turn(target, Some(&running))? {
                    return Err(ConversationError::TurnRunning { turn_id: running });
                }
                begin(Self::new_attachments(&images))?
            }
            other => other?,
        };
        if !begun.created {
            return Ok(begun);
        }
        // The mark comes before the launch, so a proposal of this turn always says it read a
        // report. A turn that cannot be marked never launches. A candidate's summary is not a
        // report, so its turn is not marked. Attached files are third-party content, so their turn
        // takes the web read's mark too: it may not act on its own.
        let reads_report = evidence.is_some_and(|evidence| evidence.is_report);
        let unmarked = (reads_report && store.mark_turn_read_report(turn_id).is_err())
            || (!files.is_empty() && store.mark_turn_read_web(turn_id).is_err());
        let block = evidence.map(|evidence| evidence.block.as_str());
        let failure = match resolved {
            _ if unmarked => Some(RuntimeFailure::Failed),
            Err(failure) => Some(failure),
            // A proposal the agent makes at once must find the turn's authority (DPES-1360).
            _ if record.is_some_and(|permission| {
                store.record_conversation_turn_permission(turn_id, permission).is_err()
            }) => Some(RuntimeFailure::Failed),
            Ok(launched) => self.launch(
                &identity, choice, launched, target, turn_id, text, actions, wake, block,
                routed, images, files, &mut question_revision,
            ),
        };
        if let Some(failure) = failure {
            let detail = if question_revision.is_some() {
                REVISION_NOT_LAUNCHED.to_owned()
            } else {
                failure.detail()
            };
            store.finish_conversation_turn_with_detail(
                turn_id,
                &TurnOutcome::Failed(failure.code().to_owned()),
                &detail,
            )?;
        }
        let turn = store
            .conversation_turn(turn_id)?
            .ok_or(ConversationError::TurnNotFound)?;
        Ok(BegunTurn { turn, ..begun })
    }

    /// Cancels the running turn of `target` when it is a wake turn (`only` names the turn
    /// the caller saw, when it knows one). Returns true when nothing is left running that
    /// blocks the caller: no turn, or a wake turn this call closed. A running user turn is
    /// left alone and gives false.
    pub(crate) fn cancel_wake_turn(
        &self,
        target: &ConversationTarget,
        only: Option<&str>,
    ) -> Result<bool, ConversationError> {
        let Some(turn) = self.shared.store.running_conversation_turn(target)? else {
            return Ok(true);
        };
        if turn.trigger != TurnTrigger::Wake || only.is_some_and(|id| id != turn.id) {
            return Ok(false);
        }
        self.cancel(target, &turn.id)?;
        Ok(true)
    }

    /// Start the runtime for a begun turn. A failure code means the turn must
    /// be closed as failed; a store error while registering the control is one
    /// too, so no turn is left running with nothing to finish it.
    #[allow(clippy::too_many_arguments)]
    fn launch(
        &self,
        identity: &RuntimeIdentity,
        choice: Option<&Choice>,
        mode: Option<ResolvedMode>,
        target: &ConversationTarget,
        turn_id: &str,
        text: &str,
        actions: bool,
        wake: Option<&WakeBrief>,
        relay: Option<&str>,
        routed: bool,
        images: Vec<ImageInput>,
        files: Vec<FileInput>,
        question_revision: &mut Option<i64>,
    ) -> Option<RuntimeFailure> {
        if let Some(failure) = self.pin_failure(choice) {
            return Some(failure);
        }
        // Without a mode no agent runs, so the tier below only shapes the turn's record.
        let tier = mode
            .as_ref()
            .map_or(PermissionLevel::Restricted, |mode| mode.tier);
        let Ok(rules) = turn_rules(&self.shared.store, target) else {
            return Some(RuntimeFailure::Failed);
        };
        let omp = choice.is_some_and(|choice| choice.agent == OMP) || identity.name == OMP;
        let propose = offers_action_tool(actions, wake.is_some(), omp, tier);
        let mcp = self.mcp_view(turn_id, wake.is_some(), relay.is_some(), propose);
        let snapshot_mark = SnapshotMark::read(&self.shared.store);
        let snapshot = build_turn_snapshot(
            &self.shared.store,
            self.shared.project_roots.as_ref(),
            target,
            actions,
            &self.shared.load.read(Instant::now()),
            &self.runtime.last_known_catalogs(),
            choice,
            &self.shared.split_nudges,
            turn_id,
            choice.is_some_and(|choice| choice.agent == OMP) || identity.name == OMP,
            false,
            wake.map(|brief| brief.routed_request_ids.as_slice()),
        );
        if wake.is_some_and(|brief| {
            !wake_requests_visible(
                &self.shared.store,
                target,
                &brief.routed_request_ids,
                &snapshot,
            )
        }) {
            return Some(RuntimeFailure::Failed);
        }
        let context_with_mcp = (mcp.is_some()
            && tier != PermissionLevel::Full
            && (choice.is_some_and(|choice| choice.agent == OMP) || identity.name == OMP))
            .then(|| {
                build_turn_snapshot(
                    &self.shared.store,
                    self.shared.project_roots.as_ref(),
                    target,
                    actions,
                    &self.shared.load.read(Instant::now()),
                    &self.runtime.last_known_catalogs(),
                    choice,
                    &self.shared.split_nudges,
                    turn_id,
                    true,
                    true,
                    wake.map(|brief| brief.routed_request_ids.as_slice()),
                )
            });
        let launch = launch_key(identity, choice, mode.as_ref());
        let request = TurnRequest {
            target: target.clone(),
            text: text.to_owned(),
            identity: identity.clone(),
            choice: choice.cloned(),
            mode,
            history: self.history(target, turn_id),
            context: Some({
                // A turn nobody asked for sees no path or token a task title may hold.
                let snapshot = if wake.is_some() {
                    redact_snapshot(&snapshot)
                } else {
                    snapshot
                };
                // The relayed report follows the snapshot, inside its own delimiters.
                match relay {
                    Some(block) => format!("{snapshot}\n\n{block}"),
                    None => snapshot,
                }
            }),
            context_with_mcp,
            actions,
            wake: wake.cloned(),
            mcp,
            charter: match target {
                ConversationTarget::Workstream(id) => {
                    Some(workstream_charter(&self.shared.store, id))
                }
                ConversationTarget::Global => None,
            },
            rules,
            // A wake turn's text is the app's, never the user's, so it invokes nothing.
            skill: wake
                .is_none()
                .then(|| {
                    let project = full_turn_working_dir(&self.shared.store, target);
                    invocation(&skill_roots(project.as_deref()), text)
                })
                .flatten(),
            working_dir: (tier == PermissionLevel::Full)
                .then(|| full_turn_working_dir(&self.shared.store, target))
                .flatten(),
            wake_routed: routed,
            images,
            files,
            files_dir: None,
        };
        let sink = ReplySink {
            shared: self.shared.clone(),
            turn_id: turn_id.to_owned(),
            target: target.clone(),
            actions,
            level: tier,
            trigger: wake.map_or(TurnTrigger::User, |_| TurnTrigger::Wake),
            snapshot_mark,
            mcp_read_calls: Arc::new(Mutex::new(None)),
            launch,
            filter: Arc::new(Mutex::new(ReplyFilter::default())),
        };
        match self.runtime.start_turn(request, sink) {
            Ok(control) => {
                if let Some(record_id) = question_revision.take() {
                    self.ack_question_revision(record_id);
                }
                self.register(turn_id, control)
                    .err()
                    .map(|_| RuntimeFailure::Failed)
            }
            Err(failure) => Some(failure),
        }
    }

    /// The read-only view for a turn that may be offered the MCP server. One read of the
    /// settings; a read error means off. A turn that relays a scout report is never
    /// offered it: it already runs at the least authority.
    fn mcp_view(
        &self,
        turn_id: &str,
        wake: bool,
        relay: bool,
        propose: bool,
    ) -> Option<Arc<McpView>> {
        self.mcp_offered(wake, relay).then(|| {
            let mut view = McpView::new(
                self.shared.store.clone(),
                self.shared.project_roots.clone(),
                turn_id.to_owned(),
            );
            if let Some(hold) = self.shared.cloud_dispatch_hold.get() {
                view = view.with_cloud_dispatch_hold(Arc::clone(hold));
            }
            Arc::new(if propose {
                view.with_proposals(self.action_proposals())
            } else {
                view
            })
        })
    }

    /// Whether a turn is offered the read-only MCP server: the setting is on and `turn_mcp` allows
    /// the turn. A relay of agent text is never offered it. One read of the settings; a read error
    /// means off. The image pre-check and the launch both read this, so their route facts agree.
    fn mcp_offered(&self, wake: bool, relay: bool) -> bool {
        let enabled = !relay
            && self
                .shared
                .store
                .orchestrator_settings()
                .map(|settings| settings.mcp.enabled)
                .unwrap_or(false);
        turn_mcp(enabled, wake)
    }

    /// Refuses a selected agent only when the daemon has no pins at all. A
    /// version that is not pinned is not refused here: the runtime checks that
    /// the agent still offers what the chat needs, and the turn runs with an
    /// unverified-version warning otherwise (DPES-1106).
    fn pin_failure(&self, choice: Option<&Choice>) -> Option<RuntimeFailure> {
        if !self.runtime.requires_pin(choice) {
            return None;
        }
        (!self.pinned).then_some(RuntimeFailure::Unpinned)
    }

    /// The newest completed exchanges before `current_turn`, oldest first: up to
    /// [`MAX_HISTORY_TURNS`] user exchanges and [`MAX_WAKE_HISTORY_TURNS`] wake exchanges, each
    /// read in a window of its own. Over [`MAX_HISTORY_BYTES`] the oldest wake exchanges go first;
    /// a user exchange goes only when none is left, and the newest one is always kept.
    /// Best effort: an unreadable transcript yields no history, not a failure.
    fn history(&self, target: &ConversationTarget, current_turn: &str) -> Vec<HistoryTurn> {
        let store = &self.shared.store;
        let (Ok(user), Ok(wake)) = (
            store.conversation_history_by_trigger(target, TurnTrigger::User, HISTORY_USER_SCAN),
            store.conversation_history_by_trigger(target, TurnTrigger::Wake, HISTORY_WAKE_SCAN),
        ) else {
            return Vec::new();
        };
        // Without the counts the replayed texts would claim no image existed, so the history is left out whole.
        let Some(images) = self.history_images(user.iter().chain(&wake)) else {
            return Vec::new();
        };
        let mut turns = exchanges(&user, &images, false, current_turn, MAX_HISTORY_TURNS);
        turns.extend(exchanges(
            &wake,
            &images,
            true,
            current_turn,
            MAX_WAKE_HISTORY_TURNS,
        ));
        turns.sort_by_key(|turn| turn.sequence);
        let mut bytes: usize = turns.iter().map(Exchange::bytes).sum();
        while bytes > MAX_HISTORY_BYTES {
            let Some(oldest_wake) = turns.iter().position(|turn| turn.wake) else {
                break;
            };
            bytes -= turns.remove(oldest_wake).bytes();
        }
        while bytes > MAX_HISTORY_BYTES && turns.len() > 1 {
            bytes -= turns.remove(0).bytes();
        }
        turns.into_iter().map(|turn| turn.turn).collect()
    }

    /// How many images each user message among `entries` carries, by entry id. `None` when the read
    /// fails: the caller treats that like an unreadable transcript, since a count of none would
    /// hide that an earlier message had images.
    fn history_images<'a>(
        &self,
        entries: impl Iterator<Item = &'a ConversationEntry>,
    ) -> Option<HashMap<String, usize>> {
        let ids: Vec<String> = entries
            .filter(|entry| entry.kind == "user_message")
            .map(|entry| entry.id.clone())
            .collect();
        let attachments = self
            .shared
            .store
            .conversation_attachments_for_entries(&ids)
            .ok()?;
        let mut counts = HashMap::new();
        for image in attachments {
            *counts.entry(image.entry_id).or_insert(0) += 1;
        }
        Some(counts)
    }

    /// Keep the control only while the turn is still running; a runtime that
    /// finished synchronously has nothing left to cancel. On a store error the
    /// runtime is stopped, because nothing could cancel it later.
    fn register(
        &self,
        turn_id: &str,
        control: Box<dyn TurnControl>,
    ) -> Result<(), ConversationError> {
        let mut controls = self.shared.controls();
        let running = match self.shared.store.conversation_turn(turn_id) {
            Ok(turn) => turn.is_some_and(|turn| turn.state == TurnState::Running),
            Err(error) => {
                control.cancel();
                return Err(error);
            }
        };
        if running {
            controls.insert(turn_id.to_owned(), control);
        }
        Ok(())
    }

    /// Close a running turn as canceled. Returns the turn and whether this
    /// call applied the cancellation. Stopping the runtime is best effort.
    pub(crate) fn cancel(
        &self,
        target: &ConversationTarget,
        turn_id: &str,
    ) -> Result<(ConversationTurn, bool), ConversationError> {
        self.stop_turn(target, turn_id, "", false)
    }

    /// Close a running turn as canceled and record `detail` on its terminal entry.
    pub(crate) fn cancel_with_detail(
        &self,
        target: &ConversationTarget,
        turn_id: &str,
        detail: &str,
    ) -> Result<(ConversationTurn, bool), ConversationError> {
        self.stop_turn(target, turn_id, detail, false)
    }

    /// Gracefully interrupt a running turn without auto-draining queued messages.
    pub(crate) fn interrupt(
        &self,
        target: &ConversationTarget,
        turn_id: &str,
    ) -> Result<(ConversationTurn, bool), ConversationError> {
        self.stop_turn(target, turn_id, "interrupted", true)
    }

    fn stop_turn(
        &self,
        target: &ConversationTarget,
        turn_id: &str,
        detail: &str,
        graceful: bool,
    ) -> Result<(ConversationTurn, bool), ConversationError> {
        let store = &self.shared.store;
        let turn = store
            .conversation_turn(turn_id)?
            .ok_or(ConversationError::TurnNotFound)?;
        let page = store.conversation_page(target, 0, 1)?;
        if page.conversation_id.as_deref() != Some(turn.conversation_id.as_str()) {
            return Err(ConversationError::TurnNotFound);
        }
        let applied = store
            .finish_conversation_turn_with_detail(turn_id, &TurnOutcome::Cancelled, detail)?
            .is_some();
        if applied {
            let control = self.shared.controls().remove(turn_id);
            if let Some(control) = control {
                if graceful {
                    control.interrupt();
                } else {
                    control.cancel();
                }
            }
        }
        let turn = store
            .conversation_turn(turn_id)?
            .ok_or(ConversationError::TurnNotFound)?;
        Ok((turn, applied))
    }

    /// Enqueue a follow-up message to drain after the currently running turn finishes.
    /// `choice` is the message's own selection; an inherited choice resolves when it starts.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn enqueue(
        &self,
        target: &ConversationTarget,
        id: &str,
        idempotency_key: &str,
        text: &str,
        choice: Option<&Choice>,
        mode: &ModeRequest,
        actions: bool,
    ) -> Result<QueuedConversationMessage, ConversationError> {
        let selection_json = choice
            .map(serde_json::to_string)
            .transpose()
            .map_err(|_| ConversationError::InvalidInput("selection"))?;
        let mode_json = encode_mode_request(mode)?;
        self.shared.store.enqueue_conversation_message(
            target,
            id,
            idempotency_key,
            text,
            selection_json.as_deref(),
            &mode_json,
            actions,
        )
    }

    /// The launch a native steer of `choice` and `mode` asks for, when `turn` can take one in place: a
    /// user turn, on a harness that steers in place, whose mode resolves. `None` sends the steer down
    /// the restart path. A wake's steer always restarts, so the user's words open a turn of their own.
    fn steerable_launch(
        &self,
        turn: &ConversationTurn,
        choice: Option<&Choice>,
        mode: &ModeRequest,
    ) -> Option<String> {
        if turn.trigger != TurnTrigger::User || !steers_in_place(&turn.runtime_name) {
            return None;
        }
        let resolved = self.runtime.permission(choice, mode).ok()?;
        Some(launch_key(
            &self.runtime.identity(choice),
            choice,
            resolved.as_ref(),
        ))
    }

    /// Steers the active turn. A native steer goes to the agent that runs it, when the turn can take one
    /// (see [`ConversationService::steerable_launch`]). Otherwise the turn is interrupted and a new turn
    /// starts with `text`. A refusal from the agent, or a steer the turn cannot carry, is returned and the
    /// turn keeps running.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn steer(
        &self,
        target: &ConversationTarget,
        active_turn_id: &str,
        next_turn_id: &str,
        text: &str,
        choice: Option<&Choice>,
        mode: ModeRequest,
        negotiated: bool,
    ) -> Result<SteerResult, ConversationError> {
        let store = &self.shared.store;
        let active = store
            .conversation_turn(active_turn_id)?
            .ok_or(ConversationError::TurnNotFound)?;
        let page = store.conversation_page(target, 0, 1)?;
        if page.conversation_id.as_deref() != Some(active.conversation_id.as_str()) {
            return Err(ConversationError::TurnNotFound);
        }
        let entry_id = format!("{next_turn_id}:steer");
        if let Some(entry) = store.conversation_entry(&entry_id)? {
            if entry.turn_id != active_turn_id || entry.body != text || entry.kind != "user_message"
            {
                return Err(ConversationError::InvalidInput("steer id"));
            }
            return Ok(SteerResult::Native(active, entry));
        }
        if active.state != TurnState::Running {
            return Err(ConversationError::TurnNotRunning(active.state));
        }
        // A native steer that invokes a skill carries the skill, as the restarted turn below does.
        let project = full_turn_working_dir(store, target);
        let steer_text = with_skill(&skill_roots(project.as_deref()), text);
        if let Some(launch) = self.steerable_launch(&active, choice, &mode) {
            // The steered text a turn carries is bounded together, as one message is. A steer that would
            // overflow the bound is refused, and the turn keeps the words it has.
            let held = store.turn_user_words(active_turn_id)?.unwrap_or_default();
            if SqliteStore::joined_user_words([held.as_str(), text]).len()
                > MAX_CONVERSATION_MESSAGE_BYTES
            {
                return Err(ConversationError::SteerRefused(
                    "this turn already holds the most steered text it can carry; interrupt it to send more"
                        .to_owned(),
                ));
            }
            let record_store = self.shared.store.clone();
            let record_turn = active_turn_id.to_owned();
            let record_id = entry_id.clone();
            let record_text = text.to_owned();
            let native = self.shared.steers.steer_with(
                active_turn_id,
                0,
                steer_text,
                STEER_REPLY_TIMEOUT,
                Some(launch.as_str()),
                Some(Box::new(move || {
                    record_store
                        .append_conversation_steer(&record_turn, &record_id, &record_text)
                        .is_ok()
                })),
            );
            match native {
                Ok(_) => {
                    let entry = store
                        .conversation_entry(&entry_id)
                        .map_err(|_| ConversationError::SteerUnconfirmed)?
                        .ok_or(ConversationError::SteerUnconfirmed)?;
                    let turn = store
                        .conversation_turn(active_turn_id)?
                        .ok_or(ConversationError::TurnNotFound)?;
                    return Ok(SteerResult::Native(turn, entry));
                }
                Err(SteerError::Refused(reason)) => {
                    return Err(ConversationError::SteerRefused(reason));
                }
                Err(SteerError::Unconfirmed | SteerError::NotWriter) => {
                    return Err(ConversationError::SteerUnconfirmed);
                }
                // The agent's route is not open yet, or is already closing. The turn is still running, so
                // the steer is refused for now and the turn is left alone.
                Err(SteerError::NotRunning) => {
                    return Err(ConversationError::SteerRefused(
                        "the agent is not ready for a steer; send it again".to_owned(),
                    ));
                }
                // Nothing reached the agent, so the steer takes the restart path below.
                Err(_) => {}
            }
        }
        let _ = self.interrupt(target, active_turn_id)?;
        let begun = self.start(
            target,
            next_turn_id,
            text,
            choice,
            mode,
            negotiated,
            Vec::new(),
            Vec::new(),
        )?;
        Ok(SteerResult::Restarted(begun))
    }

    /// Starts the next message queued for `target`, if one waits. The message's own selection is
    /// what the user picked. An inherited choice is resolved now, so a primary that ran out since
    /// the message was queued gives way to its backup.
    pub(crate) fn drain_next_queued(&self, target: &ConversationTarget) {
        let Ok(Some(queued)) = self
            .shared
            .store
            .pop_next_queued_conversation_message(target)
        else {
            return;
        };
        let choice = queued
            .selection_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<Choice>(raw).ok());
        let Ok(choice) = self.turn_choice(target, choice) else {
            return;
        };
        let mode = decode_mode_request(&queued.mode_json)
            .unwrap_or(ModeRequest::Legacy(PermissionLevel::Restricted));
        let turn_id = crate::idempotency::stable_id("conversation-turn", &queued.idempotency_key);
        let _ = self.runtime.prepare(choice.as_ref());
        let _ = self.start(
            target,
            &turn_id,
            &queued.text,
            choice.as_ref(),
            mode,
            queued.actions,
            Vec::new(),
            Vec::new(),
        );
    }
}

#[cfg(test)]
mod mcp_gate_tests {
    use super::*;
    use orchestrator_store::Store;

    #[test]
    fn a_user_turn_is_offered_the_mcp_server_only_while_the_setting_is_on() {
        assert!(turn_mcp(true, false));
        assert!(!turn_mcp(false, false));
    }

    #[test]
    fn a_wake_turn_is_never_offered_the_mcp_server() {
        assert!(!turn_mcp(true, true));
        assert!(!turn_mcp(false, true));
    }

    fn mark(events: i64, workstreams: i64) -> SnapshotMark {
        SnapshotMark {
            events,
            digest: SnapshotDigest {
                workstreams,
                revisions: 0,
                priorities: 0,
                snapshots: 0,
                objective_revisions: 0,
                links: 0,
                repositories: 0,
                proposals: 0,
                proposal_updates: String::new(),
            },
        }
    }

    #[test]
    fn toolless_state_metadata_is_emitted_only_when_the_durable_state_changes() {
        let start = mark(42, 7);
        assert_eq!(state_delta_note(Some(&start), Some(&mark(42, 7))), None);
        // A workstream rename moves no event, but it moves the digest.
        assert!(state_delta_note(Some(&start), Some(&mark(42, 8)))
            .is_some_and(|note| note.contains("event sequence from 42 to 42")));
        assert!(state_delta_note(Some(&start), Some(&mark(45, 7)))
            .is_some_and(|note| note.contains("from 42 to 45")));
        assert!(state_delta_note(None, Some(&start))
            .is_some_and(|note| note.contains("could not be checked")));
    }

    #[test]
    fn a_freshness_note_never_takes_an_empty_or_quiet_reply() {
        assert!(!reply_is_answer(""));
        assert!(!reply_is_answer(" \n\t"));
        assert!(!reply_is_answer(&format!(" {QUIET_TOKEN}\n")));
        assert!(reply_is_answer("The task is done."));
    }

    #[test]
    fn the_freshness_note_is_stripped_back_off_a_reply() {
        let note = state_note("durable state changed");
        let reply = format!("The task is done.{note}");
        assert_eq!(without_state_note(&reply), "The task is done.");
        assert_eq!(without_state_note("The task is done."), "The task is done.");
    }

    #[test]
    fn full_turn_working_dir_resolves_project_workstream_and_global_home() {
        use orchestrator_core::workstream::Workstream;
        use orchestrator_core::{
            AutonomyPolicy, DeliveryPolicy, Project, TaskContract, TaskKind, VerificationPolicy,
        };
        use serde_json::json;

        let temp = tempfile::tempdir().unwrap();
        let store = SqliteStore::new(&temp.path().join("store.sqlite")).unwrap();
        let repo_a = temp.path().join("repo-a");
        let repo_b = temp.path().join("repo-b");
        let home = temp.path().join("home");
        std::fs::create_dir(&repo_a).unwrap();
        std::fs::create_dir(&repo_b).unwrap();
        std::fs::create_dir(&home).unwrap();
        let a = repo_a.to_str().unwrap().to_owned();
        let b = repo_b.to_str().unwrap().to_owned();
        let h = home.to_str().unwrap().to_owned();

        assert_eq!(
            full_turn_working_dir(&store, &ConversationTarget::Global),
            None
        );
        store
            .update_orchestrator_settings(&orchestrator_store::SettingsPatch {
                home_directory: Some(Some(h.clone())),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(
            full_turn_working_dir(&store, &ConversationTarget::Global),
            Some(home.clone())
        );

        for root in [&a, &b] {
            store
                .register_project(&Project {
                    id: root.clone(),
                    root_path: root.clone(),
                    settings: json!({}),
                })
                .unwrap();
        }
        let ws = Workstream::new("ws-1", "One project", "s").unwrap();
        store.create_workstream(&ws, "user").unwrap();
        assert_eq!(
            full_turn_working_dir(&store, &ConversationTarget::Workstream(ws.id.clone())),
            None
        );
        let make_task = |id: &str, project_id: &str| TaskContract {
            cloud_overflow: None,
            id: id.into(),
            project_id: project_id.into(),
            parent_id: None,
            objective: id.into(),
            kind: TaskKind::Implement,
            agent: "codex".into(),
            dependencies: Vec::new(),
            verification: VerificationPolicy::None,
            delivery: DeliveryPolicy::LocalReview,
            autonomy: AutonomyPolicy::WorkspaceWrites,
            max_retries: 1,
            max_repairs: 0,
            model_selection: None,
            permission: Default::default(),
            work_item: None,
            execution_target: Some(orchestrator_core::contract::ExecutionTarget::Local),
            title: None,
        };
        let task_1 = make_task("task-1", &a);
        store
            .create(&task_1, &crate::base_resolver::test_assignment(&task_1))
            .unwrap();
        store.link_task(&ws.id, "task-1", None).unwrap();
        assert_eq!(
            full_turn_working_dir(&store, &ConversationTarget::Workstream(ws.id.clone())),
            Some(repo_a.clone())
        );
        let task_2 = make_task("task-2", &b);
        store
            .create(&task_2, &crate::base_resolver::test_assignment(&task_2))
            .unwrap();
        store.link_task(&ws.id, "task-2", None).unwrap();
        assert_eq!(
            full_turn_working_dir(&store, &ConversationTarget::Workstream(ws.id)),
            None
        );
    }
}

#[cfg(test)]
mod history_image_tests {
    use super::*;

    fn entry(sequence: i64, id: &str, turn_id: &str, kind: &str, body: &str) -> ConversationEntry {
        ConversationEntry {
            sequence,
            id: id.to_owned(),
            conversation_id: "global".to_owned(),
            turn_id: turn_id.to_owned(),
            kind: kind.to_owned(),
            author: "user".to_owned(),
            body: body.to_owned(),
            error_code: None,
            created_at: String::new(),
        }
    }

    #[test]
    fn steer_history_keeps_original_message_and_late_steer() {
        let entries = [
            entry(1, "m1", "t1", "user_message", "original"),
            entry(2, "r1", "t1", "reply_chunk", "answer"),
            entry(3, "c1", "t1", "turn_completed", ""),
            entry(4, "m2", "t2", "user_message", "next"),
            entry(5, "s1", "t1", "user_message", "steer"),
        ];
        let images = HashMap::from([("m1".to_owned(), 2)]);
        let kept = exchanges(&entries, &images, false, "t2", 6);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].turn.user, "original\n\nsteer");
        assert_eq!(kept[0].turn.images, 2);
    }

    #[test]
    fn an_exchange_carries_the_count_of_images_its_user_message_had() {
        let entries = [
            entry(1, "m1", "t1", "user_message", "look"),
            entry(2, "r1", "t1", "reply_chunk", "a cat"),
            entry(3, "c1", "t1", "turn_completed", ""),
            entry(4, "m2", "t2", "user_message", "again"),
            entry(5, "r2", "t2", "reply_chunk", "still a cat"),
            entry(6, "c2", "t2", "turn_completed", ""),
        ];
        let images = HashMap::from([("m1".to_owned(), 2)]);
        let kept = exchanges(&entries, &images, false, "t3", 6);
        let seen: Vec<(&str, usize)> = kept
            .iter()
            .map(|exchange| (exchange.turn.user.as_str(), exchange.turn.images))
            .collect();
        assert_eq!(seen, [("look", 2), ("again", 0)]);
    }

    #[test]
    fn a_freshness_note_is_not_part_of_the_reply_the_next_turn_sees() {
        // The session's record holds the reply as the agent wrote it, so catch-up can match it.
        let note = state_note("durable state changed");
        let entries = [
            entry(1, "m1", "t1", "user_message", "look"),
            entry(2, "r1", "t1", "reply_chunk", "a cat"),
            entry(3, "n1", "t1", "reply_chunk", &note),
            entry(4, "c1", "t1", "turn_completed", ""),
        ];
        let kept = exchanges(&entries, &HashMap::new(), false, "t2", 6);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].turn.reply, "a cat");
    }
}
