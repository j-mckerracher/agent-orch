use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{self, Read, Write};
use thiserror::Error;

pub(crate) const VERSION: u16 = 1;
pub(crate) const HEADER_LEN: usize = 6;
/// Legacy version-1 frame limit assumed for peers that do not advertise `max_body`.
pub(crate) const LEGACY_MAX_BODY: usize = 1024 * 1024;
// shortcut: `tasks.list` sends every full task record (~6 KB each at 184 tasks), so this holds
// about 2,500 tasks; page or slim the list before a store gets near that.
pub(crate) const MAX_BODY: usize = 16 * 1024 * 1024;

/// Negotiates the peer's maximum frame body length. An absent limit means a legacy v1 peer
/// capped at `LEGACY_MAX_BODY`; a non-zero advertised limit is clamped to `[1, MAX_BODY]`.
/// A zero value is rejected as invalid.
pub(crate) fn negotiate_max_body(advertised: Option<usize>) -> Option<usize> {
    match advertised {
        None => Some(LEGACY_MAX_BODY),
        Some(0) => None,
        Some(limit) => Some(limit.min(MAX_BODY)),
    }
}

#[derive(Debug, Error)]
pub enum FrameError {
    #[error("frame body length {declared} exceeds maximum {maximum}")]
    Oversized { declared: u32, maximum: usize },
    #[error("truncated frame {part}")]
    Truncated { part: &'static str },
    #[error("unsupported frame version {received}; supported version is {supported}")]
    WrongVersion { received: u16, supported: u16 },
    #[error("malformed JSON frame")]
    MalformedJson,
    #[error("frame I/O failed: {0}")]
    Io(io::ErrorKind),
}

impl From<io::Error> for FrameError {
    fn from(error: io::Error) -> Self {
        Self::Io(error.kind())
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    Health,
    Projects,
    Tasks,
    Sessions,
    Events,
    Approvals,
    Workspaces,
    Delivery,
    Agents,
    Coordinator,
    Review,
    Host,
    Queue,
    Workstreams,
    /// Clearing conversation history (DPES-1105).
    ConversationHistory,
    /// A model and effort chosen for one `conversations.send` (DPES-1105).
    ConversationSelection,
    /// Images and files attached to `conversations.send` and the `conversations.attachment` read
    /// (DPES-1250). An older daemon rejects the unknown `images` and `files` fields.
    ConversationImages,
    /// Optional `limit` (1..=1000) and `metadata_on_last_page` on `conversations.get` (DPES-1314).
    /// An older daemon rejects those unknown fields.
    ConversationLightPages,
    /// Pictures on a task message, sent as `tasks.message`'s `images` (DPES-1250). An older daemon rejects the field.
    TaskImages,
    /// A permission level chosen for one `conversations.send` (DPES-1105). Not
    /// advertised by an older daemon, which runs every message read-only.
    PermissionLevels,
    /// A native work mode chosen for one `conversations.send` (DPES-1105), with
    /// `mode` on the send and `modes` in the catalog. Not advertised by an older
    /// daemon, which takes only `permission`.
    ChatModes,
    /// A completed reply may end in one `mcao-actions` block that becomes
    /// pending proposals (DPES-1105). Not advertised by an older daemon, which
    /// never parses a reply.
    OrchestratorActions,
    /// `settings.get` and the user-only `settings.set`: the machine load limits and the
    /// live state of the load gate (DPES-1105).
    Settings,
    /// `monitoring.get` and `monitoring.ack` (open) and the user-only `monitoring.set`: the
    /// wake-up mode and the paused and unseen state of each scope (DPES-1105).
    Monitoring,
    /// `holds.list` (open) and the user-only `holds.set` and `holds.release` (DPES-1105).
    Holds,
    /// `grants.list` (open) and the user-only `grants.create` and `grants.revoke`: standing
    /// approvals, plus the open `monitoring.brief` and `monitoring.brief_ack` return brief and
    /// the open `memory.list` with the user-only `memory.set`, `memory.remove` and
    /// `memory.restore`, and the open `knowledge.list` and `knowledge.get` with the user-only
    /// `knowledge.set`, `knowledge.confirm`, `knowledge.remove` and `knowledge.restore`
    /// (DPES-1105, DPES-1108). Not advertised by an older daemon.
    StandingApprovals,
    /// `pulls.list` and `pulls.refresh` (both open, read-only): the pull requests the daemon
    /// watches. Merging is not a method: it is the `delivery.merge` action kind, resolved through
    /// `actions.resolve` (DPES-1105). Not advertised by an older daemon.
    Landing,
    /// `cli_permissions.list` (open) and the user-only `cli_permissions.grant` and
    /// `cli_permissions.revoke`: time-bound grants for guarded external CLIs.
    CliPermissions,
    /// `cloud.*` (DPES-881): submit, status, logs, cancel, fetch, source export, and result
    /// import for motif-mcao-cloud runs. Not advertised by an older daemon.
    Cloud,
    /// `skills.list` (open) and the user-only `skills.stage`, `skills.install`,
    /// `skills.uninstall` and `skills.discard` (DPES-940): the agent skills on this machine,
    /// and the person's adds and removes of them. Not advertised by an older daemon.
    Skills,
    /// User-only `mcp_servers.list`, `mcp_servers.discover`, `mcp_servers.add`,
    /// `mcp_servers.set_enabled` and `mcp_servers.remove`: external MCP servers that agent
    /// launches run. Not advertised by an older daemon.
    McpServers,
    /// User-only `workflows.*` methods: Jira publishing, Capture Lessons, and Lessons Audit.
    /// Not advertised by an older daemon.
    Workflows,
}

impl Capability {
    pub const ALL: [Self; 32] = [
        Self::Health,
        Self::Projects,
        Self::Tasks,
        Self::Sessions,
        Self::Events,
        Self::Approvals,
        Self::Workspaces,
        Self::Delivery,
        Self::Agents,
        Self::Coordinator,
        Self::Review,
        Self::Host,
        Self::Queue,
        Self::Workstreams,
        Self::ConversationHistory,
        Self::ConversationSelection,
        Self::ConversationImages,
        Self::ConversationLightPages,
        Self::TaskImages,
        Self::PermissionLevels,
        Self::ChatModes,
        Self::OrchestratorActions,
        Self::Settings,
        Self::Monitoring,
        Self::Holds,
        Self::StandingApprovals,
        Self::Landing,
        Self::CliPermissions,
        Self::Cloud,
        Self::Skills,
        Self::McpServers,
        Self::Workflows,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Health => "health",
            Self::Projects => "projects",
            Self::Tasks => "tasks",
            Self::Sessions => "sessions",
            Self::Events => "events",
            Self::Approvals => "approvals",
            Self::Workspaces => "workspaces",
            Self::Delivery => "delivery",
            Self::Agents => "agents",
            Self::Coordinator => "coordinator",
            Self::Review => "review",
            Self::Host => "host",
            Self::Queue => "queue",
            Self::Workstreams => "workstreams",
            Self::ConversationHistory => "conversation_history",
            Self::ConversationSelection => "conversation_selection",
            Self::ConversationImages => "conversation_images",
            Self::ConversationLightPages => "conversation_light_pages",
            Self::TaskImages => "task_images",
            Self::PermissionLevels => "permission_levels",
            Self::ChatModes => "chat_modes",
            Self::OrchestratorActions => "orchestrator_actions",
            Self::Settings => "settings",
            Self::Monitoring => "monitoring",
            Self::Holds => "holds",
            Self::StandingApprovals => "standing_approvals",
            Self::Landing => "landing",
            Self::CliPermissions => "cli_permissions",
            Self::Cloud => "cloud",
            Self::Skills => "skills",
            Self::McpServers => "mcp_servers",
            Self::Workflows => "workflows",
        }
    }

