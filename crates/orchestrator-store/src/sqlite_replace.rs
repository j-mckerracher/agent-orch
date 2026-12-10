//! Replacing not-started tasks in one transaction (DPES-739).
//!
//! A replace cancels the sources that have not started, creates and admits each replacement,
//! links it to its workstream, writes its lineage, and journals `policy.changed` on each replaced
//! task when the change is a policy change. The set commits together or not at all, so the
//! journal never shows a policy change without its replacement, or a replacement without the row
//! that records it.

use orchestrator_core::assignment_profile::TaskAssignment;
use orchestrator_core::contract::{ExecutionTarget, TaskContract};
use orchestrator_core::execution_guard::{admission_capacity, CloudRefusal, GUARD_ADMITTED};
use orchestrator_core::task::{AttemptState, TaskEvent, TaskState};
use serde_json::json;
use sqlx::{Sqlite, Transaction};

use crate::sqlite_cloud::count_cloud_tasks_on;
use crate::sqlite_coordinators::set_task_request_in;
use crate::sqlite_events::append_durable_event;
use crate::sqlite_lineage::{add_task_lineage_in, LineageRelation};
use crate::sqlite_ops::{
    apply_task_event_in, apply_task_event_with_fields_in, create_in, load_record,
    update_attempt_state_in, validate_task_id,
};
use crate::sqlite_workstreams::{link_task_in, WorkstreamStoreError};
use crate::{SqliteStore, StoreError};

/// A task that takes the place of `source_task_id`.
pub struct ReplacementTask {
    pub contract: TaskContract,
    pub assignment: TaskAssignment,
    pub source_task_id: String,
    pub note: String,
    /// The open routed request the replacement keeps serving, which its source served. It is written
    /// in the same transaction as the admission.
    pub routed_request: Option<String>,
}

/// The sources to cancel and the replacements to admit, applied in one transaction.
pub struct TaskReplacement {
    pub workstream_id: String,
    pub objective_id: Option<String>,
    /// Sources that have not started. Each one's non-terminal attempts are cancelled first.
    pub cancel: Vec<String>,
    pub replacements: Vec<ReplacementTask>,
    pub orchestrator_proposed: bool,
    /// Journal `policy.changed` on each replaced task, naming its replacement.
    pub journal_policy_change: bool,
    /// The most cloud tasks the queue may hold: the effective bound (DPES-882). The batch's cloud
    /// replacements must fit under it once the sources it cancels have left the queue.
    pub cloud_queue_limit: usize,
}

/// Why a replace was refused. Either way the whole replace rolled back.
#[derive(Debug, thiserror::Error)]
pub enum ReplaceError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Workstream(#[from] WorkstreamStoreError),
    #[error("task {0} started or has a live session, so it cannot be replaced")]
    SourceStarted(String),
    #[error("cloud admission refused: {0:?}")]
    Cloud(CloudRefusal),
}

impl SqliteStore {
    /// Applies `replace` in one transaction and returns the created task ids in request order.
    pub fn replace_tasks(&self, replace: TaskReplacement) -> Result<Vec<String>, ReplaceError> {
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            match apply_replacement(&mut transaction, &replace).await {
                Ok(created) => {
                    transaction.commit().await?;
                    Ok(Ok(created))
                }
                Err(error) => {
                    transaction.rollback().await?;
                    Ok(Err(error))
                }
            }
        })?
    }
}

async fn apply_replacement(
    transaction: &mut Transaction<'_, Sqlite>,
    replace: &TaskReplacement,
) -> Result<Vec<String>, ReplaceError> {
    for source_id in &replace.cancel {
        validate_task_id(source_id)?;
        cancel_not_started(transaction, source_id).await?;
    }
    // The batch's cloud replacements must fit once the sources cancelled above have left the queue.
    // This count runs after those cancels, in this transaction, so a concurrent writer cannot take
    // the room between the check and the admits (DPES-882).
    let incoming = replace
        .replacements
        .iter()
        .filter(|replacement| is_cloud(&replacement.contract))
        .count();
    if incoming > 0 {
        let queued =
            count_cloud_tasks_on(transaction, TaskState::Queued, replace.cloud_queue_limit).await?;
        admission_capacity(queued, incoming, replace.cloud_queue_limit)
            .map_err(ReplaceError::Cloud)?;
    }
    let mut created = Vec::with_capacity(replace.replacements.len());
    for replacement in &replace.replacements {
        let task_id = replacement.contract.id.as_str();
        validate_task_id(&replacement.source_task_id)?;
        create_in(
            transaction,
            &replacement.contract,
            &replacement.assignment,
            replace.orchestrator_proposed,
        )
        .await?;
        if is_cloud(&replacement.contract) {
            apply_task_event_with_fields_in(
                transaction,
                task_id,
                TaskEvent::Admit,
                &[("guard", GUARD_ADMITTED)],
            )
            .await?;
        } else {
            apply_task_event_in(transaction, task_id, TaskEvent::Admit).await?;
        }
        link_task_in(
            transaction,
            &replace.workstream_id,
            task_id,
            replace.objective_id.as_deref(),
        )
        .await?;
        if let Some(request_id) = &replacement.routed_request {
            set_task_request_in(transaction, task_id, &replace.workstream_id, request_id).await?;
        }
        add_task_lineage_in(
            transaction,
            task_id,
            &replacement.source_task_id,
            LineageRelation::RevisedFrom,
            Some(&replacement.note),
        )
        .await?;
        if replace.journal_policy_change {
            let payload = json!({"replacement_task_id": task_id});
            append_durable_event(
                transaction,
                &replacement.source_task_id,
                None,
                "policy.changed",
                &payload,
            )
            .await?;
        }
        created.push(task_id.to_owned());
    }
    Ok(created)
}

/// Whether a replacement targets the cloud: its admission is guarded and journaled (DPES-882).
fn is_cloud(contract: &TaskContract) -> bool {
    contract.execution_target == Some(ExecutionTarget::Cloud)
}

/// Cancels a task that has not started: its non-terminal attempts first, then the task. The
/// executor takes no gate, so a source that started or has a live session is refused here,
/// inside the transaction that would cancel it.
async fn cancel_not_started(
    transaction: &mut Transaction<'_, Sqlite>,
    task_id: &str,
) -> Result<(), ReplaceError> {
    let record = load_record(transaction, task_id).await?;
    if !matches!(record.state, TaskState::Created | TaskState::Queued)
        || record
            .sessions
            .iter()
            .any(|session| !session.state.is_terminal())
    {
        return Err(ReplaceError::SourceStarted(task_id.to_owned()));
    }
    for attempt in record
        .attempts
        .iter()
        .filter(|attempt| !attempt.state.is_terminal())
    {
        update_attempt_state_in(transaction, task_id, &attempt.id, AttemptState::Cancelled).await?;
    }
    apply_task_event_in(transaction, task_id, TaskEvent::CancelRequested).await?;
    Ok(())
}
