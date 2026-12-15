//! Authenticated local JSON-RPC control plane between daemon and clients.
//!
//! Updated: 2026-12-02T16:50:00-07:00. Each frame is `u16` protocol version
//! (big-endian), `u32` JSON byte length (big-endian), then exactly that many
//! UTF-8 JSON bytes. Version 1 is current. Peers negotiate `max_body` during
//! handshake up to 16 MiB, defaulting to 1 MiB when a peer does not advertise
//! one. Bodies over the negotiated limit are rejected before allocation, and a
//! result over it is answered `result_too_large` without closing the
//! connection, or `committed_result_too_large` when a keyed mutation has
//! already applied. Typed frame errors distinguish oversized, truncated,
//! wrong-version, malformed-JSON, and I/O failures. Malformed-JSON errors carry
//! no parser detail or input text. JSON-RPC 2.0 `handshake` is the first
//! request on each stream. Request IDs accept strings and numbers. Its params
//! have a lowercase 64-character hex token, supported versions, requested
//! capabilities, and an optional lowercase 64-character hex `approver`. Server
//! picks the highest common version and compares the
//! token in constant time. It negotiates only implemented, requested
//! capabilities; `capabilities` reports that set. `health` returns package
//! version, uptime seconds, and data directory. `shutdown` remains lifecycle
//! control even when no feature capability is negotiated. Unsupported
//! capabilities fail with a typed, payload-free error. Handlers may
//! name their journal with `journal_epoch`. The welcome carries it as an
//! optional `journal_epoch`, `events.subscribe` returns it as `epoch` and
//! accepts an `epoch` that must match (else typed `epoch_mismatch`, code
//! -32018). Both are additive, so protocol version 1 is unchanged. Tokens use fresh
//! 32-byte OS randomness. On Unix, `daemon.token` has mode 0600, and the data
//! directory is owner-owned and not group/other-writable. On Windows, the token
//! file is created with a protected DACL for the current process token SID before
//! secret bytes are written, then published by temp-file rename. Unix startup
//! removes stale token files only after owner and identity checks. Token bytes
//! and attacker-supplied capability text never appear in errors or debug output.
//!
//! Unix socket lives at `data_dir/ipc/daemon.sock`. Its directory has mode
//! 0700 and the socket has mode 0600. Listener cleanup unlinks only its
//! recorded device, inode, and owner identity. Startup reclaims only an
//! owner-matched socket whose connect probe returns `ConnectionRefused`, after
//! rechecking identity. Any other probe result fails closed. Orderly shutdown
//! removes owned token and socket. Acquire the daemon lock before creating
//! server resources. Idle timer resets on authenticated requests and events.
//! Active-work handlers can keep the daemon alive past the default 60 seconds.
//! The accept loop is nonblocking for idle checks; accepted streams are reset
//! to blocking before per-stream read and write timeouts are applied.
//!
//! Windows transport contract updated: 2026-11-08T16:55:20Z. Named-pipe names
//! derive only from canonical data-directory paths. Protected DACLs grant access
//! only to the current process token SID. Pipes reject remote clients and cap
//! instances at 16. Every accepted stream reaches the shared handshake and token
//! check before method dispatch. Other targets use the typed `Unsupported`
//! transport.
//!
//! Approver credential (DPES-1105). Only the desktop host holds the 32-byte
//! approver secret: it generates it, passes it to the daemon it spawns over an
//! inherited pipe, and presents it in the `approver` field of its handshakes,
//! until a daemon refuses it and it clears the secret. The proof is compared in
//! constant time once, at handshake. The welcome always carries `approver`
//! (true only when the proof held; a daemon that predates it omits the field,
//! which reads as false). A missing, malformed or wrong value does not fail the
//! handshake: the session connects as a non-approver. A non-approver calling a
//! user-only method (`actions.resolve`, `approvals.resolve`,
//! `review.request_approval`, `review.request_changes`) gets `Forbidden`,
//! code -32012, after the capability check and before the handler runs. This
//! closes the protocol-level hole (token plus socket is enough to approve); it
//! is not a sandbox. The secret never appears in errors, logs or debug output.
//!

#[cfg(any(unix, windows))]
mod approver;
#[cfg(any(unix, windows))]
mod auth;
mod protocol;
#[cfg(any(unix, windows))]
mod session;
#[cfg(any(unix, windows))]
mod transport;
#[cfg(unix)]
mod unix_transport;
#[cfg(windows)]
mod windows_transport;

