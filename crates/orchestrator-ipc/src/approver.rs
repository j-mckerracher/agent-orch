//! The desktop-only approver credential (DPES-1105): a 32-byte secret that only
//! the desktop host holds. The host generates it and hands it to the daemon it
//! spawns over an inherited pipe; it is never written to disk. A session that
//! presents it in the handshake may call the user-only methods, and every other
//! session is refused them with `Forbidden`.
//!
//! This closes the protocol-level hole: the token and the socket are no longer
//! enough to approve. It is not a sandbox, because a process that can edit the
//! store or replace the daemon is not stopped by any credential.

use crate::auth::{decode, encode};
use crate::transport::random_token;
use crate::{IpcError, RpcError};
use std::fmt;
use std::io::Read;
use subtle::ConstantTimeEq;

/// 64 hex characters and one optional trailing newline.
const MAX_WIRE_LEN: usize = 66;

/// Not `Clone`, `Copy`, `Display` or `Serialize`, and `Debug` is redacted, so the
/// bytes leave this type only through `to_wire`.
pub struct ApproverSecret {
    bytes: [u8; 32],
}

impl fmt::Debug for ApproverSecret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ApproverSecret([REDACTED])")
    }
}

impl ApproverSecret {
    /// 32 bytes from the OS CSPRNG.
    pub fn generate() -> Result<Self, IpcError> {
        let bytes = random_token().map_err(|_| IpcError::Operation)?;
        Ok(Self { bytes })
    }

    /// 64 lowercase hex characters. For the daemon's stdin pipe and the
    /// handshake only.
    pub fn to_wire(&self) -> String {
        encode(&self.bytes)
    }

    /// Strict: exactly 64 lowercase hex characters, after removing at most one
    /// trailing newline. All zeros is refused: `generate` never produces it, so
    /// it can only be a placeholder or a host bug.
    pub fn from_wire(text: &str) -> Option<Self> {
        let bytes = decode(text.strip_suffix('\n').unwrap_or(text))?;
        if bytes == [0u8; 32] {
            return None;
        }
        Some(Self { bytes })
    }

    /// Reads at most one byte past the longest valid input, to EOF. Input over
    /// 66 bytes, input that is not UTF-8 and bad hex are all one fixed error, so
    /// nothing read is ever echoed.
    pub fn read_from(input: &mut impl Read) -> Result<Self, IpcError> {
        let mut buffer = Vec::with_capacity(MAX_WIRE_LEN + 1);
        input
            .take(MAX_WIRE_LEN as u64 + 1)
            .read_to_end(&mut buffer)
            .map_err(|_| IpcError::Operation)?;
        if buffer.len() > MAX_WIRE_LEN {
            return Err(IpcError::Operation);
        }
        let text = std::str::from_utf8(&buffer).map_err(|_| IpcError::Operation)?;
        Self::from_wire(text).ok_or(IpcError::Operation)
    }

    /// Constant-time on the decoded 32 bytes. A supplied value that is not
    /// exactly 64 lowercase hex characters is simply no match.
    pub(crate) fn matches(&self, supplied: &str) -> bool {
        let Some(supplied) = decode(supplied) else {
            return false;
        };
        bool::from(self.bytes.as_slice().ct_eq(supplied.as_slice()))
    }
}

