//! SQLite persistence for the approval state machine.
//!
//! Approval transitions append their state event and global stream event in
//! the same transaction. The task `events` table remains task-only because
//! `Store::get` decodes each payload as a task audit event.
//!
//! Updated: 2026-11-08T16:58:08+00:00.

use std::fmt;
use std::future::Future;

use orchestrator_core::approval::{
    self, Actor, Approval, ApprovalAction, ApprovalActionKind, ApprovalError, ApprovalEvent,
    ApprovalEventKind, ApprovalState, ApprovalStateKind, ApproverAllowlist, DecisionAuthority,
};
use serde::de::DeserializeOwned;
use serde::Serialize;
use sqlx::sqlite::{Sqlite, SqlitePool, SqliteRow};
use sqlx::{Row, Transaction};

use crate::sqlite_events::append_durable_event;
use crate::SqliteStore;

const APPROVAL_REFUSED_KIND: &str = "approval.refused";

/// Closed set of auditable refusal reasons for approval operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ApprovalRefusal {
    UnauthorizedActor,
    UnauthorizedPolicyChange,
    AgentCannotDecide,
    IllegalTransition,
}

impl ApprovalRefusal {
    pub(crate) const fn code(self) -> &'static str {
        match self {
            Self::UnauthorizedActor => "unauthorized_actor",
            Self::UnauthorizedPolicyChange => "unauthorized_policy_change",
            Self::AgentCannotDecide => "agent_cannot_decide",
            Self::IllegalTransition => "illegal_transition",
        }
    }

    /// Map an `ApprovalError` to its closed refusal reason, if it is a refusal.
    /// Validation, persistence, and not-found errors are not mapped.
    pub(crate) fn from_error(error: &ApprovalError) -> Option<Self> {
        match error {
            ApprovalError::UnauthorizedActor { .. } => Some(Self::UnauthorizedActor),
            ApprovalError::UnauthorizedPolicyChange { .. } => Some(Self::UnauthorizedPolicyChange),
            ApprovalError::AgentCannotDecide { .. } => Some(Self::AgentCannotDecide),
            ApprovalError::IllegalTransition { .. } => Some(Self::IllegalTransition),
            _ => None,
        }
    }

    /// Classify an allowlist-gate refusal: an agent trying to decide gets
    /// `AgentCannotDecide`; any other un-allowlisted actor gets `UnauthorizedActor`.
    pub(crate) fn for_decision_actor(actor: &Actor, error: &ApprovalError) -> Option<Self> {
        if matches!(actor, Actor::Agent(_))
            && matches!(error, ApprovalError::UnauthorizedActor { .. })
        {
            Some(Self::AgentCannotDecide)
        } else {
            Self::from_error(error)
        }
    }
}

impl SqliteStore {
    /// Create a pending approval and supersede changed active actions for its task.
    ///
    /// Agents may request delivery approvals. Policy changes require a user or
    /// allowlisted actor. Replacing an active action and recording its event
    /// happen in the same transaction as creating the new request.
    pub fn request_approval(
        &self,
        id: &str,
        action: &ApprovalAction,
        requested_by: &Actor,
        allowlist: &ApproverAllowlist,
    ) -> Result<Approval, ApprovalError> {
        self.request_approval_inner(id, action, requested_by, allowlist, None)
    }

    /// Create a pending approval and store the readable parameters its digest covers.
    ///
    /// The parameters commit in the same transaction as the request, so a
    /// reviewer can never see an approval whose digest has no readable form.
    pub fn request_approval_with_parameters(
        &self,
        id: &str,
        action: &ApprovalAction,
        requested_by: &Actor,
        allowlist: &ApproverAllowlist,
        parameters: &serde_json::Value,
    ) -> Result<Approval, ApprovalError> {
        let parameters = encode(parameters)?;
        self.request_approval_inner(id, action, requested_by, allowlist, Some(parameters))
    }