pub use protocol::{Capability, FrameError};

#[derive(Clone, Copy)]
pub enum CloudWorkOperation {
    Preview,
    Submit,
    Status,
    Result,
    Save,
}

impl CloudWorkOperation {
    pub fn method(self) -> &'static str {
        match self {
            Self::Preview => "cloud.work_preview",
            Self::Submit => "cloud.work_submit",
            Self::Status => "cloud.work_status",
            Self::Result => "cloud.work_result",
            Self::Save => "cloud.work_save",
        }
    }
}
#[cfg(any(unix, windows))]
mod client;
#[cfg(any(unix, windows))]
mod relay;
#[cfg(any(unix, windows))]
mod server;
#[cfg(not(any(unix, windows)))]
mod unsupported;
#[cfg(any(unix, windows))]
pub use approver::{ApproverSecret, USER_ONLY_METHODS};
#[cfg(any(unix, windows))]
pub use client::{Client, DEFAULT_IO_TIMEOUT};
#[cfg(any(unix, windows))]
pub use relay::{CloseReason, Relay, RelayError, RelayEvent};
#[cfg(any(unix, windows))]
pub use server::{Server, ServerConfig};
#[cfg(not(any(unix, windows)))]
pub use unsupported::{ApproverSecret, Client, Server, ServerConfig, DEFAULT_IO_TIMEOUT};

#[cfg(all(test, any(unix, windows)))]
#[path = "actions_tests.rs"]
mod actions_tests;
#[cfg(all(test, any(unix, windows)))]
#[path = "approver_tests.rs"]
mod approver_tests;
#[cfg(all(test, any(unix, windows)))]
#[path = "brief_tests.rs"]
mod brief_tests;
#[cfg(all(test, any(unix, windows)))]
#[path = "cloud_tests.rs"]
mod cloud_tests;
#[cfg(all(test, any(unix, windows)))]
#[path = "coordinator_review_tests.rs"]
mod coordinator_review_tests;
#[cfg(all(test, any(unix, windows)))]
#[path = "event_stream_tests.rs"]
mod event_stream_tests;
#[cfg(all(test, any(unix, windows)))]
#[path = "grants_tests.rs"]
mod grants_tests;
#[cfg(all(test, any(unix, windows)))]
#[path = "history_tests.rs"]
mod history_tests;
#[cfg(all(test, any(unix, windows)))]
#[path = "holds_tests.rs"]
mod holds_tests;
#[cfg(all(test, any(unix, windows)))]
#[path = "host_tests.rs"]
mod host_tests;
#[cfg(all(test, any(unix, windows)))]
#[path = "idle_subscription_tests.rs"]
mod idle_subscription_tests;
#[cfg(all(test, unix))]
#[path = "integration_tests.rs"]
mod integration_tests;
#[cfg(all(test, any(unix, windows)))]
#[path = "knowledge_tests.rs"]
mod knowledge_tests;
#[cfg(all(test, any(unix, windows)))]
#[path = "landing_tests.rs"]
mod landing_tests;
#[cfg(all(test, unix))]
#[path = "lifecycle_tests.rs"]
mod lifecycle_tests;
#[cfg(all(test, any(unix, windows)))]
#[path = "memory_tests.rs"]
mod memory_tests;
#[cfg(all(test, any(unix, windows)))]
#[path = "monitoring_tests.rs"]
mod monitoring_tests;
#[cfg(all(test, any(unix, windows)))]
#[path = "queue_tests.rs"]
mod queue_tests;
#[cfg(all(test, any(unix, windows)))]
#[path = "reports_tests.rs"]
mod reports_tests;
#[cfg(all(test, any(unix, windows)))]
#[path = "workstreams_tests.rs"]
mod workstreams_tests;

/// One path-free durable event returned by the authenticated daemon stream.
#[derive(Clone, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct IpcEvent {
    /// Monotonic database-wide sequence.
    pub sequence: i64,
    /// Owning task identifier.
    pub task_id: String,
    /// Session identifier for session-scoped events.
    pub session_id: Option<String>,
    /// Stable event type.
    pub kind: String,
    /// Event-specific, path-free payload.
    pub payload: serde_json::Value,
    /// Event creation time in UTC.
    pub created_at: String,
}

