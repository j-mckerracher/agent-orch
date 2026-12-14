//! `tasks.force_stop`: a person's escalation of a Stop that did not end the run (DPES-940).
//!
//! A local stop targets processes linked to the recorded run, but does not prove that all descendants stopped.
//! A placed cloud run settles only when the service reports it cancelled. Intent is journaled before any signal
//! or cloud call, and the outcome after.

use orchestrator_core::force_stop::{ForceStopProof, UnconfirmedReason};
use orchestrator_core::identity::ProcessObservation;
use orchestrator_runtime::process_tree::{kill_tree, RunMarker};
use orchestrator_runtime::reconcile::observe_process;
use orchestrator_store::StoreError;

use super::cloud::{cloud_error, connect, RunCancel};
use super::*;
use crate::executor::SESSION_STOP_GRACE;

/// How long the run owner's monitor is given to consume the cancellation request and end the agent itself, which
/// leaves the task Cancelled through its own confirm, before the tree is killed from here.
const MONITOR_WINDOW: Duration = Duration::from_secs(5);
const MONITOR_POLL: Duration = Duration::from_millis(100);
const CLOUD_CONFIRM_WINDOW: Duration = Duration::from_secs(45);
const CLOUD_CONFIRM_POLL: Duration = Duration::from_millis(500);

impl DaemonApi {
    pub(super) fn force_stop_task(&self, params: Value) -> Result<Value, RpcError> {
        self.force_stop_task_with(params, CLOUD_CONFIRM_WINDOW, || connect(&self.config.cloud))
    }

    /// [`Self::force_stop_task`] over any canceller. `connect` runs only for a placed task with a run to cancel.
    pub(super) fn force_stop_task_with<C: RunCancel>(
        &self,
        params: Value,
        cloud_confirm_window: Duration,
        connect: impl FnOnce() -> Result<C, RpcError>,
    ) -> Result<Value, RpcError> {
        let request: CancelParams = parse_params(params)?;
        let (outcome, audit_recorded) = idempotency::run_force_stop(
            &self.store,
            &self.idempotency_gate,
            &request.task_id,
            &request.idempotency_key,
            &request,
            || self.force_stop(&request.task_id, cloud_confirm_window, connect),
        )?;
        let record = self.store.get(&request.task_id).map_err(map_store_error)?;
        Ok(json!({
            "task": self.task_json(&record)?,
            "outcome": outcome,
            "audit_recorded": audit_recorded,
        }))
    }

    fn force_stop<C: RunCancel>(
        &self,
        task_id: &str,
        cloud_confirm_window: Duration,
        connect: impl FnOnce() -> Result<C, RpcError>,
    ) -> Result<ForceStopProof, RpcError> {
        let task = self.store.get(task_id).map_err(map_store_error)?;
        if task.state != TaskState::Running {
            return Err(RpcError::Conflict);
        }
        let placed = self
            .store
            .cloud_placement(task_id)
            .map_err(map_store_error)?
            .is_some();
        if !placed && task.contract.execution_target == Some(ExecutionTarget::Cloud) {
            return Err(RpcError::InvalidParamsDetail(
                "a running cloud task is cancelled with cloud.cancel, not tasks.force_stop"
                    .to_owned(),
            ));
        }
        if placed
            && self
                .store
                .cloud_run_id(task_id)
                .map_err(map_store_error)?
                .is_none()
        {
            return Err(RpcError::InvalidParamsDetail(
                "the cloud run has not started, so there is no run to stop".to_owned(),
            ));
        }
        self.store
            .append_force_stop_requested(task_id)
            .map_err(map_store_error)?;
        if placed {
            self.force_stop_placed(task_id, cloud_confirm_window, connect)
        } else {
            self.force_stop_local(task_id)
        }
    }

    /// Asks the cloud service again to stop a placed run and reads the state it answers with. Only a `cancelled`
    /// answer settles the task, through the same store call the reconciler makes.
    fn force_stop_placed<C: RunCancel>(
        &self,
        task_id: &str,
        confirm_window: Duration,
        connect: impl FnOnce() -> Result<C, RpcError>,
    ) -> Result<ForceStopProof, RpcError> {
        let Some(run_id) = self
            .store
            .request_placed_run_cancel(task_id)
            .map_err(map_store_error)?
        else {
            return Err(RpcError::Conflict);
        };
        let canceller = match connect() {
            Ok(canceller) => canceller,
            Err(error) => {
                self.config.diagnostics.warn(
                    "api",
                    "force_stop_cloud_connection_failed",
                    &[("task_id", task_id), ("error", &format!("{error:?}"))],
                );
                return Ok(ForceStopProof::unconfirmed(
                    UnconfirmedReason::CloudUnreachable,
                    None,
                ));
            }
        };
        let answer = match canceller.cancel(&run_id) {
            Ok(answer) => answer,
            Err(error) => {
                let safe_error = match error {
                    orchestrator_cloud::Error::Http { status, .. } => format!("HTTP {status}"),
                    other => format!("{:?}", cloud_error(other)),
                };
                self.config.diagnostics.warn(
                    "api",
                    "force_stop_cloud_call_failed",
                    &[("task_id", task_id), ("error", &safe_error)],
                );
                return Ok(ForceStopProof::unconfirmed(
                    UnconfirmedReason::CloudUnreachable,
                    None,
                ));
            }
        };
        let state = orchestrator_cloud::work::safe_state(answer["state"].as_str().unwrap_or(""));
        if state != "cancelled" {
            if state == "cancel_requested"
                && self.wait_for_cloud_cancel(task_id, &run_id, confirm_window)
            {
                return Ok(ForceStopProof::CloudCancelled);
            }
            return Ok(ForceStopProof::unconfirmed(
                UnconfirmedReason::CloudStopPending,
                (state != "unknown").then(|| state.to_owned()),
            ));
        }
        match self
            .store
            .cancel_placed_run(task_id, &run_id, "cancelled by the user")
        {
            Ok(_) => {}
            // The reconciler may have settled the same answer first.
            Err(error) => {
                let settled = self
                    .store
                    .placed_run_is_cancelled(task_id, &run_id)
                    .unwrap_or(false);
                if !settled {
                    self.config.diagnostics.warn(
                        "api",
                        "force_stop_cloud_settlement_failed",
                        &[("task_id", task_id), ("error", &error.to_string())],
                    );
                }
            }
        }
        Ok(ForceStopProof::CloudCancelled)
    }

