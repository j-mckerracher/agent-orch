//! SQLite persistence for Workflows (DPES-940, migration 0160):
//! incremental Capture Lessons checkpoints and Lessons Audit batches.

use crate::{MemoryEntry, MemoryWriter, SqliteStore, StoreError};

/// One scope's last incremental Capture Lessons sweep checkpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LessonCheckpoint {
    pub scope: String,
    pub last_swept_at_ms: u64,
    pub last_turn_id: Option<String>,
    pub pending_turn_id: Option<String>,
    pub pending_swept_at_ms: Option<u64>,
}

/// One stored Lessons Audit batch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LessonAuditBatchRecord {
    pub id: String,
    pub state: String,
    pub created_at_ms: u64,
    pub applied_at_ms: Option<u64>,
    pub items_json: String,
    pub results_json: Option<String>,
}

fn ms(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

fn db_ms(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn parse_writer(value: &str) -> MemoryWriter {
    if value == "orchestrator" {
        MemoryWriter::Orchestrator
    } else {
        MemoryWriter::User
    }
}

type CheckpointRow = (String, i64, Option<String>, Option<String>, Option<i64>);
type LearningRow = (String, String, String, String, i64, i64);
type BatchRow = (String, String, i64, Option<i64>, String, Option<String>);

fn batch_from_row(row: BatchRow) -> LessonAuditBatchRecord {
    let (id, state, created_at_ms, applied_at_ms, items_json, results_json) = row;
    LessonAuditBatchRecord {
        id,
        state,
        created_at_ms: ms(created_at_ms),
        applied_at_ms: applied_at_ms.map(ms),
        items_json,
        results_json,
    }
}

impl SqliteStore {
    /// Promotes completed pending Capture Lessons sweeps to durable checkpoints and clears
    /// failed or cancelled pending sweeps without advancing `last_swept_at_ms`.
    pub fn reconcile_lesson_checkpoints(&self) -> Result<Vec<LessonCheckpoint>, StoreError> {
        self.call(|pool| async move {
            let rows: Vec<CheckpointRow> = sqlx::query_as(
                "SELECT scope, last_swept_at_ms, last_turn_id, pending_turn_id, pending_swept_at_ms \
                 FROM workflow_lesson_checkpoints ORDER BY scope ASC",
            )
            .fetch_all(&pool)
            .await?;

            let mut out = Vec::with_capacity(rows.len());
            for (scope, last_swept_at_ms, last_turn_id, pending_turn_id, pending_swept_at_ms) in rows {
                let mut resolved_swept = last_swept_at_ms;
                let mut resolved_turn = last_turn_id;
                let mut resolved_pending_turn = pending_turn_id.clone();
                let mut resolved_pending_ms = pending_swept_at_ms;

                if let Some(pending_id) = &pending_turn_id {
                    let state: Option<String> = sqlx::query_scalar(
                        "SELECT state FROM conversation_turns WHERE id = ?",
                    )
                    .bind(pending_id)
                    .fetch_optional(&pool)
                    .await?;
                    match state.as_deref() {
                        Some("completed") => {
                            let promoted_ms = pending_swept_at_ms.unwrap_or(last_swept_at_ms);
                            sqlx::query(
                                "UPDATE workflow_lesson_checkpoints \
                                 SET last_swept_at_ms = ?, last_turn_id = ?, \
                                     pending_turn_id = NULL, pending_swept_at_ms = NULL \
                                 WHERE scope = ?",
                            )
                            .bind(promoted_ms)
                            .bind(pending_id)
                            .bind(&scope)
                            .execute(&pool)
                            .await?;
                            resolved_swept = promoted_ms;
                            resolved_turn = Some(pending_id.clone());
                            resolved_pending_turn = None;
                            resolved_pending_ms = None;
                        }
                        Some("running") => {}
                        _ => {
                            sqlx::query(
                                "UPDATE workflow_lesson_checkpoints \
                                 SET pending_turn_id = NULL, pending_swept_at_ms = NULL \
                                 WHERE scope = ?",
                            )
                            .bind(&scope)
                            .execute(&pool)
                            .await?;
                            resolved_pending_turn = None;
                            resolved_pending_ms = None;
                        }
                    }
                }

                out.push(LessonCheckpoint {
                    scope,
                    last_swept_at_ms: ms(resolved_swept),
                    last_turn_id: resolved_turn,
                    pending_turn_id: resolved_pending_turn,
                    pending_swept_at_ms: resolved_pending_ms.map(ms),
                });
            }
            Ok(out)
        })
    }

    /// Every recorded Capture Lessons checkpoint, ordered by scope.
    pub fn get_lesson_checkpoints(&self) -> Result<Vec<LessonCheckpoint>, StoreError> {
        self.call_read(|pool| async move {
            let rows: Vec<CheckpointRow> = sqlx::query_as(
                "SELECT scope, last_swept_at_ms, last_turn_id, pending_turn_id, pending_swept_at_ms \
                 FROM workflow_lesson_checkpoints ORDER BY scope ASC",
            )
            .fetch_all(&pool)
            .await?;
            Ok(rows
                .into_iter()
                .map(
                    |(scope, last_swept_at_ms, last_turn_id, pending_turn_id, pending_swept_at_ms)| {
                        LessonCheckpoint {
                            scope,
                            last_swept_at_ms: ms(last_swept_at_ms),
                            last_turn_id,
                            pending_turn_id,
                            pending_swept_at_ms: pending_swept_at_ms.map(ms),
                        }
                    },
                )
                .collect())
        })
    }

    /// Atomically claims `scope` for an in-flight Capture Lessons sweep inside one transaction.
    /// Returns `Ok(true)` if the claim succeeded and `Ok(false)` if another sweep is already
    /// pending for `scope`.
    pub fn claim_pending_lesson_sweep(
        &self,
        scope: &str,
        fallback_last_swept_at_ms: u64,
        pending_swept_at_ms: u64,
        pending_turn_id: &str,
    ) -> Result<bool, StoreError> {
        let scope = scope.to_owned();
        let pending_turn_id = pending_turn_id.to_owned();
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let existing: Option<(Option<String>,)> = sqlx::query_as(
                "SELECT pending_turn_id FROM workflow_lesson_checkpoints WHERE scope = ?",
            )
            .bind(&scope)
            .fetch_optional(&mut *transaction)
            .await?;
            match existing {
                Some((Some(_),)) => Ok(false),
                Some((None,)) => {
                    sqlx::query(
                        "UPDATE workflow_lesson_checkpoints \
                         SET pending_turn_id = ?, pending_swept_at_ms = ? \
                         WHERE scope = ? AND pending_turn_id IS NULL",
                    )
                    .bind(&pending_turn_id)
                    .bind(db_ms(pending_swept_at_ms))
                    .bind(&scope)
                    .execute(&mut *transaction)
                    .await?;
                    transaction.commit().await?;
                    Ok(true)
                }
                None => {
                    sqlx::query(
                        "INSERT INTO workflow_lesson_checkpoints \
                             (scope, last_swept_at_ms, last_turn_id, pending_turn_id, pending_swept_at_ms) \
                         VALUES (?, ?, NULL, ?, ?)",
                    )
                    .bind(&scope)
                    .bind(db_ms(fallback_last_swept_at_ms))
                    .bind(&pending_turn_id)
                    .bind(db_ms(pending_swept_at_ms))
                    .execute(&mut *transaction)
                    .await?;
                    transaction.commit().await?;
                    Ok(true)
                }
            }
        })
    }

    /// Updates a claimed pending sweep's turn id if the actual started turn id differs.
    pub fn finalize_pending_lesson_sweep(
        &self,
        scope: &str,
        claimed_turn_id: &str,
        started_turn_id: &str,
    ) -> Result<(), StoreError> {
        if claimed_turn_id == started_turn_id {
            return Ok(());
        }
        let scope = scope.to_owned();
        let claimed_turn_id = claimed_turn_id.to_owned();
        let started_turn_id = started_turn_id.to_owned();
        self.call(move |pool| async move {
            sqlx::query(
                "UPDATE workflow_lesson_checkpoints SET pending_turn_id = ? \
                 WHERE scope = ? AND pending_turn_id = ?",
            )
            .bind(&started_turn_id)
            .bind(&scope)
            .bind(&claimed_turn_id)
            .execute(&pool)
            .await?;
            Ok(())
        })
    }

    /// Releases a pending sweep claim if starting the capture turn failed.
    pub fn release_pending_lesson_sweep(
        &self,
        scope: &str,
        claimed_turn_id: &str,
    ) -> Result<(), StoreError> {
        let scope = scope.to_owned();
        let claimed_turn_id = claimed_turn_id.to_owned();
        self.call(move |pool| async move {
            sqlx::query(
                "UPDATE workflow_lesson_checkpoints \
                 SET pending_turn_id = NULL, pending_swept_at_ms = NULL \
                 WHERE scope = ? AND pending_turn_id = ?",
            )
            .bind(&scope)
            .bind(&claimed_turn_id)
            .execute(&pool)
            .await?;
            Ok(())
        })
    }

    /// Records an in-flight Capture Lessons turn without advancing `last_swept_at_ms` until
    /// the turn completes.
    pub fn record_pending_lesson_sweep(
        &self,
        scope: &str,
        fallback_last_swept_at_ms: u64,
        pending_swept_at_ms: u64,
        pending_turn_id: &str,
    ) -> Result<(), StoreError> {
        let scope = scope.to_owned();
        let pending_turn_id = pending_turn_id.to_owned();
        self.call(move |pool| async move {
            sqlx::query(
                "INSERT INTO workflow_lesson_checkpoints \
                     (scope, last_swept_at_ms, last_turn_id, pending_turn_id, pending_swept_at_ms) \
                 VALUES (?, ?, NULL, ?, ?) \
                 ON CONFLICT(scope) DO UPDATE SET \
                     pending_turn_id = excluded.pending_turn_id, \
                     pending_swept_at_ms = excluded.pending_swept_at_ms",
            )
            .bind(&scope)
            .bind(db_ms(fallback_last_swept_at_ms))
            .bind(&pending_turn_id)
            .bind(db_ms(pending_swept_at_ms))
            .execute(&pool)
            .await?;
            Ok(())
        })
    }

    /// Inserts or updates a scope's durable Capture Lessons checkpoint directly.
    pub fn upsert_lesson_checkpoint(
        &self,
        scope: &str,
        swept_at_ms: u64,
        turn_id: Option<&str>,
    ) -> Result<(), StoreError> {
        let scope = scope.to_owned();
        let turn_id = turn_id.map(str::to_owned);
        self.call(move |pool| async move {
            sqlx::query(
                "INSERT INTO workflow_lesson_checkpoints \
                     (scope, last_swept_at_ms, last_turn_id, pending_turn_id, pending_swept_at_ms) \
                 VALUES (?, ?, ?, NULL, NULL) \
                 ON CONFLICT(scope) DO UPDATE SET \
                     last_swept_at_ms = excluded.last_swept_at_ms, \
                     last_turn_id = excluded.last_turn_id, \
                     pending_turn_id = NULL, \
                     pending_swept_at_ms = NULL",
            )
            .bind(&scope)
            .bind(db_ms(swept_at_ms))
            .bind(turn_id.as_deref())
            .execute(&pool)
            .await?;
            Ok(())
        })
    }

    /// Returns whether `scope` (`"global"` or `"workstream:<id>"`) has non-workflow conversation
    /// or task activity at or after `since_ms`. Runs on the concurrent reader pool.
    pub fn scope_has_activity_since(
        &self,
        scope: &str,
        since_ms: u64,
    ) -> Result<bool, StoreError> {
        let scope = scope.to_owned();
        // `CURRENT_TIMESTAMP` is whole-second UTC; rounding down avoids dropping events
        // recorded later in the same second as the prior checkpoint.
        let since_secs = db_ms(since_ms / 1000);
        self.call_read(move |pool| async move {
            let count: i64 = if scope == "global" {
                sqlx::query_scalar(
                    "SELECT ( \
                        SELECT COUNT(1) FROM conversation_turns t \
                        JOIN conversations c ON c.id = t.conversation_id \
                        WHERE c.target_kind = 'global' \
                          AND t.updated_at >= datetime(?, 'unixepoch') \
                          AND NOT EXISTS ( \
                              SELECT 1 FROM conversation_entries ce \
                              WHERE ce.turn_id = t.id \
                                AND ce.kind = 'user_message' \
                                AND ce.body LIKE 'Workflow: Capture lessons%' \
                          ) \
                     ) + ( \
                        SELECT COUNT(1) FROM events e \
                        WHERE e.created_at >= datetime(?, 'unixepoch') \
                          AND NOT EXISTS (SELECT 1 FROM workstream_tasks wt WHERE wt.task_id = e.task_id) \
                     )",
                )
                .bind(since_secs)
                .bind(since_secs)
                .fetch_one(&pool)
                .await?
            } else if let Some(workstream_id) = scope.strip_prefix("workstream:") {
                sqlx::query_scalar(
                    "SELECT ( \
                        SELECT COUNT(1) FROM conversation_turns t \
                        JOIN conversations c ON c.id = t.conversation_id \
                        WHERE c.target_kind = 'workstream' AND c.workstream_id = ? \
                          AND t.updated_at >= datetime(?, 'unixepoch') \
                          AND NOT EXISTS ( \
                              SELECT 1 FROM conversation_entries ce \
                              WHERE ce.turn_id = t.id \
                                AND ce.kind = 'user_message' \
                                AND ce.body LIKE 'Workflow: Capture lessons%' \
                          ) \
                     ) + ( \
                        SELECT COUNT(1) FROM events e \
                        JOIN workstream_tasks wt ON wt.task_id = e.task_id \
                        WHERE wt.workstream_id = ? \
                          AND e.created_at >= datetime(?, 'unixepoch') \
                     ) + ( \
                        SELECT COUNT(1) FROM workstream_tasks wt \
                        WHERE wt.workstream_id = ? \
                          AND wt.linked_at >= datetime(?, 'unixepoch') \
                     )",
                )
                .bind(workstream_id)
                .bind(since_secs)
                .bind(workstream_id)
                .bind(since_secs)
                .bind(workstream_id)
                .bind(since_secs)
                .fetch_one(&pool)
                .await?
            } else {
                0
            };
            Ok(count > 0)
        })
    }

    /// Saved learnings across all scopes, oldest-confirmed first and bounded by `limit` so
    /// fleet-wide audit batches cannot exceed the IPC frame budget.
    pub fn list_all_learnings(&self, limit: usize) -> Result<Vec<(String, MemoryEntry)>, StoreError> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.call_read(move |pool| async move {
            let rows: Vec<LearningRow> = sqlx::query_as(
                "SELECT scope, key, text, written_by, created_at_ms, confirmed_at_ms \
                 FROM memory_entries WHERE kind = 'learning' \
                 ORDER BY confirmed_at_ms ASC, scope ASC, key ASC \
                 LIMIT ?",
            )
            .bind(limit)
            .fetch_all(&pool)
            .await?;
            Ok(rows
                .into_iter()
                .map(
                    |(scope, key, text, written_by, created_at_ms, confirmed_at_ms)| {
                        (
                            scope,
                            MemoryEntry {
                                key,
                                text,
                                written_by: parse_writer(&written_by),
                                created_at_ms: ms(created_at_ms),
                                confirmed_at_ms: ms(confirmed_at_ms),
                            },
                        )
                    },
                )
                .collect())
        })
    }

    /// Dismisses any prior `'pending'` Lessons Audit batch and inserts the new `'pending'` batch.
    pub fn create_lesson_audit_batch(
        &self,
        id: &str,
        created_at_ms: u64,
        items_json: &str,
    ) -> Result<LessonAuditBatchRecord, StoreError> {
        let id = id.to_owned();
        let items_json = items_json.to_owned();
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            sqlx::query(
                "UPDATE workflow_lesson_audit_batches SET state = 'dismissed' \
                 WHERE state = 'pending'",
            )
            .execute(&mut *transaction)
            .await?;
            sqlx::query(
                "INSERT INTO workflow_lesson_audit_batches \
                 (id, state, created_at_ms, applied_at_ms, items_json, results_json) \
                 VALUES (?, 'pending', ?, NULL, ?, NULL)",
            )
            .bind(&id)
            .bind(db_ms(created_at_ms))
            .bind(&items_json)
            .execute(&mut *transaction)
            .await?;
            transaction.commit().await?;
            Ok(LessonAuditBatchRecord {
                id,
                state: "pending".to_owned(),
                created_at_ms,
                applied_at_ms: None,
                items_json,
                results_json: None,
            })
        })
    }

    /// The current `'pending'` Lessons Audit batch, if one exists.
    pub fn pending_lesson_audit_batch(&self) -> Result<Option<LessonAuditBatchRecord>, StoreError> {
        self.call(|pool| async move {
            let row: Option<BatchRow> = sqlx::query_as(
                "SELECT id, state, created_at_ms, applied_at_ms, items_json, results_json \
                 FROM workflow_lesson_audit_batches \
                 WHERE state = 'pending' \
                 ORDER BY created_at_ms DESC LIMIT 1",
            )
            .fetch_optional(&pool)
            .await?;
            Ok(row.map(batch_from_row))
        })
    }

    /// Marks a `'pending'` batch `'applied'` with its results JSON. Returns `false` if the batch
    /// does not exist or is no longer `'pending'`.
    pub fn complete_lesson_audit_batch(
        &self,
        batch_id: &str,
        applied_at_ms: u64,
        results_json: &str,
    ) -> Result<bool, StoreError> {
        let batch_id = batch_id.to_owned();
        let results_json = results_json.to_owned();
        self.call(move |pool| async move {
            let outcome = sqlx::query(
                "UPDATE workflow_lesson_audit_batches \
                 SET state = 'applied', applied_at_ms = ?, results_json = ? \
                 WHERE id = ? AND state = 'pending'",
            )
            .bind(db_ms(applied_at_ms))
            .bind(&results_json)
            .bind(&batch_id)
            .execute(&pool)
            .await?;
            Ok(outcome.rows_affected() > 0)
        })
    }
}