    pub(crate) fn from_name(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|capability| capability.as_str() == value)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(untagged)]
pub(crate) enum RpcId {
    String(String),
    Number(serde_json::Number),
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RpcRequest {
    pub(crate) jsonrpc: String,
    pub(crate) id: RpcId,
    pub(crate) method: String,
    #[serde(default)]
    pub(crate) params: Value,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct RpcResponse {
    pub(crate) jsonrpc: String,
    pub(crate) id: RpcId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) error: Option<RpcFailure>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct RpcNotification {
    pub(crate) jsonrpc: String,
    pub(crate) method: String,
    pub(crate) params: Value,
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(crate) enum IncomingMessage {
    Response(RpcResponse),
    Notification(RpcNotification),
}

#[derive(Deserialize, Serialize)]
pub(crate) struct RpcFailure {
    pub(crate) code: i32,
    pub(crate) message: String,
    /// Machine-readable detail a client acts on; left out when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) data: Option<Value>,
}

/// No `Debug`: `token` and `approver` are secrets.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Handshake {
    pub(crate) token: Option<String>,
    pub(crate) versions: Vec<u16>,
    pub(crate) capabilities: Vec<String>,
    /// Proof of the approver secret. Left out when absent, so a daemon that
    /// predates it (and refuses unknown fields) still accepts the handshake.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) approver: Option<String>,
    /// Maximum frame body bytes this client can receive. Absent from legacy v1
    /// clients (which default to 1 MiB) and omitted on fallback to a legacy daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) max_body: Option<usize>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Welcome {
    pub(crate) version: u16,
    pub(crate) capabilities: Vec<Capability>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) journal_epoch: Option<String>,
    /// True when this session proved the approver secret. A daemon that
    /// predates it omits the field, which reads as false.
    #[serde(default)]
    pub(crate) approver: bool,
    /// Maximum frame body bytes this daemon accepts and may send (capped by the
    /// client's advertised limit). Absent from legacy v1 daemons (default 1 MiB).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) max_body: Option<usize>,
}

#[cfg(test)]
pub(crate) fn read<T: for<'de> Deserialize<'de>>(stream: &mut impl Read) -> Result<T, FrameError> {
    read_with_limit(stream, MAX_BODY)
}

pub(crate) fn read_with_limit<T: for<'de> Deserialize<'de>>(
    stream: &mut impl Read,
    maximum: usize,
) -> Result<T, FrameError> {
    let mut header = [0u8; HEADER_LEN];
    read_part(stream, &mut header, "header")?;
    read_body(stream, &header, maximum)
}

pub(crate) fn read_optional_with_limit<T: for<'de> Deserialize<'de>>(
    stream: &mut impl Read,
    maximum: usize,
) -> Result<Option<T>, FrameError> {
    let mut first = [0u8; 1];
    loop {
        match stream.read(&mut first) {
            Ok(0) => return Err(FrameError::Truncated { part: "header" }),
            Ok(_) => break,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                ) =>
            {
                return Ok(None)
            }
            Err(error) => return Err(FrameError::Io(error.kind())),
        }
    }
    let mut header = [0u8; HEADER_LEN];
    header[0] = first[0];
    read_part(stream, &mut header[1..], "header")?;
    read_body(stream, &header, maximum).map(Some)
}

fn read_body<T: for<'de> Deserialize<'de>>(
    stream: &mut impl Read,
    header: &[u8; HEADER_LEN],
    maximum: usize,
) -> Result<T, FrameError> {
    let version = u16::from_be_bytes([header[0], header[1]]);
    if version != VERSION {
        return Err(FrameError::WrongVersion {
            received: version,
            supported: VERSION,
        });
    }
    let length = u32::from_be_bytes([header[2], header[3], header[4], header[5]]);
    if length as usize > maximum {
        return Err(FrameError::Oversized {
            declared: length,
            maximum,
        });
    }
    let mut body = vec![0; length as usize];
    read_part(stream, &mut body, "body")?;
    serde_json::from_slice(&body).map_err(|_| FrameError::MalformedJson)
}

fn read_part(
    stream: &mut impl Read,
    buffer: &mut [u8],
    part: &'static str,
) -> Result<(), FrameError> {
    match stream.read_exact(buffer) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
            Err(FrameError::Truncated { part })
        }
        Err(error) => Err(FrameError::Io(error.kind())),
    }
}