/// Sanitized failure returned by a method handler.
#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RpcError {
    InvalidParams,
    /// Invalid params whose message names what was refused, such as the work class
    /// behind a submit. Same code as `InvalidParams`. The message goes to the caller,
    /// so it must be sanitized.
    InvalidParamsDetail(String),
    /// A refusal that the same request id can never get past, such as a cloud submit whose id
    /// expired. Same code and message as `InvalidParamsDetail`; `data` names it with
    /// `new_request_id`, so the client mints a new id before it retries.
    InvalidParamsNewRequestId(String),
    NotFound,
    ParentNotFound,
    Conflict,
    /// A conflict with a safe explanation of what happened and what the caller can do next.
    ConflictDetail(String),
    Forbidden,
    IdempotencyConflict,
    IdempotencyInProgress,
    SlowConsumer,
    ResultTooLarge,
    /// A keyed request completed on the daemon and stored its reply under `idempotency_key`, but
    /// the serialized reply exceeded the negotiated frame limit. Sent only for params with a string
    /// `idempotency_key`. The caller can rely on three things: the daemon finished handling the
    /// request and persisted its outcome under the key; the same key with the same params replays
    /// this answer without re-running the handler; and the same key with other params returns
    /// `IdempotencyConflict`. It does not reveal the serialized reply body (which could itself
    /// carry a domain outcome such as a failed proposal revision) or the record's current state.
    CommittedResultTooLarge,
    ReplayGap,
    EpochMismatch,
    /// A history clear was refused because a reply to this conversation is running.
    ConversationBusy,
    /// No stored action proposal has this id (DPES-1105).
    ProposalNotFound,
    /// The action proposal was already decided or superseded (DPES-1105).
    ProposalNotPending,
    /// The action proposal cannot run now, such as before its parent executed (DPES-1105).
    ProposalInvalid,
    /// No standing grant has this id (DPES-1105).
    GrantNotFound,
    /// The standing grant's terms are refused, such as a kind no grant may cover (DPES-1105).
    GrantInvalid,
    /// A steer the daemon refused. Daemon sentences name the cause; an agent refusal
    /// carries that agent's reason, sanitized and capped (DPES-1095).
    SteerRefused(String),
    /// A steer was sent but no answer came back, so delivery is unknown (DPES-1095).
    SteerUnconfirmed,
    /// The connection does not hold the steer claim for the session (DPES-1095).
    SteerNotWriter,
    /// Transient cloud capacity refusal: the queue or the run slots are full, and the same request
    /// may succeed later (DPES-882).
    CapacityExhausted,
    /// The task selection probe is still in progress. Nothing was admitted.
    TaskCatalogPending,
    /// The selected adapter's executable was not found. The detail contains no path.
    TaskAgentUnavailable(String),
    Internal,
}

impl RpcError {
    pub(crate) const fn code(&self) -> i32 {
        match self {
            Self::InvalidParams
            | Self::InvalidParamsDetail(_)
            | Self::InvalidParamsNewRequestId(_) => -32602,
            Self::NotFound => -32010,
            Self::ParentNotFound => -32020,
            Self::Conflict | Self::ConflictDetail(_) => -32011,
            Self::Forbidden => -32012,
            Self::IdempotencyConflict => -32013,
            Self::IdempotencyInProgress => -32014,
            Self::SlowConsumer => -32015,
            Self::ResultTooLarge => -32016,
            Self::CommittedResultTooLarge => -32030,
            Self::ReplayGap => -32017,
            Self::EpochMismatch => -32018,
            Self::ConversationBusy => -32019,
            Self::ProposalNotFound => -32021,
            Self::ProposalNotPending => -32022,
            Self::ProposalInvalid => -32023,
            Self::GrantNotFound => -32024,
            Self::GrantInvalid => -32025,
            Self::SteerRefused(_) => -32026,
            Self::SteerUnconfirmed => -32027,
            Self::SteerNotWriter => -32028,
            Self::CapacityExhausted => -32029,
            Self::TaskCatalogPending => -32031,
            Self::TaskAgentUnavailable(_) => -32032,
            Self::Internal => -32603,
        }
    }

    /// The JSON-RPC `data` member, set only where a client acts on it.
    pub(crate) fn data(&self) -> Option<serde_json::Value> {
        match self {
            Self::InvalidParamsNewRequestId(_) => Some(serde_json::json!({"new_request_id": true})),
            _ => None,
        }
    }

