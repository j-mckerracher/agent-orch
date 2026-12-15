//! Synchronous JSON-RPC client with cursor tracking. A `call()` keeps any events
//! that arrive before its response (for example a replay in flight), so the
//! connection stays in sync; the daemon pages replay and bounds live lag.
//! Updated: 2026-11-08T18:09:45+00:00.
use crate::approver::ApproverSecret;
use crate::protocol::{
    self, Capability, Handshake, IncomingMessage, RpcId, RpcRequest, RpcResponse, Welcome,
};
use crate::transport::{check_endpoint, connect as connect_local, IpcStream, TransportError};
use crate::{CloudWorkOperation, FrameError, Health, IpcError, IpcEvent};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::Read;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// I/O timeout `Client::connect` uses for the handshake and each call.
pub const DEFAULT_IO_TIMEOUT: Duration = Duration::from_secs(2);

pub struct Client {
    data_dir: PathBuf,
    requested: Vec<Capability>,
    stream: Box<dyn IpcStream>,
    negotiated: Vec<Capability>,
    next_id: u64,
    subscription: Option<String>,
    last_event_sequence: Option<i64>,
    journal_epoch: Option<String>,
    cursor_epoch: Option<String>,
    events: VecDeque<Result<IpcEvent, IpcError>>,
    io_timeout: Duration,
    /// Presented in every handshake, `reconnect()` included, so a reconnect
    /// keeps the role. Never formatted or logged.
    approver: Option<Arc<ApproverSecret>>,
    /// What the welcome said: true only when the daemon accepted the proof.
    approver_granted: bool,
    /// Negotiated outgoing request body limit on this session.
    /// Incoming reads stay at `MAX_BODY` so a 0.1.84 daemon (which sends up to 16 MiB without
    /// advertising `max_body`) is never disconnected after fallback.
    max_body: usize,
}

impl Client {
    pub fn connect(data_dir: impl AsRef<Path>) -> Result<Self, IpcError> {
        Self::connect_with_capabilities(data_dir, &Capability::ALL)
    }

    pub fn connect_with_capabilities(
        data_dir: impl AsRef<Path>,
        requested: &[Capability],
    ) -> Result<Self, IpcError> {
        Self::connect_with_timeout(data_dir, requested, DEFAULT_IO_TIMEOUT)
    }

    /// Like `connect_with_capabilities`, with a per-read and per-write I/O
    /// timeout for the handshake and every later call. A call that spans a slow
    /// daemon operation (for example Git work on a slow host) needs a larger
    /// bound than `DEFAULT_IO_TIMEOUT`; `reconnect()` keeps the chosen value.
    pub fn connect_with_timeout(
        data_dir: impl AsRef<Path>,
        requested: &[Capability],
        io_timeout: Duration,
    ) -> Result<Self, IpcError> {
        Self::connect_with_approver(data_dir, requested, io_timeout, None)
    }

    /// Like `connect_with_timeout`, presenting the approver secret in the
    /// handshake. A daemon that does not accept it still connects; the session
    /// is then not an approver (see `is_approver`). `reconnect()` presents it
    /// again.
    pub fn connect_with_approver(
        data_dir: impl AsRef<Path>,
        requested: &[Capability],
        io_timeout: Duration,
        approver: Option<Arc<ApproverSecret>>,
    ) -> Result<Self, IpcError> {
        let data_dir = data_dir.as_ref();
        check_endpoint(data_dir).map_err(connect_failure)?;
        let token = read_token(data_dir)?;
        let (stream, welcome) =
            handshake_with_fallback(data_dir, &token, requested, io_timeout, approver.as_deref())?;
        let max_body = protocol::negotiate_max_body(welcome.max_body).ok_or(IpcError::Operation)?;
        if welcome.version != 1
            || welcome
                .capabilities
                .iter()
                .any(|cap| !requested.contains(cap))
        {
            return Err(IpcError::UnsupportedVersion);
        }
        Ok(Self {
            data_dir: data_dir.to_path_buf(),
            requested: requested.to_vec(),
            stream,
            negotiated: welcome.capabilities,
            next_id: 2,
            subscription: None,
            last_event_sequence: None,
            journal_epoch: welcome.journal_epoch,
            cursor_epoch: None,
            events: VecDeque::new(),
            io_timeout,
            approver,
            approver_granted: welcome.approver,
            max_body,
        })
    }

    /// True when the daemon accepted this session's approver secret, so it may
    /// call the user-only methods (`actions.resolve`, `approvals.resolve`).
    pub fn is_approver(&self) -> bool {
        self.approver_granted
    }

    pub fn health(&mut self) -> Result<Health, IpcError> {
        let result = self.call_feature(Capability::Health, "health", Value::Null)?;
        serde_json::from_value(result).map_err(|_| IpcError::Operation)
    }

    pub fn capabilities(&mut self) -> Result<Vec<Capability>, IpcError> {
        let result = self.call("capabilities", Value::Null)?;
        let value = result
            .get("capabilities")
            .cloned()
            .ok_or(IpcError::Operation)?;
        let reported: Vec<Capability> =
            serde_json::from_value(value).map_err(|_| IpcError::Operation)?;
        if reported != self.negotiated {
            return Err(IpcError::Operation);
        }
        Ok(reported)
    }

    pub fn shutdown(&mut self) -> Result<(), IpcError> {
        self.call("shutdown", Value::Null).map(|_| ())
    }

    /// Asks the daemon to exit only if it is idle. `true` means it accepted and
    /// is stopping; `false` means it is busy and nothing changed.
    pub fn shutdown_if_idle(&mut self) -> Result<bool, IpcError> {
        self.call_feature(Capability::Health, "shutdown_if_idle", Value::Null)?
            .get("stopping")
            .and_then(Value::as_bool)
            .ok_or(IpcError::Operation)
    }

    pub fn projects_list(&mut self) -> Result<Value, IpcError> {
        self.call_feature(Capability::Projects, "projects.list", Value::Null)
    }

    /// Registers the Git repository at an absolute path as a project.
    pub fn projects_register(&mut self, path: &str) -> Result<Value, IpcError> {
        self.call_feature(
            Capability::Projects,
            "projects.register",
            json!({"path": path}),
        )
    }

