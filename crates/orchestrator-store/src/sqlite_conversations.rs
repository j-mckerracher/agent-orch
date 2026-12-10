//! SQLite persistence for orchestrator conversations (M7-08).
//!
//! A conversation is a transcript between the user and the orchestrator, either
//! global or scoped to one workstream. The transcript is data only: this module
//! never touches tasks, approvals, deliveries, or policy, and nothing stored
//! here is read back as a command.
//!
//! # Ordering and recovery
//!
//! - `conversation_entries.sequence` is the replay cursor. Entries are
//!   append-only (enforced by triggers), so a cursor read after a restart sees
//!   the same history in the same order. The one exception is a history clear
//!   (DPES-1105, see [`SqliteStore::clear_conversation_history`]), which deletes
//!   a conversation's rows and advances its `clear_generation`.
//! - A conversation has at most one `running` turn. A message that arrives while
//!   a turn runs is refused ([`ConversationError::TurnRunning`]); that keeps a
//!   reply correlated with exactly one message.
//! - Every turn ends in exactly one terminal state. The state change and its
//!   terminal entry commit together, so a late reply chunk after cancel or
//!   failure is refused rather than appended.
//! - The store owns the transcript. It does not own the runtime that produced a
//!   reply. [`SqliteStore::interrupt_open_conversation_turns`] marks any turn
//!   still `running` after a restart as failed with `interrupted_by_restart`;
//!   runtime state is never trusted or resumed.
//!
//! # Workstream seam (M7-07)
//!
//! M7-07 owns the workstream entity. This module stores `workstream_id` as an
//! opaque, non-empty string and does not check that it exists. The daemon
//! resolves it through `WorkstreamDirectory` before a conversation is created.
//! M7-07 may add a foreign key in its own migration; nothing here changes.

use std::fmt;
use std::future::Future;

use orchestrator_core::memory::MemoryScope;
use orchestrator_core::orchestrator_action::{Action, ActionBlock, Rejection};
use orchestrator_core::permission::PermissionLevel;
use sqlx::sqlite::SqliteRow;
use sqlx::Row;
use sqlx::SqlitePool;

use crate::sqlite_actions::{
    delete_scope_proposals, insert_block_proposals, ActionBlockOutcome, TurnBlock,
};
use crate::sqlite_attachments::{insert_attachments, NewAttachment};
use crate::sqlite_conversation_usage::TurnTrigger;
use crate::sqlite_history::{
    record_audit, set_clear_gate, tombstone_conversation_sends, ClearOutcome,
};
use crate::sqlite_thinking::{tool_finished_body, tool_started_body, THINKING_TRUNCATED_MARKER};
use crate::sqlite_turn_links::record_turn_links;
use crate::sqlite_turn_outcomes::{
    block_outcome, encode_ledger, limit_refusals, refusals, stored_entries, stored_ledger,
    unpositioned, ActionDisposition, StoredOutcome, ACTIONS_NOT_NEGOTIATED,
    MAX_IN_TURN_LEDGER_ENTRIES, NO_ACTIONS_STORED, PROPOSAL_LIMIT_EXCEEDED, REJECTED_UNSPECIFIED,
};
use crate::sqlite_wake::delete_scope_wake_records;
use crate::{SqliteStore, StoreError};

/// Largest accepted user message, in bytes.
pub const MAX_CONVERSATION_MESSAGE_BYTES: usize = 8 * 1024;
/// Largest single reply chunk, in bytes.
pub const MAX_REPLY_CHUNK_BYTES: usize = 16 * 1024;
/// Largest total reply for one turn, in bytes.
pub const MAX_REPLY_BYTES_PER_TURN: usize = 256 * 1024;
/// Largest total thinking for one turn, in bytes. Thinking has its own budget so it never
/// takes room from the reply.
pub const MAX_THINKING_BYTES_PER_TURN: usize = 1024 * 1024;
/// Most `tool_started` entries one turn or session stores. The next start stores one
/// `{"truncated": true}` marker entry and every later start is dropped.
pub const MAX_TOOL_STARTS: usize = 400;
/// Largest accepted workstream identifier, in bytes.
pub const MAX_WORKSTREAM_ID_BYTES: usize = 128;
/// Most queued follow-up messages held per conversation while a turn is running.
pub const MAX_QUEUED_CONVERSATION_MESSAGES: usize = 10;

/// Error code recorded when a restart interrupted a running turn.
pub const INTERRUPTED_BY_RESTART: &str = "interrupted_by_restart";

/// What a conversation is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConversationTarget {
    Global,
    /// Opaque reference resolved by M7-07.
    Workstream(String),
}

impl ConversationTarget {
    pub(crate) fn id(&self) -> String {
        match self {
            Self::Global => "conversation:global".to_owned(),
            Self::Workstream(id) => format!("conversation:workstream:{id}"),
        }
    }

    /// The scope of this conversation's preferences and learnings (migration 0068).
    pub fn memory_scope(&self) -> MemoryScope {
        match self {
            Self::Global => MemoryScope::Global,
            Self::Workstream(id) => MemoryScope::Workstream(id.clone()),
        }
    }

    fn parts(&self) -> (&'static str, Option<&str>) {
        match self {
            Self::Global => ("global", None),
            Self::Workstream(id) => ("workstream", Some(id.as_str())),
        }
    }

    fn validate(&self) -> Result<(), ConversationError> {
        match self {
            Self::Workstream(id)
                if id.is_empty()
                    || id.len() > MAX_WORKSTREAM_ID_BYTES
                    || id.chars().any(char::is_control) =>
            {
                Err(ConversationError::InvalidInput("workstream id"))
            }
            _ => Ok(()),
        }
    }
}

/// What storing the one action a running turn proposed in-turn came to (DPES-1360).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InTurnStored {
    /// The card's id: the new card, or the pending card an identical request matched.
    Card(String),
    /// The action was refused and stored no card. The reason it was refused with.
    Refused(String),
    /// The turn is no longer running, so nothing was stored.
    TurnClosed,
    /// The turn or its conversation already holds the most cards it may, or its ledger is full, so
    /// nothing was stored.
    Full,
}

/// Lifecycle of one turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnState {
    Running,
    Completed,
    Failed,
    Cancelled,
}

impl TurnState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    fn parse(value: &str) -> Result<Self, StoreError> {
        match value {
            "running" => Ok(Self::Running),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            "cancelled" => Ok(Self::Cancelled),
            other => Err(corrupt(format!("unknown turn state {other}"))),
        }
    }
}

/// How a running turn ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnOutcome {
    Completed,
    /// Stable, machine-readable code (1-64 bytes). Never free-form runtime text.
    Failed(String),
    Cancelled,
}

/// One message or reply fragment in a transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationEntry {
    pub sequence: i64,
    pub id: String,
    pub conversation_id: String,
    pub turn_id: String,
    /// `user_message`, `reply_chunk`, `thinking_chunk`, `tool_started`, `tool_finished`,
    /// `turn_completed`, `turn_failed`, or `turn_cancelled`.
    pub kind: String,
    /// `user`, `orchestrator`, or `system`.
    pub author: String,
    pub body: String,
    pub error_code: Option<String>,
    pub created_at: String,
}

/// The permission level a turn was started with and the argument profile it
/// ran with (DPES-1105). A turn from before permission levels has none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnPermission {
    pub level: PermissionLevel,
    pub profile: String,
}

/// One user message and the reply it produces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationTurn {
    pub id: String,
    pub conversation_id: String,
    pub state: TurnState,
    pub error_code: Option<String>,
    pub runtime_name: String,
    pub runtime_version: String,
    pub reply_bytes: u64,
    /// The level the turn ran with. `None` for a turn from before permission levels.
    pub permission_level: Option<PermissionLevel>,
    /// The argument profile the turn ran with, such as `codex:auto:v1`.
    pub permission_profile: Option<String>,
    /// What the reply's action block did. `None` when the reply had no block, or the
    /// turn predates migration 0037.
    pub action_block: Option<ActionBlockOutcome>,
    /// Bounded reason lines for refused actions or a rejected whole action block.
    pub action_rejections: Option<String>,
    /// The reply's action outcome ledger as JSON (DPES-1359), read with
    /// [`SqliteStore::turn_action_outcomes`]. `None` when the reply had no action block.
    pub action_outcomes: Option<String>,
    /// What opened the turn: a user message, or an automatic wake (DPES-1105 phase 3).
    pub trigger: TurnTrigger,
    /// Daemon-chosen detail recorded on the turn's terminal entry (for example `user_stop`),
    /// or `None` when the turn is still running or finished with no detail.
    pub detail: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// A new turn and the user message that opened it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BegunTurn {
    pub turn: ConversationTurn,
    pub user_entry: ConversationEntry,
    /// False when `turn_id` already existed and the stored turn is returned.
    pub created: bool,
}

/// One bounded read of a transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationPage {
    /// Absent until the first message creates the conversation.
    pub conversation_id: Option<String>,
    pub entries: Vec<ConversationEntry>,
    /// Newest sequence in this conversation; 0 when it is empty.
    pub latest_sequence: i64,
    pub latest_turn: Option<ConversationTurn>,
    /// Incremented by every history clear of this conversation; 0 before the first.
    pub clear_generation: i64,
}

/// One queued follow-up message waiting for a conversation's running turn to finish.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedConversationMessage {
    pub id: String,
    pub conversation_id: String,
    pub idempotency_key: String,
    pub text: String,
    pub selection_json: Option<String>,
    pub mode_json: String,
    pub actions: bool,
    pub created_at: String,
}

/// A conversation's composer selection (DPES-1108 phase 8), as `composer_selection` reads it.
/// `selection_json` is the agent, model and effort as a serialized choice, or `None` for the
/// daemon's default agent. `mode_json` is the stored mode request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComposerSelectionRow {
    pub selection_json: Option<String>,
    pub mode_json: String,
    pub updated_at: String,
}