    pub(crate) fn message(&self) -> &str {
        match self {
            Self::InvalidParams => "request parameters are invalid",
            Self::InvalidParamsDetail(detail) | Self::InvalidParamsNewRequestId(detail) => {
                detail.as_str()
            }
            Self::NotFound => "resource was not found",
            Self::ParentNotFound => {
                "parent task was not found; provide an existing task ID or leave the parent blank"
            }
            Self::Conflict => "operation conflicts with current state",
            Self::ConflictDetail(detail) => detail.as_str(),
            Self::Forbidden => "operation is not authorized",
            Self::IdempotencyConflict => "idempotency key conflicts with prior request",
            Self::IdempotencyInProgress => "idempotent operation is still in progress",
            Self::SlowConsumer => "event subscriber fell behind",
            Self::ResultTooLarge => "result exceeds size limit",
            Self::CommittedResultTooLarge => "keyed request completed; result exceeds size limit",
            Self::ReplayGap => "event cursor is ahead of the durable journal",
            Self::EpochMismatch => "event cursor belongs to a different durable journal",
            Self::ConversationBusy => "conversation has a reply in progress",
            Self::ProposalNotFound => "action proposal was not found",
            Self::ProposalNotPending => "action proposal is no longer pending",
            Self::ProposalInvalid => "action proposal cannot be approved now",
            Self::GrantNotFound => "standing grant was not found",
            Self::GrantInvalid => "standing grant terms are not allowed",
            Self::SteerRefused(reason) => reason.as_str(),
            Self::SteerUnconfirmed => "the agent did not confirm the steer; delivery is unknown",
            Self::SteerNotWriter => "attach to this session before steering it",
            Self::CapacityExhausted => "cloud capacity is exhausted; retry later",
            Self::TaskCatalogPending => "the task agent's model list is still loading",
            Self::TaskAgentUnavailable(detail) => detail.as_str(),
            Self::Internal => "internal operation failed",
        }
    }
}

/// What the calling session negotiated, passed to [`RpcHandler::dispatch_in`]
/// for each request. [`CallContext::NONE`] negotiates nothing, so a handler
/// that ignores the context fails closed.
#[derive(Clone, Copy, Debug, Default)]
pub struct CallContext<'a> {
    capabilities: &'a [Capability],
    connection: Option<u64>,
}

impl<'a> CallContext<'a> {
    /// A session that negotiated no capability beyond the handshake, on no connection.
    pub const NONE: CallContext<'static> = CallContext {
        capabilities: &[],
        connection: None,
    };

    /// The context of a session that negotiated `capabilities`.
    pub fn new(capabilities: &'a [Capability]) -> Self {
        Self {
            capabilities,
            connection: None,
        }
    }

    /// The same context, carried by connection `connection` (DPES-1095). A claim is held
    /// under this id and released when the connection closes.
    pub fn with_connection(self, connection: u64) -> Self {
        Self {
            connection: Some(connection),
            ..self
        }
    }

    /// The connection this call arrived on, when it arrived on one.
    pub fn connection(&self) -> Option<u64> {
        self.connection
    }

    /// Whether the session negotiated `capability`.
    pub fn negotiated(&self, capability: Capability) -> bool {
        self.capabilities.contains(&capability)
    }
}