    /// `projects.get_defaults`: the defaults of one project (open to every session).
    pub fn projects_get_defaults(&mut self, params: Value) -> Result<Value, IpcError> {
        self.call_feature(Capability::Projects, "projects.get_defaults", params)
    }

    /// `projects.set_defaults`: changes one project's defaults. The daemon refuses a
    /// session that did not prove the approver secret.
    pub fn projects_set_defaults(&mut self, params: Value) -> Result<Value, IpcError> {
        self.call_feature(Capability::Projects, "projects.set_defaults", params)
    }

    /// `projects.remove`: archives one project by id. The daemon refuses a session
    /// that did not prove the approver secret.
    pub fn projects_remove(&mut self, params: Value) -> Result<Value, IpcError> {
        self.call_feature(Capability::Projects, "projects.remove", params)
    }

    pub fn tasks_submit(&mut self, params: Value) -> Result<Value, IpcError> {
        self.call_feature(Capability::Tasks, "tasks.submit", params)
    }

    pub fn tasks_list(&mut self) -> Result<Value, IpcError> {
        self.call_feature(Capability::Tasks, "tasks.list", Value::Null)
    }

    pub fn tasks_get(&mut self, task_id: &str) -> Result<Value, IpcError> {
        self.call_feature(Capability::Tasks, "tasks.get", json!({"task_id": task_id}))
    }

    /// `tasks.recent_events`: returns a bounded window of journal activity, newest first.
    pub fn tasks_recent_events(&mut self, task_id: &str) -> Result<Value, IpcError> {
        self.call_feature(
            Capability::Tasks,
            "tasks.recent_events",
            json!({"task_id": task_id}),
        )
    }

    pub fn tasks_cancel(
        &mut self,
        task_id: &str,
        idempotency_key: &str,
    ) -> Result<Value, IpcError> {
        self.call_feature(
            Capability::Tasks,
            "tasks.cancel",
            json!({"task_id": task_id, "idempotency_key": idempotency_key}),
        )
    }

    /// `tasks.force_stop`: attempts to kill processes linked to a local run, or waits for a cloud stop confirmation.
    pub fn tasks_force_stop(
        &mut self,
        task_id: &str,
        idempotency_key: &str,
    ) -> Result<Value, IpcError> {
        self.stream
            .set_timeouts(self.io_timeout.max(Duration::from_secs(480)))
            .map_err(|_| IpcError::Operation)?;
        let result = self.call_feature(
            Capability::Tasks,
            "tasks.force_stop",
            json!({"task_id": task_id, "idempotency_key": idempotency_key}),
        );
        self.stream
            .set_timeouts(self.io_timeout)
            .map_err(|_| IpcError::Operation)?;
        result
    }

    /// `cloud.submit`: creates the run, uploads its source, and starts it. The daemon answers only
    /// after the upload, so use a client from `connect_with_timeout` with a timeout above
    /// `DEFAULT_IO_TIMEOUT`. A lost answer is safe to retry with the same `request_uuid`.
    pub fn cloud_submit(&mut self, params: Value) -> Result<Value, IpcError> {
        self.call_feature(Capability::Cloud, "cloud.submit", params)
    }

    /// Repo-less work operations require an approver connection and the Cloud capability.
    pub fn cloud_work(
        &mut self,
        operation: CloudWorkOperation,
        params: Value,
    ) -> Result<Value, IpcError> {
        if !self.negotiated.contains(&Capability::Cloud) {
            return Err(IpcError::UnsupportedCapability);
        }
        self.call_with_work_detail(
            operation.method(),
            params,
            self.approver_granted.then_some(operation),
        )
    }

    /// `cloud.status`: the run's state as the cloud service reports it.
    pub fn cloud_status(&mut self, run_id: &str) -> Result<Value, IpcError> {
        self.call_feature(Capability::Cloud, "cloud.status", json!({"run_id": run_id}))
    }

    /// `cloud.logs`: one page of the run's log lines, starting after `cursor`.
    pub fn cloud_logs(
        &mut self,
        run_id: &str,
        cursor: Option<&str>,
        limit: Option<u32>,
    ) -> Result<Value, IpcError> {
        self.call_feature(
            Capability::Cloud,
            "cloud.logs",
            json!({"run_id": run_id, "cursor": cursor, "limit": limit}),
        )
    }

    /// `cloud.cancel`: asks the cloud service to cancel the run.
    pub fn cloud_cancel(&mut self, run_id: &str) -> Result<Value, IpcError> {
        self.call_feature(Capability::Cloud, "cloud.cancel", json!({"run_id": run_id}))
    }

    /// `cloud.fetch`: fetches the run's result into `out_dir`.
    pub fn cloud_fetch(&mut self, run_id: &str, out_dir: &str) -> Result<Value, IpcError> {
        self.call_feature(
            Capability::Cloud,
            "cloud.fetch",
            json!({"run_id": run_id, "out_dir": out_dir}),
        )
    }

    /// `cloud.source_export`: exports `commit` and the task file into `out_dir`.
    pub fn cloud_source_export(
        &mut self,
        repo: &str,
        commit: &str,
        task_file: &str,
        out_dir: &str,
    ) -> Result<Value, IpcError> {
        self.call_feature(
            Capability::Cloud,
            "cloud.source_export",
            json!({"repo": repo, "commit": commit, "task_file": task_file, "out_dir": out_dir}),
        )
    }

    /// `cloud.result_import`: imports a fetched run result as a local review ref in `repo`.
    pub fn cloud_result_import(&mut self, run_id: &str, repo: &str) -> Result<Value, IpcError> {
        self.call_feature(
            Capability::Cloud,
            "cloud.result_import",
            json!({"run_id": run_id, "repo": repo}),
        )
    }

    /// `cloud.review_checkout`: imports a finished run's result as its review branch in `repo` and
    /// checks the branch out in a pool slot. A repeat call returns the same slot.
    pub fn cloud_review_checkout(&mut self, run_id: &str, repo: &str) -> Result<Value, IpcError> {
        self.call_feature(
            Capability::Cloud,
            "cloud.review_checkout",
            json!({"run_id": run_id, "repo": repo}),
        )
    }

