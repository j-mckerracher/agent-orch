//! SQLite persistence and queries used during reconciliation.
//!
//! Process identity is stored separately from the core session lifecycle.
//! Workspace paths remain opaque; CLI recovery consumes these persisted
//! snapshots without treating them as task outcomes.
//!
//! Updated: 2026-11-08T08:14:55+00:00.

use orchestrator_core::contract::ModelSelection;
use orchestrator_core::identity::{ProcessIdentity, ProcessPlatform};
use orchestrator_core::records::Workspace;
use sqlx::{sqlite::SqliteRow, Row};

use crate::{SqliteStore, StoreError};

impl SqliteStore {
    /// Lists every persisted workspace in stable task and insertion order (`rowid`).
    pub fn list_workspaces(&self) -> Result<Vec<Workspace>, StoreError> {
        self.call_read(|pool| async move {
            let rows = sqlx::query(
                "SELECT id, task_id, path, branch, base_commit FROM workspaces \
                 ORDER BY task_id, rowid",
            )
            .fetch_all(&pool)
            .await?;
            rows.into_iter()
                .map(|row| {
                    Ok(Workspace {
                        id: row.try_get("id")?,
                        task_id: row.try_get("task_id")?,
                        path: row.try_get("path")?,
                        branch: row.try_get("branch")?,
                        base_commit: row.try_get("base_commit")?,
                    })
                })
                .collect()
        })
    }

    /// Records the model and effort a session launched with (DPES-1106). `None` is the adapter's own
    /// default. The session must belong to the task.
    pub fn record_session_launch(
        &self,
        task_id: &str,
        session_id: &str,
        selection: &ModelSelection,
    ) -> Result<(), StoreError> {
        let task_id = task_id.to_owned();
        let session_id = session_id.to_owned();
        let model = selection.model.clone();
        let effort = selection.effort.clone();
        self.call(move |pool| async move {
            sqlx::query(
                "UPDATE sessions SET launch_model = ?, launch_effort = ? WHERE task_id = ? AND id = ?",
            )
            .bind(model)
            .bind(effort)
            .bind(&task_id)
            .bind(&session_id)
            .execute(&pool)
            .await?;
            Ok(())
        })
    }

    /// The launch selection of each session of a task, by session id (DPES-1106). A session with no
    /// recorded selection ran the adapter's own default.
    pub fn session_launches(
        &self,
        task_id: &str,
    ) -> Result<Vec<(String, ModelSelection)>, StoreError> {
        let task_id = task_id.to_owned();
        self.call_read(move |pool| async move {
            let rows: Vec<(String, Option<String>, Option<String>)> = sqlx::query_as(
                "SELECT id, launch_model, launch_effort FROM sessions WHERE task_id = ?",
            )
            .bind(&task_id)
            .fetch_all(&pool)
            .await?;
            Ok(rows
                .into_iter()
                .map(|(id, model, effort)| (id, ModelSelection { model, effort }))
                .collect())
        })
    }

    /// Records a launch-time identity for an existing session.
    ///
    /// Unknown sessions fail with `StoreError::NoSession`. Repeating the same
    /// identity is a no-op; conflicting identities fail and never overwrite.
    pub fn record_session_identity(
        &self,
        task_id: &str,
        session_id: &str,
        identity: &ProcessIdentity,
    ) -> Result<(), StoreError> {
        self.record_session_identity_with_marker(task_id, session_id, identity, None)
    }