/// A conversation mutation failed.
#[derive(Debug)]
pub enum ConversationError {
    Store(StoreError),
    /// The conversation already has a running turn.
    TurnRunning {
        turn_id: String,
    },
    TurnNotFound,
    /// A native steer may have reached the agent but was not confirmed.
    SteerUnconfirmed,
    /// The agent refused a native steer, so the message was not delivered. Carries the agent's reason.
    SteerRefused(String),
    /// The turn is no longer running, so it accepts no more output.
    TurnNotRunning(TurnState),
    /// The reply would exceed the per-turn or per-chunk bound.
    ReplyTooLarge,
    /// The turn's thinking reached its bound. The turn itself is unaffected.
    ThinkingFull,
    InvalidInput(&'static str),
    /// The conversation already holds [`MAX_QUEUED_CONVERSATION_MESSAGES`] queued messages.
    QueueFull,
    /// The agent and route cannot carry the message's images. Nothing was written.
    ImagesUnsupported {
        agent: String,
        detail: String,
    },
    /// The agent cannot read the message's attached files at the level it runs. Nothing was written.
    FilesUnsupported {
        agent: String,
    },
}

impl fmt::Display for ConversationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(error) => write!(formatter, "{error}"),
            Self::TurnRunning { turn_id } => {
                write!(formatter, "conversation already has running turn {turn_id}")
            }
            Self::TurnNotFound => formatter.write_str("conversation turn not found"),
            Self::SteerUnconfirmed => formatter.write_str("steer delivery is unconfirmed"),
            Self::SteerRefused(reason) => write!(formatter, "steer refused: {reason}"),
            Self::TurnNotRunning(state) => {
                write!(
                    formatter,
                    "turn is {} and accepts no output",
                    state.as_str()
                )
            }
            Self::ReplyTooLarge => formatter.write_str("reply exceeds its size bound"),
            Self::ThinkingFull => formatter.write_str("thinking exceeds its size bound"),
            Self::InvalidInput(field) => write!(formatter, "invalid {field}"),
            Self::QueueFull => formatter.write_str("conversation queue is full"),
            Self::ImagesUnsupported { agent, detail } => {
                write!(formatter, "{agent} cannot carry images: {detail}")
            }
            Self::FilesUnsupported { agent } => {
                write!(formatter, "{agent} cannot read attached files")
            }
        }
    }
}

impl std::error::Error for ConversationError {}

impl From<StoreError> for ConversationError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

impl From<sqlx::Error> for ConversationError {
    fn from(error: sqlx::Error) -> Self {
        Self::Store(StoreError::Database(error))
    }
}

macro_rules! entry_columns {
    () => {
        "sequence, id, conversation_id, turn_id, kind, author, body, error_code, created_at"
    };
}
macro_rules! turn_columns {
    () => {
        "id, conversation_id, state, error_code, runtime_name, runtime_version, reply_bytes, \
         permission_level, permission_profile, action_block, action_rejections, \
         action_outcomes, trigger_kind, \
         (SELECT body FROM conversation_entries WHERE id = conversation_turns.id || ':end') AS detail, \
         created_at, updated_at"
    };
}

impl SqliteStore {
    /// Record a user message and open the turn that will answer it.
    ///
    /// The conversation is created on first use. The conversation row, turn row
    /// and user entry commit together. Calling again with the same `turn_id`
    /// returns the stored turn unchanged (`created == false`).
    pub fn begin_conversation_turn(
        &self,
        target: &ConversationTarget,
        turn_id: &str,
        text: &str,
        runtime_name: &str,
        runtime_version: &str,
    ) -> Result<BegunTurn, ConversationError> {
        self.begin_conversation_turn_as(
            target,
            turn_id,
            text,
            runtime_name,
            runtime_version,
            TurnTrigger::User,
            Vec::new(),
        )
    }