    /// `cloud.review_release`: returns the pool slot that holds review `branch` in `repo`. A dirty
    /// slot stays leased, and the answer says so.
    pub fn cloud_review_release(&mut self, repo: &str, branch: &str) -> Result<Value, IpcError> {
        self.call_feature(
            Capability::Cloud,
            "cloud.review_release",
            json!({"repo": repo, "branch": branch}),
        )
    }

    /// `cloud.github.connect`: starts a GitHub device authorization for the owner. The answer holds the
    /// user code to enter and the address to enter it at. The device code never leaves the controller.
    pub fn cloud_github_connect(&mut self) -> Result<Value, IpcError> {
        self.call_feature(Capability::Cloud, "cloud.github.connect", json!({}))
    }

    /// `cloud.github.poll`: one poll of the pending flow `flow_id`. The answer is `pending`, `connected`,
    /// `expired` or `denied`.
    pub fn cloud_github_poll(&mut self, flow_id: &str) -> Result<Value, IpcError> {
        self.call_feature(
            Capability::Cloud,
            "cloud.github.poll",
            json!({"flow_id": flow_id}),
        )
    }

    /// `cloud.github.status`: whether GitHub sign-in is available here, and the connected account's login.
    pub fn cloud_github_status(&mut self) -> Result<Value, IpcError> {
        self.call_feature(Capability::Cloud, "cloud.github.status", json!({}))
    }

    /// `cloud.github.disconnect`: revokes the grant's live tokens at GitHub, then deletes the grant.
    pub fn cloud_github_disconnect(&mut self) -> Result<Value, IpcError> {
        self.call_feature(Capability::Cloud, "cloud.github.disconnect", json!({}))
    }

    /// `cloud.check_sign_in`: deterministic check of this machine's Google Cloud sign-in.
    pub fn cloud_check_sign_in(&mut self) -> Result<Value, IpcError> {
        self.call_feature(Capability::Cloud, "cloud.check_sign_in", json!({}))
    }

    pub fn sessions_list(&mut self, task_id: Option<&str>) -> Result<Value, IpcError> {
        self.call_feature(
            Capability::Sessions,
            "sessions.list",
            json!({"task_id": task_id}),
        )
    }

    pub fn sessions_get(&mut self, task_id: &str, session_id: &str) -> Result<Value, IpcError> {
        self.call_feature(
            Capability::Sessions,
            "sessions.get",
            json!({"task_id": task_id, "session_id": session_id}),
        )
    }

    pub fn sessions_events(
        &mut self,
        task_id: &str,
        session_id: &str,
        after_sequence: Option<i64>,
    ) -> Result<Value, IpcError> {
        self.sessions_events_in_epoch(task_id, session_id, after_sequence, None)
    }

    /// Like `sessions_events`, but fails with `IpcError::EpochMismatch` when
    /// the cursor was issued under another journal than the daemon's. Pass the
    /// `epoch` field of an earlier result to resume a page safely.
    pub fn sessions_events_in_epoch(
        &mut self,
        task_id: &str,
        session_id: &str,
        after_sequence: Option<i64>,
        epoch: Option<&str>,
    ) -> Result<Value, IpcError> {
        self.call_feature(
            Capability::Sessions,
            "sessions.events",
            json!({
                "task_id": task_id,
                "session_id": session_id,
                "after_sequence": after_sequence,
                "epoch": epoch
            }),
        )
    }

    /// sessions.output_tail: the newest retained output lines of one session.
    /// The output is redacted best-effort (pattern matching, not a guarantee) and lives only
    /// in the daemon's memory.
    pub fn sessions_output_tail(
        &mut self,
        task_id: &str,
        session_id: &str,
        limit: Option<i64>,
        after_sequence: Option<i64>,
    ) -> Result<Value, IpcError> {
        self.call_feature(
            Capability::Sessions,
            "sessions.output_tail",
            json!({
                "task_id": task_id,
                "session_id": session_id,
                "limit": limit,
                "after_sequence": after_sequence
            }),
        )
    }

    pub fn approvals_list(&mut self) -> Result<Value, IpcError> {
        self.call_feature(Capability::Approvals, "approvals.list", Value::Null)
    }

    pub fn approvals_resolve(
        &mut self,
        approval_id: &str,
        decision: &str,
        idempotency_key: &str,
    ) -> Result<Value, IpcError> {
        self.call_feature(
            Capability::Approvals,
            "approvals.resolve",
            json!({
                "approval_id": approval_id,
                "decision": decision,
                "idempotency_key": idempotency_key
            }),
        )
    }

    pub fn tasks_retry(&mut self, task_id: &str, idempotency_key: &str) -> Result<Value, IpcError> {
        self.call_feature(
            Capability::Tasks,
            "tasks.retry",
            json!({"task_id": task_id, "idempotency_key": idempotency_key}),
        )
    }

    pub fn agents_capabilities(&mut self) -> Result<Value, IpcError> {
        self.call_feature(Capability::Agents, "agents.capabilities", Value::Null)
    }

    /// Read-only scheduler capacity and queue view; see `docs/queue-snapshot.md`.
    pub fn queue_snapshot(&mut self) -> Result<Value, IpcError> {
        self.call_feature(Capability::Queue, "queue.snapshot", Value::Null)
    }

    pub fn agents_catalog(&mut self) -> Result<Value, IpcError> {
        self.call_feature(Capability::Agents, "agents.catalog", Value::Null)
    }

    /// Explicit GitHub Copilot sign-in check; see `agents.check_copilot_sign_in`.
    pub fn agents_check_copilot_sign_in(&mut self, force: bool) -> Result<Value, IpcError> {
        self.call_feature(
            Capability::Agents,
            "agents.check_copilot_sign_in",
            json!({"force": force}),
        )
    }

