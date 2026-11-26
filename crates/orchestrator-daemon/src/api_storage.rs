//! The storage report and the retention cleanup (DPES-1220): `storage.usage`,
//! `storage.usage.refresh`, `storage.preview` and `storage.cleanup`. All four share the `settings`
//! capability, and only `storage.cleanup` is user-only (`approver.rs`).
//!
//! * `storage.usage` answers the kept report, and measures again once the report is older than
//!   [`USAGE_TTL_MS`] or when none is kept. `storage.usage.refresh` always measures.
//! * `storage.preview` takes `{retention}`, the settings to preview under, and writes nothing.
//! * `storage.cleanup` runs a pass now under the stored settings. It drops the kept report, so the
//!   next read measures again.
//!
//! Measuring walks every project's worktree pool and the task status folders, so the first read of
//! a large install takes a while. A folder that cannot be read counts as zero, and the report says
//! what it measured.

use std::sync::{MutexGuard, PoisonError};

use orchestrator_core::retention::{RetentionSettings, StoragePreviewItem, StorageUsageReport};
use orchestrator_store::WorktreeBytes;

use super::*;

/// How long a measured report is served before `storage.usage` measures again.
const USAGE_TTL_MS: u64 = 5 * 60 * 1000;
const MIB: u64 = 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PreviewParams {
    retention: RetentionSettings,
}

impl DaemonApi {
    pub(super) fn storage_usage(&self, params: Value) -> Result<Value, RpcError> {
        require_empty_params(&params)?;
        let now = self.retention.now_ms();
        let mut kept = self.usage_guard();
        if let Some(report) = kept
            .as_ref()
            .filter(|report| now.saturating_sub(report.measured_at_ms) < USAGE_TTL_MS)
        {
            return wire(report);
        }
        let report = self.measure_storage(now)?;
        let value = wire(&report)?;
        *kept = Some(report);
        Ok(value)
    }

    pub(super) fn storage_usage_refresh(&self, params: Value) -> Result<Value, RpcError> {
        require_empty_params(&params)?;
        let report = self.measure_storage(self.retention.now_ms())?;
        let value = wire(&report)?;
        *self.usage_guard() = Some(report);
        Ok(value)
    }

    pub(super) fn storage_preview(&self, params: Value) -> Result<Value, RpcError> {
        let retention = parse_params::<PreviewParams>(params)?.retention;
        retention.validate().map_err(|_| RpcError::InvalidParams)?;
        let now = self.retention.now_ms();
        let active = self
            .retention
            .active_sessions()
            .map_err(|cause| internal("retention", &cause))?;
        let mut report = self
            .store
            .preview_retention(&retention, now, &active)
            .map_err(map_store_error)?;
        let tasks = report
            .items
            .iter()
            .find(|item| item.kind == "tasks")
            .map_or(0, |item| item.rows_to_remove);
        let (slots, slot_bytes) = self
            .retention
            .preview_worktrees(&retention, now)
            .map_err(|cause| internal("retention", &cause))?;
        let status_bytes = self
            .retention
            .estimate_task_status(tasks)
            .map_err(|cause| internal("retention", &cause))?;
        report.items.push(preview_item(
            "worktrees",
            "Worktrees",
            slots,
            slot_bytes,
            worktree_summary(slots, slot_bytes),
        ));
        report.items.push(preview_item(
            "task_status",
            "Task status files",
            tasks,
            status_bytes,
            status_summary(tasks, status_bytes),
        ));
        report.total_estimated_bytes = report.items.iter().map(|item| item.estimated_bytes).sum();
        wire(&report)
    }

    pub(super) fn storage_cleanup(&self, params: Value) -> Result<Value, RpcError> {
        require_empty_params(&params)?;
        let result = self.retention.run_pass_now(self.retention.now_ms());
        // Whatever the pass did, the kept report no longer describes the storage.
        *self.usage_guard() = None;
        let report = result.map_err(|cause| internal("retention", &cause))?;
        wire(&report)
    }

    fn usage_guard(&self) -> MutexGuard<'_, Option<StorageUsageReport>> {
        self.usage_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Measures the storage at `now_ms`: the database through the store, each project's worktree
    /// pool through treehouse, and the task status folders.
    fn measure_storage(&self, now_ms: u64) -> Result<StorageUsageReport, RpcError> {
        let projects = self.store.list_projects().map_err(map_store_error)?;
        let worktrees: Vec<WorktreeBytes> = projects
            .iter()
            .filter(|project| !project.is_in_place())
            .map(|project| {
                self.retention
                    .pool_bytes(&project.id, Path::new(&project.root_path))
            })
            .collect();
        let mut report = self
            .store
            .storage_usage(now_ms, &worktrees)
            .map_err(map_store_error)?;
        report.task_status_bytes = self.retention.task_status_bytes();
        Ok(report)
    }
}

fn wire<T: serde::Serialize>(report: &T) -> Result<Value, RpcError> {
    serde_json::to_value(report).map_err(|_| RpcError::Internal)
}

fn preview_item(
    kind: &str,
    label: &str,
    rows: u64,
    bytes: u64,
    summary: String,
) -> StoragePreviewItem {
    StoragePreviewItem {
        kind: kind.to_owned(),
        label: label.to_owned(),
        rows_to_remove: rows,
        estimated_bytes: bytes,
        summary,
    }
}

fn worktree_summary(slots: u64, bytes: u64) -> String {
    if slots == 0 {
        "No worktree has been idle long enough to clean.".to_owned()
    } else {
        format!(
            "This removes about {} from {slots} idle worktrees.",
            human_size(bytes)
        )
    }
}

fn status_summary(tasks: u64, bytes: u64) -> String {
    if tasks == 0 {
        "No finished task is due for pruning.".to_owned()
    } else {
        format!(
            "This removes the status files of {tasks} finished tasks, about {} in all.",
            human_size(bytes)
        )
    }
}

/// A size as the user reads it: KB under a megabyte, MB above.
fn human_size(bytes: u64) -> String {
    if bytes < MIB {
        format!("{} KB", bytes.div_ceil(1024))
    } else {
        format!("{:.1} MB", bytes as f64 / MIB as f64)
    }
}