    fn request_approval_inner(
        &self,
        id: &str,
        action: &ApprovalAction,
        requested_by: &Actor,
        allowlist: &ApproverAllowlist,
        parameters: Option<String>,
    ) -> Result<Approval, ApprovalError> {
        validate_approval_id(id)?;
        validate_actor(requested_by)?;
        if action.kind() == ApprovalActionKind::PolicyChange && !allowlist.allows(requested_by) {
            let approval_id = id.to_owned();
            let task_id = action.task_id().to_owned();
            let action_kind = action.kind();
            let actor = requested_by.clone();
            approval_call(self, move |pool| async move {
                append_refusal_event(
                    &pool,
                    &task_id,
                    &approval_id,
                    Some(action_kind),
                    &actor,
                    ApprovalRefusal::UnauthorizedPolicyChange,
                )
                .await
            })?;
            return Err(ApprovalError::UnauthorizedPolicyChange {
                actor_id: requested_by.id().to_owned(),
            });
        }

        let id = id.to_owned();
        let action = action.clone();
        let requested_by = requested_by.clone();
        approval_call(self, move |pool| async move {
            let mut transaction = pool
                .begin_with("BEGIN IMMEDIATE")
                .await
                .map_err(persistence)?;
            let active = sqlx::query(
                "SELECT id, task_id, action, status, granted_by FROM approvals \
                 WHERE task_id = ? AND status IN ('requested', 'approved') ORDER BY id",
            )
            .bind(action.task_id())
            .fetch_all(&mut *transaction)
            .await
            .map_err(persistence)?;

            for row in active {
                let existing = decode_approval(row)?;
                if existing.action != action {
                    let event = ApprovalEvent::Superseded {
                        by: requested_by.clone(),
                    };
                    let next = approval::transition(Some(&existing.state), &event)?;
                    update_approval(&mut transaction, &existing, &event, &next, None).await?;
                }
            }

            let event = ApprovalEvent::Requested { by: requested_by };
            let state = approval::transition(None, &event)?;
            sqlx::query(
                "INSERT INTO approvals (id, task_id, action, status, granted_by) \
                 VALUES (?, ?, ?, ?, NULL)",
            )
            .bind(&id)
            .bind(action.task_id())
            .bind(encode(&action)?)
            .bind(state_status(&state))
            .execute(&mut *transaction)
            .await
            .map_err(persistence)?;
            if let Some(parameters) = &parameters {
                sqlx::query(
                    "INSERT INTO approval_parameters (approval_id, parameters) VALUES (?, ?)",
                )
                .bind(&id)
                .bind(parameters)
                .execute(&mut *transaction)
                .await
                .map_err(persistence)?;
            }
            insert_event(
                &mut transaction,
                &id,
                action.task_id(),
                action.kind(),
                &event,
                None,
            )
            .await?;
            transaction.commit().await.map_err(persistence)?;

            Ok(Approval { id, action, state })
        })
    }

    /// Approve a pending action as an allowlisted non-agent identity.
    ///
    /// This delegates to [`SqliteStore::approve_reviewed_approval`], so it
    /// cannot bypass the changes-requested guard. An approval with requested
    /// changes has no legal approve edge and reports `IllegalTransition`.
    pub fn approve_approval(
        &self,
        id: &str,
        actor: &Actor,
        allowlist: &ApproverAllowlist,
    ) -> Result<Approval, ApprovalError> {
        self.approve_reviewed_approval(id, actor, allowlist)
            .map_err(|error| match error {
                crate::ReviewError::Approval(error) => error,
                crate::ReviewError::ChangesRequested { .. } => ApprovalError::IllegalTransition {
                    from: Some(ApprovalStateKind::Requested),
                    event: ApprovalEventKind::Approved,
                },
                other => persistence(other),
            })
    }

    /// Reject a pending action as an allowlisted non-agent identity.
    pub fn reject_approval(
        &self,
        id: &str,
        actor: &Actor,
        allowlist: &ApproverAllowlist,
    ) -> Result<Approval, ApprovalError> {
        validate_approval_id(id)?;
        validate_actor(actor)?;
        let authority = match authorize_decision(actor, allowlist) {
            Ok(authority) => authority,
            Err(error) => return Err(journal_decision_refusal_for_id(self, id, actor, error)),
        };
        let id = id.to_owned();
        let actor = actor.clone();
        approval_call(self, move |pool| async move {
            let mut transaction = pool
                .begin_with("BEGIN IMMEDIATE")
                .await
                .map_err(persistence)?;
            let current = load_approval(&mut transaction, &id).await?;
            let event = ApprovalEvent::Rejected { by: actor.clone() };
            let next = match approval::transition(Some(&current.state), &event) {
                Ok(next) => next,
                Err(error) => {
                    if let Some(refusal) = ApprovalRefusal::from_error(&error) {
                        transaction.rollback().await.map_err(persistence)?;
                        append_refusal_event(
                            &pool,
                            current.action.task_id(),
                            &current.id,
                            Some(current.action.kind()),
                            &actor,
                            refusal,
                        )
                        .await?;
                    }
                    return Err(error);
                }
            };
            let updated =
                match update_approval(&mut transaction, &current, &event, &next, Some(&authority))
                    .await
                {
                    Ok(updated) => updated,
                    Err(error) => {
                        if let Some(refusal) = ApprovalRefusal::from_error(&error) {
                            transaction.rollback().await.map_err(persistence)?;
                            append_refusal_event(
                                &pool,
                                current.action.task_id(),
                                &current.id,
                                Some(current.action.kind()),
                                &actor,
                                refusal,
                            )
                            .await?;
                        }
                        return Err(error);
                    }
                };
            transaction.commit().await.map_err(persistence)?;
            Ok(updated)
        })
    }

