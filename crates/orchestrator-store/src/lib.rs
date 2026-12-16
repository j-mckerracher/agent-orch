//! Durable task records for `orchestrator-core`.
//!
//! `FileStore` writes one JSON file per task. `SqliteStore` uses normalized
//! SQLite tables, WAL, foreign keys, and embedded migrations. Both implement
//! the synchronous [`Store`] trait. Existing `FileStore` data is not migrated.
//!
//! Updated: 2026-11-08T16:58:08+00:00.
//!
//! # Invariants
//!
//! - [`Store::create`] validates contracts through
//!   [`orchestrator_core::contract::validate`]. An invalid contract never
//!   produces a record. An admitted contract is stored verbatim.
//! - [`Store::transition`] calls the central
//!   [`orchestrator_core::task::transition`] table and records its audit event.
//!   `FileStore` replaces one complete JSON file. `SqliteStore` commits the
//!   state and event in one database transaction.
//! - Attempts and sessions have separate identifiers and lifetimes. Neither
//!   changes [`orchestrator_core::task::TaskState`]. Only a task transition can
//!   make a task succeed.
//! - Core state tables validate task, attempt, and session lifecycle edges.
//!   Failed attempts and terminal sessions remain in history.
//!
//! # SQLite lifecycle
//!
//! - Each `SqliteStore` handle owns one Tokio worker and a one-connection
//!   SQLx pool. The worker preserves the synchronous trait signatures. Calls
//!   on one handle run in order. Separate handles use separate connections.
//!   SQLite's five-second busy timeout serializes writers or returns a typed
//!   database error.
//! - Every connection enables foreign keys and WAL. Embedded versioned
//!   migrations run before `SqliteStore::new` returns. `durable_events` assigns
//!   one global sequence; the legacy `events` table remains task-transition-only.
//!   `store_epoch()` names the database (migration 0007); a replaced file has a
//!   new epoch, so a cursor from another journal can be detected.
//! - Project, workspace, verification-log, and artifact paths are references.
//!   The store does not open those files. Artifact contents remain outside
//!   SQLite.
//! - SQLite transactions protect against process interruption. This store
//!   makes no power-loss durability guarantee. It uses SQLite's default
//!   synchronous mode and does not explicitly sync parent-directory metadata.
//!
//! # FileStore limits
//!
//! `FileStore` serializes callers only within one handle. Separate handles or
//! processes can overwrite each other's records and must not share a data
//! directory. It does not sync the record file or parent directory. A failed
//! write may leave an ignored `<id>.<pid>.tmp` file.
// Owner-only permissions (0700/0600 on Unix, a protected owner-only DACL on
// Windows) live in their own crate so the desktop host shares them.
pub use orchestrator_private_fs::{create_private_dir, create_private_file, restrict_to_owner};
mod instant;
pub use instant::utc_instant;
pub mod sqlite;
mod sqlite_actions;
mod sqlite_approvals;
mod sqlite_archive;
mod sqlite_attachments;
mod sqlite_attempts;
mod sqlite_authority;
mod sqlite_brief;
mod sqlite_cli_permissions;
mod sqlite_cloud;
mod sqlite_cloud_pr_repairs;
mod sqlite_conversation_usage;
mod sqlite_conversations;
mod sqlite_coordinators;
mod sqlite_cutover;
mod sqlite_delivery;
mod sqlite_grants;
mod sqlite_handoff;
mod sqlite_history;
mod sqlite_holds;
mod sqlite_knowledge;
mod sqlite_lineage;
mod sqlite_mcp_servers;
mod sqlite_memory;
mod sqlite_ops;
mod sqlite_pr_feedback;
mod sqlite_process_audit;
mod sqlite_project_defaults;
mod sqlite_pull_request_claims;
pub use sqlite_pull_request_claims::PullRequestClaim;
mod sqlite_pull_request_watch;
pub use sqlite_pull_request_watch::{
    PullRequestMessage, PullRequestWatch, SessionWindow, WatchState,
};
mod sqlite_pull_requests;
mod sqlite_questions;
mod sqlite_replace;
mod sqlite_reports;
mod sqlite_review;
mod sqlite_settings;
mod sqlite_skill_audit;
pub use sqlite_skill_audit::SkillAuditRow;
mod sqlite_stamped;
pub use sqlite_stamped::StampedCommit;
mod sqlite_supervision;
mod sqlite_thinking;
mod sqlite_tool_calls;
mod sqlite_turn_links;
mod sqlite_turn_outcomes;
pub use sqlite_turn_outcomes::{ActionDisposition, TurnActionOutcome};
mod sqlite_verification;
mod sqlite_wake;
mod sqlite_worker_status;
mod sqlite_workflows;
pub use sqlite_workflows::{LessonAuditBatchRecord, LessonCheckpoint};
mod sqlite_workstream_transfer;
mod sqlite_workstreams;
pub use sqlite_actions::{
    stored_error_detail, ActionBlockOutcome, ActionOutcome, ActionProposal, ProposalEvent,
    ProposalState, ResolveError, RoutedTask, TurnBlock, DEPENDENCY_NOT_EXECUTED,
};
pub use sqlite_archive::ArchiveError;
pub use sqlite_attachments::{AttachmentBytes, AttachmentMeta, NewAttachment};
pub use sqlite_authority::{AuthorityError, OriginKind, TaskOrigin, TaskOverride};
pub use sqlite_cli_permissions::CliPermissionStoreError;
pub use sqlite_cloud::{
    CloudPlacement, DeliveryCheck, DeliveryClaim, DeliveryRecord, PendingDelivery, PlacedTask,
    PlacementRevert, TaskCloudRun,
};
pub use sqlite_cloud_pr_repairs::{CloudPrRepair, CloudPrRepairDispatch, CloudPrRepairMessage};
pub use sqlite_conversation_usage::{ConversationUsageReceipt, TurnTrigger};
pub use sqlite_conversations::{
    BegunTurn, ComposerSelectionRow, ConversationEntry, ConversationError, ConversationPage,
    ConversationTarget, ConversationTurn, InTurnStored, QueuedConversationMessage, TurnOutcome,
    TurnPermission, TurnState, INTERRUPTED_BY_RESTART, MAX_CONVERSATION_MESSAGE_BYTES,
    MAX_QUEUED_CONVERSATION_MESSAGES, MAX_REPLY_BYTES_PER_TURN, MAX_REPLY_CHUNK_BYTES,
    MAX_THINKING_BYTES_PER_TURN, MAX_TOOL_STARTS, MAX_WORKSTREAM_ID_BYTES,
};
pub use sqlite_coordinators::{
    CoordinatorError, CoordinatorFact, CoordinatorReport, CoordinatorTarget, NewCoordinatorFact,
    RoutedRequest,
};
pub use sqlite_cutover::{InventoryError, ReportInventory};
pub use sqlite_delivery::{DeliveryOutcome, DeliveryStepRecord};
pub use sqlite_grants::{GrantClaimError, GrantError, GrantEvent, GrantEventKind, GrantOutcome};
pub use sqlite_handoff::{
    HandoffBinding, HandoffClaim, HandoffError, HandoffPullRequest, HandoffReceipt, HandoffState,
    HANDOFF_PAGE_SIZE,
};
pub use sqlite_history::{AuditRecord, ClearOutcome};
pub use sqlite_holds::{DecisionHold, HoldError, HoldState, HoldSubject};
pub use sqlite_knowledge::{
    ArchivePage, ArchiveReason, ArchivedDocument, ConfirmOutcome, DocumentIndexEntry,
    DocumentInput, DocumentWriteOutcome, DocumentWriter, ProjectMemoryMigrationReport,
    ProjectMemoryMigrationSkipped, RemoveOutcome, RestoreOutcome, WorkstreamDocument,
    WorkstreamKnowledge, KNOWLEDGE_ARCHIVE_LISTED,
};
pub use sqlite_lineage::{LineageError, LineageRelation, TaskLineage};
pub use sqlite_mcp_servers::McpServerStoreError;
pub use sqlite_memory::{
    ArchivedMemoryEntry, ConversationMemory, MemoryCasOutcome, MemoryEntry, MemoryRestoreOutcome,
    MemoryWriteOutcome, MemoryWriter, MEMORY_ARCHIVE_LISTED,
};
pub use sqlite_process_audit::{
    DaemonHealth, HealthCause, ProcessAuditRow, WatcherHealth, PROCESS_KINDS,
};
pub use sqlite_project_defaults::{ProjectDefaultsError, ProjectDefaultsPatch, ProjectDefaultsRow};
pub use sqlite_pull_requests::{
    GrantIssue, MergeAttempt, MergeClaim, MergeState, PullRequestChange, PullRequestError,
    PullRequestRow, PullRequestSeen, StoredCheck, MAX_STORED_CHECKS,
};
pub use sqlite_questions::{
    ClosingKind, DecisionQuestion, QuestionClosing, QuestionError, QuestionRaiser,
};
pub use sqlite_replace::{ReplaceError, ReplacementTask, TaskReplacement};
pub use sqlite_reports::{
    ReportScope, TaskReport, TaskReportError, TaskReportSummary, MAX_REPORT_BYTES,
};
pub use sqlite_review::{ApprovalDecisionView, ChangeRequest, ReviewError, MAX_FEEDBACK_BYTES};
pub use sqlite_settings::{
    AgentChoice, AwayWindows, DispatchDefaults, LoadPatch, McpPatch, McpSettings,
    OrchestratorSettings, RoleChoices, SettingsPatch, SupervisionPatch, SupervisionSettings,
    WakeLimitsPatch, WorkerLimits,
};
pub use sqlite_supervision::{
    GlobalOpenItem, OpenItemKind, RunningAttempt, ScopeLoad, TaskWakeFacts,
};
pub use sqlite_turn_links::{PullRequestLink, MAX_TURN_LINKS};
pub use sqlite_wake::{
    FailedProposalWake, NewWakeRecord, Settle, SkipReason, StaleProposal, WakeFailure, WakeKind,
    WakeOutcome, WakeRecord, WakeState, WAKE_PAGE_SIZE,
};
pub use sqlite_worker_status::{
    MessageAuthor, PendingReply, ReplyKind, ResumeTarget, StatusEvent, TaskMessageImage, WaitError,
    WorkerQuestion, MAX_QUEUED_MESSAGES,
};
pub use sqlite_workstream_transfer::{TransferOutcome, TransferRefusal};
pub use sqlite_workstreams::{
    CapHitCounts, RepositoryBackfillReport, SnapshotDigest, WorkstreamCapHit, WorkstreamRevision,
    WorkstreamStoreError, WorkstreamTask, WorkstreamTasks,
};
pub mod audit_batch;
mod audit_canonical;
mod audit_chain;
pub use audit_chain::{AuditChainBreak, AuditChainReport};
pub mod audit_envelope;
pub mod audit_identity;
mod audit_sanitize;
mod daily_rollup;
pub use daily_rollup::{daily_rollups, DailyRollup, HomeDailyRollup, JournalRow, RollupError};
mod factory_reset_archive;
pub mod siem_export;
mod siem_spool;
pub use siem_spool::AssumedKeyRows;
pub use siem_spool::QuarantinedEvent;
pub use siem_spool::SiemDisarm;
mod sqlite_cloud_work;
pub use sqlite_cloud_work::{CloudWorkApproval, ReviewedCloudInput};
mod sqlite_events;
pub use sqlite_events::{
    DeliveryLineage, IdempotencyStart, RecentTaskEvent, StreamEvent, TaskDurableEvent,
    FORCE_STOP_PROVED, FORCE_STOP_REQUESTED, FORCE_STOP_UNCONFIRMED,
};
mod pr_outcomes;
pub use pr_outcomes::{
    count_outcomes, OutcomeCounts, OutcomeRow, PeriodOutcomes, PullRequestOutcomes, RevertCoverage,
    RevertCoverageState,
};
mod task_timeline;
pub use task_timeline::{task_timeline, task_timeline_with_page_size, TimelineEntry};
mod sqlite_reconcile;
mod sqlite_record;
mod sqlite_retention;
mod sqlite_usage;
pub mod usage_prices;
pub use sqlite::SqliteStore;
pub use sqlite_ops::{
    CancellationOwner, CancellationStatus, EventJournalEntry, OpenTask, TaskOverview, TaskSummary,
};
pub use sqlite_record::{DecisionRecord, SessionHandoff, WorktreeCleanupCandidates, WorktreeSlot};
pub use sqlite_retention::{ConversationRetentionStatus, WorktreeBytes};
pub use sqlite_thinking::{
    ActivityEntry, SessionActivityPage, SessionThinkingPage, ThinkingChunk,
    MAX_THINKING_BYTES_PER_SESSION, MAX_THINKING_CHUNK_BYTES,
};
pub use sqlite_usage::{
    MetricSessions, ProviderUsage, ReceiptOutcome, UsageBucket, UsageFigures, UsageReceipt,
    UsageSource, UsageWindowSummary,
};
pub use sqlite_verification::Settlement;

