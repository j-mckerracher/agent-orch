use crate::approver::{require_approver, ApproverSecret};
use crate::auth::{authenticate, AuthError, Secret};
use crate::protocol::{
    self, Capability, FrameError, Handshake, RpcFailure, RpcId, RpcRequest, RpcResponse,
};
use crate::transport::IpcStream;
use crate::{CallContext, Health, IpcError, IpcEvent, RpcError, RpcHandler};
use serde_json::{json, Value};
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

pub(crate) struct State {
    pub(crate) secret: Arc<Secret>,
    pub(crate) health: Health,
    pub(crate) started: Instant,
    pub(crate) idle_timeout: Duration,
    pub(crate) stream_timeout: Duration,
    /// Idle bookkeeping, read and changed under one lock so the idle decision
    /// sees a consistent state: a count reaching zero and the idle clock
    /// restarting are a single step.
    activity: Mutex<Activity>,
    pub(crate) stopping: Arc<AtomicBool>,
    pub(crate) handler: Option<Arc<dyn RpcHandler>>,
    pub(crate) capabilities: Vec<Capability>,
    /// The secret a session must present to call a user-only method. Fixed at
    /// start, so it needs no lock. `None` makes every session a non-approver.
    approver: Option<Arc<ApproverSecret>>,
}

impl State {
    /// Shares the caller's stop flag, so a signal and an IPC `shutdown` end the server the same way.
    pub(crate) fn with_stop_flag(mut self, stopping: Arc<AtomicBool>) -> Self {
        self.stopping = stopping;
        self
    }

    pub(crate) fn new(
        secret: Arc<Secret>,
        data_dir: PathBuf,
        version: String,
        idle_timeout: Duration,
        stream_timeout: Duration,
        handler: Option<Arc<dyn RpcHandler>>,
        approver: Option<Arc<ApproverSecret>>,
    ) -> Self {
        let started = Instant::now();
        let mut capabilities = vec![Capability::Health];
        if let Some(handler) = &handler {
            for capability in handler.capabilities() {
                if !capabilities.contains(&capability) {
                    capabilities.push(capability);
                }
            }
        }
        Self {
            secret,
            health: Health {
                package_version: version,
                uptime_seconds: 0,
                data_directory: data_dir,
            },
            started,
            idle_timeout,
            stream_timeout,
            activity: Mutex::new(Activity {
                last_request: started,
                live_subscriptions: 0,
                in_flight: 0,
            }),
            stopping: Arc::new(AtomicBool::new(false)),
            handler,
            capabilities,
            approver,
        }
    }

    fn lock_activity(&self) -> MutexGuard<'_, Activity> {
        self.activity
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    pub(crate) fn touch(&self) {
        self.lock_activity().last_request = Instant::now();
    }

    /// Changes the counts and restarts the idle clock in one critical section.
    fn change_activity(&self, change: impl FnOnce(&mut Activity)) {
        let mut activity = self.lock_activity();
        change(&mut activity);
        activity.last_request = Instant::now();
    }

    /// True when nothing is in use and the idle period has passed since the
    /// last activity.
    pub(crate) fn is_idle(&self) -> bool {
        let activity = self.lock_activity();
        activity.live_subscriptions == 0
            && activity.in_flight == 0
            && activity.last_request.elapsed() >= self.idle_timeout
    }

    /// Closes admission when nothing is in flight and the handler agrees. The
    /// check and `stopping` are one step under the activity lock, as is
    /// `InFlight::new`, so no call can start between them. `timed_out` also
    /// requires the idle period and no live subscriptions, and lets a server
    /// without a handler exit; an explicit request needs a handler.
    pub(crate) fn try_begin_idle_stop(&self, timed_out: bool) -> bool {
        let activity = self.lock_activity();
        if self.stopping.load(Ordering::Acquire) {
            return true;
        }
        if activity.in_flight != 0
            || (timed_out
                && (activity.live_subscriptions != 0
                    || activity.last_request.elapsed() < self.idle_timeout))
        {
            return false;
        }
        let accepted = match &self.handler {
            Some(handler) => handler.try_begin_idle_shutdown(),
            None => timed_out,
        };
        if accepted {
            self.stopping.store(true, Ordering::Release);
        }
        accepted
    }
}

/// Idle bookkeeping for [`State`]; see `State::activity`.
struct Activity {
    last_request: Instant,
    /// Authenticated connections whose event subscription is still delivering.
    /// While any exists the server is in use and must not idle out.
    live_subscriptions: usize,
    /// Handler calls that have started and not finished. A call that outlasts
    /// the idle timeout must not let the server exit under it.
    in_flight: usize,
}

/// Counts one live event subscription as server activity. Dropping it, when
/// the subscription ends or its connection closes for any reason, restarts the
/// idle clock so a daemon whose last UI just left still gets the full idle
/// period instead of exiting at once.
struct LiveSubscription(Arc<State>);

impl LiveSubscription {
    fn new(state: &Arc<State>) -> Self {
        state.change_activity(|activity| activity.live_subscriptions += 1);
        Self(state.clone())
    }
}

impl Drop for LiveSubscription {
    fn drop(&mut self) {
        self.0
            .change_activity(|activity| activity.live_subscriptions -= 1);
    }
}

/// Counts one running handler call as server activity and restarts the idle
/// clock when it ends, so the idle period is measured from the response.
struct InFlight<'a>(&'a State);

impl<'a> InFlight<'a> {
    /// `None` once admission has closed for shutdown.
    fn new(state: &'a State) -> Option<Self> {
        let mut activity = state.lock_activity();
        if state.stopping.load(Ordering::Acquire) {
            return None;
        }
        activity.in_flight += 1;
        activity.last_request = Instant::now();
        Some(Self(state))
    }
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.change_activity(|activity| activity.in_flight -= 1);
    }
}

/// `AGENT_ORCH_TRACE_REQUESTS` set to anything writes one line to stderr (the
/// daemon log) when a handler call starts and when it ends. It records the
/// method, request id, elapsed time and outcome; never parameters or results.
fn trace_requests() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("AGENT_ORCH_TRACE_REQUESTS").is_some())
}

fn trace(line: std::fmt::Arguments<'_>) {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis());
    eprintln!("[{millis}] {line}");
}

fn sync_live(
    live: &mut Option<LiveSubscription>,
    subscription: &Option<Subscription>,
    state: &Arc<State>,
) {
    let active = subscription.as_ref().is_some_and(|s| !s.ended);
    match (active, live.is_some()) {
        (true, false) => *live = Some(LiveSubscription::new(state)),
        (false, true) => *live = None,
        _ => {}
    }
}