    /// Load one persisted approval.
    pub fn get_approval(&self, id: &str) -> Result<Approval, ApprovalError> {
        validate_approval_id(id)?;
        let id = id.to_owned();
        approval_call_read(self, move |pool| async move {
            let row = sqlx::query(
                "SELECT id, task_id, action, status, granted_by FROM approvals WHERE id = ?",
            )
            .bind(&id)
            .fetch_optional(&pool)
            .await
            .map_err(persistence)?
            .ok_or_else(|| ApprovalError::NotFound {
                approval_id: id.clone(),
            })?;
            decode_approval(row)
        })
    }
    /// Lists all approvals that still await an allowlisted decision.
    pub fn pending_approvals(&self) -> Result<Vec<Approval>, ApprovalError> {
        approval_call_read(self, move |pool| async move {
            let rows = sqlx::query(
                "SELECT id, task_id, action, status, granted_by FROM approvals \
                 WHERE status = 'requested' ORDER BY id",
            )
            .fetch_all(&pool)
            .await
            .map_err(persistence)?;
            rows.into_iter().map(decode_approval).collect()
        })
    }

    /// Check approval state and all bound action dimensions against a proposal.
    pub fn check_approval(&self, id: &str, proposed: &ApprovalAction) -> Result<(), ApprovalError> {
        let approval = self.get_approval(id)?;
        approval::check(&approval, proposed)
    }

    /// Load approval events in database sequence order.
    pub fn approval_events(&self, id: &str) -> Result<Vec<ApprovalEvent>, ApprovalError> {
        validate_approval_id(id)?;
        let id = id.to_owned();
        approval_call_read(self, move |pool| async move {
            let exists = sqlx::query_scalar::<_, i64>(
                "SELECT EXISTS (SELECT 1 FROM approvals WHERE id = ?)",
            )
            .bind(&id)
            .fetch_one(&pool)
            .await
            .map_err(persistence)?;
            if exists == 0 {
                return Err(ApprovalError::NotFound { approval_id: id });
            }

            let rows = sqlx::query(
                "SELECT kind, payload FROM approval_events WHERE approval_id = ? ORDER BY seq",
            )
            .bind(&id)
            .fetch_all(&pool)
            .await
            .map_err(persistence)?;
            rows.into_iter()
                .map(|row| {
                    let kind: String = row.try_get("kind").map_err(persistence)?;
                    let payload: String = row.try_get("payload").map_err(persistence)?;
                    let event: ApprovalEvent = decode(&payload)?;
                    if kind != event.kind() {
                        return Err(persistence(format!(
                            "approval event kind {kind:?} does not match payload"
                        )));
                    }
                    Ok(event)
                })
                .collect()
        })
    }
}

pub(crate) fn approval_call<T, F, Fut>(
    store: &SqliteStore,
    operation: F,
) -> Result<T, ApprovalError>
where
    T: Send + 'static,
    F: FnOnce(SqlitePool) -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, ApprovalError>> + Send + 'static,
{
    store
        .call(move |pool| async move { Ok(operation(pool).await) })
        .map_err(persistence)?
}

fn approval_call_read<T, F, Fut>(
    store: &SqliteStore,
    operation: F,
) -> Result<T, ApprovalError>
where
    T: Send + 'static,
    F: FnOnce(SqlitePool) -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, ApprovalError>> + Send + 'static,
{
    store
        .call_read(move |pool| async move { Ok(operation(pool).await) })
        .map_err(persistence)?
}

pub(crate) fn validate_approval_id(id: &str) -> Result<(), ApprovalError> {
    if id.is_empty() {
        Err(ApprovalError::InvalidApprovalId)
    } else {
        Ok(())
    }
}

pub(crate) fn validate_actor(actor: &Actor) -> Result<(), ApprovalError> {
    if actor.id().is_empty() {
        Err(ApprovalError::InvalidActor)
    } else {
        Ok(())
    }
}