use std::path::Path;

use orchestrator_core::assignment_profile::{AssignmentError, TaskAssignment};
use orchestrator_core::contract::{validate as validate_contract, ContractError, TaskContract};
use orchestrator_core::task::{
    attempt_transition, session_transition, transition, Attempt, AttemptState, AuditEvent,
    LifecycleError, Session, SessionState, TaskEvent, TaskState, TransitionError,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[cfg(test)]
pub(crate) fn test_assignment(contract: &TaskContract) -> TaskAssignment {
    TaskAssignment::provisional(
        orchestrator_core::assignment_profile::AssignmentProfile::Standard,
        contract,
        "1111111111111111111111111111111111111111",
    )
    .expect("provisional standard assignment")
}

/// The full durable record of one task. Attempts and sessions are stored as
/// separate collections (separate ids, separate lifetimes), not folded into
/// the task row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskRecord {
    /// The admitted contract, stored verbatim at creation and immutable.
    pub contract: TaskContract,
    /// The verification decision admitted with the task. `None` only for a task admitted before
    /// decisions were recorded; a retry reads it back and never recomputes it.
    #[serde(default)]
    pub assignment: Option<TaskAssignment>,
    /// Current task state. Only [`Store::transition`] may change it.
    pub state: TaskState,
    /// Execution attempts of this task, in creation order. Append-only:
    /// entries are never removed; terminal entries are never modified.
    pub attempts: Vec<Attempt>,
    /// Agent sessions of this task, in creation order. Same rules as
    /// `attempts`.
    pub sessions: Vec<Session>,
    /// Ordered audit journal: one entry per accepted task transition, in
    /// transition order. Grows with the record; never truncated.
    pub events: Vec<AuditEvent>,
    /// Bumped on every accepted mutation; lets a future backend detect
    /// lost or stale updates.
    pub version: u64,
}

