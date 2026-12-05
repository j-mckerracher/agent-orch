//! The workstream coordinator's conversation view: its scope sentence, open work, newest routed
//! requests and newest reports (DPES-1105, DPES-1108 phase 7).

use super::*;

/// Newest routed requests and reports a coordinator view lists.
const COORDINATOR_WIRE_ROWS: usize = 20;

impl DaemonApi {
    /// What a workstream coordinator's conversation view shows besides its log: its summary as
    /// scope sentence, open tasks, newest routed requests and newest reports on its parent channel.
    pub(super) fn workstream_coordinator_wire(
        &self,
        workstream_id: &str,
    ) -> Result<Value, RpcError> {
        let summary = self
            .store
            .get_workstream(workstream_id)
            .ok()
            .map(|ws| ws.summary)
            .filter(|s| !s.trim().is_empty());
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
            "scope_sentence": summary,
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
}
