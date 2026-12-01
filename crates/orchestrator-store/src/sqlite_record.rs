//! Decisions, session handoffs and worktree slots (DPES-1220, migrations 0086 and 0087).
//!
//! A decision is what the orchestrator chose and why. It is written once; only its task link may
//! change, and only to be dropped when retention prunes the task. A handoff is what a session
//! leaves for the next one to pick up, and never changes. A worktree slot is one checkout a
//! project's tasks run in, with the time it was last used and whether its dependency directories
//! were removed. The store only records these: the git layer measures and removes the directories
//! and records each removal here.

use orchestrator_core::retention::DAY_MS;
use sqlx::sqlite::SqliteRow;
use sqlx::Row;

use crate::sqlite_settings::read_settings;
use crate::{SqliteStore, StoreError};

/// One decision the orchestrator made, as stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecisionRecord {
    pub id: String,
    /// `global`, `workstream` or `project`.
    pub scope_kind: String,
    pub scope_id: Option<String>,
    /// The task the decision is about, while it is not pruned.
    pub task_id: Option<String>,
    pub workstream_id: Option<String>,
    pub actor: String,
    pub decision: String,
    pub reason: Option<String>,
    pub created_at_ms: u64,
}

/// What a session left for the next one to pick up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionHandoff {
    pub id: String,
    /// `global`, `workstream` or `project`.
    pub scope_kind: String,
    pub scope_id: Option<String>,
    pub agent: String,
    pub model: Option<String>,
    pub reason: String,
    pub summary: String,
    pub created_at_ms: u64,
}

/// One worktree slot of a project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreeSlot {
    pub slot_path: String,
    pub project_id: String,
    pub last_used_at_ms: u64,
    /// When its dependency directories were removed. `None` while they are there.
    pub deps_cleaned_at_ms: Option<u64>,
    /// When it went back to the pool. `None` while a task holds it.
    pub released_at_ms: Option<u64>,
}

/// The slots the git layer may clean. A slot is listed once it is back in the pool and has been
/// idle for longer than its setting. `deps` lists the slots whose dependency directories may go
/// first, which the idle setting for dependencies decides.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorktreeCleanupCandidates {
    pub slots: Vec<String>,
    pub deps: Vec<String>,
}