/// Failures of store operations. Variants distinguish policy violations,
/// filesystem failures, serialization errors, and SQLite errors. The enum is
/// not `Clone` or `PartialEq` because wrapped errors do not implement them.
#[derive(Debug, Error)]
pub enum StoreError {
    /// `create` for an id that already has a record.
    #[error("task {0} already exists")]
    AlreadyExists(String),
    /// The id has no record.
    #[error("task {0} not found")]
    NotFound(String),
    /// A typed non-task record has no matching row.
    #[error("{entity} {id} not found")]
    RecordNotFound { entity: &'static str, id: String },
    /// The id is not a plain file name, so no record path can be formed.
    #[error("invalid task id {0:?}")]
    InvalidTaskId(String),
    /// The attempt names a different task than the record it was added to.
    #[error("attempt {attempt_id} belongs to task {attempt_task}, not {record_task}")]
    CrossTaskAttempt {
        attempt_id: String,
        attempt_task: String,
        record_task: String,
    },
    /// Attempt numbers are sequential from 1; this one breaks the sequence.
    #[error("attempt number {got} out of sequence (expected {expected}) for task {task_id}")]
    BadAttemptNumber {
        expected: u32,
        got: u32,
        task_id: String,
    },
    /// `create` rejected the contract.
    #[error("contract rejected: {0}")]
    InvalidContract(#[from] ContractError),
    /// `create` rejected the assignment: it does not match the contract or the admitted policy.
    #[error("assignment rejected: {0}")]
    InvalidAssignment(#[from] AssignmentError),
    /// The event is not a legal edge from the current state.
    #[error("illegal transition: {0}")]
    IllegalTransition(#[from] TransitionError),
    /// An attempt already records this id.
    #[error("attempt {attempt_id} already recorded for task {task_id}")]
    DuplicateAttempt { attempt_id: String, task_id: String },
    /// The session references an attempt this task has not recorded. A
    /// session belongs to exactly one attempt.
    #[error("session {session_id} references unknown attempt {attempt_id}")]
    UnknownAttempt {
        session_id: String,
        attempt_id: String,
    },
    /// An attempt already records this session id.
    #[error("session {session_id} already recorded for task {task_id}")]
    DuplicateSession { session_id: String, task_id: String },
    /// The attempt has no record.
    #[error("attempt {attempt_id} not found for task {task_id}")]
    NoAttempt { attempt_id: String, task_id: String },
    /// The session has no record.
    #[error("session {session_id} not found for task {task_id}")]
    NoSession { session_id: String, task_id: String },
    /// A cloud task with a recorded run cannot be requeued: the run belongs to the service, so a
    /// requeue would start a second one (DPES-882).
    #[error("cloud task {task_id} has a recorded run and cannot be retried")]
    CloudRunRecorded { task_id: String },
    /// A local start of a task that cloud overflow placed on the cloud (DPES-1296).
    #[error("task {task_id} is placed on the cloud and cannot start locally")]
    PlacedOnCloud { task_id: String },
    /// A placement or revert argument failed validation (bad base commit or refusal code).
    #[error("invalid cloud placement {field}: {reason}")]
    InvalidPlacement {
        field: &'static str,
        reason: &'static str,
    },
    /// A terminal attempt cannot be updated; the history is preserved.
    #[error("attempt {attempt_id} is terminal ({state:?}) and immutable")]
    TerminalAttempt {
        attempt_id: String,
        state: AttemptState,
    },
    /// A terminal session cannot be updated.
    #[error("session {session_id} is terminal ({state:?}) and immutable")]
    TerminalSession {
        session_id: String,
        state: SessionState,
    },
    /// A new attempt can only be recorded while the task is `Queued`;
    /// `Created` tasks have not been admitted, `Succeeded`/`Cancelled`
    /// tasks are settled, and `Running`/`Verifying` already own an attempt.
    #[error("cannot add an attempt while the task is in state {0:?}")]
    NotAcceptingAttempts(TaskState),
    /// A new attempt must carry a nonempty id.
    #[error("attempt id must be nonempty for task {task_id}")]
    EmptyAttemptId { task_id: String },
    /// A new attempt must start `Pending`; a fresh row is not yet running.
    #[error("new attempt {attempt_id} must start Pending, got {state:?}")]
    AttemptNotPending {
        attempt_id: String,
        state: AttemptState,
    },
    /// A new session must start `Spawning`.
    #[error("new session {session_id} must start Spawning, got {state:?}")]
    SessionNotSpawning {
        session_id: String,
        state: SessionState,
    },
    /// The attempt a session names is recorded on this task but carries a
    /// different `task_id` — a malformed record that must not be linked.
    #[error("session {session_id} names attempt {attempt_id} with a foreign task_id")]
    MalformedAttempt {
        session_id: String,
        attempt_id: String,
    },
    /// The attempt or session state change is not a legal edge.
    #[error("lifecycle: {0}")]
    Lifecycle(#[from] LifecycleError),
    /// A stored file does not parse as a [`TaskRecord`].
    #[error("corrupt record for task {task_id}: {detail}")]
    Corrupt { task_id: String, detail: String },
    /// (De)serialization failed while reading or writing a durable value.
    #[error("serialization: {0}")]
    Serde(#[from] serde_json::Error),
    /// Operating-system I/O failure.
    #[error("i/o: {0}")]
    Io(#[from] std::io::Error),
    /// SQLx reported a SQLite database or connection error.
    #[error("database: {0}")]
    Database(#[from] sqlx::Error),
    /// An embedded SQLite migration failed while opening the store.
    #[error("database migration: {0}")]
    Migration(#[from] sqlx::migrate::MigrateError),
    /// The journal cannot be folded into daily rollups: a malformed login or a bad timestamp.
    #[error("daily rollup: {0}")]
    Rollup(#[from] RollupError),
    /// Event cursor must be nonnegative.
    #[error("event cursor must be nonnegative")]
    InvalidEventCursor,
    /// Event page size must be within its bounded range.
    #[error("event page limit is invalid")]
    InvalidEventLimit,
    /// Idempotency key or fingerprint is malformed.
    #[error("idempotency key is invalid")]
    InvalidIdempotencyKey,
    /// A key was already bound to a different request.
    #[error("idempotency key conflicts with prior request")]
    IdempotencyConflict,
    /// Cancellation owner generation is not a lowercase 128-bit hex UUID.
    #[error("cancellation owner identity is invalid")]
    InvalidCancellationOwner,
    /// No active run owner is registered for the task/session.
    #[error("no active cancellation owner for task {task_id} session {session_id}")]
    NoActiveCancellationOwner { task_id: String, session_id: String },
    /// Cancellation protocol conflicts with the durable task/owner state.
    #[error("cancellation for task {task_id} conflicts with its state: {detail}")]
    CancellationConflict {
        task_id: String,
        detail: &'static str,
    },
    /// The SQLite worker stopped before responding to a request.
    #[error("SQLite worker stopped unexpectedly")]
    WorkerStopped,
    /// The audit chain failed verification at the first broken record.
    #[error(transparent)]
    AuditChain(#[from] AuditChainBreak),
    /// Rotation boundary must lie after the anchor and at or before the head.
    #[error(
        "audit rotation through {through} is outside the chain (anchor {anchor}, head {head})"
    )]
    InvalidAuditRotation {
        through: i64,
        anchor: i64,
        head: i64,
    },
    /// SIEM spool refused a journal row, or rotation would drop rows it has not projected.
    #[error("SIEM spool: {0}")]
    SiemSpool(String),
}

/// Durable store for task records. `FileStore` and `SqliteStore` implement this
/// unchanged synchronous interface.
///
/// Each successful mutation is atomic. A process interruption leaves either
/// the prior state or the complete new state, including its audit event when
/// the operation creates one. This contract does not promise power-loss
/// durability.
pub trait Store {
    /// Validate and persist a new contract with its admitted assignment as a `Created` task.
    fn create(
        &self,
        contract: &TaskContract,
        assignment: &TaskAssignment,
    ) -> Result<(), StoreError>;

    /// Load the full record for a task.
    fn get(&self, task_id: &str) -> Result<TaskRecord, StoreError>;

    /// Load every record in the store.
    fn list(&self) -> Result<Vec<TaskRecord>, StoreError>;

    /// Apply a central transition: validate with the single state table,
    /// move the state, append the matching audit event, and persist both
    /// atomically. Returns the audit event that was recorded.
    fn transition(&self, task_id: &str, event: TaskEvent) -> Result<AuditEvent, StoreError>;

    /// Append a new execution attempt. The attempt must name this task,
    /// its id must be fresh, and its number must continue the sequence
    /// from 1. This is how a retry gets its new attempt without erasing
    /// the failed one.
    fn add_attempt(&self, task_id: &str, attempt: &Attempt) -> Result<(), StoreError>;

    /// Advance one attempt's own state. Terminal attempts are immutable.
    /// This never touches task state.
    fn update_attempt_state(
        &self,
        task_id: &str,
        attempt_id: &str,
        state: AttemptState,
    ) -> Result<(), StoreError>;

    /// Mark a nonterminal attempt failed and store its safe display reason in
    /// the same mutation. This never touches task state.
    fn record_attempt_failure(
        &self,
        task_id: &str,
        attempt_id: &str,
        failure_reason: &str,
    ) -> Result<(), StoreError>;

    /// Store what an attempt's agent reported and how many files it changed. Either may be
    /// `None`, which clears it. The caller bounds and redacts the text. This never touches the
    /// attempt's state or the task's state.
    fn record_attempt_summary(
        &self,
        task_id: &str,
        attempt_id: &str,
        summary: Option<&str>,
        changed_files: Option<u32>,
    ) -> Result<(), StoreError>;

    /// Append a new agent session. The attempt must already be recorded on
    /// the task. This never touches task state.
    fn add_session(&self, task_id: &str, session: &Session) -> Result<(), StoreError>;

    /// Advance one session's own state. Terminal sessions are immutable.
    /// This never touches task state: a session exiting can not succeed,
    /// fail, or cancel the task.
    fn update_session_state(
        &self,
        task_id: &str,
        session_id: &str,
        state: SessionState,
    ) -> Result<(), StoreError>;
}

/// File-backed [`Store`]: one `<data_dir>/tasks/<task_id>.json` per task,
/// written by temp-file + rename. A failed write or a process exit between
/// the temp write and the rename may leave the temp file behind; `list`
/// ignores non-`.json` names, so a leftover is harmless and the previous
/// record is always intact.
pub struct FileStore {
    tasks: std::path::PathBuf,
    /// Serializes `create` and every mutation on this handle so concurrent
    /// in-process callers cannot share the pid-only temp path, race the
    /// duplicate-create check, or lose a transition. It does not span
    /// handles or processes: one handle per data directory (crate header).
    lock: std::sync::Mutex<()>,
}

impl FileStore {
    /// Open (creating the directory tree if needed) a store rooted at
    /// `data_dir`. The store itself holds no file handles.
    pub fn new(data_dir: &Path) -> Result<Self, StoreError> {
        let tasks = data_dir.join("tasks");
        std::fs::create_dir_all(&tasks)?;
        Ok(Self {
            tasks,
            lock: std::sync::Mutex::new(()),
        })
    }

    fn path_for(&self, task_id: &str) -> Result<std::path::PathBuf, StoreError> {
        // A task id is also a file name. Accept only a plain-file-name
        // alphabet (ASCII alphanumeric, '-', '_') so a hostile id cannot
        // escape the tasks directory: no '/' or '\\' (path separators),
        // no '.' (so ".." cannot traverse), no ':' (Windows drive syntax
        // and alternate-data-stream names both need it). Plan section 16.
        let safe = !task_id.is_empty()
            && task_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        if !safe {
            return Err(StoreError::InvalidTaskId(task_id.to_string()));
        }
        Ok(self.tasks.join(format!("{task_id}.json")))
    }

    fn read(&self, task_id: &str) -> Result<TaskRecord, StoreError> {
        let path = self.path_for(task_id)?;
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(StoreError::NotFound(task_id.to_string()));
            }
            Err(e) => return Err(StoreError::Io(e)),
        };
        serde_json::from_slice(&bytes).map_err(|e| StoreError::Corrupt {
            task_id: task_id.to_string(),
            detail: e.to_string(),
        })
    }

    fn write(&self, record: &TaskRecord) -> Result<(), StoreError> {
        let path = self.path_for(&record.contract.id)?;
        let tmp = self
            .tasks
            .join(format!("{}.{}.tmp", record.contract.id, std::process::id()));
        let bytes = serde_json::to_vec_pretty(record)?;
        std::fs::write(&tmp, &bytes)?;
        std::fs::rename(&tmp, &path).inspect_err(|_| {
            // Best-effort: a failed rename may leave a temp file behind;
            // the previous record is untouched, which is the important part.
            let _ = std::fs::remove_file(&tmp);
        })?;
        Ok(())
    }

    /// Read-modify-write, serialized by the handle's mutex so in-process
    /// callers never share the pid-only temp path or lose a transition.
    /// The atomic rename is what makes each individual write durable;
    /// cross-process locking is M2 scope.
    fn mutate<F>(&self, task_id: &str, f: F) -> Result<TaskRecord, StoreError>
    where
        F: FnOnce(&mut TaskRecord) -> Result<(), StoreError>,
    {
        let _g = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        let mut record = self.read(task_id)?;
        f(&mut record)?;
        record.version += 1;
        self.write(&record)?;
        Ok(record)
    }
}

impl Store for FileStore {
    fn create(
        &self,
        contract: &TaskContract,
        assignment: &TaskAssignment,
    ) -> Result<(), StoreError> {
        validate_contract(contract)?;
        assignment.validate_for(contract)?;
        // Same lock as `mutate`: the duplicate check and the write are one
        // critical section, so two in-process creates of the same id on
        // this handle cannot both pass the check.
        let _g = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        let path = self.path_for(&contract.id)?;
        if path.exists() {
            return Err(StoreError::AlreadyExists(contract.id.clone()));
        }
        let record = TaskRecord {
            contract: contract.clone(),
            assignment: Some(assignment.clone()),
            state: TaskState::Created,
            attempts: Vec::new(),
            sessions: Vec::new(),
            // The journal starts empty: admission (`Admit`) is the first
            // audited transition, recorded by `transition`, not here.
            events: Vec::new(),
            version: 1,
        };
        self.write(&record)
    }

    fn get(&self, task_id: &str) -> Result<TaskRecord, StoreError> {
        self.read(task_id)
    }

    fn list(&self) -> Result<Vec<TaskRecord>, StoreError> {
        let mut out = Vec::new();
        for entry in std::fs::read_dir(&self.tasks)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(stem) = name.to_str().and_then(|s| s.strip_suffix(".json")) else {
                continue; // skip .tmp and foreign files
            };
            out.push(self.read(stem)?);
        }
        out.sort_by(|a, b| a.contract.id.cmp(&b.contract.id));
        Ok(out)
    }

    fn transition(&self, task_id: &str, event: TaskEvent) -> Result<AuditEvent, StoreError> {
        if event == TaskEvent::CancellationConfirmed {
            return Err(StoreError::CancellationConflict {
                task_id: task_id.to_owned(),
                detail: "confirmation requires the owner acknowledgement API",
            });
        }
        // The next state and audit event are computed from the record
        // being mutated, inside the same locked read-modify-write, so the
        // state and its journal entry always come from the same state.
        let mut audit = None;
        self.mutate(task_id, |r| {
            let (next, a) = transition(r.state, event)?;
            r.state = next;
            r.events.push(a);
            audit = Some(a);
            Ok(())
        })?;
        Ok(audit.expect("mutate returned Ok without running the closure"))
    }

    fn add_attempt(&self, task_id: &str, attempt: &Attempt) -> Result<(), StoreError> {
        self.mutate(task_id, |r| {
            if r.attempts.iter().any(|a| a.id == attempt.id) {
                return Err(StoreError::DuplicateAttempt {
                    attempt_id: attempt.id.clone(),
                    task_id: task_id.to_string(),
                });
            }
            // A new attempt is only legal while the task is `Queued` (the
            // engine has admitted it and its scheduler slot is open):
            // `Created` is not yet admitted; `Running`/`Verifying` already
            // own an attempt; `Succeeded`/`Cancelled` are settled and take
            // no work; `Failed`/`VerificationFailed` retry via a transition
            // that re-queues first, so the new attempt still lands here.
            if r.state != TaskState::Queued {
                return Err(StoreError::NotAcceptingAttempts(r.state));
            }
            if attempt.id.is_empty() {
                return Err(StoreError::EmptyAttemptId {
                    task_id: task_id.to_string(),
                });
            }
            if attempt.state != AttemptState::Pending {
                return Err(StoreError::AttemptNotPending {
                    attempt_id: attempt.id.clone(),
                    state: attempt.state,
                });
            }
            // Bind the attempt to this task's contract and keep its
            // numbering sequential from 1, so a stray or reordered row
            // cannot be slipped into the history.
            if attempt.task_id != r.contract.id {
                return Err(StoreError::CrossTaskAttempt {
                    attempt_id: attempt.id.clone(),
                    attempt_task: attempt.task_id.clone(),
                    record_task: r.contract.id.clone(),
                });
            }
            let expected = r.attempts.len() as u32 + 1;
            if attempt.attempt_number != expected {
                return Err(StoreError::BadAttemptNumber {
                    expected,
                    got: attempt.attempt_number,
                    task_id: task_id.to_string(),
                });
            }
            r.attempts.push(attempt.clone());
            Ok(())
        })?;
        Ok(())
    }

    fn update_attempt_state(
        &self,
        task_id: &str,
        attempt_id: &str,
        state: AttemptState,
    ) -> Result<(), StoreError> {
        self.mutate(task_id, |r| {
            let a = r
                .attempts
                .iter_mut()
                .find(|a| a.id == attempt_id)
                .ok_or_else(|| StoreError::NoAttempt {
                    attempt_id: attempt_id.to_string(),
                    task_id: task_id.to_string(),
                })?;
            if a.state.is_terminal() {
                return Err(StoreError::TerminalAttempt {
                    attempt_id: attempt_id.to_string(),
                    state: a.state,
                });
            }
            // The core table decides the edge; the store just persists.
            attempt_transition(a.state, state)?;
            if a.task_id != r.contract.id {
                return Err(StoreError::CrossTaskAttempt {
                    attempt_id: attempt_id.to_string(),
                    attempt_task: a.task_id.clone(),
                    record_task: r.contract.id.clone(),
                });
            }
            a.state = state;
            Ok(())
        })?;
        Ok(())
    }

    fn record_attempt_failure(
        &self,
        task_id: &str,
        attempt_id: &str,
        failure_reason: &str,
    ) -> Result<(), StoreError> {
        self.mutate(task_id, |r| {
            let attempt = r
                .attempts
                .iter_mut()
                .find(|attempt| attempt.id == attempt_id)
                .ok_or_else(|| StoreError::NoAttempt {
                    attempt_id: attempt_id.to_owned(),
                    task_id: task_id.to_owned(),
                })?;
            if attempt.state.is_terminal() {
                return Err(StoreError::TerminalAttempt {
                    attempt_id: attempt_id.to_owned(),
                    state: attempt.state,
                });
            }
            attempt_transition(attempt.state, AttemptState::Failed)?;
            if attempt.task_id != r.contract.id {
                return Err(StoreError::CrossTaskAttempt {
                    attempt_id: attempt_id.to_owned(),
                    attempt_task: attempt.task_id.clone(),
                    record_task: r.contract.id.clone(),
                });
            }
            attempt.state = AttemptState::Failed;
            attempt.failure_reason = Some(failure_reason.to_owned());
            Ok(())
        })?;
        Ok(())
    }

    fn record_attempt_summary(
        &self,
        task_id: &str,
        attempt_id: &str,
        summary: Option<&str>,
        changed_files: Option<u32>,
    ) -> Result<(), StoreError> {
        self.mutate(task_id, |r| {
            let attempt = r
                .attempts
                .iter_mut()
                .find(|attempt| attempt.id == attempt_id)
                .ok_or_else(|| StoreError::NoAttempt {
                    attempt_id: attempt_id.to_owned(),
                    task_id: task_id.to_owned(),
                })?;
            attempt.summary = summary.map(str::to_owned);
            attempt.changed_files = changed_files;
            Ok(())
        })?;
        Ok(())
    }

    fn add_session(&self, task_id: &str, session: &Session) -> Result<(), StoreError> {
        self.mutate(task_id, |r| {
            if r.sessions.iter().any(|s| s.id == session.id) {
                return Err(StoreError::DuplicateSession {
                    session_id: session.id.clone(),
                    task_id: task_id.to_string(),
                });
            }
            // A session belongs to exactly one attempt; it must be one this
            // task already recorded *with this task's own id*. A malformed
            // record whose attempt row names a foreign task is rejected
            // here rather than linked into the session history.
            let attempt = r
                .attempts
                .iter()
                .find(|a| a.id == session.attempt_id)
                .ok_or_else(|| StoreError::UnknownAttempt {
                    session_id: session.id.clone(),
                    attempt_id: session.attempt_id.clone(),
                })?;
            if attempt.task_id != r.contract.id {
                return Err(StoreError::MalformedAttempt {
                    session_id: session.id.clone(),
                    attempt_id: session.attempt_id.clone(),
                });
            }
            if session.state != SessionState::Spawning {
                return Err(StoreError::SessionNotSpawning {
                    session_id: session.id.clone(),
                    state: session.state,
                });
            }
            r.sessions.push(session.clone());
            Ok(())
        })?;
        Ok(())
    }

    fn update_session_state(
        &self,
        task_id: &str,
        session_id: &str,
        state: SessionState,
    ) -> Result<(), StoreError> {
        self.mutate(task_id, |r| {
            let s = r
                .sessions
                .iter_mut()
                .find(|s| s.id == session_id)
                .ok_or_else(|| StoreError::NoSession {
                    session_id: session_id.to_string(),
                    task_id: task_id.to_string(),
                })?;
            if s.state.is_terminal() {
                return Err(StoreError::TerminalSession {
                    session_id: session_id.to_string(),
                    state: s.state,
                });
            }
            // The core table decides the edge; the store just persists.
            session_transition(s.state, state)?;
            s.state = state;
            Ok(())
        })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use orchestrator_core::contract::{
        AutonomyPolicy, DeliveryPolicy, TaskKind, VerificationPolicy,
    };

    /// A fresh unique data directory per test. `temp_dir + pid + counter`
    /// keeps tests independent without a tempfile dependency.
    static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    fn new_dir() -> std::path::PathBuf {
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("orch-store-test-{}-{n}", std::process::id()));
        FileStore::new(&dir).unwrap();
        dir
    }

    fn contract(id: &str) -> TaskContract {
        TaskContract {
            cloud_overflow: None,
            id: id.into(),
            project_id: "p1".into(),
            parent_id: None,
            objective: "Implement the thing".into(),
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
            execution_target: Some(orchestrator_core::contract::ExecutionTarget::Local),
            title: None,
        }
    }

    fn attempt(id: &str, task_id: &str, n: u32) -> Attempt {
        Attempt {
            id: id.into(),
            task_id: task_id.into(),
            attempt_number: n,
            state: AttemptState::Pending,
            failure_reason: None,
            summary: None,
            changed_files: None,
        }
    }

    fn session(id: &str, attempt_id: &str) -> Session {
        Session {
            id: id.into(),
            attempt_id: attempt_id.into(),
            adapter: "codex".into(),
            state: SessionState::Spawning,
        }
    }

    /// Drive a record (currently in `from`) through the happy path up to
    /// `up_to`, which must be a later state on that path.
    fn drive(store: &FileStore, task: &str, from: TaskState, up_to: TaskState) {
        let events = [
            (TaskEvent::Admit, TaskState::Queued),
            (TaskEvent::ExecutionStarted, TaskState::Running),
            (TaskEvent::CandidateReady, TaskState::Verifying),
            (
                TaskEvent::VerificationOutcome { passed: true },
                TaskState::Succeeded,
            ),
        ];
        // `from` is the state we're in; each event's target names the state
        // it moves us into, so the first event to apply is the one after the
        // one whose target is `from` (all events if `from` is Created).
        let started = events
            .iter()
            .position(|(_, next)| *next == from)
            .map(|i| i + 1)
            .unwrap_or(0);
        for (event, next) in &events[started..] {
            store.transition(task, *event).unwrap();
            if *next == up_to {
                return;
            }
        }
        panic!("drive: never reached {up_to:?}");
    }

    #[test]
    fn create_persists_validated_contract_and_rejects_invalid() {
        let dir = new_dir();
        let store = FileStore::new(&dir).unwrap();
        store
            .create(&contract("t1"), &crate::test_assignment(&contract("t1")))
            .unwrap();
        let rec = store.get("t1").unwrap();
        assert_eq!(rec.contract, contract("t1"));
        assert_eq!(rec.state, TaskState::Created);
        assert!(rec.attempts.is_empty());
        assert!(rec.sessions.is_empty());

        // Duplicate create is rejected, original untouched.
        assert!(matches!(
            store.create(&contract("t1"), &crate::test_assignment(&contract("t1"))),
            Err(StoreError::AlreadyExists(_))
        ));

        // An invalid contract never produces a record.
        let mut blank = contract("bad2");
        blank.objective = "   ".into();
        assert!(matches!(
            store.create(&blank, &crate::test_assignment(&blank)),
            Err(StoreError::InvalidContract(ContractError::EmptyObjective))
        ));
        assert!(matches!(store.get("bad2"), Err(StoreError::NotFound(_))));

        // list sees t1 only.
        let ids: Vec<_> = store
            .list()
            .unwrap()
            .into_iter()
            .map(|r| r.contract.id)
            .collect();
        assert_eq!(ids, vec!["t1"]);
    }

    #[test]
    fn close_and_reopen_preserves_everything() {
        let dir = new_dir();
        {
            let store = FileStore::new(&dir).unwrap();
            store
                .create(&contract("t1"), &crate::test_assignment(&contract("t1")))
                .unwrap();
            store.transition("t1", TaskEvent::Admit).unwrap();
            store.add_attempt("t1", &attempt("a1", "t1", 1)).unwrap();
            store.add_session("t1", &session("s1", "a1")).unwrap();
            store
                .update_session_state("t1", "s1", SessionState::Running)
                .unwrap();
            store
                .update_session_state("t1", "s1", SessionState::Exited)
                .unwrap();
            store.transition("t1", TaskEvent::ExecutionStarted).unwrap();
        }
        // A brand-new handle over the same directory is the reopen.
        let store = FileStore::new(&dir).unwrap();
        let rec = store.get("t1").unwrap();
        assert_eq!(rec.contract, contract("t1"));
        assert_eq!(rec.state, TaskState::Running);
        assert_eq!(rec.attempts.len(), 1);
        assert_eq!(rec.attempts[0].id, "a1");
        assert_eq!(rec.sessions[0].state, SessionState::Exited);
        assert_eq!(
            rec.events,
            vec![AuditEvent::TaskAdmitted, AuditEvent::ExecutionStarted]
        );
        assert!(rec.version >= 6);
    }

    #[test]
    fn invalid_transition_changes_nothing() {
        let dir = new_dir();
        let store = FileStore::new(&dir).unwrap();
        store
            .create(&contract("t1"), &crate::test_assignment(&contract("t1")))
            .unwrap();
        let before = store.get("t1").unwrap();

        // Created cannot start execution without Admit, and no other event
        // is legal from it. Every one of these must fail with a typed error.
        for event in [
            TaskEvent::ExecutionStarted,
            TaskEvent::CandidateReady,
            TaskEvent::VerificationOutcome { passed: true },
            TaskEvent::ExecutionFailed,
            TaskEvent::RetryRequested,
        ] {
            let err = store.transition("t1", event).unwrap_err();
            assert!(
                matches!(
                    err,
                    StoreError::IllegalTransition(TransitionError::Illegal {
                        from: TaskState::Created,
                        ..
                    })
                ),
                "expected Illegal from Created, got {err:?}"
            );
        }
        // Succeeded is irreversible: no event may leave it.
        store.transition("t1", TaskEvent::Admit).unwrap();
        drive(&store, "t1", TaskState::Queued, TaskState::Succeeded);
        let after_success = store.get("t1").unwrap();
        for event in [
            TaskEvent::Admit,
            TaskEvent::RetryRequested,
            TaskEvent::CancelRequested,
            TaskEvent::ExecutionFailed,
        ] {
            assert!(
                store.transition("t1", event).is_err(),
                "terminal Succeeded accepted {event:?}"
            );
        }
        // The record is byte-for-byte the pre-failure snapshot (plus the
        // successful transitions): no state drift, no spurious journal rows.
        let after = store.get("t1").unwrap();
        assert_eq!(after, after_success);
        assert_ne!(before.state, TaskState::Succeeded);
    }

    #[test]
    fn state_change_and_audit_event_persist_together() {
        let dir = new_dir();
        let store = FileStore::new(&dir).unwrap();
        store
            .create(&contract("t1"), &crate::test_assignment(&contract("t1")))
            .unwrap();
        // Walk every edge of the state table that leads to Succeeded and
        // verify the journal matches the state one-for-one, in order.
        store.transition("t1", TaskEvent::Admit).unwrap();
        store.transition("t1", TaskEvent::ExecutionStarted).unwrap();
        store.transition("t1", TaskEvent::CandidateReady).unwrap();
        store
            .transition("t1", TaskEvent::VerificationOutcome { passed: true })
            .unwrap();
        let rec = store.get("t1").unwrap();
        assert_eq!(rec.state, TaskState::Succeeded);
        assert_eq!(
            rec.events,
            vec![
                AuditEvent::TaskAdmitted,
                AuditEvent::ExecutionStarted,
                AuditEvent::CandidateRecorded,
                AuditEvent::VerificationPassed,
            ]
        );
    }

    #[test]
    fn failed_attempt_preserved_and_retry_appends_new_one() {
        let dir = new_dir();
        let store = FileStore::new(&dir).unwrap();
        store
            .create(&contract("t1"), &crate::test_assignment(&contract("t1")))
            .unwrap();
        store.transition("t1", TaskEvent::Admit).unwrap();
        store.add_attempt("t1", &attempt("a1", "t1", 1)).unwrap();
        store
            .update_attempt_state("t1", "a1", AttemptState::Running)
            .unwrap();
        store.transition("t1", TaskEvent::ExecutionStarted).unwrap();
        store
            .record_attempt_failure("t1", "a1", "safe failure detail")
            .unwrap();
        // Task fails; retry is legal and moves it back to Queued.
        store.transition("t1", TaskEvent::ExecutionFailed).unwrap();
        assert_eq!(store.get("t1").unwrap().state, TaskState::Failed);
        store.transition("t1", TaskEvent::RetryRequested).unwrap();
        assert_eq!(store.get("t1").unwrap().state, TaskState::Queued);
        // The retry creates attempt 2. Attempt 1 stays Failed, forever.
        store.add_attempt("t1", &attempt("a2", "t1", 2)).unwrap();
        let rec = store.get("t1").unwrap();
        assert_eq!(rec.attempts.len(), 2);
        assert_eq!(rec.attempts[0].id, "a1");
        assert_eq!(rec.attempts[0].state, AttemptState::Failed);
        assert_eq!(
            rec.attempts[0].failure_reason.as_deref(),
            Some("safe failure detail")
        );
        assert_eq!(rec.attempts[1].id, "a2");
        assert_eq!(rec.attempts[1].state, AttemptState::Pending);
        // A terminal attempt cannot be rewritten back to Running.
        assert!(matches!(
            store.update_attempt_state("t1", "a1", AttemptState::Running),
            Err(StoreError::TerminalAttempt { .. })
        ));
        // The journal proves the failed attempt's history: execution start,
        // execution failure, retry scheduled — all still present.
        assert_eq!(
            rec.events,
            vec![
                AuditEvent::TaskAdmitted,
                AuditEvent::ExecutionStarted,
                AuditEvent::ExecutionFailed,
                AuditEvent::RetryScheduled,
            ]
        );
    }

    #[test]
    fn session_exit_does_not_affect_task_state() {
        let dir = new_dir();
        let store = FileStore::new(&dir).unwrap();
        store
            .create(&contract("t1"), &crate::test_assignment(&contract("t1")))
            .unwrap();
        store.transition("t1", TaskEvent::Admit).unwrap();
        store.add_attempt("t1", &attempt("a1", "t1", 1)).unwrap();
        store.add_session("t1", &session("s1", "a1")).unwrap();
        store.transition("t1", TaskEvent::ExecutionStarted).unwrap();
        // The agent process exits (cleanly, with whatever it thinks is
        // success). None of these may move the task: session facts report
        // into the attempt, and only the supervisor's translated task event
        // moves the task.
        store
            .update_session_state("t1", "s1", SessionState::Exited)
            .unwrap();
        store
            .update_attempt_state("t1", "a1", AttemptState::Running)
            .unwrap();
        store
            .update_attempt_state("t1", "a1", AttemptState::CandidateReady)
            .unwrap();
        let rec = store.get("t1").unwrap();
        assert_eq!(rec.state, TaskState::Running);
        assert_eq!(rec.sessions[0].state, SessionState::Exited);
        // Terminal sessions are immutable too: no "Exited then Aborted".
        assert!(matches!(
            store.update_session_state("t1", "s1", SessionState::Aborted),
            Err(StoreError::TerminalSession { .. })
        ));
        // Only the engine's verification outcome can make the task succeed.
        store.transition("t1", TaskEvent::CandidateReady).unwrap();
        assert_eq!(store.get("t1").unwrap().state, TaskState::Verifying);
        store
            .transition("t1", TaskEvent::VerificationOutcome { passed: true })
            .unwrap();
        assert_eq!(store.get("t1").unwrap().state, TaskState::Succeeded);
    }

    #[test]
    fn session_must_reference_recorded_attempt() {
        let dir = new_dir();
        let store = FileStore::new(&dir).unwrap();
        store
            .create(&contract("t1"), &crate::test_assignment(&contract("t1")))
            .unwrap();
        // No attempt recorded yet: the session cannot exist.
        assert!(matches!(
            store.add_session("t1", &session("s1", "ghost")),
            Err(StoreError::UnknownAttempt { .. })
        ));
    }

    #[test]
    fn list_ignores_foreign_files() {
        let dir = new_dir();
        let store = FileStore::new(&dir).unwrap();
        store
            .create(&contract("t1"), &crate::test_assignment(&contract("t1")))
            .unwrap();
        std::fs::write(dir.join("tasks").join("stray.txt"), b"junk").unwrap();
        std::fs::write(dir.join("tasks").join("t1.42.tmp"), b"partial").unwrap();
        let ids: Vec<_> = store
            .list()
            .unwrap()
            .into_iter()
            .map(|r| r.contract.id)
            .collect();
        assert_eq!(ids, vec!["t1"]);
    }

    #[test]
    fn invalid_task_ids_are_rejected_not_panics() {
        let dir = new_dir();
        let store = FileStore::new(&dir).unwrap();
        // Separators, traversal, Windows drive/alternate-stream syntax,
        // dots, NUL, and empty: none of these may reach the filesystem.
        for bad in [
            "", ".", "..", "a/b", "a\\b", "C:evil", "C:/evil", "x.json", "a:b", "a\0b", "a b",
            "a.b",
        ] {
            match store.get(bad) {
                Err(StoreError::InvalidTaskId(_)) => {}
                other => panic!("expected InvalidTaskId for {bad:?}, got {other:?}"),
            }
        }
        // A contract whose id is not a plain file name is rejected by
        // `create` the same way.
        let hostile = contract("..");
        assert!(matches!(
            store.create(&hostile, &crate::test_assignment(&hostile)),
            Err(StoreError::InvalidTaskId(_))
        ));
        // Nothing escaped: no sibling of the data dir was created, and
        // the tasks dir gained no record.
        assert!(!dir.parent().unwrap().join("tasks..json").exists());
        let ids = store
            .list()
            .unwrap()
            .into_iter()
            .map(|r| r.contract.id)
            .collect::<Vec<_>>();
        assert!(ids.is_empty());
    }

    #[test]
    fn attempt_must_match_task_and_sequence() {
        let dir = new_dir();
        let store = FileStore::new(&dir).unwrap();
        store
            .create(&contract("t1"), &crate::test_assignment(&contract("t1")))
            .unwrap();
        store.transition("t1", TaskEvent::Admit).unwrap();
        // A numbered attempt belonging to a different task is rejected.
        assert!(matches!(
            store.add_attempt("t1", &attempt("a1", "other-task", 1)),
            Err(StoreError::CrossTaskAttempt { .. })
        ));
        // The first attempt must be number 1.
        assert!(matches!(
            store.add_attempt("t1", &attempt("a1", "t1", 2)),
            Err(StoreError::BadAttemptNumber {
                expected: 1,
                got: 2,
                ..
            })
        ));
        store.add_attempt("t1", &attempt("a1", "t1", 1)).unwrap();
        // The next one must be 2, and the id must be fresh.
        assert!(matches!(
            store.add_attempt("t1", &attempt("a2", "t1", 1)),
            Err(StoreError::BadAttemptNumber {
                expected: 2,
                got: 1,
                ..
            })
        ));
        assert!(matches!(
            store.add_attempt("t1", &attempt("a1", "t1", 2)),
            Err(StoreError::DuplicateAttempt { .. })
        ));
        store.add_attempt("t1", &attempt("a2", "t1", 2)).unwrap();
        // A recorded attempt is updatable on its own task.
        store
            .update_attempt_state("t1", "a2", AttemptState::Running)
            .unwrap();
        assert_eq!(
            store.get("t1").unwrap().attempts[1].state,
            AttemptState::Running
        );
    }

    #[test]
    fn session_cannot_carry_a_foreign_attempt() {
        let dir = new_dir();
        let store = FileStore::new(&dir).unwrap();
        store
            .create(&contract("t1"), &crate::test_assignment(&contract("t1")))
            .unwrap();
        store.transition("t1", TaskEvent::Admit).unwrap();
        store.add_attempt("t1", &attempt("a1", "t1", 1)).unwrap();
        // A session referencing an attempt that is not recorded on this
        // task (i.e. an attempt of some other task) is rejected.
        assert!(matches!(
            store.add_session("t1", &session("s1", "a-from-t2")),
            Err(StoreError::UnknownAttempt { .. })
        ));
        // And a session on the recorded attempt works.
        store.add_session("t1", &session("s1", "a1")).unwrap();
        assert_eq!(store.get("t1").unwrap().sessions[0].attempt_id, "a1");
    }

    #[test]
    fn concurrent_mutations_do_not_lose_a_transition() {
        use std::sync::Arc;
        let dir = new_dir();
        let store = Arc::new(FileStore::new(&dir).unwrap());
        store
            .create(&contract("t1"), &crate::test_assignment(&contract("t1")))
            .unwrap();
        store.transition("t1", TaskEvent::Admit).unwrap();
        // Add 4 attempts from 4 threads against one shared handle. The
        // mutex serializes them, so whichever order they acquire the lock
        // in, the record must be a contiguous prefix 1..=k of the
        // sequence — no gaps, no duplicates, no lost writes.
        let handles: Vec<_> = (1..=4u32)
            .map(|n| {
                let store = Arc::clone(&store);
                std::thread::spawn(move || {
                    store
                        .add_attempt("t1", &attempt(&format!("a{n}"), "t1", n))
                        .is_ok()
                })
            })
            .collect();
        let ok: Vec<bool> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        // Exactly the thread that got the lock first for each number
        // succeeds; a racing caller may lose with BadAttemptNumber. The
        // record, however, must be a valid prefix 1..=k of the sequence.
        let rec = store.get("t1").unwrap();
        assert!(!rec.attempts.is_empty());
        for (i, a) in rec.attempts.iter().enumerate() {
            assert_eq!(
                a.attempt_number,
                i as u32 + 1,
                "sequence must stay contiguous"
            );
        }
        assert!(ok.iter().any(|&b| b), "at least one attempt must land");
    }

    #[test]
    fn attempt_state_moves_follow_central_table() {
        let dir = new_dir();
        let store = FileStore::new(&dir).unwrap();
        store
            .create(&contract("t1"), &crate::test_assignment(&contract("t1")))
            .unwrap();
        store.transition("t1", TaskEvent::Admit).unwrap();
        store.add_attempt("t1", &attempt("a1", "t1", 1)).unwrap();
        store
            .update_attempt_state("t1", "a1", AttemptState::Running)
            .unwrap();
        // Regression and jump-over edges are rejected exactly as in core.
        assert!(store
            .update_attempt_state("t1", "a1", AttemptState::Pending)
            .is_err());
        store
            .update_attempt_state("t1", "a1", AttemptState::CandidateReady)
            .unwrap();
        store
            .update_attempt_state("t1", "a1", AttemptState::Succeeded)
            .unwrap();
        // Terminal attempts are immutable.
        assert!(matches!(
            store.update_attempt_state("t1", "a1", AttemptState::Running),
            Err(StoreError::TerminalAttempt { .. })
        ));
        assert_eq!(
            store.get("t1").unwrap().attempts[0].state,
            AttemptState::Succeeded
        );
    }

    #[test]
    fn session_state_moves_follow_central_table() {
        let dir = new_dir();
        let store = FileStore::new(&dir).unwrap();
        store
            .create(&contract("t1"), &crate::test_assignment(&contract("t1")))
            .unwrap();
        store.transition("t1", TaskEvent::Admit).unwrap();
        store.add_attempt("t1", &attempt("a1", "t1", 1)).unwrap();
        store.add_session("t1", &session("s1", "a1")).unwrap();
        store
            .update_session_state("t1", "s1", SessionState::Running)
            .unwrap();
        // No state is ever undone.
        assert!(store
            .update_session_state("t1", "s1", SessionState::Spawning)
            .is_err());
        store
            .update_session_state("t1", "s1", SessionState::Exited)
            .unwrap();
        assert!(matches!(
            store.update_session_state("t1", "s1", SessionState::Aborted),
            Err(StoreError::TerminalSession { .. })
        ));
        assert_eq!(
            store.get("t1").unwrap().sessions[0].state,
            SessionState::Exited
        );
    }

    #[test]
    fn new_attempt_requires_queued_task() {
        let dir = new_dir();
        let store = FileStore::new(&dir).unwrap();
        store
            .create(&contract("t1"), &crate::test_assignment(&contract("t1")))
            .unwrap();
        // Not yet admitted: no attempt can exist.
        let before = store.get("t1").unwrap();
        assert!(matches!(
            store.add_attempt("t1", &attempt("a1", "t1", 1)),
            Err(StoreError::NotAcceptingAttempts(TaskState::Created))
        ));
        assert_eq!(store.get("t1").unwrap(), before, "version must not move");
        // Settled task: no attempt can resurrect it.
        store.transition("t1", TaskEvent::Admit).unwrap();
        store.add_attempt("t1", &attempt("a1", "t1", 1)).unwrap();
        drive(&store, "t1", TaskState::Queued, TaskState::Succeeded);
        let before = store.get("t1").unwrap();
        assert!(matches!(
            store.add_attempt("t1", &attempt("a2", "t1", 2)),
            Err(StoreError::NotAcceptingAttempts(TaskState::Succeeded))
        ));
        assert_eq!(store.get("t1").unwrap(), before, "version must not move");
    }

    #[test]
    fn new_attempt_must_be_pending_with_nonempty_id() {
        let dir = new_dir();
        let store = FileStore::new(&dir).unwrap();
        store
            .create(&contract("t1"), &crate::test_assignment(&contract("t1")))
            .unwrap();
        store.transition("t1", TaskEvent::Admit).unwrap();
        let before = store.get("t1").unwrap();
        let mut running = attempt("a1", "t1", 1);
        running.state = AttemptState::Running;
        assert!(matches!(
            store.add_attempt("t1", &running),
            Err(StoreError::AttemptNotPending {
                state: AttemptState::Running,
                ..
            })
        ));
        assert!(matches!(
            store.add_attempt("t1", &attempt("", "t1", 1)),
            Err(StoreError::EmptyAttemptId { .. })
        ));
        assert_eq!(store.get("t1").unwrap(), before, "version must not move");
        store.add_attempt("t1", &attempt("a1", "t1", 1)).unwrap();
        assert_eq!(store.get("t1").unwrap().attempts.len(), 1);
    }

    #[test]
    fn new_session_must_start_spawning() {
        let dir = new_dir();
        let store = FileStore::new(&dir).unwrap();
        store
            .create(&contract("t1"), &crate::test_assignment(&contract("t1")))
            .unwrap();
        store.transition("t1", TaskEvent::Admit).unwrap();
        store.add_attempt("t1", &attempt("a1", "t1", 1)).unwrap();
        let mut running = session("s1", "a1");
        running.state = SessionState::Running;
        assert!(matches!(
            store.add_session("t1", &running),
            Err(StoreError::SessionNotSpawning {
                state: SessionState::Running,
                ..
            })
        ));
        assert!(store.get("t1").unwrap().sessions.is_empty());
        store.add_session("t1", &session("s1", "a1")).unwrap();
        assert_eq!(store.get("t1").unwrap().sessions.len(), 1);
    }

    #[test]
    fn malformed_stored_attempt_is_not_linked_to_new_rows() {
        // Simulate a record whose attempt row names a foreign task (a
        // legacy or corrupted row): neither sessions nor state updates may
        // accept it.
        let dir = new_dir();
        let store = FileStore::new(&dir).unwrap();
        store
            .create(&contract("t1"), &crate::test_assignment(&contract("t1")))
            .unwrap();
        store.transition("t1", TaskEvent::Admit).unwrap();
        store.add_attempt("t1", &attempt("a1", "t1", 1)).unwrap();
        let path = dir.join("tasks").join("t1.json");
        let mut rec: TaskRecord =
            serde_json::from_str(std::fs::read_to_string(&path).unwrap().as_str()).unwrap();
        rec.attempts[0].task_id = "other".into();
        std::fs::write(&path, serde_json::to_vec_pretty(&rec).unwrap()).unwrap();
        // A fresh handle (the reopen) must refuse the malformed row.
        let store = FileStore::new(&dir).unwrap();
        assert!(matches!(
            store.add_session("t1", &session("s1", "a1")),
            Err(StoreError::MalformedAttempt { .. })
        ));
        assert!(matches!(
            store.update_attempt_state("t1", "a1", AttemptState::Running),
            Err(StoreError::CrossTaskAttempt { .. })
        ));
    }

    #[test]
    fn concurrent_creates_same_id_exactly_one_wins() {
        use std::sync::Arc;
        let dir = new_dir();
        let store = Arc::new(FileStore::new(&dir).unwrap());
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let store = Arc::clone(&store);
                std::thread::spawn(move || {
                    store
                        .create(&contract("dup"), &crate::test_assignment(&contract("dup")))
                        .is_ok()
                })
            })
            .collect();
        let ok: Vec<bool> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        assert_eq!(
            ok.iter().filter(|&&b| b).count(),
            1,
            "exactly one create may win: {ok:?}"
        );
        // The winner's record is well-formed; no temp files leaked in.
        let rec = store.get("dup").unwrap();
        assert_eq!(rec.contract.id, "dup");
    }
}