    pub fn agents_validate_selection(
        &mut self,
        agent: &str,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<Value, IpcError> {
        self.call_feature(
            Capability::Agents,
            "agents.validate_selection",
            json!({"agent": agent, "model": model, "effort": effort}),
        )
    }

    /// Lists the pending proposals of every conversation; see `actions.pending`.
    pub fn actions_pending(&mut self) -> Result<Value, IpcError> {
        self.call_feature(
            Capability::OrchestratorActions,
            "actions.pending",
            Value::Null,
        )
    }

    /// Approves or rejects one proposed action; see `actions.resolve`.
    pub fn actions_resolve(
        &mut self,
        proposal_id: &str,
        decision: &str,
        digest: &str,
        idempotency_key: &str,
    ) -> Result<Value, IpcError> {
        self.call_feature(
            Capability::OrchestratorActions,
            "actions.resolve",
            json!({
                "proposal_id": proposal_id,
                "decision": decision,
                "digest": digest,
                "idempotency_key": idempotency_key
            }),
        )
    }

    pub fn workspaces_diff(
        &mut self,
        task_id: &str,
        workspace_id: Option<&str>,
        path: Option<&str>,
    ) -> Result<Value, IpcError> {
        self.call_feature(
            Capability::Workspaces,
            "workspaces.diff",
            json!({"task_id": task_id, "workspace_id": workspace_id, "path": path}),
        )
    }

    pub fn delivery_request(&mut self, params: Value) -> Result<Value, IpcError> {
        self.call_feature(Capability::Delivery, "delivery.request", params)
    }

    /// `reports.list`: the newest scout reports, without their text.
    pub fn reports_list(&mut self, params: Value) -> Result<Value, IpcError> {
        self.call_feature(Capability::Coordinator, "reports.list", params)
    }

    /// `reports.get`: one scout report with its text.
    pub fn reports_get(&mut self, params: Value) -> Result<Value, IpcError> {
        self.call_feature(Capability::Coordinator, "reports.get", params)
    }

    /// `reports.relay`: asks the orchestrator to read one scout report in a new Restricted
    /// turn of the global conversation.
    pub fn reports_relay(&mut self, params: Value) -> Result<Value, IpcError> {
        self.call_feature(Capability::Coordinator, "reports.relay", params)
    }

    pub fn review_request_approval(&mut self, params: Value) -> Result<Value, IpcError> {
        self.call_feature(Capability::Review, "review.request_approval", params)
    }

    /// `host.metrics`: cached CPU, memory, disk and GPU meters. See
    /// `docs/host-metrics.md`.
    pub fn host_metrics(&mut self) -> Result<Value, IpcError> {
        self.call_feature(Capability::Host, "host.metrics", Value::Null)
    }

    /// `settings.get`: the machine load limits and the live state of the load gate.
    pub fn settings_get(&mut self) -> Result<Value, IpcError> {
        self.call_feature(Capability::Settings, "settings.get", json!({}))
    }

    /// `settings.set`: changes some load limits (`load` holds `cpu_percent`,
    /// `memory_percent` and `disk_percent` as wanted). The daemon refuses a session
    /// that did not prove the approver secret.
    pub fn settings_set(&mut self, load: Value, idempotency_key: &str) -> Result<Value, IpcError> {
        self.call_feature(
            Capability::Settings,
            "settings.set",
            json!({"idempotency_key": idempotency_key, "load": load}),
        )
    }

    /// `monitoring.get`: the wake-up mode, the paused scopes and the unseen counts.
    pub fn monitoring_get(&mut self) -> Result<Value, IpcError> {
        self.call_feature(Capability::Monitoring, "monitoring.get", json!({}))
    }

    /// `monitoring.set`: changes the wake-up mode only (`on`, `quiet` or `off`). The
    /// daemon refuses a session that did not prove the approver secret.
    pub fn monitoring_set(&mut self, mode: &str, idempotency_key: &str) -> Result<Value, IpcError> {
        self.call_feature(
            Capability::Monitoring,
            "monitoring.set",
            json!({"idempotency_key": idempotency_key, "mode": mode}),
        )
    }

    /// `monitoring.ack`: marks the records of one scope seen. `target` is the
    /// `conversations.get` target shape.
    pub fn monitoring_ack(
        &mut self,
        target: Value,
        idempotency_key: &str,
    ) -> Result<Value, IpcError> {
        self.call_feature(
            Capability::Monitoring,
            "monitoring.ack",
            json!({"idempotency_key": idempotency_key, "target": target}),
        )
    }

    /// `holds.set`: places a hold on one subject until the given day. The daemon
    /// refuses a session that did not prove the approver secret.
    pub fn holds_set(
        &mut self,
        subject_kind: &str,
        subject_id: &str,
        until: &str,
        idempotency_key: &str,
    ) -> Result<Value, IpcError> {
        self.call_feature(
            Capability::Holds,
            "holds.set",
            json!({
                "subject_kind": subject_kind,
                "subject_id": subject_id,
                "until": until,
                "idempotency_key": idempotency_key
            }),
        )
    }

    /// `holds.release`: removes one hold. The daemon refuses a session that did not
    /// prove the approver secret.
    pub fn holds_release(
        &mut self,
        hold_id: &str,
        idempotency_key: &str,
    ) -> Result<Value, IpcError> {
        self.call_feature(
            Capability::Holds,
            "holds.release",
            json!({"hold_id": hold_id, "idempotency_key": idempotency_key}),
        )
    }

    /// `monitoring.brief`: the return brief for the away window, or `null` when none is due.
    pub fn monitoring_brief(&mut self) -> Result<Value, IpcError> {
        self.call_feature(Capability::StandingApprovals, "monitoring.brief", json!({}))
    }

    /// `monitoring.brief_ack`: marks the closed brief seen. Idempotent.
    pub fn monitoring_brief_ack(&mut self, idempotency_key: &str) -> Result<Value, IpcError> {
        self.call_feature(
            Capability::StandingApprovals,
            "monitoring.brief_ack",
            json!({"idempotency_key": idempotency_key}),
        )
    }

    /// `grants.create`: creates one standing grant from `params` (scope, kinds, expiry, use
    /// limit, token budget and an idempotency key). The daemon refuses a session that did
    /// not prove the approver secret.
    pub fn grants_create(&mut self, params: Value) -> Result<Value, IpcError> {
        self.call_feature(Capability::StandingApprovals, "grants.create", params)
    }

    /// `grants.revoke`: revokes one standing grant, taking `grant_id` and an idempotency key
    /// from `params`. The daemon refuses a session that did not prove the approver secret.
    pub fn grants_revoke(&mut self, params: Value) -> Result<Value, IpcError> {
        self.call_feature(Capability::StandingApprovals, "grants.revoke", params)
    }

    /// `grants.delete`: hides one standing grant (revoking it first if still active),
    /// taking `grant_id` and an idempotency key from `params`. The daemon refuses a
    /// session that did not prove the approver secret.
    pub fn grants_delete(&mut self, params: Value) -> Result<Value, IpcError> {
        self.call_feature(Capability::StandingApprovals, "grants.delete", params)
    }

    /// `grants.list`: the standing grants and the policy limits.
    pub fn grants_list(&mut self, params: Value) -> Result<Value, IpcError> {
        self.call_feature(Capability::StandingApprovals, "grants.list", params)
    }

    /// `memory.list`: one preference or learning document, its budget and its archive, from
    /// `params` (`kind`, `scope`).
    pub fn memory_list(&mut self, params: Value) -> Result<Value, IpcError> {
        self.call_feature(Capability::StandingApprovals, "memory.list", params)
    }

    /// `pulls.list`: the watched pull requests, from `params` (`project_id`, optional).
    pub fn pulls_list(&mut self, params: Value) -> Result<Value, IpcError> {
        self.call_feature(Capability::Landing, "pulls.list", params)
    }

    /// `pulls.refresh`: one fresh read of one task's pull request, from `params` (`task_id`).
    /// The daemon rate limits it per task.
    pub fn pulls_refresh(&mut self, params: Value) -> Result<Value, IpcError> {
        self.call_feature(Capability::Landing, "pulls.refresh", params)
    }

    /// `memory.set`: writes one entry in place, from `params` (`kind`, `scope`, `key`, `text`,
    /// an idempotency key). The daemon refuses a session that did not prove the approver secret.
    pub fn memory_set(&mut self, params: Value) -> Result<Value, IpcError> {
        self.call_feature(Capability::StandingApprovals, "memory.set", params)
    }

    /// `memory.remove`: moves one entry to the archive, from `params` (`kind`, `scope`, `key`,
    /// an idempotency key). User-only.
    pub fn memory_remove(&mut self, params: Value) -> Result<Value, IpcError> {
        self.call_feature(Capability::StandingApprovals, "memory.remove", params)
    }

    /// `memory.restore`: puts an archived entry back, from `params` (`archive_id`, an
    /// idempotency key). User-only.
    pub fn memory_restore(&mut self, params: Value) -> Result<Value, IpcError> {
        self.call_feature(Capability::StandingApprovals, "memory.restore", params)
    }

    /// `knowledge.list`: one workstream's documents as the index lists them, with the archive and
    /// the limits, from `params` (`workstream_id`). Never a body.
    pub fn knowledge_list(&mut self, params: Value) -> Result<Value, IpcError> {
        self.call_feature(Capability::StandingApprovals, "knowledge.list", params)
    }

    /// `knowledge.get`: one document with its body, from `params` (`workstream_id`, `key`).
    pub fn knowledge_get(&mut self, params: Value) -> Result<Value, IpcError> {
        self.call_feature(Capability::StandingApprovals, "knowledge.get", params)
    }

    /// `knowledge.set`: writes one document, from `params` (`workstream_id`, `key`, `kind`, `title`,
    /// `summary`, `body`, an idempotency key). The daemon refuses a session that did not prove the
    /// approver secret.
    pub fn knowledge_set(&mut self, params: Value) -> Result<Value, IpcError> {
        self.call_feature(Capability::StandingApprovals, "knowledge.set", params)
    }

    /// `knowledge.confirm`: marks one document as confirmed now, from `params` (`workstream_id`,
    /// `key`, an idempotency key). User-only.
    pub fn knowledge_confirm(&mut self, params: Value) -> Result<Value, IpcError> {
        self.call_feature(Capability::StandingApprovals, "knowledge.confirm", params)
    }

    /// `knowledge.remove`: moves one document to the archive, from `params` (`workstream_id`,
    /// `key`, an idempotency key). User-only.
    pub fn knowledge_remove(&mut self, params: Value) -> Result<Value, IpcError> {
        self.call_feature(Capability::StandingApprovals, "knowledge.remove", params)
    }

    /// `knowledge.restore`: puts an archived document back, from `params` (`archive_id`, an
    /// idempotency key). User-only.
    pub fn knowledge_restore(&mut self, params: Value) -> Result<Value, IpcError> {
        self.call_feature(Capability::StandingApprovals, "knowledge.restore", params)
    }

    /// `holds.list`: the holds in place.
    pub fn holds_list(&mut self) -> Result<Value, IpcError> {
        self.call_feature(Capability::Holds, "holds.list", json!({}))
    }

    /// `skills.list`: the skill roots, the skills in them, and the install history.
    pub fn skills_list(&mut self) -> Result<Value, IpcError> {
        self.call_feature(Capability::Skills, "skills.list", json!({}))
    }

    /// `skills.stage`: validates a folder or git source into a staged copy. User-only.
    pub fn skills_stage(&mut self, params: Value) -> Result<Value, IpcError> {
        self.call_feature(Capability::Skills, "skills.stage", params)
    }

    /// `skills.install`: installs a staged skill into its target roots. User-only.
    pub fn skills_install(&mut self, params: Value) -> Result<Value, IpcError> {
        self.call_feature(Capability::Skills, "skills.install", params)
    }

    /// `skills.uninstall`: removes one installed skill folder. User-only.
    pub fn skills_uninstall(&mut self, params: Value) -> Result<Value, IpcError> {
        self.call_feature(Capability::Skills, "skills.uninstall", params)
    }

    /// `skills.discard`: drops a staged skill. User-only.
    pub fn skills_discard(&mut self, params: Value) -> Result<Value, IpcError> {
        self.call_feature(Capability::Skills, "skills.discard", params)
    }

    pub fn review_evidence(
        &mut self,
        task_id: &str,
        approval_id: Option<&str>,
        path: Option<&str>,
    ) -> Result<Value, IpcError> {
        self.call_feature(
            Capability::Review,
            "review.evidence",
            json!({"task_id": task_id, "approval_id": approval_id, "path": path}),
        )
    }

    pub fn review_request_changes(
        &mut self,
        approval_id: &str,
        candidate_commit: &str,
        feedback: &str,
        idempotency_key: &str,
    ) -> Result<Value, IpcError> {
        self.call_feature(
            Capability::Review,
            "review.request_changes",
            json!({
                "approval_id": approval_id,
                "candidate_commit": candidate_commit,
                "feedback": feedback,
                "idempotency_key": idempotency_key
            }),
        )
    }

    /// Calls one `workstreams.*` method. The daemon authorizes by method name,
    /// so a non-workstream method is refused here rather than gated wrongly.
    pub fn workstreams_call(&mut self, method: &str, params: Value) -> Result<Value, IpcError> {
        if !method.starts_with("workstreams.") {
            return Err(IpcError::Operation);
        }
        self.call_feature(Capability::Workstreams, method, params)
    }

    pub fn events_subscribe(&mut self, after_sequence: Option<i64>) -> Result<String, IpcError> {
        self.events_subscribe_in_epoch(after_sequence, None)
    }

    /// Subscribes after a cursor that was issued under `epoch` (see
    /// `cursor_epoch`). A daemon whose journal has another epoch refuses with
    /// `IpcError::EpochMismatch` rather than replaying unrelated events.
    pub fn events_subscribe_in_epoch(
        &mut self,
        after_sequence: Option<i64>,
        epoch: Option<&str>,
    ) -> Result<String, IpcError> {
        if self.subscription.is_some() {
            return Err(IpcError::Conflict);
        }
        if after_sequence.is_some_and(|sequence| sequence < 0) {
            return Err(IpcError::InvalidParams);
        }
        let mut params = json!({});
        if let Some(sequence) = after_sequence {
            params["after_sequence"] = json!(sequence);
        }
        if let Some(epoch) = epoch {
            params["epoch"] = json!(epoch);
        }
        let result = self.call_feature(Capability::Events, "events.subscribe", params)?;
        let subscription = result
            .get("subscription_id")
            .and_then(Value::as_str)
            .ok_or(IpcError::Operation)?
            .to_owned();
        self.subscription = Some(subscription.clone());
        self.last_event_sequence = Some(after_sequence.unwrap_or(0));
        self.cursor_epoch = result
            .get("epoch")
            .and_then(Value::as_str)
            .map(str::to_owned);
        Ok(subscription)
    }

    pub fn next_event(&mut self) -> Result<IpcEvent, IpcError> {
        if let Some(event) = self.events.pop_front() {
            return self.accept_event(event?);
        }
        if self.subscription.is_none() {
            return Err(IpcError::NoSubscription);
        }
        self.stream
            .set_timeouts(Duration::from_secs(24 * 60 * 60))
            .map_err(|_| IpcError::Operation)?;
        let result = self.read_event();
        let reset = self.stream.set_timeouts(self.io_timeout);
        if reset.is_err() {
            return Err(IpcError::Operation);
        }
        self.accept_event(result?)
    }

    /// Replaces the connection with a freshly authenticated one and resumes the
    /// event stream after the last sequence this client accepted. Use it after
    /// a transport error, a typed stream error, or a daemon restart; unread
    /// buffered events are dropped and replayed by the daemon.
    ///
    /// The cursor is kept until a resume succeeds, so calling `reconnect()`
    /// again after any failure retries the same resume and never returns `Ok`
    /// without a subscription. `IpcError::ReplayGap` is terminal for that
    /// cursor: the daemon journal is behind it. `IpcError::EpochMismatch` is
    /// terminal for it too: the journal was replaced, so the cursor names
    /// events of another journal. The cursor and its epoch stay recorded, so a
    /// repeated `reconnect()` fails the same way instead of resuming silently.
    /// For either error, refresh state with the list methods, then call
    /// `events_subscribe(None)` to start a new stream on the current journal.
    pub fn reconnect(&mut self) -> Result<(), IpcError> {
        let cursor = self.last_event_sequence;
        let cursor_epoch = self.cursor_epoch.clone();
        let mut fresh = Self::connect_with_approver(
            &self.data_dir,
            &self.requested,
            self.io_timeout,
            self.approver.clone(),
        )?;
        let resumed = match cursor {
            Some(cursor) => fresh
                .events_subscribe_in_epoch(Some(cursor), cursor_epoch.as_deref())
                .map(|_| ()),
            None => Ok(()),
        };
        fresh.last_event_sequence = cursor;
        fresh.cursor_epoch = cursor_epoch;
        *self = fresh;
        resumed
    }

    /// Journal epoch announced by the daemon this connection reached, when the
    /// daemon provides one.
    pub fn journal_epoch(&self) -> Option<&str> {
        self.journal_epoch.as_deref()
    }

    /// Journal epoch the current event cursor was issued under.
    pub fn cursor_epoch(&self) -> Option<&str> {
        self.cursor_epoch.as_deref()
    }

    pub fn last_event_sequence(&self) -> Option<i64> {
        self.last_event_sequence
    }

    fn call_feature(
        &mut self,
        capability: Capability,
        method: &str,
        params: Value,
    ) -> Result<Value, IpcError> {
        if !self.negotiated.contains(&capability) {
            return Err(IpcError::UnsupportedCapability);
        }
        self.call(method, params)
    }

    pub(crate) fn call(&mut self, method: &str, params: Value) -> Result<Value, IpcError> {
        self.call_with_work_detail(method, params, None)
    }

    fn call_with_work_detail(
        &mut self,
        method: &str,
        params: Value,
        cloud_work: Option<CloudWorkOperation>,
    ) -> Result<Value, IpcError> {
        let submitted = matches!(cloud_work, Some(CloudWorkOperation::Submit));
        let response_error = |error| {
            if submitted {
                IpcError::CloudWorkSubmissionUnconfirmed
            } else {
                error
            }
        };
        let id = self.next_id;
        self.next_id = self.next_id.checked_add(1).ok_or(IpcError::Operation)?;
        let rpc_id = RpcId::Number(id.into());
        protocol::write_with_limit(
            &mut self.stream,
            &RpcRequest {
                jsonrpc: "2.0".into(),
                id: rpc_id.clone(),
                method: method.into(),
                params,
            },
            self.max_body,
        )
        .map_err(|error| match error {
            FrameError::Io(_) => response_error(error.into()),
            _ => error.into(),
        })?;
        loop {
            match protocol::read_with_limit::<IncomingMessage>(&mut self.stream, protocol::MAX_BODY)
                .map_err(|error| response_error(error.into()))?
            {
                IncomingMessage::Notification(notification) => {
                    self.queue_notification(notification).map_err(response_error)?;
                }
                IncomingMessage::Response(response) => {
                    if response.jsonrpc != "2.0" || response.id != rpc_id {
                        return Err(response_error(IpcError::Operation));
                    }
                    if let Some(error) = response.error {
                        // The daemon also reports a lost cloud answer as an internal error.
                        if submitted && error.code == -32603 {
                            return Err(response_error(IpcError::Operation));
                        }
                        if cloud_work.is_some() && error.code == -32602 {
                            if let Some(detail) = cloud_work_refusal(&error.message) {
                                return Err(IpcError::CloudWorkRefusal(detail));
                            }
                        }
                        return Err(map_remote(error.code));
                    }
                    return response.result.ok_or_else(|| response_error(IpcError::Operation));
                }
            }
        }
    }

    fn read_event(&mut self) -> Result<IpcEvent, IpcError> {
        loop {
            if let Some(event) = self.events.pop_front() {
                return event;
            }
            match protocol::read_with_limit::<IncomingMessage>(
                &mut self.stream,
                protocol::MAX_BODY,
            )? {
                IncomingMessage::Notification(notification) => {
                    self.queue_notification(notification)?;
                }
                IncomingMessage::Response(_) => return Err(IpcError::Operation),
            }
        }
    }

    fn queue_notification(
        &mut self,
        notification: crate::protocol::RpcNotification,
    ) -> Result<(), IpcError> {
        if notification.jsonrpc != "2.0" {
            return Err(IpcError::Operation);
        }
        let subscription = self
            .subscription
            .as_deref()
            .ok_or(IpcError::NoSubscription)?;
        match notification.method.as_str() {
            "events.event" => {
                let params: EventParams =
                    serde_json::from_value(notification.params).map_err(|_| IpcError::Operation)?;
                if params.subscription_id != subscription {
                    return Err(IpcError::Operation);
                }
                self.events.push_back(Ok(params.event));
            }
            "events.error" => {
                let params: EventErrorParams =
                    serde_json::from_value(notification.params).map_err(|_| IpcError::Operation)?;
                if params.subscription_id != subscription {
                    return Err(IpcError::Operation);
                }
                self.subscription = None;
                self.events.push_back(Err(map_remote(params.error.code)));
            }
            _ => return Err(IpcError::Operation),
        }
        Ok(())
    }

    fn accept_event(&mut self, event: IpcEvent) -> Result<IpcEvent, IpcError> {
        let expected = self
            .last_event_sequence
            .and_then(|sequence| sequence.checked_add(1))
            .ok_or(IpcError::Operation)?;
        if event.sequence != expected {
            return Err(IpcError::Operation);
        }
        self.last_event_sequence = Some(event.sequence);
        Ok(event)
    }
}

#[derive(serde::Deserialize)]
struct EventParams {
    subscription_id: String,
    event: IpcEvent,
}

#[derive(serde::Deserialize)]
struct EventErrorParams {
    subscription_id: String,
    error: RemoteEventError,
}

#[derive(serde::Deserialize)]
struct RemoteEventError {
    code: i32,
    #[serde(rename = "message")]
    _message: String,
}

#[cfg(any(unix, windows))]
pub(crate) fn read_token(data_dir: &Path) -> Result<String, IpcError> {
    let path = data_dir.join("daemon.token");
    let before = fs::symlink_metadata(&path).map_err(|_| IpcError::Authentication)?;
    #[cfg(unix)]
    {
        let owner = fs::metadata(data_dir)
            .map_err(|_| IpcError::Authentication)?
            .uid();
        if !before.is_file() || before.uid() != owner || before.mode() & 0o777 != 0o600 {
            return Err(IpcError::Authentication);
        }
    }
    #[cfg(windows)]
    if !crate::auth::is_regular_file(&before) {
        return Err(IpcError::Authentication);
    }
    let mut file = File::open(&path).map_err(|_| IpcError::Authentication)?;
    #[cfg(unix)]
    {
        let opened = file.metadata().map_err(|_| IpcError::Authentication)?;
        if (before.dev(), before.ino(), before.uid()) != (opened.dev(), opened.ino(), opened.uid())
        {
            return Err(IpcError::Authentication);
        }
    }
    #[cfg(windows)]
    {
        use crate::auth::{file_id_from_file, file_id_from_path};
        let opened = file.metadata().map_err(|_| IpcError::Authentication)?;
        let expected = file_id_from_path(&path, &before);
        if expected.is_none() || file_id_from_file(&file, &opened) != expected {
            return Err(IpcError::Authentication);
        }
    }
    read_token_contents(&mut file)
}

fn read_token_contents(file: &mut File) -> Result<String, IpcError> {
    let mut token = String::new();
    file.read_to_string(&mut token)
        .map_err(|_| IpcError::Authentication)?;
    if token.len() != 64
        || !token
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(IpcError::Authentication);
    }
    Ok(token)
}