pub(crate) fn ms(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

pub(crate) fn db_ms(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

/// The instant `days` before `now_ms`, or `None` when the setting is off.
pub(crate) fn idle_cutoff(now_ms: u64, days: Option<u32>) -> Option<i64> {
    days.map(|days| db_ms(now_ms.saturating_sub(u64::from(days) * DAY_MS)))
}

fn decision_from_row(row: &SqliteRow) -> Result<DecisionRecord, StoreError> {
    Ok(DecisionRecord {
        id: row.try_get("id")?,
        scope_kind: row.try_get("scope_kind")?,
        scope_id: row.try_get("scope_id")?,
        task_id: row.try_get("task_id")?,
        workstream_id: row.try_get("workstream_id")?,
        actor: row.try_get("actor")?,
        decision: row.try_get("decision")?,
        reason: row.try_get("reason")?,
        created_at_ms: ms(row.try_get::<i64, _>("created_at_ms")?),
    })
}

fn handoff_from_row(row: &SqliteRow) -> Result<SessionHandoff, StoreError> {
    Ok(SessionHandoff {
        id: row.try_get("id")?,
        scope_kind: row.try_get("scope_kind")?,
        scope_id: row.try_get("scope_id")?,
        agent: row.try_get("agent")?,
        model: row.try_get("model")?,
        reason: row.try_get("reason")?,
        summary: row.try_get("summary")?,
        created_at_ms: ms(row.try_get::<i64, _>("created_at_ms")?),
    })
}

fn slot_from_row(row: &SqliteRow) -> Result<WorktreeSlot, StoreError> {
    Ok(WorktreeSlot {
        slot_path: row.try_get("slot_path")?,
        project_id: row.try_get("project_id")?,
        last_used_at_ms: ms(row.try_get::<i64, _>("last_used_at_ms")?),
        deps_cleaned_at_ms: row.try_get::<Option<i64>, _>("deps_cleaned_at_ms")?.map(ms),
        released_at_ms: row.try_get::<Option<i64>, _>("released_at_ms")?.map(ms),
    })
}

/// Writes one decision row on an open connection, so a caller can make it part of its own transaction.
pub(crate) async fn insert_decision(
    connection: &mut sqlx::SqliteConnection,
    record: &DecisionRecord,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO decision_log \
         (id, scope_kind, scope_id, task_id, workstream_id, actor, decision, reason, \
          created_at_ms) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&record.id)
    .bind(&record.scope_kind)
    .bind(&record.scope_id)
    .bind(&record.task_id)
    .bind(&record.workstream_id)
    .bind(&record.actor)
    .bind(&record.decision)
    .bind(&record.reason)
    .bind(db_ms(record.created_at_ms))
    .execute(&mut *connection)
    .await?;
    Ok(())
}

impl SqliteStore {
    /// Whether a decision with this id is recorded.
    pub fn decision_recorded(&self, id: &str) -> Result<bool, StoreError> {
        let id = id.to_owned();
        self.call(move |pool| async move {
            let found: Option<i64> = sqlx::query_scalar("SELECT 1 FROM decision_log WHERE id = ?")
                .bind(&id)
                .fetch_optional(&pool)
                .await?;
            Ok(found.is_some())
        })
    }

    /// Records one decision. The database refuses a second record with the same id.
    pub fn record_decision(&self, record: &DecisionRecord) -> Result<(), StoreError> {
        let record = record.clone();
        self.call(move |pool| async move {
            sqlx::query(
                "INSERT INTO decision_log \
                 (id, scope_kind, scope_id, task_id, workstream_id, actor, decision, reason, \
                  created_at_ms) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&record.id)
            .bind(&record.scope_kind)
            .bind(&record.scope_id)
            .bind(&record.task_id)
            .bind(&record.workstream_id)
            .bind(&record.actor)
            .bind(&record.decision)
            .bind(&record.reason)
            .bind(db_ms(record.created_at_ms))
            .execute(&pool)
            .await?;
            Ok(())
        })
    }

    /// Links an existing decision row whose `task_id` is `NULL` to the task created when its
    /// `task.propose` executed. No-op when the row does not exist or already has a task link.
    pub fn attach_decision_task(&self, decision_id: &str, task_id: &str) -> Result<(), StoreError> {
        let decision_id = decision_id.to_owned();
        let task_id = task_id.to_owned();
        self.call(move |pool| async move {
            sqlx::query("UPDATE decision_log SET task_id = ? WHERE id = ? AND task_id IS NULL")
                .bind(&task_id)
                .bind(&decision_id)
                .execute(&pool)
                .await?;
            Ok(())
        })
    }

    /// The newest `limit` decisions of one scope, newest first.
    pub fn recent_decisions(
        &self,
        scope_kind: &str,
        scope_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<DecisionRecord>, StoreError> {
        let scope_kind = scope_kind.to_owned();
        let scope_id = scope_id.map(str::to_owned);
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.call(move |pool| async move {
            let rows = sqlx::query(
                "SELECT id, scope_kind, scope_id, task_id, workstream_id, actor, decision, reason, \
                 created_at_ms FROM decision_log WHERE scope_kind = ? AND scope_id IS ? \
                 ORDER BY created_at_ms DESC, rowid DESC LIMIT ?",
            )
            .bind(&scope_kind)
            .bind(&scope_id)
            .bind(limit)
            .fetch_all(&pool)
            .await?;
            rows.iter().map(decision_from_row).collect()
        })
    }

    /// Records one session handoff. The database refuses a second record with the same id.
    pub fn record_session_handoff(&self, handoff: &SessionHandoff) -> Result<(), StoreError> {
        let handoff = handoff.clone();
        self.call(move |pool| async move {
            sqlx::query(
                "INSERT INTO session_handoffs \
                 (id, scope_kind, scope_id, agent, model, reason, summary, created_at_ms) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&handoff.id)
            .bind(&handoff.scope_kind)
            .bind(&handoff.scope_id)
            .bind(&handoff.agent)
            .bind(&handoff.model)
            .bind(&handoff.reason)
            .bind(&handoff.summary)
            .bind(db_ms(handoff.created_at_ms))
            .execute(&pool)
            .await?;
            Ok(())
        })
    }

    /// The newest handoff of one scope, if it has one.
    pub fn latest_session_handoff(
        &self,
        scope_kind: &str,
        scope_id: Option<&str>,
    ) -> Result<Option<SessionHandoff>, StoreError> {
        Ok(self
            .session_handoffs(scope_kind, scope_id)?
            .into_iter()
            .next())
    }

    /// Every handoff of one scope, newest first.
    pub fn session_handoffs(
        &self,
        scope_kind: &str,
        scope_id: Option<&str>,
    ) -> Result<Vec<SessionHandoff>, StoreError> {
        let scope_kind = scope_kind.to_owned();
        let scope_id = scope_id.map(str::to_owned);
        self.call(move |pool| async move {
            let rows = sqlx::query(
                "SELECT id, scope_kind, scope_id, agent, model, reason, summary, created_at_ms \
                 FROM session_handoffs WHERE scope_kind = ? AND scope_id IS ? \
                 ORDER BY created_at_ms DESC, rowid DESC",
            )
            .bind(&scope_kind)
            .bind(&scope_id)
            .fetch_all(&pool)
            .await?;
            rows.iter().map(handoff_from_row).collect()
        })
    }

    /// Records that a task is using `slot_path`: the slot is in use from `now_ms`, so it is no
    /// longer released and its dependency directories are due again.
    pub fn record_worktree_use(
        &self,
        slot_path: &str,
        project_id: &str,
        now_ms: u64,
    ) -> Result<(), StoreError> {
        let (slot_path, project_id) = (slot_path.to_owned(), project_id.to_owned());
        self.call(move |pool| async move {
            sqlx::query(
                "INSERT INTO worktree_slots (slot_path, project_id, last_used_at_ms) \
                 VALUES (?, ?, ?) ON CONFLICT(slot_path) DO UPDATE SET \
                 last_used_at_ms = excluded.last_used_at_ms, deps_cleaned_at_ms = NULL, \
                 released_at_ms = NULL",
            )
            .bind(&slot_path)
            .bind(&project_id)
            .bind(db_ms(now_ms))
            .execute(&pool)
            .await?;
            Ok(())
        })
    }

    /// Records that `slot_path` went back to the pool. False when the slot is unknown.
    pub fn mark_worktree_released(&self, slot_path: &str, now_ms: u64) -> Result<bool, StoreError> {
        let slot_path = slot_path.to_owned();
        self.call(move |pool| async move {
            let changed =
                sqlx::query("UPDATE worktree_slots SET released_at_ms = ? WHERE slot_path = ?")
                    .bind(db_ms(now_ms))
                    .bind(&slot_path)
                    .execute(&pool)
                    .await?
                    .rows_affected();
            Ok(changed > 0)
        })
    }

    /// Records that the git layer removed the dependency directories of `slot_path`. False when
    /// the slot is unknown.
    pub fn mark_worktree_deps_cleaned(
        &self,
        slot_path: &str,
        now_ms: u64,
    ) -> Result<bool, StoreError> {
        let slot_path = slot_path.to_owned();
        self.call(move |pool| async move {
            let changed =
                sqlx::query("UPDATE worktree_slots SET deps_cleaned_at_ms = ? WHERE slot_path = ?")
                    .bind(db_ms(now_ms))
                    .bind(&slot_path)
                    .execute(&pool)
                    .await?
                    .rows_affected();
            Ok(changed > 0)
        })
    }

    /// Forgets a slot the git layer removed. False when the slot is unknown.
    pub fn forget_worktree_slot(&self, slot_path: &str) -> Result<bool, StoreError> {
        let slot_path = slot_path.to_owned();
        self.call(move |pool| async move {
            let changed = sqlx::query("DELETE FROM worktree_slots WHERE slot_path = ?")
                .bind(&slot_path)
                .execute(&pool)
                .await?
                .rows_affected();
            Ok(changed > 0)
        })
    }

    /// The slots of one project, by path.
    pub fn worktree_slots(&self, project_id: &str) -> Result<Vec<WorktreeSlot>, StoreError> {
        let project_id = project_id.to_owned();
        self.call(move |pool| async move {
            let rows = sqlx::query(
                "SELECT slot_path, project_id, last_used_at_ms, deps_cleaned_at_ms, released_at_ms \
                 FROM worktree_slots WHERE project_id = ? ORDER BY slot_path",
            )
            .bind(&project_id)
            .fetch_all(&pool)
            .await?;
            rows.iter().map(slot_from_row).collect()
        })
    }

    /// The slots the git layer may clean at `now_ms`, under the current settings. A slot in use
    /// is never listed. Its dependency directories are listed once it has been back in the pool
    /// for the idle-dependencies setting, and the slot itself once for the idle-worktrees setting.
    pub fn worktree_cleanup_candidates(
        &self,
        now_ms: u64,
    ) -> Result<WorktreeCleanupCandidates, StoreError> {
        self.call(move |pool| async move {
            let mut connection = pool.acquire().await?;
            let settings = read_settings(&mut connection).await?.retention;
            let mut candidates = WorktreeCleanupCandidates::default();
            if let Some(cutoff) = idle_cutoff(now_ms, settings.idle_worktree_days) {
                candidates.slots = sqlx::query_scalar(
                    "SELECT slot_path FROM worktree_slots WHERE released_at_ms IS NOT NULL \
                     AND last_used_at_ms < ? ORDER BY slot_path",
                )
                .bind(cutoff)
                .fetch_all(&mut *connection)
                .await?;
            }
            if let Some(cutoff) = idle_cutoff(now_ms, settings.idle_deps_days) {
                candidates.deps = sqlx::query_scalar(
                    "SELECT slot_path FROM worktree_slots WHERE released_at_ms IS NOT NULL \
                     AND deps_cleaned_at_ms IS NULL AND last_used_at_ms < ? ORDER BY slot_path",
                )
                .bind(cutoff)
                .fetch_all(&mut *connection)
                .await?;
            }
            Ok(candidates)
        })
    }
}
