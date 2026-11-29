//! Coordinator conversation methods.
//!
//! A proposal is validated by the M3-01 decomposition validator and stored with
//! its structured outcome. It carries no authority: it never creates a task,
//! an approval, or a policy change. The message author is fixed by the daemon
//! per method and is never read from the wire.
//!
//! DPES-1105: `coordinator.clear` deletes a log, and `coordinator.remove` deletes it
//! and hides the coordinator. `coordinator.restore` adds a coordinator, empty. A project
//! has none until it is added: registration does not create one. The idempotency
//! record for a send keeps references only, so a cleared message leaves no text behind.
//!
//! DPES-1108 phase 7: `coordinator.set_scope` stores the scope sentence a coordinator's
//! charter is rendered from, and `coordinator.remove` is refused (`conflict`) while the
//! coordinator owns unfinished tasks or an unanswered routed request.

use orchestrator_core::decomposition::{self, DecompositionError};
use orchestrator_store::{
    ConversationTarget, CoordinatorChange, CoordinatorEntry, CoordinatorError,
};

use super::conversations::{reference_instant, reference_str};
use super::*;

const MAX_MESSAGE_BYTES: usize = 8 * 1024;
const MAX_PROPOSAL_BYTES: usize = 64 * 1024;
const COORDINATOR_PAGE_SIZE: usize = 100;
const MAX_ERROR_CHARS: usize = 512;
/// Newest routed requests and reports a coordinator view lists.
const COORDINATOR_WIRE_ROWS: usize = 20;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SendMessageParams {
    project_id: String,
    text: String,
    idempotency_key: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ProposeParams {
    project_id: String,
    proposal: String,
    idempotency_key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CoordinatorGetParams {
    project_id: String,
    after_sequence: Option<i64>,
}

impl DaemonApi {
    pub(super) fn coordinator_send_message(&self, params: Value) -> Result<Value, RpcError> {
        let request: SendMessageParams = parse_params(params)?;
        if request.text.trim().is_empty() || request.text.len() > MAX_MESSAGE_BYTES {
            return Err(RpcError::InvalidParams);
        }
        let key = request.idempotency_key.clone();
        let reference = idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "coordinator.send_message",
            &key,
            &request,
            || {
                self.require_active_coordinator(&request.project_id)?;
                let id = idempotency::stable_id("coordinator-message", &request.idempotency_key);
                let entry = self
                    .store
                    .append_coordinator_entry(
                        &id,
                        &request.project_id,
                        "message",
                        "user",
                        &request.text,
                        None,
                    )
                    .map_err(map_store_error)?;
                Ok(entry_reference(&entry))
            },
        )?;
        self.coordinator_reply(&request.project_id, &reference)
    }

    pub(super) fn coordinator_propose(&self, params: Value) -> Result<Value, RpcError> {
        let request: ProposeParams = parse_params(params)?;
        if request.proposal.trim().is_empty() || request.proposal.len() > MAX_PROPOSAL_BYTES {
            return Err(RpcError::InvalidParams);
        }
        let key = request.idempotency_key.clone();
        let reference = idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "coordinator.propose",
            &key,
            &request,
            || {
                self.require_active_coordinator(&request.project_id)?;
                let validation = validation_outcome(&request.project_id, &request.proposal);
                let id = idempotency::stable_id("coordinator-proposal", &request.idempotency_key);
                let entry = self
                    .store
                    .append_coordinator_entry(
                        &id,
                        &request.project_id,
                        "proposal",
                        "coordinator",
                        &request.proposal,
                        Some(&validation),
                    )
                    .map_err(map_store_error)?;
                Ok(entry_reference(&entry))
            },
        )?;
        self.coordinator_reply(&request.project_id, &reference)
    }

    pub(super) fn coordinator_get(&self, params: Value) -> Result<Value, RpcError> {
        let request: CoordinatorGetParams = parse_params(params)?;
        let cursor = request.after_sequence.unwrap_or(0);
        if cursor < 0 {
            return Err(RpcError::InvalidParams);
        }
        self.require_active_coordinator(&request.project_id)?;
        let scope = self
            .store
            .coordinator_scope(&request.project_id)
            .map_err(map_store_error)?;
        let mut entries = self
            .store
            .coordinator_entries_after(&request.project_id, cursor, COORDINATOR_PAGE_SIZE + 1)
            .map_err(map_store_error)?;
        let more = entries.len() > COORDINATOR_PAGE_SIZE;
        entries.truncate(COORDINATOR_PAGE_SIZE);
        let next_after_sequence = entries.last().map_or(cursor, |entry| entry.sequence);
        Ok(json!({
            "project_id": request.project_id,
            "entries": entries.iter().map(entry_json).collect::<Vec<_>>(),
            "more": more,
            "next_after_sequence": next_after_sequence,
            "clear_generation": scope.clear_generation
        }))
    }

    /// Permanently deletes a project coordinator's log (DPES-1105). The project and its
    /// tasks are untouched. Refused with NotFound while the coordinator is removed.
    pub(super) fn coordinator_clear(&self, params: Value) -> Result<Value, RpcError> {
        let request: CoordinatorHistoryParams = parse_params(params)?;
        let key = request.idempotency_key.clone();
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "coordinator.clear",
            &key,
            &request,
            || {
                let outcome = self
                    .store
                    .clear_coordinator_history(&request.project_id)
                    .map_err(super::conversations::map_clear_error)?;
                Ok(json!({
                    "project_id": request.project_id,
                    "cleared": outcome.cleared,
                    "entries_deleted": outcome.entries_deleted,
                    "clear_generation": outcome.clear_generation
                }))
            },
        )
    }

    /// Removes a project's coordinator from the conversation targets and deletes its log
    /// permanently (DPES-1105). Idempotent. The project and its tasks stay.
    pub(super) fn coordinator_remove(&self, params: Value) -> Result<Value, RpcError> {
        let request: CoordinatorHistoryParams = parse_params(params)?;
        let key = request.idempotency_key.clone();
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "coordinator.remove",
            &key,
            &request,
            || {
                let change = self
                    .store
                    .remove_coordinator(&request.project_id)
                    .map_err(super::conversations::map_clear_error)?;
                self.conversations
                    .drop_session(&ConversationTarget::Project(request.project_id.clone()));
                Ok(coordinator_change_json(&request.project_id, &change))
            },
        )
    }

    /// Adds a coordinator to a project that has none, never added or removed. It starts
    /// empty. Idempotent.
    pub(super) fn coordinator_restore(&self, params: Value) -> Result<Value, RpcError> {
        let request: CoordinatorHistoryParams = parse_params(params)?;
        let key = request.idempotency_key.clone();
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "coordinator.restore",
            &key,
            &request,
            || {
                let change = self
                    .store
                    .restore_coordinator(&request.project_id)
                    .map_err(map_store_error)?;
                Ok(coordinator_change_json(&request.project_id, &change))
            },
        )
    }

    /// Sets or clears the scope sentence of an active coordinator (DPES-1108 phase 7). The
    /// charter of every later coordinator turn is rendered from it, and the global orchestrator
    /// routes work by it. A blank or empty sentence clears it. User-only.
    pub(super) fn coordinator_set_scope(&self, params: Value) -> Result<Value, RpcError> {
        let request: SetScopeParams = parse_params(params)?;
        let sentence = request
            .scope_sentence
            .as_deref()
            .filter(|sentence| !sentence.trim().is_empty());
        if sentence
            .is_some_and(|sentence| !orchestrator_core::charter::check_scope_sentence(sentence))
        {
            return Err(RpcError::InvalidParams);
        }
        let key = request.idempotency_key.clone();
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "coordinator.set_scope",
            &key,
            &request,
            || {
                self.require_active_coordinator(&request.project_id)?;
                self.store
                    .set_coordinator_scope_sentence(&request.project_id, sentence)
                    .map_err(|error| match CoordinatorError::of(&error) {
                        Some(CoordinatorError::NotActive) => RpcError::NotFound,
                        Some(_) => RpcError::InvalidParams,
                        None => map_store_error(error),
                    })?;
                Ok(json!({
                    "project_id": request.project_id,
                    "scope_sentence": sentence,
                }))
            },
        )
    }

    /// Builds a message or proposal response from its cached reference. The entry is
    /// read back from the store; a cleared entry is answered as a reference with
    /// `cleared: true`.
    fn coordinator_reply(&self, project_id: &str, reference: &Value) -> Result<Value, RpcError> {
        let entry_id = reference_str(reference, "entry_id")?;
        match self
            .store
            .coordinator_entry(entry_id)
            .map_err(map_store_error)?
        {
            Some(entry) => Ok(entry_json(&entry)),
            None => Ok(json!({
                "id": entry_id,
                "sequence": reference.get("entry_sequence").cloned().unwrap_or(Value::Null),
                "created_at": reference_instant(reference),
                "project_id": project_id,
                "cleared": true
            })),
        }
    }

    /// What a coordinator's conversation view shows besides its log (DPES-1108 phase 7): the
    /// scope sentence, how many owned tasks are not finished, the newest routed requests and the
    /// newest reports on its parent channel. A report's note is the coordinator's own text.
    pub(super) fn coordinator_wire(&self, project_id: &str) -> Result<Value, RpcError> {
        let sentence = self
            .store
            .coordinator_scope_sentence(project_id)
            .map_err(map_store_error)?;
        let summary = self
            .store
            .coordinator_summaries()
            .map_err(map_store_error)?
            .into_iter()
            .find(|summary| summary.project_id == project_id);
        let requests = self
            .store
            .routed_requests(project_id, COORDINATOR_WIRE_ROWS)
            .map_err(map_store_error)?;
        let reports = self
            .store
            .coordinator_reports(project_id, COORDINATOR_WIRE_ROWS)
            .map_err(map_store_error)?;
        Ok(json!({
            "scope_sentence": sentence,
            "open_tasks": summary.as_ref().map_or(0, |summary| summary.open_tasks),
            "open_requests": summary.as_ref().map_or(0, |summary| summary.open_requests),
            "routed_requests": requests.iter().map(|request| json!({
                "id": request.id,
                "work": request.work,
                "answered": request.answered,
                "created_at": request.created_at,
            })).collect::<Vec<_>>(),
            "reports": reports.iter().map(|report| json!({
                "id": report.id,
                "author": report.author,
                "verb": report.verb,
                "request_id": report.request_id,
                "task_id": report.task_id,
                "key": report.key,
                "note": report.note,
                "created_at": report.created_at,
            })).collect::<Vec<_>>(),
        }))
    }

    /// What a workstream coordinator's conversation view shows besides its log: its summary as
    /// scope sentence, open tasks, newest routed requests and newest reports on its parent channel.
    pub(super) fn workstream_coordinator_wire(
        &self,
        workstream_id: &str,
    ) -> Result<Value, RpcError> {
        let ws = self
            .store
            .get_workstream(workstream_id)
            .map_err(super::workstreams::map_workstream_error)?;
        let target = orchestrator_store::CoordinatorTarget::Workstream(workstream_id.to_owned());
        let requests = self
            .store
            .routed_requests_for_target(&target, COORDINATOR_WIRE_ROWS)
            .map_err(map_store_error)?;
        let reports = self
            .store
            .coordinator_reports_for_target(&target, COORDINATOR_WIRE_ROWS)
            .map_err(map_store_error)?;
        let open_tasks: usize = self
            .store
            .workstream_task_overview(workstream_id, 1)
            .ok()
            .map_or(0, |overview| {
                overview
                    .counts
                    .iter()
                    .filter(|(state, _)| {
                        matches!(
                            state,
                            TaskState::Created
                                | TaskState::Queued
                                | TaskState::Running
                                | TaskState::Waiting
                                | TaskState::Verifying
                        )
                    })
                    .map(|(_, count)| *count)
                    .sum()
            });
        let open_requests = self
            .store
            .open_routed_request_count(&target)
            .map_err(map_store_error)?;
        Ok(json!({
            "scope_sentence": (!ws.summary.trim().is_empty()).then_some(ws.summary),
            "open_tasks": open_tasks,
            "open_requests": open_requests,
            "routed_requests": requests.iter().map(|request| json!({
                "id": request.id,
                "work": request.work,
                "answered": request.answered,
                "created_at": request.created_at,
            })).collect::<Vec<_>>(),
            "reports": reports.iter().map(|report| json!({
                "id": report.id,
                "author": report.author,
                "verb": report.verb,
                "request_id": report.request_id,
                "task_id": report.task_id,
                "key": report.key,
                "note": report.note,
                "created_at": report.created_at,
            })).collect::<Vec<_>>(),
        }))
    }

    /// Fails with NotFound for an unknown project and for a project without an active
    /// coordinator.
    fn require_active_coordinator(&self, project_id: &str) -> Result<(), RpcError> {
        self.require_project(project_id)?;
        let scope = self
            .store
            .coordinator_scope(project_id)
            .map_err(map_store_error)?;
        if scope.removed {
            return Err(RpcError::NotFound);
        }
        Ok(())
    }

    fn require_project(&self, project_id: &str) -> Result<(), RpcError> {
        self.store
            .get_project(project_id)
            .map(|_| ())
            .map_err(map_store_error)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SetScopeParams {
    project_id: String,
    /// `null` or blank clears the sentence.
    scope_sentence: Option<String>,
    idempotency_key: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CoordinatorHistoryParams {
    project_id: String,
    idempotency_key: String,
}

fn coordinator_change_json(project_id: &str, change: &CoordinatorChange) -> Value {
    json!({
        "project_id": project_id,
        "changed": change.changed,
        "removed": change.removed,
        "entries_deleted": change.entries_deleted,
        "clear_generation": change.clear_generation
    })
}

/// The reference a fresh message or proposal caches: its id, sequence and creation time.
fn entry_reference(entry: &CoordinatorEntry) -> Value {
    json!({
        "entry_id": entry.id,
        "entry_sequence": entry.sequence,
        "entry_created_at": entry.created_at
    })
}

fn entry_json(entry: &CoordinatorEntry) -> Value {
    json!({
        "sequence": entry.sequence,
        "id": entry.id,
        "project_id": entry.project_id,
        "kind": entry.kind,
        "author": entry.author,
        "body": entry.body,
        "validation": entry.validation,
        "created_at": entry.created_at
    })
}

/// Validate a proposal and describe the outcome as a stable wire shape.
///
/// `authority` is always `none`: the engine alone creates tasks and approvals.
fn validation_outcome(project_id: &str, proposal: &str) -> Value {
    match decomposition::validate_proposal(proposal) {
        Ok(plan) => {
            let foreign: Vec<Value> = plan
                .tasks()
                .iter()
                .filter(|task| task.contract().project_id != project_id)
                .map(|task| {
                    json!({
                        "code": "project_mismatch",
                        "task_key": task.contract().id,
                        "message": "task project does not match the conversation project"
                    })
                })
                .collect();
            if !foreign.is_empty() {
                return invalid(foreign);
            }
            json!({
                "status": "valid",
                "authority": "none",
                "objective": plan.objective(),
                "tasks": plan.tasks().iter().map(|task| json!({
                    "id": task.contract().id,
                    "title": task.title(),
                    "dependencies": task.contract().dependencies,
                    "contract": task.contract(),
                })).collect::<Vec<_>>()
            })
        }
        Err(error) => invalid(decomposition_errors(&error)),
    }
}

fn invalid(errors: Vec<Value>) -> Value {
    json!({"status": "invalid", "authority": "none", "errors": errors})
}

fn decomposition_errors(error: &DecompositionError) -> Vec<Value> {
    let one = |code: &str, task_key: Option<&str>, message: String| json!({"code": code, "task_key": task_key.map(bounded), "message": bounded(&message)});
    match error {
        DecompositionError::Json(source) => {
            vec![one("invalid_json", None, source.to_string())]
        }
        DecompositionError::EmptyTasks => vec![one("empty_tasks", None, error.to_string())],
        DecompositionError::DuplicateKey(key) => {
            vec![one("duplicate_key", Some(key), error.to_string())]
        }
        DecompositionError::UnknownDependency { task_key, .. } => {
            vec![one("unknown_dependency", Some(task_key), error.to_string())]
        }
        DecompositionError::InvalidContracts { failures } => failures
            .iter()
            .map(|failure| {
                one(
                    "invalid_contract",
                    Some(&failure.key),
                    failure.error.to_string(),
                )
            })
            .collect(),
        DecompositionError::DependencyCycle { .. } => {
            vec![one("dependency_cycle", None, error.to_string())]
        }
        DecompositionError::Scheduler(_) => vec![one("scheduler", None, error.to_string())],
    }
}

fn bounded(text: &str) -> String {
    text.chars().take(MAX_ERROR_CHARS).collect()
}