pub(crate) fn serve(mut stream: Box<dyn IpcStream>, state: Arc<State>) {
    if stream.set_timeouts(state.stream_timeout).is_err() {
        return;
    }
    let request =
        match protocol::read_with_limit::<RpcRequest>(&mut stream, protocol::LEGACY_MAX_BODY) {
            Ok(request) if request.jsonrpc == "2.0" && request.method == "handshake" => request,
            _ => return,
        };
    let handshake = match serde_json::from_value::<Handshake>(request.params) {
        Ok(handshake) => handshake,
        Err(_) => {
            let _ = write_error(
                &mut stream,
                request.id,
                -32600,
                "invalid handshake",
                protocol::LEGACY_MAX_BODY,
            );
            return;
        }
    };
    let Some(max_body) = protocol::negotiate_max_body(handshake.max_body) else {
        let _ = write_error(
            &mut stream,
            request.id,
            -32600,
            "invalid handshake",
            protocol::LEGACY_MAX_BODY,
        );
        return;
    };
    let (version, capabilities) = match authenticate(&state.secret, &handshake, &state.capabilities)
    {
        Ok(selected) => selected,
        Err(error) => {
            let (code, message) = match error {
                AuthError::Failed => (-32001, "authentication failed"),
                AuthError::UnsupportedCapability => (-32002, "requested capability is unavailable"),
                AuthError::UnsupportedVersion => (-32003, "no common protocol version"),
                _ => (-32600, "invalid handshake"),
            };
            let _ = write_error(
                &mut stream,
                request.id,
                code,
                message,
                protocol::LEGACY_MAX_BODY,
            );
            return;
        }
    };
    let journal_epoch = match state
        .handler
        .as_ref()
        .map(|handler| handler.journal_epoch())
    {
        Some(Ok(epoch)) => epoch,
        Some(Err(error)) => {
            let _ = write_rpc_error(&mut stream, request.id, error, protocol::LEGACY_MAX_BODY);
            return;
        }
        None => None,
    };
    // The one place the proof is checked. A missing, malformed or wrong value is
    // not an error: the session connects as a non-approver. Nothing re-checks it
    // later, and a second `handshake` is refused, so a session cannot upgrade.
    let approver = match (&state.approver, handshake.approver.as_deref()) {
        (Some(secret), Some(supplied)) => secret.matches(supplied),
        _ => false,
    };
    let mut welcome = json!({
        "version": version,
        "capabilities": &capabilities,
        "approver": approver,
        "max_body": max_body,
    });
    if let Some(epoch) = journal_epoch {
        welcome["journal_epoch"] = json!(epoch);
    }
    // Welcome is still a handshake frame, so it uses the pre-negotiation limit (matching both
    // clients, which read the welcome with `LEGACY_MAX_BODY`).
    if !matches!(
        write_result(&mut stream, request.id, welcome, protocol::LEGACY_MAX_BODY),
        Ok(true)
    ) {
        return;
    }
    state.touch();

    let connection = NEXT_CONNECTION_ID.fetch_add(1, Ordering::Relaxed);
    let _closed = ConnectionClosed {
        state: state.clone(),
        connection,
    };

    let mut subscription = None;
    let mut live = None;
    let session = SessionContext {
        capabilities: &capabilities,
        approver,
        connection,
        max_body,
    };
    let mut last_activity = Instant::now();
    while !state.stopping.load(Ordering::Acquire) {
        let request = match protocol::read_optional_with_limit::<RpcRequest>(&mut stream, max_body)
        {
            Ok(Some(request)) if request.jsonrpc == "2.0" => Some(request),
            Ok(Some(_)) => break,
            Err(error) => {
                eprintln!("orchestrator-ipc: request read failed, closing connection: {error}");
                break;
            }
            Ok(None) if subscription.is_none() && last_activity.elapsed() >= state.idle_timeout => {
                break;
            }
            Ok(None) => None,
        };
        if state.stopping.load(Ordering::Acquire) {
            break;
        }
        if let Some(request) = request {
            state.touch();
            if !handle_request(&mut stream, &state, &session, request, &mut subscription) {
                break;
            }
            last_activity = Instant::now();
        }
        if let Some(subscription) = &mut subscription {
            if !send_pending_events(&mut stream, &state, subscription, max_body) {
                break;
            }
        }
        sync_live(&mut live, &subscription, &state);
    }
}

static NEXT_SUBSCRIPTION_ID: AtomicU64 = AtomicU64::new(0);
static NEXT_CONNECTION_ID: AtomicU64 = AtomicU64::new(0);

/// Tells the handler that a connection closed, on every exit from `serve` (DPES-1095).
struct ConnectionClosed {
    state: Arc<State>,
    connection: u64,
}

impl Drop for ConnectionClosed {
    fn drop(&mut self) {
        if let Some(handler) = &self.state.handler {
            handler.connection_closed(self.connection);
        }
    }
}

const MAX_BUFFERED_EVENTS: usize = 256;

struct Subscription {
    id: String,
    cursor: i64,
    /// Latest durable sequence when the subscription began. Events up to here
    /// are replayed in pages; only live backlog beyond it can lag.
    replay_until: i64,
    ended: bool,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SubscribeParams {
    #[serde(default)]
    after_sequence: Option<i64>,
    /// Journal epoch the cursor was issued under. A different journal fails
    /// with `EpochMismatch` instead of replaying unrelated events.
    #[serde(default)]
    epoch: Option<String>,
}

struct SessionContext<'a> {
    capabilities: &'a [Capability],
    approver: bool,
    connection: u64,
    max_body: usize,
}