    fn wait_for_cloud_cancel(&self, task_id: &str, run_id: &str, window: Duration) -> bool {
        let deadline = Instant::now() + window;
        loop {
            match self.store.placed_run_is_cancelled(task_id, run_id) {
                Ok(true) => return true,
                Ok(false) => {}
                Err(error) => {
                    self.config.diagnostics.warn(
                        "api",
                        "force_stop_cloud_confirmation_unreadable",
                        &[("task_id", task_id), ("error", &error.to_string())],
                    );
                    return false;
                }
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            std::thread::sleep(remaining.min(CLOUD_CONFIRM_POLL));
        }
    }

    /// Records the cancellation request for the run owner to act on, gives the owner's monitor a moment to end the
    /// agent and confirm, then kills whatever the recorded identity still names. The task is never settled here:
    /// only the owner's confirm moves a Running task to Cancelled, and a kill that beats it ends the run as the
    /// agent's own exit does.
    fn force_stop_local(&self, task_id: &str) -> Result<ForceStopProof, RpcError> {
        let not_live = ForceStopProof::unconfirmed(UnconfirmedReason::OwnerNotLive, None);
        match self.require_live_cancellation_owner(task_id) {
            Ok(()) => {}
            Err(RpcError::Conflict) => return Ok(not_live),
            Err(error) => return Err(error),
        }
        let owners = self
            .store
            .open_cancellation_owners()
            .map_err(map_store_error)?;
        let Some(owner) = owners.iter().find(|owner| owner.task_id == task_id) else {
            return Ok(not_live);
        };
        let status = match self.store.request_cancellation_for_task(task_id) {
            Ok(status) => status,
            Err(StoreError::NoActiveCancellationOwner { .. }) => return Ok(not_live),
            Err(error) => return Err(map_store_error(error)),
        };
        if self.executor.is_some() && status == CancellationStatus::Pending {
            self.wait_for_monitor(task_id);
        }
        Ok(self.kill_session_tree(task_id, &owner.session_id))
    }

    fn wait_for_monitor(&self, task_id: &str) {
        let deadline = Instant::now() + MONITOR_WINDOW;
        while Instant::now() < deadline {
            match self.store.get(task_id) {
                Ok(task) if task.state == TaskState::Running => std::thread::sleep(MONITOR_POLL),
                _ => return,
            }
        }
    }

    /// An empty sweep cannot rule out descendants that have lost their run marker and parent links.
    fn kill_session_tree(&self, task_id: &str, session_id: &str) -> ForceStopProof {
        let (identity, marker) = match self.store.session_process(task_id, session_id) {
            Ok(Some(recorded)) => recorded,
            Ok(None) => {
                return ForceStopProof::unconfirmed(UnconfirmedReason::IdentityUnverifiable, None)
            }
            Err(error) => {
                self.config.diagnostics.warn(
                    "api",
                    "force_stop_session_identity_unreadable",
                    &[("task_id", task_id), ("error", &error.to_string())],
                );
                return ForceStopProof::unconfirmed(UnconfirmedReason::IdentityUnverifiable, None);
            }
        };
        let marker = marker.as_deref().and_then(RunMarker::parse);
        let leader_matches = identity.start_time_micros.is_some()
            && observe_process(identity) == ProcessObservation::Alive(identity);
        let report = kill_tree(
            marker.as_ref(),
            leader_matches.then_some(identity),
            SESSION_STOP_GRACE,
        );
        let reason = if !report.survivors.is_empty() {
            UnconfirmedReason::KillSurvivors
        } else if report.unverified || (!leader_matches && report.signalled == 0) {
            UnconfirmedReason::IdentityUnverifiable
        } else {
            UnconfirmedReason::LocalStopUnverified
        };
        ForceStopProof::unconfirmed(reason, None)
    }
}