#[cfg(test)]
pub(crate) fn write<T: Serialize>(stream: &mut impl Write, value: &T) -> Result<(), FrameError> {
    write_with_limit(stream, value, MAX_BODY)
}

pub(crate) fn write_with_limit<T: Serialize>(
    stream: &mut impl Write,
    value: &T,
    maximum: usize,
) -> Result<(), FrameError> {
    stream.write_all(&encode_with_limit(value, maximum)?)?;
    Ok(())
}

#[cfg(test)]
/// The whole frame as bytes, for a caller that writes it in slices.
pub(crate) fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>, FrameError> {
    encode_with_limit(value, MAX_BODY)
}

/// The whole frame as bytes, capped at `maximum` body bytes.
pub(crate) fn encode_with_limit<T: Serialize>(
    value: &T,
    maximum: usize,
) -> Result<Vec<u8>, FrameError> {
    let body = serde_json::to_vec(value).map_err(|_| FrameError::MalformedJson)?;
    if body.len() > maximum {
        return Err(FrameError::Oversized {
            declared: body.len().min(u32::MAX as usize) as u32,
            maximum,
        });
    }
    let mut frame = Vec::with_capacity(HEADER_LEN + body.len());
    frame.extend_from_slice(&VERSION.to_be_bytes());
    frame.extend_from_slice(&(body.len() as u32).to_be_bytes());
    frame.extend_from_slice(&body);
    Ok(frame)
}
#[cfg(test)]
#[path = "protocol_tests.rs"]
mod tests;