fn handle_request(
    stream: &mut Box<dyn IpcStream>,
    state: &State,
    session: &SessionContext<'_>,
    request: RpcRequest,
    subscription: &mut Option<Subscription>,
) -> bool {
    let capabilities = session.capabilities;
    let approver = session.approver;
    let connection = session.connection;
    let max_body = session.max_body;
    let method = request.method.as_str();
    let keyed = carries_idempotency_key(&request.params);
    if !id_fits_error_budget(&request.id, keyed, max_body) {
        return false;
    }
    if matches!(
        method,
        "capabilities" | "health" | "shutdown" | "shutdown_if_idle"
    ) && !empty_control_params(&request.params)
    {
        return write_rpc_error(stream, request.id, RpcError::InvalidParams, max_body);
    }
    if method == "capabilities" {
        let names: Vec<_> = capabilities
            .iter()
            .map(|capability| capability.as_str())
            .collect();
        return write_result(stream, request.id, json!({"capabilities": names}), max_body).is_ok();
    }
    if method == "health" {
        if !capabilities.contains(&Capability::Health) {
            return write_error(
                stream,
                request.id,
                -32004,
                "capability not negotiated",
                max_body,
            )
            .is_ok();
        }
        let health = json!({
            "package_version": &state.health.package_version,
            "uptime_seconds": state.started.elapsed().as_secs(),
            "data_directory": &state.health.data_directory
        });
        return write_result(stream, request.id, health, max_body).is_ok();
    }
    if method == "shutdown" {
        state.stopping.store(true, Ordering::Release);
        let _ = write_result(stream, request.id, json!({"stopping": true}), max_body);
        return false;
    }
    if method == "shutdown_if_idle" {
        if !capabilities.contains(&Capability::Health) {
            return write_error(
                stream,
                request.id,
                -32004,
                "capability not negotiated",
                max_body,
            )
            .is_ok();
        }
        if state.handler.is_none() {
            return write_error(stream, request.id, -32601, "method unavailable", max_body).is_ok();
        }
        if state.try_begin_idle_stop(false) {
            let _ = write_result(stream, request.id, json!({"stopping": true}), max_body);
            return false;
        }
        return write_result(stream, request.id, json!({"stopping": false}), max_body).is_ok();
    }
    if method == "events.subscribe" {
        if !capabilities.contains(&Capability::Events) {
            return write_error(
                stream,
                request.id,
                -32004,
                "capability not negotiated",
                max_body,
            )
            .is_ok();
        }
        if subscription.is_some() {
            return write_rpc_error(stream, request.id, RpcError::Conflict, max_body);
        }
        let params = match serde_json::from_value::<SubscribeParams>(request.params) {
            Ok(params) => params,
            Err(_) => {
                return write_rpc_error(stream, request.id, RpcError::InvalidParams, max_body)
            }
        };
        let cursor = params.after_sequence.unwrap_or(0);
        if cursor < 0 {
            return write_rpc_error(stream, request.id, RpcError::InvalidParams, max_body);
        }
        let Some(handler) = &state.handler else {
            return write_error(stream, request.id, -32601, "method unavailable", max_body).is_ok();
        };
        let epoch = match handler.journal_epoch() {
            Ok(epoch) => epoch,
            Err(error) => return write_rpc_error(stream, request.id, error, max_body),
        };
        if params.epoch.is_some() && params.epoch != epoch {
            return write_rpc_error(stream, request.id, RpcError::EpochMismatch, max_body);
        }
        let replay_until = match handler.latest_event_sequence() {
            Ok(latest) if cursor <= latest => latest,
            Ok(_) => return write_rpc_error(stream, request.id, RpcError::ReplayGap, max_body),
            Err(error) => return write_rpc_error(stream, request.id, error, max_body),
        };
        let id = format!(
            "subscription-{}",
            NEXT_SUBSCRIPTION_ID.fetch_add(1, Ordering::Relaxed)
        );
        let mut result = json!({"subscription_id": id, "after_sequence": cursor});
        if let Some(epoch) = epoch {
            result["epoch"] = json!(epoch);
        }
        match write_result(stream, request.id, result, max_body) {
            Ok(true) => {}
            Ok(false) => return true,
            Err(_) => return false,
        }
        *subscription = Some(Subscription {
            id,
            cursor,
            replay_until,
            ended: false,
        });
        return true;
    }

    let Some(capability) = method_capability(method) else {
        return write_error(stream, request.id, -32601, "method unavailable", max_body).is_ok();
    };
    if !capabilities.contains(&capability) {
        return write_error(
            stream,
            request.id,
            -32004,
            "capability not negotiated",
            max_body,
        )
        .is_ok();
    }
    // After the capability check and before the handler, so a refused session
    // never reaches idempotency or any proposal lookup.
    if let Err(error) = require_approver(method, approver) {
        return write_rpc_error(stream, request.id, error, max_body);
    }
    let Some(handler) = &state.handler else {
        return write_error(stream, request.id, -32601, "method unavailable", max_body).is_ok();
    };
    let Some(_in_flight) = InFlight::new(state) else {
        return false;
    };
    let traced = trace_requests().then(|| (format!("{:?}", request.id), Instant::now()));
    if let Some((id, _)) = &traced {
        trace(format_args!("request start id={id} method={method}"));
    }
    let context = CallContext::new(capabilities).with_connection(connection);
    let outcome = handler.dispatch_in(method, request.params, &context);
    if let Some((id, started)) = &traced {
        let status = match &outcome {
            Ok(_) => "ok".to_owned(),
            Err(error) => format!("error {}", error.code()),
        };
        trace(format_args!(
            "request end id={id} method={method} elapsed_ms={} status={status}",
            started.elapsed().as_millis()
        ));
    }
    match outcome {
        Ok(result) if keyed => write_committed_result(stream, request.id, result, max_body).is_ok(),
        Ok(result) => write_result(stream, request.id, result, max_body).is_ok(),
        Err(error) => write_rpc_error(stream, request.id, error, max_body),
    }
}

/// Checks that the oversize refusal this request would get (`CommittedResultTooLarge` for a keyed
/// request, `ResultTooLarge` otherwise) can echo `id` within `max_body` before dispatch runs.
/// Prevents a client from sending a request whose ID leaves no room for a typed error reply.
fn id_fits_error_budget(id: &RpcId, keyed: bool, max_body: usize) -> bool {
    let oversized = if keyed {
        RpcError::CommittedResultTooLarge
    } else {
        RpcError::ResultTooLarge
    };
    let probe = RpcResponse {
        jsonrpc: "2.0".into(),
        id: id.clone(),
        result: None,
        error: Some(RpcFailure {
            code: oversized.code(),
            message: oversized.message().into(),
            data: None,
        }),
    };
    serde_json::to_vec(&probe).is_ok_and(|bytes| bytes.len() <= max_body)
}

/// A keyed request names its `idempotency_key` in its params. The daemon records a keyed mutation
/// under that key before it replies, so its reply is committed even when it cannot be framed.
fn carries_idempotency_key(params: &Value) -> bool {
    params.get("idempotency_key").is_some_and(Value::is_string)
}

fn empty_control_params(params: &Value) -> bool {
    params.is_null() || params.as_object().is_some_and(|object| object.is_empty())
}