/// The authority an allowlisted actor decides under; any other actor is refused.
pub(crate) fn authorize_decision(
    actor: &Actor,
    allowlist: &ApproverAllowlist,
) -> Result<DecisionAuthority, ApprovalError> {
    allowlist
        .authority_for(actor)
        .ok_or_else(|| ApprovalError::UnauthorizedActor {
            actor_id: actor.id().to_owned(),
        })
}

fn refusal_payload(
    approval_id: &str,
    action_kind: Option<ApprovalActionKind>,
    actor: &Actor,
    refusal: ApprovalRefusal,
) -> serde_json::Value {
    serde_json::json!({
        "approval_id": approval_id,
        "action_kind": action_kind.map(ApprovalActionKind::label),
        "by": actor.id(),
        "actor_kind": actor_kind(actor),
        "reason": refusal.code(),
    })
}

/// The kind of the actor a refusal names. A refusal records its raw id in `by`, so the kind is what
/// lets the audit projection attribute a refused agent decision to that agent.
fn actor_kind(actor: &Actor) -> &'static str {
    match actor {
        Actor::User(_) => "user",
        Actor::Agent(_) => "agent",
        Actor::Approved(_) => "approved",
    }
}

pub(crate) async fn append_refusal_event(
    pool: &SqlitePool,
    task_id: &str,
    approval_id: &str,
    action_kind: Option<ApprovalActionKind>,
    actor: &Actor,
    refusal: ApprovalRefusal,
) -> Result<(), ApprovalError> {
    let mut transaction = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(persistence)?;
    let payload = refusal_payload(approval_id, action_kind, actor, refusal);
    append_durable_event(
        &mut transaction,
        task_id,
        None,
        APPROVAL_REFUSED_KIND,
        &payload,
    )
    .await
    .map_err(persistence)?;
    transaction.commit().await.map_err(persistence)?;
    Ok(())
}

pub(crate) fn journal_decision_refusal_for_id(
    store: &SqliteStore,
    approval_id: &str,
    actor: &Actor,
    error: ApprovalError,
) -> ApprovalError {
    let Some(refusal) = ApprovalRefusal::for_decision_actor(actor, &error) else {
        return error;
    };
    let approval_id = approval_id.to_owned();
    let actor = actor.clone();
    match approval_call(store, move |pool| async move {
        let mut transaction = pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(persistence)?;
        let row = sqlx::query(
            "SELECT id, task_id, action, status, granted_by FROM approvals WHERE id = ?",
        )
        .bind(&approval_id)
        .fetch_optional(&mut *transaction)
        .await
        .map_err(persistence)?;
        let Some(row) = row else {
            // If the approval id does not exist, write nothing: there is no task to attach the event to.
            return Ok(());
        };
        let current = decode_approval(row)?;
        let payload = refusal_payload(&approval_id, Some(current.action.kind()), &actor, refusal);
        append_durable_event(
            &mut transaction,
            current.action.task_id(),
            None,
            APPROVAL_REFUSED_KIND,
            &payload,
        )
        .await
        .map_err(persistence)?;
        transaction.commit().await.map_err(persistence)?;
        Ok(())
    }) {
        Ok(()) => error,
        Err(persistence_error) => persistence_error,
    }
}

pub(crate) async fn load_approval(
    transaction: &mut Transaction<'_, Sqlite>,
    id: &str,
) -> Result<Approval, ApprovalError> {
    let row =
        sqlx::query("SELECT id, task_id, action, status, granted_by FROM approvals WHERE id = ?")
            .bind(id)
            .fetch_optional(&mut **transaction)
            .await
            .map_err(persistence)?
            .ok_or_else(|| ApprovalError::NotFound {
                approval_id: id.to_owned(),
            })?;
    decode_approval(row)
}

pub(crate) fn decode_approval(row: SqliteRow) -> Result<Approval, ApprovalError> {
    let id: String = row.try_get("id").map_err(persistence)?;
    let task_id: String = row.try_get("task_id").map_err(persistence)?;
    let action_json: String = row.try_get("action").map_err(persistence)?;
    let status: String = row.try_get("status").map_err(persistence)?;
    let granted_by: Option<String> = row.try_get("granted_by").map_err(persistence)?;
    let action: ApprovalAction = decode(&action_json)?;
    if action.task_id() != task_id {
        return Err(persistence(format!(
            "approval {id:?} action task id does not match row"
        )));
    }
    let actor = granted_by
        .map(|value| decode::<Actor>(&value))
        .transpose()?;
    let state = match (status.as_str(), actor) {
        ("requested", None) => ApprovalState::Requested,
        ("approved", Some(actor)) if !matches!(actor, Actor::Agent(_)) => {
            ApprovalState::Approved { by: actor }
        }
        ("rejected", None) => ApprovalState::Rejected,
        ("superseded", Some(actor)) if !matches!(actor, Actor::Agent(_)) => {
            ApprovalState::Superseded {
                approved_by: Some(actor),
            }
        }
        ("superseded", None) => ApprovalState::Superseded { approved_by: None },
        _ => {
            return Err(persistence(format!(
                "approval {id:?} has invalid state or actor"
            )))
        }
    };
    Ok(Approval { id, action, state })
}