    /// Records a launch-time identity together with the run marker its processes
    /// carry. The marker is part of the recorded identity, so a repeat must match
    /// both and a conflict fails without overwriting.
    pub fn record_session_identity_with_marker(
        &self,
        task_id: &str,
        session_id: &str,
        identity: &ProcessIdentity,
        run_marker: Option<&str>,
    ) -> Result<(), StoreError> {
        let task_id = task_id.to_owned();
        let session_id = session_id.to_owned();
        let identity = *identity;
        let run_marker = run_marker.map(str::to_owned);
        if identity.pid == 0 || identity.process_group == Some(0) {
            return Err(invalid_identity("PID and process group must be nonzero"));
        }
        let start_time_micros = identity
            .start_time_micros
            .map(i64::try_from)
            .transpose()
            .map_err(|_| invalid_identity("start time exceeds SQLite integer range"))?;
        let platform = identity.platform.tag().to_owned();
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let session_exists = sqlx::query_scalar::<_, i64>(
                "SELECT EXISTS (SELECT 1 FROM sessions WHERE task_id = ? AND id = ?)",
            )
            .bind(&task_id)
            .bind(&session_id)
            .fetch_one(&mut *transaction)
            .await?;
            if session_exists == 0 {
                return Err(StoreError::NoSession {
                    task_id,
                    session_id,
                });
            }

            let existing = sqlx::query(
                "SELECT pid, process_group, start_time_micros, platform, run_marker \
                 FROM session_process_identities WHERE task_id = ? AND session_id = ?",
            )
            .bind(&task_id)
            .bind(&session_id)
            .fetch_optional(&mut *transaction)
            .await?;
            if let Some(row) = existing {
                let stored_marker: Option<String> = row.try_get("run_marker")?;
                if decode_identity(row)? == identity && stored_marker == run_marker {
                    transaction.commit().await?;
                    return Ok(());
                }
                return Err(invalid_identity("session identity already recorded"));
            }

            sqlx::query(
                "INSERT INTO session_process_identities \
                 (task_id, session_id, pid, process_group, start_time_micros, platform, run_marker) \
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&task_id)
            .bind(&session_id)
            .bind(i64::from(identity.pid))
            .bind(identity.process_group.map(i64::from))
            .bind(start_time_micros)
            .bind(platform)
            .bind(run_marker)
            .execute(&mut *transaction)
            .await?;
            transaction.commit().await?;
            Ok(())
        })
    }

    /// Loads a session identity. Returns `None` when no identity was recorded.
    pub fn session_identity(
        &self,
        task_id: &str,
        session_id: &str,
    ) -> Result<Option<ProcessIdentity>, StoreError> {
        Ok(self
            .session_process(task_id, session_id)?
            .map(|(identity, _)| identity))
    }

    /// Loads a session identity with its run marker. The marker is `None` for an
    /// identity recorded before markers existed.
    pub fn session_process(
        &self,
        task_id: &str,
        session_id: &str,
    ) -> Result<Option<(ProcessIdentity, Option<String>)>, StoreError> {
        let task_id = task_id.to_owned();
        let session_id = session_id.to_owned();
        self.call(move |pool| async move {
            let row = sqlx::query(
                "SELECT pid, process_group, start_time_micros, platform, run_marker \
                 FROM session_process_identities WHERE task_id = ? AND session_id = ?",
            )
            .bind(task_id)
            .bind(session_id)
            .fetch_optional(&pool)
            .await?;
            row.map(|row| -> Result<_, StoreError> {
                let run_marker: Option<String> = row.try_get("run_marker")?;
                Ok((decode_identity(row)?, run_marker))
            })
            .transpose()
        })
    }

    /// Records the run marker of a verification about to start for `task_id`. A later record replaces it.
    pub fn record_verification_marker(
        &self,
        task_id: &str,
        run_marker: &str,
    ) -> Result<(), StoreError> {
        let task_id = task_id.to_owned();
        let run_marker = run_marker.to_owned();
        self.call(move |pool| async move {
            sqlx::query(
                "INSERT OR REPLACE INTO verification_run_markers (task_id, run_marker) VALUES (?, ?)",
            )
            .bind(task_id)
            .bind(run_marker)
            .execute(&pool)
            .await?;
            Ok(())
        })
    }

    /// Clears the marker of `task_id`'s verification once its processes are swept.
    pub fn clear_verification_marker(&self, task_id: &str) -> Result<(), StoreError> {
        let task_id = task_id.to_owned();
        self.call(move |pool| async move {
            sqlx::query("DELETE FROM verification_run_markers WHERE task_id = ?")
                .bind(task_id)
                .execute(&pool)
                .await?;
            Ok(())
        })
    }

    /// Returns and clears every verification marker. Called once at startup, before any verification
    /// of this process exists: the markers belong to runs that a stopped daemon left in flight.
    pub fn take_verification_run_markers(&self) -> Result<Vec<String>, StoreError> {
        self.call(|pool| async move {
            let mut transaction = pool.begin().await?;
            let markers = sqlx::query_scalar::<_, String>(
                "SELECT run_marker FROM verification_run_markers ORDER BY task_id",
            )
            .fetch_all(&mut *transaction)
            .await?;
            sqlx::query("DELETE FROM verification_run_markers")
                .execute(&mut *transaction)
                .await?;
            transaction.commit().await?;
            Ok(markers)
        })
    }
}

fn decode_identity(row: SqliteRow) -> Result<ProcessIdentity, StoreError> {
    let pid: i64 = row.try_get("pid")?;
    let process_group: Option<i64> = row.try_get("process_group")?;
    let start_time_micros: Option<i64> = row.try_get("start_time_micros")?;
    let platform: String = row.try_get("platform")?;
    let platform = ProcessPlatform::from_tag(&platform)
        .ok_or_else(|| invalid_identity("invalid stored platform tag"))?;
    let pid = u32::try_from(pid).map_err(|_| invalid_identity("invalid stored PID"))?;
    let process_group = process_group
        .map(|group| u32::try_from(group).map_err(|_| invalid_identity("invalid process group")))
        .transpose()?;
    if pid == 0 || process_group == Some(0) {
        return Err(invalid_identity(
            "stored PID and process group must be nonzero",
        ));
    }
    Ok(ProcessIdentity {
        pid,
        process_group,
        start_time_micros: start_time_micros
            .map(|time| {
                u64::try_from(time).map_err(|_| invalid_identity("invalid process start time"))
            })
            .transpose()?,
        platform,
    })
}
fn invalid_identity(message: &str) -> StoreError {
    StoreError::Database(sqlx::Error::Protocol(message.to_owned()))
}