pub(crate) fn method_capability(method: &str) -> Option<Capability> {
    match method {
        "projects.list"
        | "projects.register"
        | "projects.get_defaults"
        | "projects.effective_policy"
        | "projects.remove"
        | "projects.set_defaults" => Some(Capability::Projects),
        // DPES-673: draft normalization shares the capability of the submit it feeds.
        "tasks.submit" | "tasks.list" | "tasks.get" | "tasks.cancel" | "tasks.retry"
        | "tasks.recent_events" | "tasks.archive" | "tasks.discard" | "tasks.message" | "tasks.interrupt"
        | "tasks.steer" | "tasks.recover" | "tasks.force_start" | "tasks.force_stop" | "intake.normalize"
        // Only skill names and descriptions, so not user-only.
        | "tasks.skills" => {
            Some(Capability::Tasks)
        }
        "agents.capabilities"
        | "agents.catalog"
        | "agents.validate_selection"
        | "agents.check_copilot_sign_in"
        | "agents.check_sign_in"
        | "agents.login"
        | "agents.harness_check"
        | "agents.harness_check_status"
        | "usage.summary"
        | "usage.localTools"
        | "usage.localTools.setEnabled"
        | "usage.localTools.refresh"
        | "settings.workClasses.get"
        | "settings.workClasses.set" => Some(Capability::Agents),
        "sessions.list"
        | "sessions.get"
        | "sessions.events"
        | "sessions.output_tail"
        | "sessions.thinking"
        | "sessions.activity"
        | "sessions.attach"
        | "sessions.detach"
        | "sessions.steer" => Some(Capability::Sessions),
        "approvals.list" | "approvals.for_task" | "approvals.resolve" => {
            Some(Capability::Approvals)
        }
        "workspaces.diff" => Some(Capability::Workspaces),
        "delivery.request" => Some(Capability::Delivery),
        "review.request_approval" | "review.evidence" | "review.request_changes" => {
            Some(Capability::Review)
        }
        "host.metrics" => Some(Capability::Host),
        "settings.get" | "settings.set" => Some(Capability::Settings),
        // DPES-1220: the storage report, its preview and the cleanup share the settings
        // capability. Only `storage.cleanup` is user-only (approver.rs).
        "storage.usage" | "storage.usage.refresh" | "storage.preview" | "storage.cleanup" => {
            Some(Capability::Settings)
        }
        "monitoring.get" | "monitoring.set" | "monitoring.ack" => Some(Capability::Monitoring),
        "holds.set" | "holds.release" | "holds.list" => Some(Capability::Holds),
        // Questions held for the user share the holds capability and are user-only.
        "decisions.list" | "decisions.recent" | "decisions.answer" | "decisions.amend"
        | "decisions.retract" | "decisions.defer" | "decisions.reconcile" => Some(Capability::Holds),
        "grants.create" | "grants.revoke" | "grants.delete" | "grants.list" => {
            Some(Capability::StandingApprovals)
        }
        // DPES-1105 phase 5b: the return brief shares the grants capability. Both are open: the
        // brief reads, and the ack only clears the window the user has seen.
        "monitoring.brief" | "monitoring.brief_ack" => Some(Capability::StandingApprovals),
        // DPES-1108 phase 6: preferences and learnings share the grants capability, as the notes
        // they replace did. `memory.list` is open; the writes are user-only because an entry is
        // persistent text every later prompt carries.
        "memory.list" | "memory.set" | "memory.remove" | "memory.restore" => {
            Some(Capability::StandingApprovals)
        }
        // DPES-1108: workstream knowledge shares the grants capability. The reads are open; the four
        // writes are user-only (approver.rs), because a document reaches later prompts and workers.
        "knowledge.list"
        | "knowledge.get"
        | "knowledge.set"
        | "knowledge.confirm"
        | "knowledge.remove"
        | "knowledge.restore" => Some(Capability::StandingApprovals),
        "cli_permissions.list" | "cli_permissions.grant" | "cli_permissions.revoke" => {
            Some(Capability::CliPermissions)
        }
        // External MCP servers. All five methods are user-only.
        // (approver.rs USER_ONLY_METHODS).
        "mcp_servers.list"
        | "mcp_servers.add"
        | "mcp_servers.set_enabled"
        | "mcp_servers.remove"
        | "mcp_servers.discover" => Some(Capability::McpServers),
        // DPES-1105: watched pull requests; DPES-852: their review feedback. All only read (a
        // refresh asks the daemon for one fresh view, which it rate limits), so none is user-only.
        "pulls.list" | "pulls.refresh" | "pulls.feedback" => Some(Capability::Landing),
        // DPES-881: cloud run and sign-in methods are user-only (approver.rs USER_ONLY_METHODS).
        "cloud.submit"
        | "cloud.work_preview"
        | "cloud.work_submit"
        | "cloud.work_status"
        | "cloud.work_result"
        | "cloud.work_save"
        | "cloud.status"
        | "cloud.logs"
        | "cloud.cancel"
        | "cloud.fetch"
        | "cloud.source_export"
        | "cloud.result_import"
        | "cloud.review_checkout"
        | "cloud.review_release"
        | "cloud.github.connect"
        | "cloud.github.poll"
        | "cloud.github.status"
        | "cloud.github.disconnect"
        | "cloud.check_sign_in"
        | "cloud.login" => Some(Capability::Cloud),
        "queue.snapshot" => Some(Capability::Queue),
        "workstreams.create"
        | "workstreams.list"
        | "workstreams.get"
        | "workstreams.update"
        | "workstreams.prioritize"
        | "workstreams.add_objective"
        | "workstreams.revise_objective"
        | "workstreams.set_gate"
        | "workstreams.link_task"
        | "workstreams.unlink_task"
        | "workstreams.add_repository"
        | "workstreams.remove_repository"
        | "workstreams.add_task"
        | "workstreams.split_task"
        | "workstreams.combine_tasks"
        | "workstreams.remove_task"
        | "workstreams.reassign_task"
        | "workstreams.set_task_policy" => Some(Capability::Workstreams),
        // M7-08 (proposed names): conversations share the coordinator capability.
        "conversations.send"
        | "conversations.get"
        | "conversations.attachment"
        | "conversations.cancel"
        | "conversations.interrupt"
        | "conversations.set_composer"
        // Only skill names and descriptions, so not user-only.
        | "conversations.skills"
        | "conversations.steer" => Some(Capability::Coordinator),
        // DPES-1105 phase 4a: reading scout reports, and asking the orchestrator to relay one.
        // They share the coordinator capability. None is user-only: the desktop reads data it
        // already holds redacted, and a relay only starts a Restricted chat turn.
        "reports.list" | "reports.get" | "reports.inventory" | "reports.relay" => {
            Some(Capability::Coordinator)
        }
        // DPES-1105: clearing history. An older daemon does not know this capability, so the
        // desktop disables this action.
        "conversations.clear" => Some(Capability::ConversationHistory),
        // DPES-1105: approving or rejecting a proposed action, and reading the pending
        // ones. Only a session that negotiated `orchestrator_actions` can do either.
        // `actions.pending` only reads, so it is not a user-only method.
        "actions.resolve" | "actions.pending" => Some(Capability::OrchestratorActions),
        // DPES-940: `skills.list` only reads names, paths and descriptions. The other four add or
        // remove a skill folder, so they are user-only (approver.rs).
        "skills.list" | "skills.stage" | "skills.install" | "skills.uninstall" | "skills.discard" => {
            Some(Capability::Skills)
        }
        "workflows.jira.projects"
        | "workflows.jira.project_metadata"
        | "workflows.jira.code_context"
        | "workflows.jira.publish"
        | "workflows.capture_lessons.run"
        | "workflows.lessons_audit.start"
        | "workflows.lessons_audit.pending"
        | "workflows.lessons_audit.apply" => Some(Capability::Workflows),
        _ => None,
    }
}

