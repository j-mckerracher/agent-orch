//! Test fixtures for the repository coordinators that migration 0142 retired.
//!
//! Compiled only with the `legacy-coordinator-fixtures` feature, which no shipped build enables.
//! Tests that exercise the repository-coordinator code until it is deleted (DPES-1108, task E4)
//! seed a coordinator with `restore_coordinator` or route work to a project target. Migration 0142
//! freezes both. [`SqliteStore::thaw_repository_coordination`] puts the guards back as they stood
//! before it, on that test's own database, so those tests keep running unchanged.

use crate::{SqliteStore, StoreError};

/// Drops the 0142 freeze and recreates the 0103 guard that 0142 removed.
const THAW: &str = "
DROP TRIGGER IF EXISTS coordinator_scopes_frozen_insert;
DROP TRIGGER IF EXISTS coordinator_scopes_frozen_update;
DROP TRIGGER IF EXISTS coordinator_scopes_frozen_delete;
DROP TRIGGER IF EXISTS conversations_no_new_project;
DROP TRIGGER IF EXISTS routed_requests_no_project_target;
DROP TRIGGER IF EXISTS coordinator_reports_no_project_target;
DROP TRIGGER IF EXISTS tasks_no_new_project_owner;
DROP TRIGGER IF EXISTS coordinator_scopes_retire_only_idle;
CREATE TRIGGER coordinator_scopes_retire_only_idle
BEFORE UPDATE OF removed ON coordinator_scopes
WHEN NEW.removed = 1 AND OLD.removed = 0 AND (
    EXISTS (SELECT 1 FROM tasks t
        WHERE t.coordinator_project_id = NEW.project_id
          AND NOT EXISTS (SELECT 1 FROM workstream_tasks wt WHERE wt.task_id = t.id)
          AND t.state IN ('\"Created\"', '\"Queued\"', '\"Running\"', '\"Waiting\"', '\"Verifying\"'))
    OR EXISTS (SELECT 1 FROM routed_requests r
        WHERE r.target_kind = 'project' AND r.target_id = NEW.project_id
          AND NOT EXISTS (SELECT 1 FROM coordinator_reports c
              WHERE c.request_id = r.id AND c.verb = 'answer')))
BEGIN
    SELECT RAISE(ABORT, 'a coordinator with open work cannot be removed');
END;
";

impl SqliteStore {
    /// Lets a test create repository coordinators again. Never call it outside a test.
    pub fn thaw_repository_coordination(&self) -> Result<(), StoreError> {
        self.call(|pool| async move {
            sqlx::raw_sql(THAW).execute(&pool).await?;
            Ok(())
        })
    }
}