fn cloud_work_refusal(message: &str) -> Option<&'static str> {
    // The daemon uses local, path-free sentences here. Do not display arbitrary peer text.
    [
        "cloud_not_configured",
        "cloud_sign_in_required",
        "cloud_work_idempotency_expired",
        "cloud_work_target_not_configured",
        "the daemon's AGENT_ORCH_CLOUD_TARGET is invalid",
        "the daemon's AGENT_ORCH_CLOUD_TOOLCHAIN_PROFILE is invalid",
        "the daemon's AGENT_ORCH_CLOUD_ATTRIBUTION is invalid",
        "the control URL must be an approved HTTPS origin",
        "the invoker must be a service account email",
        "the storage bucket name is not valid",
        "the cloud service refused this work request",
        "cloud work target is invalid",
        "cloud work toolchain profile is invalid",
        "cloud work request UUID is not canonical",
        "request_uuid must be an RFC 4122 version 7 UUID",
        "the task text exceeds 64 KiB",
        "the task text contains a NUL byte",
        "the task text is not valid UTF-8",
        "the task text is empty",
        "the task text starts with - or @, which an agent reads as an option or file",
        "work accepts at most 16 input and 16 output files",
        "an input file has no safe filename",
        "input filenames must be unique, ignoring case",
        "input files exceed 8 MiB total",
        "work archive exceeds 9 MiB",
        "work changed after preview; review the inputs again",
        "invalid cloud work reference",
        "the cloud returned a different work run",
        "the cloud work has no successful result yet",
        "the cloud work result failed verification",
        "report work takes no outputs; file work requires 1 to 16 outputs",
        "output type does not match its filename",
        "output filenames must be unique, ignoring case",
        "work filenames must be portable ASCII basenames",
        "work files must end in .md, .markdown, .txt, .csv, or .json",
        "input paths must be absolute and at most 4096 bytes",
        "an input must be a readable regular file, not a link",
        "an input file exceeds 1 MiB",
        "work files must be UTF-8 text",
        "work files must not contain NUL bytes",
        "a JSON work file is invalid",
        "choose an absolute save directory",
        "the work result changed; inspect it again",
        "that filename is not in the verified result",
        "that file already exists; nothing was overwritten",
        "could not save to that directory; no existing file was replaced",
    ]
    .into_iter()
    .find(|detail| *detail == message)
    .or_else(|| {
        message
            .strip_prefix("the task text contains a ")
            .and_then(|rest| rest.strip_suffix(" pattern; remove it (the matched text is not shown)"))
            .map(|_| "the work contains a possible secret; remove it before trying again")
    })
}