    /// Like [`Self::begin_conversation_turn`], and records what opened the turn. A wake
    /// turn (DPES-1105 phase 3) stores its opening text, written by the daemon, as the
    /// opening entry and is marked by [`TurnTrigger::Wake`].
    /// Its images are written in the same transaction as the message. The text may be empty when
    /// there are images.
    #[allow(clippy::too_many_arguments)]
    pub fn begin_conversation_turn_as(
        &self,
        target: &ConversationTarget,
        turn_id: &str,
        text: &str,
        runtime_name: &str,
        runtime_version: &str,
        trigger: TurnTrigger,
        attachments: Vec<NewAttachment>,
    ) -> Result<BegunTurn, ConversationError> {
        target.validate()?;
        if turn_id.is_empty() || runtime_name.is_empty() || runtime_version.is_empty() {
            return Err(ConversationError::InvalidInput("turn or runtime identity"));
        }
        // A message needs text or images, and its text may be empty when it has images.
        if (text.trim().is_empty() && attachments.is_empty())
            || text.len() > MAX_CONVERSATION_MESSAGE_BYTES
        {
            return Err(ConversationError::InvalidInput("message"));
        }
        let conversation_id = target.id();
        let (kind, workstream_id) = target.parts();
        let workstream_id = workstream_id.map(str::to_owned);
        let (turn_id, text) = (turn_id.to_owned(), text.to_owned());
        let (runtime_name, runtime_version) = (runtime_name.to_owned(), runtime_version.to_owned());
        conversation_call(self, move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            if let Some(turn) = load_turn(&mut transaction, &turn_id).await? {
                if turn.conversation_id != conversation_id {
                    return Err(ConversationError::InvalidInput("turn id"));
                }
                let user_entry = load_entry(&mut transaction, &format!("{turn_id}:user")).await?;
                transaction.commit().await?;
                return Ok(BegunTurn {
                    turn,
                    user_entry,
                    created: false,
                });
            }
            sqlx::query(
                "INSERT INTO conversations (id, target_kind, workstream_id) VALUES (?, ?, ?) \
                 ON CONFLICT(id) DO NOTHING",
            )
            .bind(&conversation_id)
            .bind(kind)
            .bind(&workstream_id)
            .execute(&mut *transaction)
            .await?;
            let running: Option<String> = sqlx::query_scalar(
                "SELECT id FROM conversation_turns WHERE conversation_id = ? AND state = 'running'",
            )
            .bind(&conversation_id)
            .fetch_optional(&mut *transaction)
            .await?;
            if let Some(running) = running {
                return Err(ConversationError::TurnRunning { turn_id: running });
            }
            sqlx::query(
                "INSERT INTO conversation_turns \
                 (id, conversation_id, state, runtime_name, runtime_version, trigger_kind) \
                 VALUES (?, ?, 'running', ?, ?, ?)",
            )
            .bind(&turn_id)
            .bind(&conversation_id)
            .bind(&runtime_name)
            .bind(&runtime_version)
            .bind(trigger.as_str())
            .execute(&mut *transaction)
            .await?;
            let user_entry = insert_entry(
                &mut transaction,
                &format!("{turn_id}:user"),
                &conversation_id,
                &turn_id,
                "user_message",
                "user",
                &text,
                None,
            )
            .await?;
            insert_attachments(
                &mut transaction,
                &conversation_id,
                &turn_id,
                &user_entry.id,
                &attachments,
            )
            .await?;
            let turn = load_turn(&mut transaction, &turn_id)
                .await?
                .ok_or_else(|| corrupt("turn missing after insert".to_owned()))?;
            transaction.commit().await?;
            Ok(BegunTurn {
                turn,
                user_entry,
                created: true,
            })
        })
    }

    /// Record a delivered steer on its original turn, even if the turn finished while the
    /// agent's acknowledgement was in flight. The entry id makes retries idempotent.
    pub fn append_conversation_steer(
        &self,
        turn_id: &str,
        entry_id: &str,
        text: &str,
    ) -> Result<ConversationEntry, ConversationError> {
        if entry_id.is_empty()
            || text.trim().is_empty()
            || text.len() > MAX_CONVERSATION_MESSAGE_BYTES
        {
            return Err(ConversationError::InvalidInput("message"));
        }
        let (turn_id, entry_id, text) = (turn_id.to_owned(), entry_id.to_owned(), text.to_owned());
        conversation_call(self, move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let turn = load_turn(&mut transaction, &turn_id)
                .await?
                .ok_or(ConversationError::TurnNotFound)?;
            if let Some(entry) = sqlx::query(concat!(
                "SELECT ",
                entry_columns!(),
                " FROM conversation_entries WHERE id = ?"
            ))
            .bind(&entry_id)
            .fetch_optional(&mut *transaction)
            .await?
            {
                let entry = decode_entry(entry)?;
                if entry.turn_id != turn_id || entry.kind != "user_message" || entry.body != text {
                    return Err(ConversationError::InvalidInput("steer id"));
                }
                transaction.commit().await?;
                return Ok(entry);
            }
            let entry = insert_entry(
                &mut transaction,
                &entry_id,
                &turn.conversation_id,
                &turn_id,
                "user_message",
                "user",
                &text,
                None,
            )
            .await?;
            transaction.commit().await?;
            Ok(entry)
        })
    }

    /// The user side of an exchange: the messages a turn holds, in the order they were sent, one
    /// paragraph apart. An empty message adds no words, so an image-only opening adds none. The
    /// history a later turn is shown, approval evidence and task provenance all read a turn this way.
    pub fn joined_user_words<'a>(bodies: impl IntoIterator<Item = &'a str>) -> String {
        bodies
            .into_iter()
            .filter(|body| !body.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    /// The words of every user message a turn holds, joined as [`SqliteStore::joined_user_words`]
    /// joins them. `None` when the turn holds no user message, or once a history clear deleted them.
    pub fn turn_user_words(&self, turn_id: &str) -> Result<Option<String>, StoreError> {
        let turn_id = turn_id.to_owned();
        self.call_read(move |pool| async move {
            let bodies: Vec<String> = sqlx::query_scalar(
                "SELECT body FROM conversation_entries \
                 WHERE turn_id = ? AND kind = 'user_message' ORDER BY sequence",
            )
            .bind(turn_id)
            .fetch_all(&pool)
            .await?;
            Ok((!bodies.is_empty()).then(|| Self::joined_user_words(bodies.iter().map(String::as_str))))
        })
    }

    /// Append one reply fragment to a running turn.
    ///
    /// Refused once the turn is terminal, so output that arrives after cancel,
    /// failure, or a restart never enters the transcript.
    pub fn append_reply_chunk(
        &self,
        turn_id: &str,
        text: &str,
    ) -> Result<ConversationEntry, ConversationError> {
        if text.is_empty() {
            return Err(ConversationError::InvalidInput("reply chunk"));
        }
        if text.len() > MAX_REPLY_CHUNK_BYTES {
            return Err(ConversationError::ReplyTooLarge);
        }
        let (turn_id, text) = (turn_id.to_owned(), text.to_owned());
        conversation_call(self, move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let turn = load_turn(&mut transaction, &turn_id)
                .await?
                .ok_or(ConversationError::TurnNotFound)?;
            if turn.state != TurnState::Running {
                return Err(ConversationError::TurnNotRunning(turn.state));
            }
            let total = turn.reply_bytes + text.len() as u64;
            if total > MAX_REPLY_BYTES_PER_TURN as u64 {
                return Err(ConversationError::ReplyTooLarge);
            }
            let chunks: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM conversation_entries WHERE turn_id = ? AND kind = 'reply_chunk'",
            )
            .bind(&turn_id)
            .fetch_one(&mut *transaction)
            .await?;
            let entry = insert_entry(
                &mut transaction,
                &format!("{turn_id}:chunk:{}", chunks + 1),
                &turn.conversation_id,
                &turn_id,
                "reply_chunk",
                "orchestrator",
                &text,
                None,
            )
            .await?;
            sqlx::query(
                "UPDATE conversation_turns SET reply_bytes = ?, updated_at = CURRENT_TIMESTAMP \
                 WHERE id = ?",
            )
            .bind(i64::try_from(total).unwrap_or(i64::MAX))
            .bind(&turn_id)
            .execute(&mut *transaction)
            .await?;
            transaction.commit().await?;
            Ok(entry)
        })
    }

    /// Append one thinking fragment to a running turn, mirroring [`Self::append_reply_chunk`]
    /// with its own budget: `thinking_bytes` counts it and `reply_bytes` never does.
    ///
    /// When the fragment would pass [`MAX_THINKING_BYTES_PER_TURN`], the first such call stores
    /// one final `[thinking truncated: limit reached]` entry; that call and every later one
    /// return [`ConversationError::ThinkingFull`]. The turn stays running.
    pub fn append_thinking_chunk(
        &self,
        turn_id: &str,
        text: &str,
    ) -> Result<ConversationEntry, ConversationError> {
        if text.is_empty() {
            return Err(ConversationError::InvalidInput("thinking chunk"));
        }
        if text.len() > MAX_REPLY_CHUNK_BYTES {
            return Err(ConversationError::ReplyTooLarge);
        }
        let (turn_id, text) = (turn_id.to_owned(), text.to_owned());
        conversation_call(self, move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let turn = load_turn(&mut transaction, &turn_id)
                .await?
                .ok_or(ConversationError::TurnNotFound)?;
            if turn.state != TurnState::Running {
                return Err(ConversationError::TurnNotRunning(turn.state));
            }
            let marker_id = format!("{turn_id}:think:truncated");
            let (used, marked): (i64, bool) = sqlx::query_as(
                "SELECT thinking_bytes, EXISTS (SELECT 1 FROM conversation_entries WHERE id = ?) \
                 FROM conversation_turns WHERE id = ?",
            )
            .bind(&marker_id)
            .bind(&turn_id)
            .fetch_one(&mut *transaction)
            .await?;
            if marked {
                return Err(ConversationError::ThinkingFull);
            }
            let total = used + text.len() as i64;
            if total > MAX_THINKING_BYTES_PER_TURN as i64 {
                insert_entry(
                    &mut transaction,
                    &marker_id,
                    &turn.conversation_id,
                    &turn_id,
                    "thinking_chunk",
                    "orchestrator",
                    THINKING_TRUNCATED_MARKER,
                    None,
                )
                .await?;
                transaction.commit().await?;
                return Err(ConversationError::ThinkingFull);
            }
            let chunks: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM conversation_entries WHERE turn_id = ? AND kind = 'thinking_chunk'",
            )
            .bind(&turn_id)
            .fetch_one(&mut *transaction)
            .await?;
            let entry = insert_entry(
                &mut transaction,
                &format!("{turn_id}:think:{}", chunks + 1),
                &turn.conversation_id,
                &turn_id,
                "thinking_chunk",
                "orchestrator",
                &text,
                None,
            )
            .await?;
            sqlx::query(
                "UPDATE conversation_turns SET thinking_bytes = ?, updated_at = CURRENT_TIMESTAMP \
                 WHERE id = ?",
            )
            .bind(total)
            .bind(&turn_id)
            .execute(&mut *transaction)
            .await?;
            transaction.commit().await?;
            Ok(entry)
        })
    }

    /// Append a `tool_started` entry to a running turn. Returns `None` when the entry was
    /// not stored: the tool id was already stored, or the turn hit [`MAX_TOOL_STARTS`] (the
    /// first start past it stores one `{"truncated": true}` marker instead).
    pub fn append_tool_started(
        &self,
        turn_id: &str,
        tool_id: &str,
        name: &str,
        summary: &str,
    ) -> Result<Option<ConversationEntry>, ConversationError> {
        let body = tool_started_body(tool_id, name, summary)
            .ok_or(ConversationError::InvalidInput("tool call"))?;
        let (turn_id, tool_id) = (turn_id.to_owned(), tool_id.to_owned());
        conversation_call(self, move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let turn = load_turn(&mut transaction, &turn_id)
                .await?
                .ok_or(ConversationError::TurnNotFound)?;
            if turn.state != TurnState::Running {
                return Err(ConversationError::TurnNotRunning(turn.state));
            }
            let count: i64 =
                sqlx::query_scalar("SELECT activity_count FROM conversation_turns WHERE id = ?")
                    .bind(&turn_id)
                    .fetch_one(&mut *transaction)
                    .await?;
            let limit = MAX_TOOL_STARTS as i64;
            if count > limit {
                return Ok(None);
            }
            let (id, body) = if count == limit {
                (
                    format!("{turn_id}:tool:truncated"),
                    r#"{"truncated":true}"#.to_owned(),
                )
            } else {
                (format!("{turn_id}:tool:start:{tool_id}"), body)
            };
            let stored: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM conversation_entries WHERE id = ?)",
            )
            .bind(&id)
            .fetch_one(&mut *transaction)
            .await?;
            if stored {
                return Ok(None);
            }
            let entry = insert_entry(
                &mut transaction,
                &id,
                &turn.conversation_id,
                &turn_id,
                "tool_started",
                "orchestrator",
                &body,
                None,
            )
            .await?;
            sqlx::query(
                "UPDATE conversation_turns SET activity_count = activity_count + 1, \
                 updated_at = CURRENT_TIMESTAMP WHERE id = ?",
            )
            .bind(&turn_id)
            .execute(&mut *transaction)
            .await?;
            transaction.commit().await?;
            Ok(Some(entry))
        })
    }

    /// Append a `tool_finished` entry to a running turn. Returns `None` unless the matching
    /// `tool_started` entry was stored and has no finish yet.
    pub fn append_tool_finished(
        &self,
        turn_id: &str,
        tool_id: &str,
        ok: bool,
        summary: &str,
    ) -> Result<Option<ConversationEntry>, ConversationError> {
        let body = tool_finished_body(tool_id, ok, summary)
            .ok_or(ConversationError::InvalidInput("tool call"))?;
        let (turn_id, tool_id) = (turn_id.to_owned(), tool_id.to_owned());
        conversation_call(self, move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let turn = load_turn(&mut transaction, &turn_id)
                .await?
                .ok_or(ConversationError::TurnNotFound)?;
            if turn.state != TurnState::Running {
                return Err(ConversationError::TurnNotRunning(turn.state));
            }
            let started = format!("{turn_id}:tool:start:{tool_id}");
            let finished = format!("{turn_id}:tool:end:{tool_id}");
            let ready: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM conversation_entries WHERE id = ?) \
                 AND NOT EXISTS (SELECT 1 FROM conversation_entries WHERE id = ?)",
            )
            .bind(&started)
            .bind(&finished)
            .fetch_one(&mut *transaction)
            .await?;
            if !ready {
                return Ok(None);
            }
            let entry = insert_entry(
                &mut transaction,
                &finished,
                &turn.conversation_id,
                &turn_id,
                "tool_finished",
                "orchestrator",
                &body,
                None,
            )
            .await?;
            transaction.commit().await?;
            Ok(Some(entry))
        })
    }

    /// The newest `limit` entries of a conversation that a prompt's history is built from
    /// (`user_message`, `reply_chunk`, `turn_completed`), oldest first. Thinking and tool
    /// entries are left out, so a tool-heavy turn cannot push earlier exchanges out of the window.
    pub fn conversation_history_entries(
        &self,
        target: &ConversationTarget,
        limit: usize,
    ) -> Result<Vec<ConversationEntry>, ConversationError> {
        target.validate()?;
        let limit = i64::try_from(limit).map_err(|_| StoreError::InvalidEventLimit)?;
        let conversation_id = target.id();
        conversation_call_read(self, move |pool| async move {
            let rows = sqlx::query(concat!(
                "SELECT ",
                entry_columns!(),
                " FROM conversation_entries WHERE conversation_id = ? \
                 AND kind IN ('user_message', 'reply_chunk', 'turn_completed') \
                 ORDER BY sequence DESC LIMIT ?"
            ))
            .bind(&conversation_id)
            .bind(limit)
            .fetch_all(&pool)
            .await?;
            let mut entries = rows
                .into_iter()
                .map(decode_entry)
                .collect::<Result<Vec<_>, _>>()?;
            entries.reverse();
            Ok(entries)
        })
    }

    /// The newest `turns` turns opened by `trigger` in a conversation, with their history
    /// entries (`user_message`, `reply_chunk`, `turn_completed`), oldest first. Each trigger has
    /// its own window, so a run of wake turns never pushes an older user turn out (DPES-1220).
    pub fn conversation_history_by_trigger(
        &self,
        target: &ConversationTarget,
        trigger: TurnTrigger,
        turns: usize,
    ) -> Result<Vec<ConversationEntry>, ConversationError> {
        target.validate()?;
        let turns = i64::try_from(turns).map_err(|_| StoreError::InvalidEventLimit)?;
        let conversation_id = target.id();
        let trigger = trigger.as_str();
        conversation_call_read(self, move |pool| async move {
            let rows = sqlx::query(concat!(
                "SELECT ",
                entry_columns!(),
                " FROM conversation_entries WHERE conversation_id = ?1 \
                 AND kind IN ('user_message', 'reply_chunk', 'turn_completed') \
                 AND turn_id IN (SELECT e.turn_id FROM conversation_entries e \
                 JOIN conversation_turns t ON t.id = e.turn_id \
                 WHERE e.conversation_id = ?1 AND e.id = t.id || ':user' \
                 AND t.trigger_kind = ?2 ORDER BY e.sequence DESC LIMIT ?3) \
                 ORDER BY sequence"
            ))
            .bind(&conversation_id)
            .bind(trigger)
            .bind(turns)
            .fetch_all(&pool)
            .await?;
            let entries = rows
                .into_iter()
                .map(decode_entry)
                .collect::<Result<Vec<_>, _>>()?;
            Ok(entries)
        })
    }

    /// Record the permission level and profile a turn launched with. Called once,
    /// after the agent started, so a turn that never launched records none.
    /// Recording does not depend on the turn's state: the agent may finish
    /// before this call returns.
    pub fn record_conversation_turn_permission(
        &self,
        turn_id: &str,
        permission: TurnPermission,
    ) -> Result<(), ConversationError> {
        let turn_id = turn_id.to_owned();
        conversation_call(self, move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let result = sqlx::query(
                "UPDATE conversation_turns \
                 SET permission_level = ?, permission_profile = ? \
                 WHERE id = ? AND permission_level IS NULL",
            )
            .bind(permission.level.as_str())
            .bind(permission.profile)
            .bind(&turn_id)
            .execute(&mut *transaction)
            .await?;
            transaction.commit().await?;
            if result.rows_affected() == 1 {
                Ok(())
            } else {
                Err(ConversationError::TurnNotFound)
            }
        })
    }

    /// Marks a turn as one the user's relay handed a scout report to (DPES-1105 phase 4a,
    /// column `read_report` of migration 0044), so a proposal made in it can say so. Safe
    /// to repeat. A turn that does not exist fails with `TurnNotFound`.
    pub fn mark_turn_read_report(&self, turn_id: &str) -> Result<(), ConversationError> {
        let turn_id = turn_id.to_owned();
        conversation_call(self, move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let result = sqlx::query("UPDATE conversation_turns SET read_report = 1 WHERE id = ?")
                .bind(&turn_id)
                .execute(&mut *transaction)
                .await?;
            transaction.commit().await?;
            if result.rows_affected() == 1 {
                Ok(())
            } else {
                Err(ConversationError::TurnNotFound)
            }
        })
    }

    /// Whether the turn was handed a scout report. `false` for a turn that does not exist.
    pub fn turn_read_report(&self, turn_id: &str) -> Result<bool, ConversationError> {
        let turn_id = turn_id.to_owned();
        conversation_call_read(self, move |pool| async move {
            let flag: Option<i64> =
                sqlx::query_scalar("SELECT read_report FROM conversation_turns WHERE id = ?")
                    .bind(&turn_id)
                    .fetch_optional(&pool)
                    .await?;
            Ok(flag.is_some_and(|flag| flag != 0))
        })
    }

    /// Marks a turn whose content is untrusted: it started a tool fetching or searching the web, or it carries
    /// files its user attached (DPES-1105 part 3b, column `read_web` of migration 0080). Such a turn may not act
    /// on its own. Safe to repeat. A turn that does not exist fails with `TurnNotFound`.
    pub fn mark_turn_read_web(&self, turn_id: &str) -> Result<(), ConversationError> {
        let turn_id = turn_id.to_owned();
        conversation_call(self, move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let result = sqlx::query("UPDATE conversation_turns SET read_web = 1 WHERE id = ?")
                .bind(&turn_id)
                .execute(&mut *transaction)
                .await?;
            transaction.commit().await?;
            if result.rows_affected() == 1 {
                Ok(())
            } else {
                Err(ConversationError::TurnNotFound)
            }
        })
    }

    /// Whether the turn started a web fetch or search. `false` for a turn that does not exist.
    pub fn turn_read_web(&self, turn_id: &str) -> Result<bool, ConversationError> {
        let turn_id = turn_id.to_owned();
        conversation_call_read(self, move |pool| async move {
            let flag: Option<i64> =
                sqlx::query_scalar("SELECT read_web FROM conversation_turns WHERE id = ?")
                    .bind(&turn_id)
                    .fetch_optional(&pool)
                    .await?;
            Ok(flag.is_some_and(|flag| flag != 0))
        })
    }

    /// End a running turn. Returns the terminal entry, or `None` when the turn
    /// was already terminal (the first terminal state wins).
    pub fn finish_conversation_turn(
        &self,
        turn_id: &str,
        outcome: &TurnOutcome,
    ) -> Result<Option<ConversationEntry>, ConversationError> {
        self.finish_conversation_turn_with_detail(turn_id, outcome, "")
    }

    /// Like [`Self::finish_conversation_turn`], and the terminal entry's body is
    /// `detail`. The detail is a daemon-chosen token of at most 64 bytes, such as
    /// the flag a refused agent no longer lists; it is never runtime text.
    pub fn finish_conversation_turn_with_detail(
        &self,
        turn_id: &str,
        outcome: &TurnOutcome,
        detail: &str,
    ) -> Result<Option<ConversationEntry>, ConversationError> {
        if detail.len() > 64 {
            return Err(ConversationError::InvalidInput("turn detail"));
        }
        let turn_id = turn_id.to_owned();
        let outcome = outcome.clone();
        let detail = detail.to_owned();
        conversation_call(self, move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let entry = finish_turn(&mut transaction, &turn_id, &outcome, &detail).await?;
            transaction.commit().await?;
            Ok(entry)
        })
    }

    /// Stores the one action a running turn proposed through its tool as a card of that turn
    /// (DPES-1360). The turn keeps running: its reply and its trailing block come later. The card
    /// is stored the way [`Self::complete_conversation_turn`] stores an action of a block: an
    /// identical pending card is matched, a denied action is stored failed, and the slot and
    /// pending caps apply.
    pub fn store_in_turn_proposal(
        &self,
        turn_id: &str,
        block: ActionBlock,
    ) -> Result<InTurnStored, ConversationError> {
        let turn_id = turn_id.to_owned();
        conversation_call(self, move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let turn = load_turn(&mut transaction, &turn_id)
                .await?
                .ok_or(ConversationError::TurnNotFound)?;
            if turn.state != TurnState::Running {
                transaction.commit().await?;
                return Ok(InTurnStored::TurnClosed);
            }
            let mut ledger = stored_entries(&turn)?;
            if ledger.len() >= MAX_IN_TURN_LEDGER_ENTRIES {
                transaction.commit().await?;
                return Ok(InTurnStored::Full);
            }
            let stored = if block.actions().is_empty() {
                Some(Vec::new())
            } else {
                insert_block_proposals(&mut transaction, &turn.conversation_id, &turn_id, &block)
                    .await?
            };
            let (result, entries) = match stored.as_deref() {
                Some([card]) => {
                    let mut entries = vec![StoredOutcome::linked(None, card)];
                    entries.extend(unpositioned(refusals(&block)));
                    (InTurnStored::Card(card.clone()), entries)
                }
                Some(_) => {
                    let reason = match block.rejections().first() {
                        Some(rejection) => rejection.line(),
                        None => NO_ACTIONS_STORED.to_owned(),
                    };
                    let entries = if block.rejections().is_empty() {
                        vec![block_outcome(ActionDisposition::ParseFailed, NO_ACTIONS_STORED)]
                    } else {
                        unpositioned(refusals(&block))
                    };
                    (InTurnStored::Refused(reason), entries)
                }
                None => (InTurnStored::Full, unpositioned(limit_refusals(&block).into_iter())),
            };
            ledger.extend(entries);
            write_turn_ledger(&mut transaction, &turn_id, &ledger).await?;
            transaction.commit().await?;
            Ok(result)
        })
    }

    /// Records why a running turn's in-turn proposal was not read (DPES-1360). Stores no card.
    pub fn record_in_turn_parse_failure(
        &self,
        turn_id: &str,
        reason: &str,
    ) -> Result<(), ConversationError> {
        let turn_id = turn_id.to_owned();
        let reason = reason.to_owned();
        conversation_call(self, move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let turn = load_turn(&mut transaction, &turn_id)
                .await?
                .ok_or(ConversationError::TurnNotFound)?;
            let mut ledger = stored_entries(&turn)?;
            if turn.state == TurnState::Running && ledger.len() < MAX_IN_TURN_LEDGER_ENTRIES {
                ledger.push(block_outcome(ActionDisposition::ParseFailed, &reason));
                write_turn_ledger(&mut transaction, &turn_id, &ledger).await?;
            }
            transaction.commit().await?;
            Ok(())
        })
    }

    /// Completes a running turn and records what its reply's action block did, in one
    /// transaction (DPES-1105). The terminal state, the block outcome and any proposals
    /// commit together, so a turn never completes without the proposals it produced.
    ///
    /// `None` means the turn was already terminal, and nothing was recorded. Otherwise
    /// the effective proposal id of each action comes back in block order. An action
    /// that matches a pending card returns that card's id.
    ///
    /// A block is stored whole or not at all. One that would leave the conversation with
    /// more than 20 pending proposals stores nothing and is recorded as
    /// [`ActionBlockOutcome::Rejected`], and the list that comes back is empty, as it is
    /// for a block refused before it got here. The turn still completes.
    ///
    /// This is a trusted-caller API. It does not check the session's negotiated
    /// capabilities. The daemon applies the `orchestrator_actions` gate, and a caller
    /// must pass [`TurnBlock::Stripped`] when the session did not negotiate it.
    pub fn complete_conversation_turn(
        &self,
        turn_id: &str,
        block: TurnBlock,
    ) -> Result<Option<Vec<String>>, ConversationError> {
        let turn_id = turn_id.to_owned();
        conversation_call(self, move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            if finish_turn(&mut transaction, &turn_id, &TurnOutcome::Completed, "")
                .await?
                .is_none()
            {
                transaction.commit().await?;
                return Ok(None);
            }
            let turn = load_turn(&mut transaction, &turn_id)
                .await?
                .ok_or(ConversationError::TurnNotFound)?;
            let mut block_tasks = match &block {
                TurnBlock::Accepted(action_block) => block_task_ids(action_block),
                _ => Vec::new(),
            };
            // A card the turn proposed in-turn names its tasks too, so a turn that only used tools keeps
            // the pull requests of the tasks it acted on (DPES-1360).
            block_tasks.extend(in_turn_task_ids(&mut transaction, &turn).await?);
            let (outcome, effective, rejections, ledger) = match block {
                TurnBlock::None => (None, Vec::new(), None, Vec::new()),
                TurnBlock::Stripped => (
                    Some(ActionBlockOutcome::Stripped),
                    Vec::new(),
                    None,
                    vec![block_outcome(
                        ActionDisposition::Refused,
                        ACTIONS_NOT_NEGOTIATED,
                    )],
                ),
                TurnBlock::Rejected => (
                    Some(ActionBlockOutcome::Rejected),
                    Vec::new(),
                    Some(REJECTED_UNSPECIFIED.to_owned()),
                    vec![block_outcome(
                        ActionDisposition::ParseFailed,
                        REJECTED_UNSPECIFIED,
                    )],
                ),
                TurnBlock::RejectedWithReason(reason) => {
                    let ledger = vec![block_outcome(ActionDisposition::ParseFailed, &reason)];
                    (
                        Some(ActionBlockOutcome::Rejected),
                        Vec::new(),
                        Some(reason),
                        ledger,
                    )
                }
                TurnBlock::Accepted(action_block) => {
                    let rejections = rejection_lines(&action_block);
                    let stored = insert_block_proposals(
                        &mut transaction,
                        &turn.conversation_id,
                        &turn_id,
                        &action_block,
                    )
                    .await?;
                    // Nothing stored means the turn is rejected: either every action was refused
                    // (`effective` is empty), or the block would have left the conversation over its
                    // limit of pending proposals (`None`). Either way the turn keeps the reasons.
                    match stored {
                        Some(effective) if !effective.is_empty() => {
                            let ledger = stored_ledger(&action_block, &effective);
                            (
                                Some(ActionBlockOutcome::Accepted),
                                effective,
                                rejections,
                                ledger,
                            )
                        }
                        Some(_) => {
                            let ledger = if action_block.rejections().is_empty() {
                                vec![block_outcome(
                                    ActionDisposition::ParseFailed,
                                    NO_ACTIONS_STORED,
                                )]
                            } else {
                                refusals(&action_block).collect()
                            };
                            (
                                Some(ActionBlockOutcome::Rejected),
                                Vec::new(),
                                rejections.or_else(|| Some(NO_ACTIONS_STORED.to_owned())),
                                ledger,
                            )
                        }
                        None => {
                            let mut reasons = rejections.unwrap_or_default();
                            if !reasons.is_empty() {
                                reasons.push('\n');
                            }
                            reasons.push_str(PROPOSAL_LIMIT_EXCEEDED);
                            (
                                Some(ActionBlockOutcome::Rejected),
                                Vec::new(),
                                Some(reasons),
                                limit_refusals(&action_block),
                            )
                        }
                    }
                }
            };
            if let Some(outcome) = outcome {
                // In-turn entries (DPES-1360) stay in front of the block's own.
                let mut kept = stored_entries(&turn)?;
                kept.extend(ledger);
                let outcomes = encode_ledger(&kept)?;
                sqlx::query(
                    "UPDATE conversation_turns SET action_block = ?, action_rejections = ?, \
                     action_outcomes = ? WHERE id = ?",
                )
                .bind(outcome.as_str())
                .bind(rejections)
                .bind(outcomes)
                .bind(&turn_id)
                .execute(&mut *transaction)
                .await?;
            }
            record_turn_links(&mut transaction, &turn_id, &block_tasks).await?;
            transaction.commit().await?;
            Ok(Some(effective))
        })
    }

    /// Fail every turn left `running` by a previous daemon process.
    ///
    /// Returns the ids of the interrupted turns.
    pub fn interrupt_open_conversation_turns(&self) -> Result<Vec<String>, ConversationError> {
        conversation_call(self, move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let open: Vec<String> = sqlx::query_scalar(
                "SELECT id FROM conversation_turns WHERE state = 'running' ORDER BY created_at, id",
            )
            .fetch_all(&mut *transaction)
            .await?;
            for turn_id in &open {
                finish_turn(
                    &mut transaction,
                    turn_id,
                    &TurnOutcome::Failed(INTERRUPTED_BY_RESTART.to_owned()),
                    "",
                )
                .await?;
            }
            transaction.commit().await?;
            Ok(open)
        })
    }

    /// Load one turn by id.
    pub fn conversation_turn(
        &self,
        turn_id: &str,
    ) -> Result<Option<ConversationTurn>, ConversationError> {
        let turn_id = turn_id.to_owned();
        conversation_call_read(self, move |pool| async move {
            let mut connection = pool.acquire().await?;
            Ok(load_turn(&mut connection, &turn_id).await?)
        })
    }

    /// The turn of `target` that is running now, if any.
    pub fn running_conversation_turn(
        &self,
        target: &ConversationTarget,
    ) -> Result<Option<ConversationTurn>, ConversationError> {
        target.validate()?;
        let conversation_id = target.id();
        conversation_call_read(self, move |pool| async move {
            let mut connection = pool.acquire().await?;
            Ok(sqlx::query(concat!(
                "SELECT ",
                turn_columns!(),
                " FROM conversation_turns WHERE conversation_id = ? AND state = 'running'"
            ))
            .bind(&conversation_id)
            .fetch_optional(&mut *connection)
            .await?
            .map(decode_turn)
            .transpose()?)
        })
    }

    /// The newest `limit` turns of `target` that ended (completed, failed or cancelled), newest first.
    pub(crate) fn recent_ended_turns(
        &self,
        target: &ConversationTarget,
        limit: usize,
    ) -> Result<Vec<ConversationTurn>, StoreError> {
        let conversation_id = target.id();
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.call_read(move |pool| async move {
            let rows = sqlx::query(concat!(
                "SELECT ",
                turn_columns!(),
                " FROM conversation_turns WHERE conversation_id = ? \
                 AND state IN ('completed', 'failed', 'cancelled') ORDER BY rowid DESC LIMIT ?"
            ))
            .bind(conversation_id)
            .bind(limit)
            .fetch_all(&pool)
            .await?;
            rows.into_iter()
                .map(decode_turn)
                .collect::<Result<Vec<_>, _>>()
        })
    }

    /// The reply text of a turn, cut to at most `max_bytes` on a character boundary: its
    /// `reply_chunk` entries joined in order. Empty when the turn wrote no reply. The daemon
    /// uses it to recognize the quiet token without reading a whole reply.
    pub fn turn_reply_text(
        &self,
        turn_id: &str,
        max_bytes: usize,
    ) -> Result<String, ConversationError> {
        let turn_id = turn_id.to_owned();
        conversation_call_read(self, move |pool| async move {
            let mut connection = pool.acquire().await?;
            let chunks: Vec<String> = sqlx::query_scalar(
                "SELECT body FROM conversation_entries \
                 WHERE turn_id = ? AND kind = 'reply_chunk' ORDER BY sequence",
            )
            .bind(&turn_id)
            .fetch_all(&mut *connection)
            .await?;
            let mut reply = String::new();
            for chunk in chunks {
                if reply.len() >= max_bytes {
                    break;
                }
                reply.push_str(&chunk);
            }
            if reply.len() > max_bytes {
                let mut end = max_bytes;
                while !reply.is_char_boundary(end) {
                    end -= 1;
                }
                reply.truncate(end);
            }
            Ok(reply)
        })
    }

    /// Read a bounded page of a transcript after `after_sequence`.
    ///
    /// A target without messages yields an empty page rather than an error.
    pub fn conversation_page(
        &self,
        target: &ConversationTarget,
        after_sequence: i64,
        limit: usize,
    ) -> Result<ConversationPage, ConversationError> {
        target.validate()?;
        if after_sequence < 0 {
            return Err(StoreError::InvalidEventCursor.into());
        }
        let limit = i64::try_from(limit).map_err(|_| StoreError::InvalidEventLimit)?;
        let conversation_id = target.id();
        conversation_call_read(self, move |pool| async move {
            let mut transaction = pool.begin().await?;
            let generation: Option<i64> =
                sqlx::query_scalar("SELECT clear_generation FROM conversations WHERE id = ?")
                    .bind(&conversation_id)
                    .fetch_optional(&mut *transaction)
                    .await?;
            let Some(clear_generation) = generation else {
                return Ok(ConversationPage {
                    conversation_id: None,
                    entries: Vec::new(),
                    latest_sequence: 0,
                    latest_turn: None,
                    clear_generation: 0,
                });
            };
            let rows = sqlx::query(concat!(
                "SELECT ",
                entry_columns!(),
                " FROM conversation_entries \
                 WHERE conversation_id = ? AND sequence > ? ORDER BY sequence LIMIT ?"
            ))
            .bind(&conversation_id)
            .bind(after_sequence)
            .bind(limit)
            .fetch_all(&mut *transaction)
            .await?;
            let entries = rows
                .into_iter()
                .map(decode_entry)
                .collect::<Result<Vec<_>, _>>()?;
            let latest_sequence: i64 = sqlx::query_scalar(
                "SELECT COALESCE(MAX(sequence), 0) FROM conversation_entries WHERE conversation_id = ?",
            )
            .bind(&conversation_id)
            .fetch_one(&mut *transaction)
            .await?;
            let latest_turn = sqlx::query(concat!(
                "SELECT ",
                turn_columns!(),
                " FROM conversation_turns WHERE conversation_id = ? \
                 ORDER BY rowid DESC LIMIT 1"
            ))
            .bind(&conversation_id)
            .fetch_optional(&mut *transaction)
            .await?
            .map(decode_turn)
            .transpose()?;
            Ok(ConversationPage {
                conversation_id: Some(conversation_id),
                entries,
                latest_sequence,
                latest_turn,
                clear_generation,
            })
        })
    }
}