fn send_pending_events(
    stream: &mut Box<dyn IpcStream>,
    state: &State,
    subscription: &mut Subscription,
    max_body: usize,
) -> bool {
    if subscription.ended {
        return true;
    }
    let Some(handler) = &state.handler else {
        return false;
    };
    while subscription.cursor < subscription.replay_until {
        if state.stopping.load(Ordering::Acquire) {
            return false;
        }
        let events = match handler.events_after(subscription.cursor, MAX_BUFFERED_EVENTS) {
            Ok(events) if !events.is_empty() => events,
            Ok(_) => return write_event_error(stream, subscription, RpcError::Internal, max_body),
            Err(error) => return write_event_error(stream, subscription, error, max_body),
        };
        if !send_events(stream, state, subscription, events, max_body) {
            return false;
        }
        if subscription.ended {
            return true;
        }
    }
    let events = match handler.events_after(subscription.cursor, MAX_BUFFERED_EVENTS + 1) {
        Ok(events) => events,
        Err(error) => return write_event_error(stream, subscription, error, max_body),
    };
    if events.len() > MAX_BUFFERED_EVENTS {
        return write_event_error(stream, subscription, RpcError::SlowConsumer, max_body);
    }
    send_events(stream, state, subscription, events, max_body)
}

/// Writes contiguous events and advances the cursor. A hole ends the
/// subscription with a typed error; a failed write returns `false`.
fn send_events(
    stream: &mut Box<dyn IpcStream>,
    state: &State,
    subscription: &mut Subscription,
    events: Vec<IpcEvent>,
    max_body: usize,
) -> bool {
    for event in events {
        if subscription.cursor.checked_add(1) != Some(event.sequence) {
            return write_event_error(stream, subscription, RpcError::Internal, max_body);
        }
        let params = json!({"subscription_id": subscription.id, "event": event});
        match protocol::write_with_limit(
            stream,
            &protocol::RpcNotification {
                jsonrpc: "2.0".into(),
                method: "events.event".into(),
                params,
            },
            max_body,
        ) {
            Ok(()) => {}
            // An unframeable event ends only the subscription with `ResultTooLarge` so the
            // connection stays open for smaller requests.
            Err(FrameError::Oversized { declared, maximum }) => {
                eprintln!(
                    "orchestrator-ipc: event {} of {declared} bytes exceeds maximum {maximum}, ending subscription with result_too_large",
                    event.sequence
                );
                return write_event_error(stream, subscription, RpcError::ResultTooLarge, max_body);
            }
            Err(_) => return false,
        }
        subscription.cursor = event.sequence;
        state.touch();
    }
    true
}

fn write_event_error(
    stream: &mut Box<dyn IpcStream>,
    subscription: &mut Subscription,
    error: RpcError,
    max_body: usize,
) -> bool {
    let result = protocol::write_with_limit(
        stream,
        &protocol::RpcNotification {
            jsonrpc: "2.0".into(),
            method: "events.error".into(),
            params: json!({
                "subscription_id": subscription.id,
                "error": {"code": error.code(), "message": error.message()}
            }),
        },
        max_body,
    )
    .is_ok();
    subscription.ended = true;
    result
}

fn write_rpc_error(
    stream: &mut Box<dyn IpcStream>,
    id: RpcId,
    error: RpcError,
    max_body: usize,
) -> bool {
    write_failure(
        stream,
        id,
        RpcFailure {
            code: error.code(),
            message: error.message().into(),
            data: error.data(),
        },
        max_body,
    )
    .is_ok()
}

/// Writes `result`, returning `Ok(true)` when the result was written and `Ok(false)` when it
/// exceeded `max_body` and was answered with `ResultTooLarge` instead.
fn write_result(
    stream: &mut Box<dyn IpcStream>,
    id: RpcId,
    result: Value,
    max_body: usize,
) -> Result<bool, IpcError> {
    write_reply(stream, id, result, max_body, RpcError::ResultTooLarge)
}

/// `write_result` for a keyed request. Its handler has finished and recorded its reply under the
/// key, so an unframeable reply is not a refusal: a client that read it as one would drop the key
/// and run the handler again.
fn write_committed_result(
    stream: &mut Box<dyn IpcStream>,
    id: RpcId,
    result: Value,
    max_body: usize,
) -> Result<bool, IpcError> {
    write_reply(
        stream,
        id,
        result,
        max_body,
        RpcError::CommittedResultTooLarge,
    )
}

/// Writes `result`. Returns `Ok(true)` if the result fit, `Ok(false)` if it exceeded `max_body`
/// and was answered with `oversized`, or `Err` if the write failed and the connection must close.
fn write_reply(
    stream: &mut Box<dyn IpcStream>,
    id: RpcId,
    result: Value,
    max_body: usize,
    oversized: RpcError,
) -> Result<bool, IpcError> {
    let response = RpcResponse {
        jsonrpc: "2.0".into(),
        id,
        result: Some(result),
        error: None,
    };
    match protocol::write_with_limit(stream, &response, max_body) {
        Ok(()) => Ok(true),
        // Nothing reached the stream, so framing is intact: refuse this request, not the
        // connection. Closing it took every other read down and the client reconnected in a loop.
        Err(FrameError::Oversized { declared, maximum }) => {
            eprintln!(
                "orchestrator-ipc: response of {declared} bytes exceeds maximum {maximum}, answered {}",
                oversized.code()
            );
            let failure = RpcFailure {
                code: oversized.code(),
                message: oversized.message().into(),
                data: oversized.data(),
            };
            write_failure(stream, response.id, failure, max_body).map_err(FrameError::from)?;
            Ok(false)
        }
        Err(error) => {
            // The caller closes the connection on this; say why (error kind only).
            eprintln!("orchestrator-ipc: response write failed, closing connection: {error}");
            Err(error.into())
        }
    }
}

fn write_error(
    stream: &mut Box<dyn IpcStream>,
    id: RpcId,
    code: i32,
    message: &str,
    max_body: usize,
) -> io::Result<()> {
    write_failure(
        stream,
        id,
        RpcFailure {
            code,
            message: message.into(),
            data: None,
        },
        max_body,
    )
}