/// Methods only the user may call. A session must have proved the approver
/// secret. Adding a method here, and routing it in `method_capability`, is the
/// whole change that protects it. Public so the daemon's wire test can walk the
/// same list. Pinned by a test, so a change to this list forces a review. One
/// name per line, so two changes that add names do not conflict.
///
/// The two `review.*` writes are listed because they act as the user: a request
/// supersedes the user's Approved approval for another candidate, and recorded
/// changes block every later approve of that approval.
///
/// `tasks.force_start` is the user's word that a queued task starts now, past the worker caps
/// and the load gate that exist to protect the machine, so only the user's app may say it.
///
/// `tasks.force_stop` (DPES-940) kills a running agent's whole process tree, or asks the cloud
/// service again to stop a placed run. Only the person may escalate a Stop, never an agent.
///
/// The four `decisions.*` methods (DPES-1108 phase 3) are the user's own decisions: only
/// the user answers, defers or reconciles a question, and the list, which carries the
/// questions the user is asked, is read by the user's app alone.
///
/// `tasks.discard` (DPES-1108 phase 5) is the user's word that a task's committed work is not
/// wanted, which is what lets that task be archived and its slot returned.
///
/// `tasks.message` (DPES-1106) and `tasks.steer` (DPES-1303) send the user's own words to a
/// worker, queued as the user's and not the orchestrator's; both methods may send
/// operator-authored steering to a running task.
///
/// `sessions.attach`, `sessions.detach` and `sessions.steer` (DPES-1095) take the operator's
/// single steer claim on a running session and send the operator's words into it. An agent
/// session must never steer another session.
///
/// `storage.cleanup` (DPES-1220) removes history and worktree folders the user chose to clear
/// under the retention settings, so only the user's app may start it. The other storage methods
/// only read or preview, and stay open to a token-only session.
///
/// `agents.login` (DPES-1234) starts a provider's sign-in, which writes credentials into the
/// user's OMP store, so only the user's app may start it. `agents.check_sign_in` only reads.
///
/// `skills.stage`, `skills.install`, `skills.uninstall` and `skills.discard` (DPES-940) add a skill
/// folder to, or remove one from, a folder a harness reads, and the staged copy comes from a
/// folder or a git source the person named. Only the user's app may do either. `skills.list` only
/// reads, and stays open.
/// `mcp_servers.add`, `mcp_servers.set_enabled` and `mcp_servers.remove` change which external
/// MCP servers every agent launch runs, so only the user's app may change them.
/// `mcp_servers.discover` reads the servers other tools configure here, with their URLs and
/// command lines, so it is user-only too. Every `mcp_servers.*` method is user-only, so
/// token-only sessions cannot read or mutate MCP configs.
#[rustfmt::skip]
pub const USER_ONLY_METHODS: &[&str] = &[
    "actions.resolve",
    "approvals.resolve",
    "review.request_approval",
    "review.request_changes",
    "settings.set",
    "monitoring.set",
    "holds.set",
    "holds.release",
    "projects.set_defaults",
    "projects.remove",
    "grants.create",
    "grants.revoke",
    "grants.delete",
    "memory.set",
    "memory.remove",
    "memory.restore",
    "knowledge.set",
    "knowledge.confirm",
    "knowledge.remove",
    "knowledge.restore",
    "reports.get",
    "reports.inventory",
    "reports.relay",
    "decisions.list",
    "decisions.recent",
    "decisions.answer",
    "decisions.amend",
    "decisions.retract",
    "decisions.defer",
    "decisions.reconcile",
    "tasks.discard",
    "tasks.message",
    "tasks.steer",
    "tasks.recover",
    "tasks.force_start",
    "tasks.force_stop",
    "sessions.attach",
    "sessions.detach",
    "sessions.steer",
    "cloud.submit",
    "cloud.work_preview",
    "cloud.work_submit",
    "cloud.work_status",
    "cloud.work_result",
    "cloud.work_save",
    "cloud.status",
    "cloud.logs",
    "cloud.cancel",
    "cloud.fetch",
    "cloud.source_export",
    "cloud.result_import",
    "cloud.review_checkout",
    "cloud.review_release",
    "cloud.github.connect",
    "cloud.github.poll",
    "cloud.github.status",
    "cloud.github.disconnect",
    "cloud.check_sign_in",
    "cloud.login",
    "cli_permissions.grant",
    "cli_permissions.revoke",
    "storage.cleanup",
    "agents.login",
    "conversations.set_composer",
    "skills.stage",
    "skills.install",
    "skills.uninstall",
    "skills.discard",
    "mcp_servers.list",
    "mcp_servers.add",
    "mcp_servers.set_enabled",
    "mcp_servers.remove",
    "mcp_servers.discover",
    "workflows.jira.projects",
    "workflows.jira.project_metadata",
    "workflows.jira.code_context",
    "workflows.jira.publish",
    "workflows.capture_lessons.run",
    "workflows.lessons_audit.start",
    "workflows.lessons_audit.pending",
    "workflows.lessons_audit.apply",
];

/// The one gate. `Ok` when the method is open to every session or the session
/// proved the secret.
pub(crate) fn require_approver(method: &str, approver: bool) -> Result<(), RpcError> {
    if approver || !USER_ONLY_METHODS.contains(&method) {
        Ok(())
    } else {
        Err(RpcError::Forbidden)
    }
}