impl SqliteStore {
    /// Permanently delete one conversation's messages, replies, turns, action
    /// proposals and the user's notes for it (DPES-1105).
    ///
    /// A running turn refuses the clear with [`ConversationError::TurnRunning`], and
    /// nothing is deleted. The check and the delete share one `BEGIN IMMEDIATE`
    /// transaction, so a turn cannot start between them. Other conversations are
    /// untouched. A conversation with nothing in it is left as it is.
    pub fn clear_conversation_history(
        &self,
        target: &ConversationTarget,
    ) -> Result<ClearOutcome, ConversationError> {
        target.validate()?;
        let conversation_id = target.id();
        let (kind, workstream_id) = target.parts();
        let workstream_id = workstream_id.map(str::to_owned);
        let outcome = conversation_call(self, move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let running: Option<String> = sqlx::query_scalar(
                "SELECT id FROM conversation_turns WHERE conversation_id = ? AND state = 'running'",
            )
            .bind(&conversation_id)
            .fetch_optional(&mut *transaction)
            .await?;
            if let Some(turn_id) = running {
                return Err(ConversationError::TurnRunning { turn_id });
            }
            // Grants and their events stay, and so do this conversation's preferences and
            // learnings: the user manages them in Settings, and none is ever deleted silently
            // (DPES-1108 phase 6).
            let entries: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM conversation_entries WHERE conversation_id = ?",
            )
            .bind(&conversation_id)
            .fetch_one(&mut *transaction)
            .await?;
            let turns: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM conversation_turns WHERE conversation_id = ?",
            )
            .bind(&conversation_id)
            .fetch_one(&mut *transaction)
            .await?;
            let wake_records: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM wake_records WHERE scope = ?")
                    .bind(&conversation_id)
                    .fetch_one(&mut *transaction)
                    .await?;
            let queued_messages: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM conversation_queued_messages WHERE conversation_id = ?",
            )
            .bind(&conversation_id)
            .fetch_one(&mut *transaction)
            .await?;
            let queued_revisions = sqlx::query(
                "DELETE FROM conversation_question_revisions AS d WHERE EXISTS \
                 (SELECT 1 FROM decision_holds h WHERE h.id = d.hold_id AND h.subject_id = ?)",
            )
            .bind(&conversation_id)
            .execute(&mut *transaction)
            .await?
            .rows_affected();
            if entries == 0
                && turns == 0
                && wake_records == 0
                && queued_messages == 0
                && queued_revisions == 0
            {
                let clear_generation: Option<i64> =
                    sqlx::query_scalar("SELECT clear_generation FROM conversations WHERE id = ?")
                        .bind(&conversation_id)
                        .fetch_optional(&mut *transaction)
                        .await?;
                transaction.commit().await?;
                return Ok(ClearOutcome {
                    cleared: false,
                    entries_deleted: 0,
                    turns_deleted: 0,
                    clear_generation: clear_generation.unwrap_or(0),
                });
            }
            let entries = u64::try_from(entries).unwrap_or(0);
            let turns = u64::try_from(turns).unwrap_or(0);
            set_clear_gate(&mut transaction, true).await?;
            delete_scope_proposals(&mut transaction, &conversation_id).await?;
            // The wake turn ledger and the usage receipts stay: they hold no text, and a
            // clear must not reset a cap or the token budget.
            delete_scope_wake_records(&mut transaction, &conversation_id).await?;
            tombstone_conversation_sends(&mut transaction, &conversation_id).await?;
            // An entry's images go first: each one references its entry.
            sqlx::query("DELETE FROM conversation_attachments WHERE conversation_id = ?")
                .bind(&conversation_id)
                .execute(&mut *transaction)
                .await?;
            sqlx::query("DELETE FROM conversation_entries WHERE conversation_id = ?")
                .bind(&conversation_id)
                .execute(&mut *transaction)
                .await?;
            sqlx::query("DELETE FROM conversation_turns WHERE conversation_id = ?")
                .bind(&conversation_id)
                .execute(&mut *transaction)
                .await?;
            sqlx::query("DELETE FROM conversation_queued_messages WHERE conversation_id = ?")
                .bind(&conversation_id)
                .execute(&mut *transaction)
                .await?;
            set_clear_gate(&mut transaction, false).await?;
            let clear_generation: i64 = sqlx::query_scalar(
                "INSERT INTO conversations (id, target_kind, workstream_id) VALUES (?, ?, ?) \
                 ON CONFLICT(id) DO UPDATE SET clear_generation = clear_generation + 1 \
                 RETURNING clear_generation",
            )
            .bind(&conversation_id)
            .bind(kind)
            .bind(&workstream_id)
            .fetch_one(&mut *transaction)
            .await?;
            record_audit(&mut transaction, "clear", &conversation_id, entries, turns).await?;
            transaction.commit().await?;
            Ok(ClearOutcome {
                cleared: true,
                entries_deleted: entries,
                turns_deleted: turns,
                clear_generation,
            })
        })?;
        self.checkpoint_wal()?;
        Ok(outcome)
    }

    /// One entry by id, or `None` once a history clear has deleted it.
    pub fn conversation_entry(&self, id: &str) -> Result<Option<ConversationEntry>, StoreError> {
        let id = id.to_owned();
        self.call_read(move |pool| async move {
            sqlx::query(concat!(
                "SELECT ",
                entry_columns!(),
                " FROM conversation_entries WHERE id = ?"
            ))
            .bind(id)
            .fetch_optional(&pool)
            .await?
            .map(decode_entry)
            .transpose()
        })
    }

    /// Stores the composer selection of one conversation, replacing its earlier one. A wake of the
    /// conversation runs at it (DPES-1108 phase 8).
    pub fn set_composer_selection(
        &self,
        target: &ConversationTarget,
        selection_json: Option<&str>,
        mode_json: &str,
    ) -> Result<(), StoreError> {
        let scope = target.id();
        let selection_json = selection_json.map(str::to_owned);
        let mode_json = mode_json.to_owned();
        self.call(move |pool| async move {
            sqlx::query(
                "INSERT INTO conversation_composer_selections \
                 (scope, selection_json, mode_json, updated_at) \
                 VALUES (?, ?, ?, CURRENT_TIMESTAMP) \
                 ON CONFLICT (scope) DO UPDATE SET selection_json = excluded.selection_json, \
                 mode_json = excluded.mode_json, updated_at = excluded.updated_at",
            )
            .bind(scope)
            .bind(selection_json)
            .bind(mode_json)
            .execute(&pool)
            .await?;
            Ok(())
        })
    }

    /// The stored composer selection of one conversation, or `None` when it has none.
    pub fn composer_selection(
        &self,
        target: &ConversationTarget,
    ) -> Result<Option<ComposerSelectionRow>, StoreError> {
        let scope = target.id();
        self.call_read(move |pool| async move {
            let Some(row) = sqlx::query(
                "SELECT selection_json, mode_json, updated_at \
                 FROM conversation_composer_selections WHERE scope = ?",
            )
            .bind(scope)
            .fetch_optional(&pool)
            .await?
            else {
                return Ok(None);
            };
            Ok(Some(ComposerSelectionRow {
                selection_json: row.try_get("selection_json")?,
                mode_json: row.try_get("mode_json")?,
                updated_at: row.try_get("updated_at")?,
            }))
        })
    }

    /// Queue a follow-up message for a conversation. Idempotent on `idempotency_key`.
    #[allow(clippy::too_many_arguments)]
    pub fn enqueue_conversation_message(
        &self,
        target: &ConversationTarget,
        id: &str,
        idempotency_key: &str,
        text: &str,
        selection_json: Option<&str>,
        mode_json: &str,
        actions: bool,
    ) -> Result<QueuedConversationMessage, ConversationError> {
        target.validate()?;
        if id.is_empty() || idempotency_key.is_empty() {
            return Err(ConversationError::InvalidInput("queued message identity"));
        }
        if text.trim().is_empty() || text.len() > MAX_CONVERSATION_MESSAGE_BYTES {
            return Err(ConversationError::InvalidInput("message"));
        }
        let conversation_id = target.id();
        let (kind, workstream_id) = target.parts();
        let workstream_id = workstream_id.map(str::to_owned);
        let (id, idempotency_key, text) =
            (id.to_owned(), idempotency_key.to_owned(), text.to_owned());
        let selection_json = selection_json.map(str::to_owned);
        let mode_json = mode_json.to_owned();
        let actions_flag = i64::from(actions);
        conversation_call(self, move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            if let Some(existing) = sqlx::query(
                "SELECT id, conversation_id, idempotency_key, text, selection_json, mode_json, \
                 actions, created_at FROM conversation_queued_messages WHERE idempotency_key = ?",
            )
            .bind(&idempotency_key)
            .fetch_optional(&mut *transaction)
            .await?
            {
                let row = decode_queued_message(existing)?;
                transaction.commit().await?;
                return Ok(row);
            }
            sqlx::query(
                "INSERT INTO conversations (id, target_kind, workstream_id) \
                 VALUES (?, ?, ?) ON CONFLICT(id) DO NOTHING",
            )
            .bind(&conversation_id)
            .bind(kind)
            .bind(&workstream_id)
            .execute(&mut *transaction)
            .await?;
            let count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM conversation_queued_messages WHERE conversation_id = ?",
            )
            .bind(&conversation_id)
            .fetch_one(&mut *transaction)
            .await?;
            if count >= MAX_QUEUED_CONVERSATION_MESSAGES as i64 {
                return Err(ConversationError::QueueFull);
            }
            sqlx::query(
                "INSERT INTO conversation_queued_messages \
                 (id, conversation_id, idempotency_key, text, selection_json, mode_json, actions) \
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&id)
            .bind(&conversation_id)
            .bind(&idempotency_key)
            .bind(&text)
            .bind(&selection_json)
            .bind(&mode_json)
            .bind(actions_flag)
            .execute(&mut *transaction)
            .await?;
            let inserted = sqlx::query(
                "SELECT id, conversation_id, idempotency_key, text, selection_json, mode_json, \
                 actions, created_at FROM conversation_queued_messages WHERE id = ?",
            )
            .bind(&id)
            .fetch_one(&mut *transaction)
            .await?;
            let row = decode_queued_message(inserted)?;
            transaction.commit().await?;
            Ok(row)
        })
    }

    /// Queued follow-up messages for a conversation in FIFO order.
    pub fn list_queued_conversation_messages(
        &self,
        target: &ConversationTarget,
    ) -> Result<Vec<QueuedConversationMessage>, ConversationError> {
        target.validate()?;
        let conversation_id = target.id();
        conversation_call_read(self, move |pool| async move {
            let rows = sqlx::query(
                "SELECT id, conversation_id, idempotency_key, text, selection_json, mode_json, \
                 actions, created_at FROM conversation_queued_messages \
                 WHERE conversation_id = ? ORDER BY rowid ASC",
            )
            .bind(&conversation_id)
            .fetch_all(&pool)
            .await?;
            rows.into_iter()
                .map(decode_queued_message)
                .collect::<Result<Vec<_>, _>>()
                .map_err(ConversationError::Store)
        })
    }

    /// Atomically remove and return the oldest queued follow-up message for a conversation.
    pub fn pop_next_queued_conversation_message(
        &self,
        target: &ConversationTarget,
    ) -> Result<Option<QueuedConversationMessage>, ConversationError> {
        target.validate()?;
        let conversation_id = target.id();
        conversation_call(self, move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let Some(row) = sqlx::query(
                "SELECT id, conversation_id, idempotency_key, text, selection_json, mode_json, \
                 actions, created_at FROM conversation_queued_messages \
                 WHERE conversation_id = ? ORDER BY rowid ASC LIMIT 1",
            )
            .bind(&conversation_id)
            .fetch_optional(&mut *transaction)
            .await?
            else {
                transaction.commit().await?;
                return Ok(None);
            };
            let message = decode_queued_message(row)?;
            sqlx::query("DELETE FROM conversation_queued_messages WHERE id = ?")
                .bind(&message.id)
                .execute(&mut *transaction)
                .await?;
            transaction.commit().await?;
            Ok(Some(message))
        })
    }

    /// Remove one queued follow-up message by id. Returns whether a row was deleted.
    pub fn remove_queued_conversation_message(
        &self,
        target: &ConversationTarget,
        id: &str,
    ) -> Result<bool, ConversationError> {
        target.validate()?;
        let conversation_id = target.id();
        let id = id.to_owned();
        conversation_call(self, move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let deleted = sqlx::query(
                "DELETE FROM conversation_queued_messages WHERE conversation_id = ? AND id = ?",
            )
            .bind(&conversation_id)
            .bind(&id)
            .execute(&mut *transaction)
            .await?
            .rows_affected();
            transaction.commit().await?;
            Ok(deleted == 1)
        })
    }
}