fn write_failure(
    stream: &mut Box<dyn IpcStream>,
    id: RpcId,
    failure: RpcFailure,
    max_body: usize,
) -> io::Result<()> {
    protocol::write_with_limit(
        stream,
        &RpcResponse {
            jsonrpc: "2.0".into(),
            id,
            result: None,
            error: Some(failure),
        },
        max_body,
    )
    .map_err(|_| io::Error::other("IPC response failed"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Client, IpcError, IpcEvent, RpcError, RpcHandler, Server, ServerConfig};
    use serde_json::{json, Value};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    struct Recorder {
        calls: Mutex<Vec<String>>,
    }

    impl RpcHandler for Recorder {
        fn capabilities(&self) -> Vec<Capability> {
            vec![Capability::Health, Capability::Sessions, Capability::Tasks]
        }

        fn dispatch(&self, method: &str, _: Value) -> Result<Value, RpcError> {
            self.calls.lock().unwrap().push(method.to_owned());
            Ok(json!({"lines": []}))
        }

        fn events_after(&self, _: i64, _: usize) -> Result<Vec<IpcEvent>, RpcError> {
            Ok(Vec::new())
        }

        fn keep_alive(&self) -> bool {
            true
        }
    }

    fn connect(dir: &std::path::Path, capabilities: &[Capability]) -> Client {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match Client::connect_with_capabilities(dir, capabilities) {
                Ok(client) => return client,
                Err(error) => {
                    assert!(Instant::now() < deadline, "daemon not ready: {error}");
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        }
    }

    #[test]
    fn output_tail_maps_to_the_sessions_capability_like_other_session_reads() {
        for method in [
            "sessions.get",
            "sessions.events",
            "sessions.output_tail",
            "sessions.thinking",
            "sessions.activity",
        ] {
            assert_eq!(method_capability(method), Some(Capability::Sessions));
        }
    }

    #[test]
    fn work_class_settings_map_to_the_agents_capability() {
        for method in ["settings.workClasses.get", "settings.workClasses.set"] {
            assert_eq!(method_capability(method), Some(Capability::Agents));
        }
    }

    #[test]
    fn intake_normalize_maps_to_the_tasks_capability_like_tasks_submit() {
        assert_eq!(
            method_capability("intake.normalize"),
            Some(Capability::Tasks)
        );
        assert_eq!(
            method_capability("intake.normalize"),
            method_capability("tasks.submit")
        );
    }

    #[test]
    fn the_server_refuses_intake_normalize_without_the_tasks_capability() {
        let dir = tempfile::TempDir::new().unwrap();
        let handler = Arc::new(Recorder {
            calls: Mutex::new(Vec::new()),
        });
        let server = {
            let dir = dir.path().to_path_buf();
            let handler = handler.clone();
            std::thread::spawn(move || {
                Server::serve_with_handler(
                    ServerConfig::new(dir, "intake-test")
                        .with_idle_timeout(Duration::from_secs(30))
                        .with_stream_timeout(Duration::from_secs(5)),
                    handler,
                )
                .unwrap();
            })
        };
        let params = json!({"input": "DPES-673"});

        let mut without = connect(dir.path(), &[Capability::Health, Capability::Sessions]);
        assert!(matches!(
            without.call("intake.normalize", params.clone()),
            Err(IpcError::UnsupportedCapability)
        ));
        assert!(handler.calls.lock().unwrap().is_empty());

        let mut with = connect(dir.path(), &[Capability::Health, Capability::Tasks]);
        assert_eq!(
            with.call("intake.normalize", params).unwrap(),
            json!({"lines": []})
        );
        assert_eq!(*handler.calls.lock().unwrap(), vec!["intake.normalize"]);

        drop(without);
        with.shutdown().unwrap();
        server.join().unwrap();
    }

    #[test]
    fn the_server_refuses_output_tail_without_the_sessions_capability() {
        let dir = tempfile::TempDir::new().unwrap();
        let handler = Arc::new(Recorder {
            calls: Mutex::new(Vec::new()),
        });
        let server = {
            let dir = dir.path().to_path_buf();
            let handler = handler.clone();
            std::thread::spawn(move || {
                Server::serve_with_handler(
                    ServerConfig::new(dir, "output-tail-test")
                        .with_idle_timeout(Duration::from_secs(30))
                        .with_stream_timeout(Duration::from_secs(5)),
                    handler,
                )
                .unwrap();
            })
        };
        let params = json!({"task_id": "t", "session_id": "s"});

        let mut without = connect(dir.path(), &[Capability::Health]);
        assert!(matches!(
            without.call("sessions.output_tail", params.clone()),
            Err(IpcError::UnsupportedCapability)
        ));
        assert!(handler.calls.lock().unwrap().is_empty());

        let mut with = connect(dir.path(), &[Capability::Health, Capability::Sessions]);
        assert_eq!(
            with.call("sessions.output_tail", params).unwrap(),
            json!({"lines": []})
        );
        assert_eq!(*handler.calls.lock().unwrap(), vec!["sessions.output_tail"]);

        drop(without);
        with.shutdown().unwrap();
        server.join().unwrap();
    }

    /// Holds `projects.list` open until released, to keep a call in flight.
    struct Blocking {
        started: Mutex<std::sync::mpsc::Sender<()>>,
        release: Mutex<std::sync::mpsc::Receiver<()>>,
        calls: Mutex<Vec<String>>,
    }

    impl RpcHandler for Blocking {
        fn capabilities(&self) -> Vec<Capability> {
            vec![Capability::Health, Capability::Projects]
        }

        fn dispatch(&self, method: &str, _: Value) -> Result<Value, RpcError> {
            self.calls.lock().unwrap().push(method.to_owned());
            self.started.lock().unwrap().send(()).unwrap();
            self.release.lock().unwrap().recv().unwrap();
            Ok(json!({}))
        }

        fn events_after(&self, _: i64, _: usize) -> Result<Vec<IpcEvent>, RpcError> {
            Ok(Vec::new())
        }
    }

    type Started = std::sync::mpsc::Receiver<()>;
    type Release = std::sync::mpsc::Sender<()>;

    fn serve_blocking(
        dir: &std::path::Path,
    ) -> (Arc<Blocking>, Started, Release, std::thread::JoinHandle<()>) {
        let (started_tx, started) = std::sync::mpsc::channel();
        let (release, release_rx) = std::sync::mpsc::channel();
        let handler = Arc::new(Blocking {
            started: Mutex::new(started_tx),
            release: Mutex::new(release_rx),
            calls: Mutex::new(Vec::new()),
        });
        let server = {
            let dir = dir.to_path_buf();
            let handler = handler.clone();
            std::thread::spawn(move || {
                Server::serve_with_handler(
                    ServerConfig::new(dir, "shutdown-if-idle-test")
                        .with_idle_timeout(Duration::from_secs(30))
                        .with_stream_timeout(Duration::from_secs(5)),
                    handler,
                )
                .unwrap();
            })
        };
        (handler, started, release, server)
    }

    #[test]
    fn shutdown_if_idle_is_busy_while_a_handler_is_in_flight_then_stops_when_idle() {
        let dir = tempfile::TempDir::new().unwrap();
        let (_, started, release, server) = serve_blocking(dir.path());
        let caps = [Capability::Health, Capability::Projects];
        let mut worker = connect(dir.path(), &caps);
        let mut control = connect(dir.path(), &caps);

        let call = std::thread::spawn(move || worker.projects_list().map(|_| worker));
        started.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(!control.shutdown_if_idle().unwrap());
        assert!(!server.is_finished());

        release.send(()).unwrap();
        let mut worker = call.join().unwrap().unwrap();
        // The in-flight slot drops just after the reply, so allow a moment.
        let deadline = Instant::now() + Duration::from_secs(10);
        while !control.shutdown_if_idle().unwrap() {
            assert!(Instant::now() < deadline, "never became idle");
            std::thread::sleep(Duration::from_millis(10));
        }
        server.join().unwrap();
        assert!(worker.health().is_err());
    }

    #[test]
    fn shutdown_if_idle_closes_admission_for_connections_opened_before_it() {
        let dir = tempfile::TempDir::new().unwrap();
        let (handler, _started, _release, server) = serve_blocking(dir.path());
        let caps = [Capability::Health, Capability::Projects];
        let mut early = connect(dir.path(), &caps);
        let mut control = connect(dir.path(), &caps);

        assert!(control.shutdown_if_idle().unwrap());
        assert!(early.projects_list().is_err());
        assert!(handler.calls.lock().unwrap().is_empty());
        server.join().unwrap();
    }

    #[test]
    fn shutdown_if_idle_is_refused_when_the_handler_vetoes_and_the_server_keeps_serving() {
        let dir = tempfile::TempDir::new().unwrap();
        let handler = Arc::new(Recorder {
            calls: Mutex::new(Vec::new()),
        });
        let server = {
            let dir = dir.path().to_path_buf();
            std::thread::spawn(move || {
                Server::serve_with_handler(
                    ServerConfig::new(dir, "shutdown-if-idle-veto")
                        .with_idle_timeout(Duration::from_secs(30))
                        .with_stream_timeout(Duration::from_secs(5)),
                    handler,
                )
                .unwrap();
            })
        };
        let mut client = connect(dir.path(), &[Capability::Health]);

        assert!(!client.shutdown_if_idle().unwrap());
        assert!(client.health().is_ok());
        assert!(!server.is_finished());

        client.shutdown().unwrap();
        server.join().unwrap();
    }

    #[test]
    fn shutdown_if_idle_needs_the_health_capability_and_an_authenticated_session() {
        let dir = tempfile::TempDir::new().unwrap();
        let (_, _started, _release, server) = serve_blocking(dir.path());
        let mut without = connect(dir.path(), &[Capability::Projects]);
        assert!(matches!(
            without.call("shutdown_if_idle", Value::Null),
            Err(IpcError::UnsupportedCapability)
        ));
        let mut stream = crate::transport::connect(dir.path()).unwrap();
        stream.set_timeouts(Duration::from_secs(5)).unwrap();
        let request = crate::protocol::RpcRequest {
            jsonrpc: "2.0".into(),
            id: crate::protocol::RpcId::Number(1u64.into()),
            method: "shutdown_if_idle".into(),
            params: Value::Null,
        };
        crate::protocol::write(&mut stream, &request).unwrap();
        assert!(crate::protocol::read::<crate::protocol::RpcResponse>(&mut stream).is_err());

        let mut health = connect(dir.path(), &[Capability::Health]);
        assert!(!server.is_finished());
        assert!(health.shutdown_if_idle().unwrap());
        server.join().unwrap();
    }

    struct Oversized;

    impl RpcHandler for Oversized {
        fn capabilities(&self) -> Vec<Capability> {
            vec![Capability::Health, Capability::Tasks, Capability::Events]
        }

        fn dispatch(&self, method: &str, params: Value) -> Result<Value, RpcError> {
            match method {
                "tasks.list" => Ok(json!("x".repeat(protocol::MAX_BODY))),
                "tasks.cancel" => Ok(json!("x".repeat(protocol::MAX_BODY))),
                "tasks.submit" => Ok(json!({"echo_len": params.to_string().len()})),
                // Over the old 1 MiB cap, which `tasks.list` outgrew at 184 tasks.
                _ => Ok(json!("y".repeat(2 * 1024 * 1024))),
            }
        }

        fn events_after(&self, _: i64, _: usize) -> Result<Vec<IpcEvent>, RpcError> {
            Ok(Vec::new())
        }

        fn latest_event_sequence(&self) -> Result<i64, RpcError> {
            Ok(0)
        }

        fn journal_epoch(&self) -> Result<Option<String>, RpcError> {
            Ok(Some("e".repeat(64)))
        }

        fn keep_alive(&self) -> bool {
            true
        }
    }

    fn serve_oversized(dir: &std::path::Path) -> std::thread::JoinHandle<()> {
        let dir = dir.to_path_buf();
        std::thread::spawn(move || {
            Server::serve_with_handler(
                ServerConfig::new(dir, "oversized-test")
                    .with_idle_timeout(Duration::from_secs(30))
                    .with_stream_timeout(Duration::from_secs(5)),
                Arc::new(Oversized),
            )
            .unwrap();
        })
    }

    #[test]
    fn an_oversized_result_fails_only_its_request_and_the_connection_stays_usable() {
        let dir = tempfile::TempDir::new().unwrap();
        let server = serve_oversized(dir.path());
        let mut client = connect(dir.path(), &[Capability::Health, Capability::Tasks]);

        assert!(matches!(
            client.call("tasks.list", Value::Null),
            Err(IpcError::ResultTooLarge)
        ));
        assert_eq!(
            client.call("tasks.get", Value::Null).unwrap(),
            json!("y".repeat(2 * 1024 * 1024))
        );
        // New peers negotiate 16 MiB for both directions, so a >1 MiB request succeeds.
        let large_request = json!({"payload": "z".repeat(2 * 1024 * 1024)});
        assert!(client.call("tasks.submit", large_request).is_ok());

        client.shutdown().unwrap();
        server.join().unwrap();
    }

    #[test]
    fn a_keyed_mutation_whose_result_is_too_large_is_reported_as_committed() {
        let dir = tempfile::TempDir::new().unwrap();
        let server = serve_oversized(dir.path());
        let mut client = connect(dir.path(), &[Capability::Health, Capability::Tasks]);

        assert!(matches!(
            client.call(
                "tasks.cancel",
                json!({"task_id": "task-1", "idempotency_key": "cancel-1"}),
            ),
            Err(IpcError::CommittedResultTooLarge)
        ));
        assert_eq!(
            client.call("tasks.get", Value::Null).unwrap(),
            json!("y".repeat(2 * 1024 * 1024))
        );

        client.shutdown().unwrap();
        server.join().unwrap();
    }

    #[test]
    fn a_legacy_client_without_max_body_is_capped_at_one_mib_without_closing_the_connection() {
        let dir = tempfile::TempDir::new().unwrap();
        let server = serve_oversized(dir.path());
        let mut admin = connect(dir.path(), &[Capability::Health]);
        let token = std::fs::read_to_string(dir.path().join("daemon.token")).unwrap();

        let mut stream = crate::transport::connect(dir.path()).unwrap();
        stream.set_timeouts(Duration::from_secs(5)).unwrap();
        let handshake = crate::protocol::RpcRequest {
            jsonrpc: "2.0".into(),
            id: crate::protocol::RpcId::Number(1u64.into()),
            method: "handshake".into(),
            params: json!({
                "token": token,
                "versions": [1],
                "capabilities": ["health", "tasks"],
            }),
        };
        crate::protocol::write_with_limit(&mut stream, &handshake, protocol::LEGACY_MAX_BODY)
            .unwrap();
        let welcome: crate::protocol::RpcResponse =
            crate::protocol::read_with_limit(&mut stream, protocol::LEGACY_MAX_BODY).unwrap();
        assert_eq!(
            welcome.result.unwrap()["max_body"],
            json!(protocol::LEGACY_MAX_BODY)
        );

        // `tasks.get` returns 2 MiB, which exceeds this legacy client's 1 MiB cap.
        let get = crate::protocol::RpcRequest {
            jsonrpc: "2.0".into(),
            id: crate::protocol::RpcId::Number(2u64.into()),
            method: "tasks.get".into(),
            params: Value::Null,
        };
        crate::protocol::write_with_limit(&mut stream, &get, protocol::LEGACY_MAX_BODY).unwrap();
        let reply: crate::protocol::RpcResponse =
            crate::protocol::read_with_limit(&mut stream, protocol::LEGACY_MAX_BODY).unwrap();
        assert_eq!(
            reply.error.map(|error| error.code),
            Some(RpcError::ResultTooLarge.code())
        );

        // Connection stays usable after the per-request refusal.
        let health = crate::protocol::RpcRequest {
            jsonrpc: "2.0".into(),
            id: crate::protocol::RpcId::Number(3u64.into()),
            method: "health".into(),
            params: Value::Null,
        };
        crate::protocol::write_with_limit(&mut stream, &health, protocol::LEGACY_MAX_BODY).unwrap();
        let reply: crate::protocol::RpcResponse =
            crate::protocol::read_with_limit(&mut stream, protocol::LEGACY_MAX_BODY).unwrap();
        assert!(reply.result.is_some());

        drop(stream);
        admin.shutdown().unwrap();
        server.join().unwrap();
    }

    #[test]
    fn welcome_uses_pre_negotiation_limit_and_oversized_subscribe_ack_does_not_install_subscription(
    ) {
        let dir = tempfile::TempDir::new().unwrap();
        let server = serve_oversized(dir.path());
        let mut admin = connect(dir.path(), &[Capability::Health]);
        let token = std::fs::read_to_string(dir.path().join("daemon.token")).unwrap();

        let mut stream = crate::transport::connect(dir.path()).unwrap();
        stream.set_timeouts(Duration::from_secs(5)).unwrap();
        // Request a 208-byte negotiated cap. The handler's 64-byte epoch makes an ack with a
        // 60-char id overflow (225 bytes), while that id still leaves room for the committed-size
        // error the server checks first (172 bytes) and an ack with a short id fits (about 170).
        // The welcome is written under LEGACY_MAX_BODY, so it still succeeds.
        let handshake = crate::protocol::RpcRequest {
            jsonrpc: "2.0".into(),
            id: crate::protocol::RpcId::Number(1u64.into()),
            method: "handshake".into(),
            params: json!({
                "token": token,
                "versions": [1],
                "capabilities": ["health", "events"],
                "max_body": 208,
            }),
        };
        crate::protocol::write_with_limit(&mut stream, &handshake, protocol::LEGACY_MAX_BODY)
            .unwrap();
        let welcome: crate::protocol::RpcResponse =
            crate::protocol::read_with_limit(&mut stream, protocol::LEGACY_MAX_BODY).unwrap();
        assert!(welcome.error.is_none());
        assert_eq!(welcome.result.unwrap()["max_body"], json!(208));

        let long_id = "r".repeat(60);
        let sub_overflow = crate::protocol::RpcRequest {
            jsonrpc: "2.0".into(),
            id: crate::protocol::RpcId::String(long_id),
            method: "events.subscribe".into(),
            params: json!({}),
        };
        crate::protocol::write_with_limit(&mut stream, &sub_overflow, 208).unwrap();
        let reply: crate::protocol::RpcResponse =
            crate::protocol::read_with_limit(&mut stream, 208).unwrap();
        assert_eq!(
            reply.error.map(|error| error.code),
            Some(RpcError::ResultTooLarge.code())
        );

        // Because the oversized ack did not install a subscription, a normal subscribe succeeds.
        let sub_ok = crate::protocol::RpcRequest {
            jsonrpc: "2.0".into(),
            id: crate::protocol::RpcId::Number(2u64.into()),
            method: "events.subscribe".into(),
            params: json!({}),
        };
        crate::protocol::write_with_limit(&mut stream, &sub_ok, 208).unwrap();
        let reply: crate::protocol::RpcResponse =
            crate::protocol::read_with_limit(&mut stream, 208).unwrap();
        assert!(reply.error.is_none(), "second subscribe must not conflict");

        drop(stream);
        admin.shutdown().unwrap();
        server.join().unwrap();
    }

    #[test]
    fn a_request_whose_id_exceeds_error_budget_is_not_dispatched() {
        let dir = tempfile::TempDir::new().unwrap();
        let server = serve_oversized(dir.path());
        let mut admin = connect(dir.path(), &[Capability::Health]);
        let token = std::fs::read_to_string(dir.path().join("daemon.token")).unwrap();

        let mut stream = crate::transport::connect(dir.path()).unwrap();
        stream.set_timeouts(Duration::from_secs(5)).unwrap();
        let handshake = crate::protocol::RpcRequest {
            jsonrpc: "2.0".into(),
            id: crate::protocol::RpcId::Number(1u64.into()),
            method: "handshake".into(),
            params: json!({
                "token": token,
                "versions": [1],
                "capabilities": ["health", "tasks"],
                "max_body": 200,
            }),
        };
        crate::protocol::write_with_limit(&mut stream, &handshake, protocol::LEGACY_MAX_BODY)
            .unwrap();
        let welcome: crate::protocol::RpcResponse =
            crate::protocol::read_with_limit(&mut stream, protocol::LEGACY_MAX_BODY).unwrap();
        assert!(welcome.error.is_none());

        // Request fits in 200 bytes, but echoing this 130-char ID in an error response exceeds 200.
        let too_long_id = crate::protocol::RpcRequest {
            jsonrpc: "2.0".into(),
            id: crate::protocol::RpcId::String("x".repeat(130)),
            method: "health".into(),
            params: Value::Null,
        };
        crate::protocol::write_with_limit(&mut stream, &too_long_id, 200).unwrap();
        assert!(
            crate::protocol::read_with_limit::<crate::protocol::RpcResponse>(&mut stream, 200)
                .is_err()
        );

        drop(stream);
        admin.shutdown().unwrap();
        server.join().unwrap();
    }

    #[test]
    fn unsubscribed_connection_survives_idle_past_stream_timeout_until_idle_timeout() {
        let dir = tempfile::TempDir::new().unwrap();
        let server = {
            let dir = dir.path().to_path_buf();
            std::thread::spawn(move || {
                Server::serve(
                    ServerConfig::new(dir, "idle-keepalive-test")
                        .with_idle_timeout(Duration::from_secs(5))
                        .with_stream_timeout(Duration::from_millis(100)),
                )
                .unwrap();
            })
        };
        let mut client = connect(dir.path(), &[Capability::Health]);
        std::thread::sleep(Duration::from_millis(350));
        assert_eq!(
            client.health().unwrap().package_version,
            "idle-keepalive-test"
        );
        client.shutdown().unwrap();
        server.join().unwrap();
    }
}