pub(crate) fn map_remote(code: i32) -> IpcError {
    match code {
        -32001 => IpcError::Authentication,
        -32002 | -32004 => IpcError::UnsupportedCapability,
        -32003 => IpcError::UnsupportedVersion,
        -32602 => IpcError::InvalidParams,
        -32010 => IpcError::NotFound,
        -32020 => IpcError::ParentNotFound,
        -32011 => IpcError::Conflict,
        -32012 => IpcError::Forbidden,
        -32013 => IpcError::IdempotencyConflict,
        -32014 => IpcError::IdempotencyInProgress,
        -32015 => IpcError::SlowConsumer,
        -32016 => IpcError::ResultTooLarge,
        -32017 => IpcError::ReplayGap,
        -32018 => IpcError::EpochMismatch,
        -32019 => IpcError::ConversationBusy,
        -32021 => IpcError::ProposalNotFound,
        -32022 => IpcError::ProposalNotPending,
        -32023 => IpcError::ProposalInvalid,
        -32024 => IpcError::GrantNotFound,
        -32025 => IpcError::GrantInvalid,
        -32030 => IpcError::CommittedResultTooLarge,
        -32031 => IpcError::TaskCatalogPending,
        -32032 => IpcError::TaskAgentUnavailable,
        _ => IpcError::Operation,
    }
}

