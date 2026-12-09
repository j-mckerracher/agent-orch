//! `sessions.attach`, `sessions.detach` and `sessions.steer`: operator steering of a running
//! session (DPES-1095). Pi only; every other harness refuses and names itself.
//!
//! - User-only: the IPC layer admits these methods on approver connections alone.
//! - Attach takes the writer claim when it is free and answers `writer: false` for an
//!   observer. It never fails because another connection holds the claim.
//! - Detach releases the claim when this connection holds it, and changes nothing otherwise.
//! - Steer needs the claim and answers with Pi's disposition. A refusal or silence is an error.
//! - Each decision is audited with ids, byte length and outcome. The message text is not.

use serde::Deserialize;

use super::*;
use crate::steer::{SteerError, MAX_STEER_BYTES, STEER_REPLY_TIMEOUT};
use orchestrator_agents::SteerDisposition;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SteerParams {
    task_id: String,
    session_id: String,
    message: String,
}

impl DaemonApi {
    pub(super) fn session_attach(
        &self,
        params: Value,
        context: &CallContext<'_>,
    ) -> Result<Value, RpcError> {
        let params: SessionParams = parse_params(params)?;
        self.require_session(&params.task_id, &params.session_id)?;
        // A call with no connection cannot hold a claim; only an IPC connection can.
        let Some(connection) = context.connection() else {
            return Err(RpcError::Forbidden);
        };
        let result = self.config.steer.attach(&params.session_id, connection);
        let outcome = match &result {
            Ok(true) => "writer",
            Ok(false) => "observer",
            Err(error) => steer_outcome(error),
        };
        self.audit_steer(
            "session_attach",
            &params.task_id,
            &params.session_id,
            Some(connection),
            None,
            outcome,
        );
        let writer = result.map_err(steer_rpc_error)?;
        Ok(claim_json(&params.task_id, &params.session_id, writer))
    }

    pub(super) fn session_detach(
        &self,
        params: Value,
        context: &CallContext<'_>,
    ) -> Result<Value, RpcError> {
        let params: SessionParams = parse_params(params)?;
        self.require_session(&params.task_id, &params.session_id)?;
        let connection = context.connection();
        let released = connection
            .is_some_and(|connection| self.config.steer.detach(&params.session_id, connection));
        let outcome = if released { "released" } else { "not-held" };
        self.audit_steer(
            "session_detach",
            &params.task_id,
            &params.session_id,
            connection,
            None,
            outcome,
        );
        Ok(claim_json(&params.task_id, &params.session_id, false))
    }

    pub(super) fn session_steer(
        &self,
        params: Value,
        context: &CallContext<'_>,
    ) -> Result<Value, RpcError> {
        let params: SteerParams = parse_params(params)?;
        if params.message.trim().is_empty() {
            return Err(RpcError::InvalidParamsDetail(
                "the steer message is empty".to_owned(),
            ));
        }
        let bytes = params.message.len();
        if bytes > MAX_STEER_BYTES {
            return Err(RpcError::InvalidParamsDetail(format!(
                "the steer message is over {MAX_STEER_BYTES} bytes"
            )));
        }
        self.require_session(&params.task_id, &params.session_id)?;
        // A call with no connection cannot hold a claim; only an IPC connection can.
        let Some(connection) = context.connection() else {
            return Err(RpcError::Forbidden);
        };
        let result = self.config.steer.steer(
            &params.session_id,
            connection,
            params.message,
            STEER_REPLY_TIMEOUT,
        );
        let outcome = match &result {
            Ok(disposition) => disposition_name(*disposition),
            Err(error) => steer_outcome(error),
        };
        self.audit_steer(
            "session_steer",
            &params.task_id,
            &params.session_id,
            Some(connection),
            Some(bytes),
            outcome,
        );
        let disposition = result.map_err(steer_rpc_error)?;
        Ok(json!({
            "task_id": params.task_id,
            "session_id": params.session_id,
            "disposition": disposition_name(disposition),
        }))
    }

    /// Fails unless `session_id` belongs to `task_id`, so a steer cannot reach another task's
    /// session through a mismatched pair of ids.
    fn require_session(&self, task_id: &str, session_id: &str) -> Result<(), RpcError> {
        let task = self.store.get(task_id).map_err(map_store_error)?;
        if task.sessions.iter().any(|session| session.id == session_id) {
            Ok(())
        } else {
            Err(RpcError::NotFound)
        }
    }

    /// Records one steer-surface decision with ids, connection, byte length and outcome.
    /// The message text is never logged.
    fn audit_steer(
        &self,
        event: &str,
        task_id: &str,
        session_id: &str,
        connection: Option<u64>,
        bytes: Option<usize>,
        outcome: &str,
    ) {
        let connection = connection.map_or_else(|| "none".to_owned(), |id| id.to_string());
        let bytes = bytes.map_or_else(|| "-".to_owned(), |len| len.to_string());
        self.config.diagnostics.info(
            "api",
            event,
            &[
                ("task_id", task_id),
                ("session_id", session_id),
                ("connection", connection.as_str()),
                ("bytes", bytes.as_str()),
                ("outcome", outcome),
            ],
        );
    }
}

fn claim_json(task_id: &str, session_id: &str, writer: bool) -> Value {
    json!({"task_id": task_id, "session_id": session_id, "writer": writer})
}

fn disposition_name(disposition: SteerDisposition) -> &'static str {
    match disposition {
        SteerDisposition::Handled => "handled",
        SteerDisposition::Queued => "queued",
    }
}

/// The audit word for a steer decision that was refused, not delivered, or not confirmed.
fn steer_outcome(error: &SteerError) -> &'static str {
    match error {
        SteerError::NotRunning => "not-running",
        SteerError::NotAccepted(_) => "not-accepted",
        SteerError::NotWriter => "not-writer",
        SteerError::Refused(_) => "refused",
        SteerError::Unconfirmed => "unconfirmed",
        SteerError::Unsupported => "unsupported",
        SteerError::Undelivered => "undelivered",
        SteerError::Mismatch => "mismatch",
    }
}

/// The error the caller sees. The harness name comes from the daemon's launch record, never from
/// agent output. A refusal reason is already bounded by the monitor.
fn steer_rpc_error(error: SteerError) -> RpcError {
    match error {
        SteerError::NotRunning => RpcError::SteerRefused("the session is not running".to_owned()),
        SteerError::NotAccepted(agent) => RpcError::SteerRefused(format!(
            "Steering is supported only for Pi sessions. This session runs {agent}."
        )),
        SteerError::NotWriter => RpcError::SteerNotWriter,
        SteerError::Refused(reason) => RpcError::SteerRefused(reason),
        SteerError::Unconfirmed => RpcError::SteerUnconfirmed,
        SteerError::Unsupported => RpcError::SteerRefused("the session does not accept steering".to_owned()),
        SteerError::Undelivered => {
            RpcError::SteerRefused("the session ended before the steer was delivered".to_owned())
        }
        SteerError::Mismatch => {
            RpcError::SteerRefused("the session runs another selection or mode".to_owned())
        }
    }
}