fn conversation_call<T, F, Fut>(store: &SqliteStore, operation: F) -> Result<T, ConversationError>
where
    T: Send + 'static,
    F: FnOnce(SqlitePool) -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, ConversationError>> + Send + 'static,
{
    store
        .call(move |pool| async move { Ok(operation(pool).await) })
        .map_err(ConversationError::Store)?
}

fn conversation_call_read<T, F, Fut>(
    store: &SqliteStore,
    operation: F,
) -> Result<T, ConversationError>
where
    T: Send + 'static,
    F: FnOnce(SqlitePool) -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, ConversationError>> + Send + 'static,
{
    store
        .call_read(move |pool| async move { Ok(operation(pool).await) })
        .map_err(ConversationError::Store)?
}

/// The tasks an accepted block names, in block order: the target of each action, the task a
/// `workstream.link_task` links, and the routed request a `task.propose` or a
/// `coordinator.report` names, which [`record_turn_links`] reads as the tasks serving it
/// (DPES-1108 integration). Their recorded pull requests become the turn's links.
/// The refused actions of a block, one line each, or `None` when it refused none. Stored on the
/// turn so the next snapshot can say why.
fn rejection_lines(block: &ActionBlock) -> Option<String> {
    let lines: Vec<String> = block.rejections().iter().map(Rejection::line).collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

fn block_task_ids(block: &ActionBlock) -> Vec<String> {
    block.actions().iter().filter_map(action_name).collect()
}

/// The task or routed request an action names, whose pull request links a turn keeps (DPES-1108).
fn action_name(action: &Action) -> Option<String> {
    match action {
        Action::WorkstreamLinkTask(link) => Some(link.task_id.clone()),
        other => other
            .target_task()
            .or_else(|| other.routed_request())
            .map(str::to_owned),
    }
}

/// The names of the cards a turn proposed in-turn (DPES-1360), read from the actions its ledger links.
async fn in_turn_task_ids(
    connection: &mut sqlx::SqliteConnection,
    turn: &ConversationTurn,
) -> Result<Vec<String>, ConversationError> {
    let mut names = Vec::new();
    for entry in stored_entries(turn)? {
        let Some(proposal_id) = entry.proposal_id else {
            continue;
        };
        let params: Option<String> =
            sqlx::query_scalar("SELECT params_json FROM action_proposals WHERE id = ?")
                .bind(&proposal_id)
                .fetch_optional(&mut *connection)
                .await?;
        if let Some(action) = params.and_then(|params| serde_json::from_str::<Action>(&params).ok())
        {
            names.extend(action_name(&action));
        }
    }
    Ok(names)
}

pub(crate) fn corrupt(detail: String) -> StoreError {
    StoreError::Corrupt {
        task_id: String::new(),
        detail,
    }
}

async fn finish_turn(
    connection: &mut sqlx::SqliteConnection,
    turn_id: &str,
    outcome: &TurnOutcome,
    detail: &str,
) -> Result<Option<ConversationEntry>, ConversationError> {
    let (state, error_code, kind, author) = match outcome {
        TurnOutcome::Completed => ("completed", None, "turn_completed", "system"),
        TurnOutcome::Failed(code) => {
            if code.is_empty() || code.len() > 64 {
                return Err(ConversationError::InvalidInput("error code"));
            }
            ("failed", Some(code.as_str()), "turn_failed", "system")
        }
        TurnOutcome::Cancelled => ("cancelled", None, "turn_cancelled", "system"),
    };
    let updated = sqlx::query(
        "UPDATE conversation_turns SET state = ?, error_code = ?, updated_at = CURRENT_TIMESTAMP \
         WHERE id = ? AND state = 'running'",
    )
    .bind(state)
    .bind(error_code)
    .bind(turn_id)
    .execute(&mut *connection)
    .await?;
    if updated.rows_affected() == 0 {
        return match load_turn(connection, turn_id).await? {
            Some(_) => Ok(None),
            None => Err(ConversationError::TurnNotFound),
        };
    }
    let conversation_id: String =
        sqlx::query_scalar("SELECT conversation_id FROM conversation_turns WHERE id = ?")
            .bind(turn_id)
            .fetch_one(&mut *connection)
            .await?;
    insert_entry(
        connection,
        &format!("{turn_id}:end"),
        &conversation_id,
        turn_id,
        kind,
        author,
        detail,
        error_code,
    )
    .await
    .map(Some)
    .map_err(ConversationError::Store)
}

#[allow(clippy::too_many_arguments)]
async fn insert_entry(
    connection: &mut sqlx::SqliteConnection,
    id: &str,
    conversation_id: &str,
    turn_id: &str,
    kind: &str,
    author: &str,
    body: &str,
    error_code: Option<&str>,
) -> Result<ConversationEntry, StoreError> {
    let row = sqlx::query(concat!(
        "INSERT INTO conversation_entries \
         (id, conversation_id, turn_id, kind, author, body, error_code) \
         VALUES (?, ?, ?, ?, ?, ?, ?) RETURNING ",
        entry_columns!()
    ))
    .bind(id)
    .bind(conversation_id)
    .bind(turn_id)
    .bind(kind)
    .bind(author)
    .bind(body)
    .bind(error_code)
    .fetch_one(connection)
    .await?;
    decode_entry(row)
}

async fn load_entry(
    connection: &mut sqlx::SqliteConnection,
    id: &str,
) -> Result<ConversationEntry, StoreError> {
    let row = sqlx::query(concat!(
        "SELECT ",
        entry_columns!(),
        " FROM conversation_entries WHERE id = ?"
    ))
    .bind(id)
    .fetch_one(connection)
    .await?;
    decode_entry(row)
}

/// Writes a turn's ledger while it runs, for an action its in-turn proposal stored or refused
/// (DPES-1360). The block's own columns are left as they are.
async fn write_turn_ledger(
    connection: &mut sqlx::SqliteConnection,
    turn_id: &str,
    entries: &[StoredOutcome],
) -> Result<(), StoreError> {
    sqlx::query("UPDATE conversation_turns SET action_outcomes = ? WHERE id = ?")
        .bind(encode_ledger(entries)?)
        .bind(turn_id)
        .execute(connection)
        .await?;
    Ok(())
}

async fn load_turn(
    connection: &mut sqlx::SqliteConnection,
    turn_id: &str,
) -> Result<Option<ConversationTurn>, StoreError> {
    sqlx::query(concat!(
        "SELECT ",
        turn_columns!(),
        " FROM conversation_turns WHERE id = ?"
    ))
    .bind(turn_id)
    .fetch_optional(connection)
    .await?
    .map(decode_turn)
    .transpose()
}

fn decode_entry(row: SqliteRow) -> Result<ConversationEntry, StoreError> {
    Ok(ConversationEntry {
        sequence: row.try_get("sequence")?,
        id: row.try_get("id")?,
        conversation_id: row.try_get("conversation_id")?,
        turn_id: row.try_get("turn_id")?,
        kind: row.try_get("kind")?,
        author: row.try_get("author")?,
        body: row.try_get("body")?,
        error_code: row.try_get("error_code")?,
        created_at: crate::instant::instant(&row, "created_at")?,
    })
}

fn decode_turn(row: SqliteRow) -> Result<ConversationTurn, StoreError> {
    let state: String = row.try_get("state")?;
    let reply_bytes: i64 = row.try_get("reply_bytes")?;
    let permission_level: Option<String> = row.try_get("permission_level")?;
    let permission_level = permission_level
        .map(|name| {
            PermissionLevel::parse(&name)
                .ok_or_else(|| corrupt(format!("unknown permission level {name}")))
        })
        .transpose()?;
    let action_block: Option<String> = row.try_get("action_block")?;
    let action_block = action_block
        .map(|name| ActionBlockOutcome::parse(&name))
        .transpose()?;
    let trigger: String = row.try_get("trigger_kind")?;
    let detail: Option<String> = row.try_get("detail")?;
    let detail = detail.filter(|value| !value.is_empty());
    Ok(ConversationTurn {
        id: row.try_get("id")?,
        conversation_id: row.try_get("conversation_id")?,
        state: TurnState::parse(&state)?,
        error_code: row.try_get("error_code")?,
        runtime_name: row.try_get("runtime_name")?,
        runtime_version: row.try_get("runtime_version")?,
        reply_bytes: u64::try_from(reply_bytes).unwrap_or(0),
        permission_level,
        permission_profile: row.try_get("permission_profile")?,
        action_block,
        action_rejections: row.try_get("action_rejections")?,
        action_outcomes: row.try_get("action_outcomes")?,
        trigger: TurnTrigger::from_column(&trigger)?,
        detail,
        created_at: crate::instant::instant(&row, "created_at")?,
        updated_at: crate::instant::instant(&row, "updated_at")?,
    })
}

fn decode_queued_message(row: SqliteRow) -> Result<QueuedConversationMessage, StoreError> {
    Ok(QueuedConversationMessage {
        id: row.try_get("id")?,
        conversation_id: row.try_get("conversation_id")?,
        idempotency_key: row.try_get("idempotency_key")?,
        text: row.try_get("text")?,
        selection_json: row.try_get("selection_json")?,
        mode_json: row.try_get("mode_json")?,
        actions: row.try_get::<i64, _>("actions")? != 0,
        created_at: crate::instant::instant(&row, "created_at")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open() -> (tempfile::TempDir, SqliteStore) {
        let directory = tempfile::tempdir().unwrap();
        let store = SqliteStore::new(&directory.path().join("store.sqlite")).unwrap();
        (directory, store)
    }

    /// Runs `sql` against the store's own database and returns the database's
    /// own answer, so a CHECK violation shows as `Err`.
    fn execute(store: &SqliteStore, sql: &'static str) -> Result<(), sqlx::Error> {
        store
            .call(move |pool| async move { Ok(sqlx::query(sql).execute(&pool).await.map(|_| ())) })
            .unwrap()
    }

    #[test]
    fn steers_are_idempotent_and_do_not_displace_turns_from_history() {
        let (_directory, store) = open();
        let target = ConversationTarget::Global;
        store
            .begin_conversation_turn(&target, "t1", "original", "omp", "1")
            .unwrap();
        let entry = store
            .append_conversation_steer("t1", "s1", "first")
            .unwrap();
        assert_eq!(
            store
                .append_conversation_steer("t1", "s1", "first")
                .unwrap(),
            entry
        );
        assert!(store
            .append_conversation_steer("t1", "s1", "different")
            .is_err());
        store
            .append_conversation_steer("t1", "s2", "second")
            .unwrap();
        store
            .finish_conversation_turn("t1", &TurnOutcome::Completed)
            .unwrap();
        store
            .begin_conversation_turn(&target, "t2", "next", "omp", "1")
            .unwrap();
        let history = store
            .conversation_history_by_trigger(&target, TurnTrigger::User, 2)
            .unwrap();
        let messages: Vec<_> = history
            .iter()
            .filter(|entry| entry.kind == "user_message")
            .map(|entry| entry.body.as_str())
            .collect();
        assert_eq!(messages, ["original", "first", "second", "next"]);
    }

    #[test]
    fn a_turns_user_words_hold_the_opening_message_and_each_steer_in_order() {
        let (_directory, store) = open();
        let target = ConversationTarget::Global;
        store
            .begin_conversation_turn(&target, "t1", "first", "omp", "1")
            .unwrap();
        store.append_conversation_steer("t1", "s1", "second").unwrap();
        store.append_conversation_steer("t1", "s2", "third").unwrap();
        assert_eq!(
            store.turn_user_words("t1").unwrap().as_deref(),
            Some("first\n\nsecond\n\nthird")
        );
        assert_eq!(store.turn_user_words("unknown").unwrap(), None);
    }

    #[test]
    fn a_turn_from_before_permission_levels_reads_null_and_a_launched_turn_records_its_level() {
        let (_directory, store) = open();
        let target = ConversationTarget::Global;
        store
            .begin_conversation_turn(&target, "turn-old", "hi", "codex", "0.167.2")
            .unwrap();
        let old = store.conversation_turn("turn-old").unwrap().unwrap();
        assert_eq!(old.permission_level, None);
        assert_eq!(old.permission_profile, None);
        store
            .finish_conversation_turn("turn-old", &TurnOutcome::Completed)
            .unwrap();

        store
            .begin_conversation_turn(&target, "turn-new", "hi", "codex", "0.167.2")
            .unwrap();
        store
            .record_conversation_turn_permission(
                "turn-new",
                TurnPermission {
                    level: PermissionLevel::Auto,
                    profile: "codex:auto:v1".into(),
                },
            )
            .unwrap();
        let recorded = store.conversation_turn("turn-new").unwrap().unwrap();
        assert_eq!(recorded.permission_level, Some(PermissionLevel::Auto));
        assert_eq!(
            recorded.permission_profile.as_deref(),
            Some("codex:auto:v1")
        );

        // The first recorded level stands: a second record changes nothing.
        let second = store.record_conversation_turn_permission(
            "turn-new",
            TurnPermission {
                level: PermissionLevel::Full,
                profile: "codex:full:v1".into(),
            },
        );
        assert!(matches!(second, Err(ConversationError::TurnNotFound)));
        let kept = store.conversation_turn("turn-new").unwrap().unwrap();
        assert_eq!(kept.permission_level, Some(PermissionLevel::Auto));
    }

    #[test]
    fn recording_a_level_for_an_unknown_turn_is_refused() {
        let (_directory, store) = open();
        let result = store.record_conversation_turn_permission(
            "no-such-turn",
            TurnPermission {
                level: PermissionLevel::Restricted,
                profile: "codex:restricted:v1".into(),
            },
        );
        assert!(matches!(result, Err(ConversationError::TurnNotFound)));
    }

    #[test]
    fn the_database_refuses_a_level_outside_the_four_and_a_blank_profile() {
        let (_directory, store) = open();
        store
            .begin_conversation_turn(
                &ConversationTarget::Global,
                "turn-1",
                "hi",
                "codex",
                "0.1.0",
            )
            .unwrap();
        assert!(execute(
            &store,
            "UPDATE conversation_turns SET permission_level = 'sandboxed' WHERE id = 'turn-1'",
        )
        .is_err());
        assert!(execute(
            &store,
            "UPDATE conversation_turns SET permission_profile = '' WHERE id = 'turn-1'",
        )
        .is_err());
        assert!(execute(
            &store,
            "UPDATE conversation_turns SET permission_level = 'extended', \
             permission_profile = 'codex:extended:v1' WHERE id = 'turn-1'",
        )
        .is_ok());
    }

    #[test]
    fn conversation_queue_preserves_fifo_idempotency_cap_pop_and_clear() {
        let (_directory, store) = open();
        let target = ConversationTarget::Global;

        let first = store
            .enqueue_conversation_message(
                &target,
                "q-1",
                "idem-1",
                "first",
                Some(r#"{"agent":"codex"}"#),
                r#"{"permission":"auto"}"#,
                true,
            )
            .unwrap();
        assert!(first.created_at.ends_with('Z'));
        assert!(first.created_at.contains('T'));
        assert_eq!(
            first.selection_json.as_deref(),
            Some(r#"{"agent":"codex"}"#)
        );
        assert!(first.actions);

        let dup = store
            .enqueue_conversation_message(
                &target,
                "q-dup",
                "idem-1",
                "ignored",
                None,
                r#"{"permission":"restricted"}"#,
                false,
            )
            .unwrap();
        assert_eq!(dup, first);

        for i in 2..=MAX_QUEUED_CONVERSATION_MESSAGES {
            store
                .enqueue_conversation_message(
                    &target,
                    &format!("q-{i}"),
                    &format!("idem-{i}"),
                    &format!("msg-{i}"),
                    None,
                    r#"{"permission":"auto"}"#,
                    false,
                )
                .unwrap();
        }
        let full = store.enqueue_conversation_message(
            &target,
            "q-overflow",
            "idem-overflow",
            "too many",
            None,
            r#"{"permission":"auto"}"#,
            false,
        );
        assert!(matches!(full, Err(ConversationError::QueueFull)));

        let listed = store.list_queued_conversation_messages(&target).unwrap();
        assert_eq!(listed.len(), MAX_QUEUED_CONVERSATION_MESSAGES);
        assert_eq!(listed[0].id, "q-1");
        assert_eq!(listed[1].id, "q-2");
        assert_eq!(
            listed[MAX_QUEUED_CONVERSATION_MESSAGES - 1].id,
            format!("q-{MAX_QUEUED_CONVERSATION_MESSAGES}")
        );

        let popped = store
            .pop_next_queued_conversation_message(&target)
            .unwrap()
            .unwrap();
        assert_eq!(popped.id, "q-1");
        assert!(store
            .remove_queued_conversation_message(&target, "q-2")
            .unwrap());
        assert!(!store
            .remove_queued_conversation_message(&target, "q-2")
            .unwrap());

        let cleared = store.clear_conversation_history(&target).unwrap();
        assert!(cleared.cleared);
        assert!(store
            .list_queued_conversation_messages(&target)
            .unwrap()
            .is_empty());
        assert!(store
            .pop_next_queued_conversation_message(&target)
            .unwrap()
            .is_none());
    }
}