fn handshake_with_fallback(
    data_dir: &Path,
    token: &str,
    requested: &[Capability],
    io_timeout: Duration,
    approver: Option<&ApproverSecret>,
) -> Result<(Box<dyn IpcStream>, Welcome), IpcError> {
    match handshake_once(
        data_dir,
        token,
        requested,
        io_timeout,
        approver,
        Some(protocol::MAX_BODY),
    ) {
        Ok(connected) => Ok(connected),
        // An older daemon uses `deny_unknown_fields` on `Handshake`, so it rejects
        // `max_body` with `-32600` and closes the stream. Retry once without it.
        Err(HandshakeAttemptError::InvalidHandshake) => {
            handshake_once(data_dir, token, requested, io_timeout, approver, None)
                .map_err(HandshakeAttemptError::into_ipc_error)
        }
        Err(error) => Err(error.into_ipc_error()),
    }
}

enum HandshakeAttemptError {
    InvalidHandshake,
    Other(IpcError),
}

impl HandshakeAttemptError {
    fn into_ipc_error(self) -> IpcError {
        match self {
            Self::InvalidHandshake => IpcError::Operation,
            Self::Other(error) => error,
        }
    }
}

/// A socket path the platform cannot hold keeps its typed reason, so the caller can name the cause.
/// Every other connect failure stays a generic operation error.
fn connect_failure(error: TransportError) -> IpcError {
    match error {
        TransportError::SocketPathTooLong { len, limit } => {
            IpcError::SocketPathTooLong { len, limit }
        }
        _ => IpcError::Operation,
    }
}