pub(crate) async fn update_approval(
    transaction: &mut Transaction<'_, Sqlite>,
    current: &Approval,
    event: &ApprovalEvent,
    next: &ApprovalState,
    authority: Option<&DecisionAuthority>,
) -> Result<Approval, ApprovalError> {
    let updated =
        sqlx::query("UPDATE approvals SET status = ?, granted_by = ? WHERE id = ? AND status = ?")
            .bind(state_status(next))
            .bind(stored_actor(next)?)
            .bind(&current.id)
            .bind(state_status(&current.state))
            .execute(&mut **transaction)
            .await
            .map_err(persistence)?;
    if updated.rows_affected() != 1 {
        return Err(ApprovalError::IllegalTransition {
            from: Some(current.state.kind()),
            event: event_kind(event),
        });
    }
    insert_event(
        transaction,
        &current.id,
        current.action.task_id(),
        current.action.kind(),
        event,
        authority,
    )
    .await?;
    Ok(Approval {
        id: current.id.clone(),
        action: current.action.clone(),
        state: next.clone(),
    })
}

async fn insert_event(
    transaction: &mut Transaction<'_, Sqlite>,
    approval_id: &str,
    task_id: &str,
    action_kind: ApprovalActionKind,
    event: &ApprovalEvent,
    authority: Option<&DecisionAuthority>,
) -> Result<(), ApprovalError> {
    sqlx::query(
        "INSERT INTO approval_events (approval_id, task_id, kind, payload) VALUES (?, ?, ?, ?)",
    )
    .bind(approval_id)
    .bind(task_id)
    .bind(event.kind())
    .bind(encode(event)?)
    .execute(&mut **transaction)
    .await
    .map_err(persistence)?;
    let kind = format!("approval.{}", event.kind());
    let mut payload = serde_json::json!({
        "approval_id": approval_id,
        "action_kind": action_kind.label(),
        "event": event,
    });
    if let Some(authority) = authority {
        payload["allowlist_entry"] = serde_json::json!(authority.allowlist_entry);
        payload["policy_digest"] = serde_json::json!(authority.policy_digest);
    }
    append_durable_event(transaction, task_id, None, &kind, &payload)
        .await
        .map_err(persistence)?;
    Ok(())
}

fn state_status(state: &ApprovalState) -> &'static str {
    match state {
        ApprovalState::Requested => "requested",
        ApprovalState::Approved { .. } => "approved",
        ApprovalState::Rejected => "rejected",
        ApprovalState::Superseded { .. } => "superseded",
    }
}

fn stored_actor(state: &ApprovalState) -> Result<Option<String>, ApprovalError> {
    match state {
        ApprovalState::Approved { by }
        | ApprovalState::Superseded {
            approved_by: Some(by),
        } => encode(by).map(Some),
        ApprovalState::Requested
        | ApprovalState::Rejected
        | ApprovalState::Superseded { approved_by: None } => Ok(None),
    }
}

fn event_kind(event: &ApprovalEvent) -> ApprovalEventKind {
    match event {
        ApprovalEvent::Requested { .. } => ApprovalEventKind::Requested,
        ApprovalEvent::Approved { .. } => ApprovalEventKind::Approved,
        ApprovalEvent::Rejected { .. } => ApprovalEventKind::Rejected,
        ApprovalEvent::Superseded { .. } => ApprovalEventKind::Superseded,
    }
}

pub(crate) fn encode<T: Serialize>(value: &T) -> Result<String, ApprovalError> {
    serde_json::to_string(value).map_err(persistence)
}

pub(crate) fn decode<T: DeserializeOwned>(value: &str) -> Result<T, ApprovalError> {
    serde_json::from_str(value).map_err(persistence)
}

pub(crate) fn persistence(error: impl fmt::Display) -> ApprovalError {
    ApprovalError::Persistence(error.to_string())
}