/// Daemon-owned API boundary used by the transport after authentication.
pub trait RpcHandler: Send + Sync + 'static {
    /// Returns only capabilities implemented by this handler.
    fn capabilities(&self) -> Vec<Capability>;

    /// Runs a negotiated method and returns a JSON result.
    fn dispatch(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, RpcError>;

    /// Runs a negotiated method with the calling session's context. A handler
    /// that does not read the context keeps `dispatch`.
    fn dispatch_in(
        &self,
        method: &str,
        params: serde_json::Value,
        context: &CallContext<'_>,
    ) -> Result<serde_json::Value, RpcError> {
        let _ = context;
        self.dispatch(method, params)
    }

    /// Called once when a connection closes, so the handler releases what that connection
    /// holds, such as a steer claim (DPES-1095).
    fn connection_closed(&self, connection: u64) {
        let _ = connection;
    }

    /// Loads a bounded, ordered page of durable events after a cursor.
    fn events_after(&self, after_sequence: i64, limit: usize) -> Result<Vec<IpcEvent>, RpcError>;
    /// Returns the latest durable event cursor.
    fn latest_event_sequence(&self) -> Result<i64, RpcError> {
        Ok(i64::MAX)
    }
    /// Names the durable journal behind the cursors this handler issues. A
    /// handler that returns one lets clients detect a replaced journal; `None`
    /// means cursors cannot be tied to a journal.
    fn journal_epoch(&self) -> Result<Option<String>, RpcError> {
        Ok(None)
    }

    /// Keeps the daemon alive while durable work remains active.
    fn keep_alive(&self) -> bool {
        false
    }

    /// Atomically decides to stop an idle server. Returning `true` means the
    /// handler now refuses new work, so the server may exit; `false` changes
    /// nothing. The server calls it with its own activity lock held, so it
    /// must not block.
    fn try_begin_idle_shutdown(&self) -> bool {
        !self.keep_alive()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum IpcError {
    #[error(transparent)]
    Frame(#[from] FrameError),
    #[error("local IPC authentication failed")]
    Authentication,
    #[error("requested capability is unavailable")]
    UnsupportedCapability,
    #[error("no common IPC protocol version")]
    UnsupportedVersion,
    #[error("local IPC transport is unsupported on this platform")]
    Unsupported,
    #[error("local IPC listener already exists")]
    AlreadyRunning,
    #[error("local IPC path has unsafe or ambiguous ownership")]
    UnsafePath,
    /// The socket path is longer than the platform allows. Carries lengths only, never the path.
    #[error("daemon socket path is {len} bytes; this platform allows at most {limit}. Use a shorter data directory.")]
    SocketPathTooLong { len: usize, limit: usize },
    #[error("invalid RPC parameters")]
    InvalidParams,
    /// A known, path-free refusal from an owner cloud work RPC.
    #[error("{0}")]
    CloudWorkRefusal(&'static str),
    /// The submit RPC may have reached the cloud without returning a usable receipt.
    #[error("the cloud work submission outcome is unknown")]
    CloudWorkSubmissionUnconfirmed,
    #[error("RPC resource not found")]
    NotFound,
    #[error("RPC parent task was not found")]
    ParentNotFound,
    #[error("RPC operation conflicts with current state")]
    Conflict,
    #[error("RPC operation is not authorized")]
    Forbidden,
    #[error("RPC idempotency key conflicts with prior request")]
    IdempotencyConflict,
    #[error("RPC idempotent operation is still in progress")]
    IdempotencyInProgress,
    #[error("RPC event subscriber fell behind")]
    SlowConsumer,
    #[error("RPC result exceeds size limit")]
    ResultTooLarge,
    #[error("RPC keyed request completed; result exceeds size limit")]
    CommittedResultTooLarge,
    #[error("event cursor is ahead of the durable journal")]
    ReplayGap,
    #[error("event cursor belongs to a different durable journal")]
    EpochMismatch,
    #[error("RPC conversation has a reply in progress")]
    ConversationBusy,
    #[error("RPC action proposal was not found")]
    ProposalNotFound,
    #[error("RPC action proposal is no longer pending")]
    ProposalNotPending,
    #[error("RPC action proposal cannot be approved now")]
    ProposalInvalid,
    #[error("RPC standing grant was not found")]
    GrantNotFound,
    #[error("RPC standing grant terms are not allowed")]
    GrantInvalid,
    #[error("event subscription is not active")]
    NoSubscription,
    #[error("the task agent's model list is still loading; retry the submission")]
    TaskCatalogPending,
    #[error(
        "the task agent's executable was not found; install it or remove the invalid override"
    )]
    TaskAgentUnavailable,
    #[error("local IPC operation failed")]
    Operation,
}

/// Refuses a data directory whose socket path the platform cannot hold. It creates and opens
/// nothing, so a daemon can run it before it opens its store or starts any worker.
#[cfg(any(unix, windows))]
pub fn check_socket_endpoint(data_dir: &std::path::Path) -> Result<(), IpcError> {
    transport::check_endpoint(data_dir).map_err(server::map_transport)
}

/// Targets without a local IPC transport have no socket path to check.
#[cfg(not(any(unix, windows)))]
pub fn check_socket_endpoint(_data_dir: &std::path::Path) -> Result<(), IpcError> {
    Ok(())
}

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
pub struct Health {
    pub package_version: String,
    pub uptime_seconds: u64,
    pub data_directory: std::path::PathBuf,
}