fn handshake_once(
    data_dir: &Path,
    token: &str,
    requested: &[Capability],
    io_timeout: Duration,
    approver: Option<&ApproverSecret>,
    max_body: Option<usize>,
) -> Result<(Box<dyn IpcStream>, Welcome), HandshakeAttemptError> {
    let mut stream = connect_local(data_dir)
        .map_err(|error| HandshakeAttemptError::Other(connect_failure(error)))?;
    stream
        .set_timeouts(io_timeout)
        .map_err(|_| HandshakeAttemptError::Other(IpcError::Operation))?;
    let handshake = RpcRequest {
        jsonrpc: "2.0".into(),
        id: RpcId::Number(1u64.into()),
        method: "handshake".into(),
        params: serde_json::to_value(Handshake {
            token: Some(token.to_owned()),
            versions: vec![1],
            capabilities: requested
                .iter()
                .map(|capability| capability.as_str().to_owned())
                .collect(),
            approver: approver.map(ApproverSecret::to_wire),
            max_body,
        })
        .map_err(|_| HandshakeAttemptError::Other(IpcError::Operation))?,
    };
    protocol::write_with_limit(&mut stream, &handshake, protocol::LEGACY_MAX_BODY)
        .map_err(|e| HandshakeAttemptError::Other(e.into()))?;
    let response = protocol::read_with_limit::<RpcResponse>(&mut stream, protocol::LEGACY_MAX_BODY)
        .map_err(|e| HandshakeAttemptError::Other(e.into()))?;
    if response.jsonrpc != "2.0" || response.id != RpcId::Number(1u64.into()) {
        return Err(HandshakeAttemptError::Other(IpcError::Operation));
    }
    if let Some(error) = response.error {
        if error.code == -32600 {
            return Err(HandshakeAttemptError::InvalidHandshake);
        }
        return Err(HandshakeAttemptError::Other(map_remote(error.code)));
    }
    let welcome: Welcome = serde_json::from_value(
        response
            .result
            .ok_or(HandshakeAttemptError::Other(IpcError::Operation))?,
    )
    .map_err(|_| HandshakeAttemptError::Other(IpcError::Operation))?;
    Ok((stream, welcome))
}
