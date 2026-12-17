//! Cloud-target tasks (DPES-882, DPES-1296): bounded counts and windowed reads over the rows whose effective
//! target is `cloud`, the start that records the cloud run id, the end of a cloud attempt that never
//! started, and the request uuid each submit replays. Each count and page is an index-backed
//! query (`tasks_by_effective_target_state`) that stops at its limit, so its work does not grow with
//! the number of tasks.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::Ordering;

use orchestrator_core::contract::CloudOverflowConsent;
use orchestrator_core::task::{AttemptState, AuditEvent, TaskEvent, TaskState};
use serde_json::json;

use crate::sqlite_events::append_durable_event;
use crate::sqlite_ops::{
    apply_task_event_with_fields_in, bump_task_version, decode, encode, load_record,
    update_attempt_state_in, validate_task_id,
};
use crate::sqlite_worker_status::{has_pending_decision_answer, WaitError};
use crate::{SqliteStore, StoreError, TaskRecord};

/// Cloud-target tasks in one state, stopped at `cap + 1`: the `LIMIT` bounds the index visits.
const COUNT_CLOUD_TASKS_SQL: &str = "SELECT COUNT(*) FROM (SELECT 1 FROM tasks \
     WHERE COALESCE(placement, json_extract(contract_json, '$.execution_target')) = 'cloud' AND state = ? \
     LIMIT ?)";
/// One keyset page of cloud-target tasks in one state, oldest rowid first.
const CLOUD_TASK_PAGE_SQL: &str = "SELECT rowid, id FROM tasks \
     WHERE COALESCE(placement, json_extract(contract_json, '$.execution_target')) = 'cloud' AND state = ? AND rowid > ? \
     ORDER BY rowid LIMIT ?";
/// The task's state with the request uuid and run id its request row holds, read in one statement so they agree.
const CLOUD_SUBMIT_SNAPSHOT_SQL: &str =
    "SELECT tasks.state, cloud_requests.request_uuid, cloud_requests.run_id \
     FROM tasks LEFT JOIN cloud_requests ON cloud_requests.task_id = tasks.id WHERE tasks.id = ?";

/// The highest rowid among the request rows, or null when there is none. It bounds one sweep pass.
const CLOUD_REQUEST_MAX_ROWID_SQL: &str = "SELECT MAX(rowid) FROM cloud_requests";
/// The last rowid of one sweep page: the page is the first `?` request rows after rowid `?` and up to rowid `?`, in
/// rowid order. Null when no row lies in that range, which ends the pass.
const CLOUD_REQUEST_PAGE_END_SQL: &str = "SELECT MAX(rowid) FROM \
     (SELECT rowid FROM cloud_requests WHERE rowid > ? AND rowid <= ? ORDER BY rowid LIMIT ?)";
/// Deletes the request rows of one page whose task is finished and whose run is recorded. A row with no run is an
/// unresolved submit: its uuid may be the only handle on a remote run, so it stays. The rowid range keeps the scan to
/// the page, and the `EXISTS` probes each row's task by its primary key.
const RELEASE_FINISHED_CLOUD_REQUESTS_SQL: &str = "DELETE FROM cloud_requests \
     WHERE rowid > ? AND rowid <= ? AND run_id IS NOT NULL \
     AND EXISTS (SELECT 1 FROM tasks WHERE tasks.id = cloud_requests.task_id AND tasks.state IN (?, ?))";

/// The overflow decision a placement records (DPES-1296): the commit the cloud clones and the reason this machine was
/// over its limits, as the JSON text the task keeps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudPlacement {
    /// The commit the cloud runs, resolved on this machine before the placement.
    pub base_commit: String,
    /// The reason as JSON text, the same text the task row keeps.
    pub reason_json: String,
}

impl CloudPlacement {
    pub fn cloud_first(base_commit: String) -> Self {
        Self {
            base_commit,
            reason_json: json!({"source": "cloud_first"}).to_string(),
        }
    }

    pub fn is_cloud_first(&self) -> bool {
        Self::cloud_first_reason(&self.reason_json)
    }

    pub fn cloud_first_reason(reason: &str) -> bool {
        serde_json::from_str::<serde_json::Value>(reason)
            .is_ok_and(|reason| reason["source"] == "cloud_first")
    }

    pub fn consent(
        reason: Option<&str>,
        overflow: Option<&CloudOverflowConsent>,
    ) -> Option<CloudOverflowConsent> {
        if reason.is_some_and(Self::cloud_first_reason) {
            Some(CloudOverflowConsent::standing())
        } else {
            overflow.cloned()
        }
    }
}

/// Persisted run facts for a cloud-target task, independent of the task's local state.
#[derive(serde::Serialize)]
pub struct TaskCloudRun {
    pub run_id: Option<String>,
    pub started_at: Option<String>,
    pub outcome_unknown: bool,
    pub orchestrator: String,
}

/// A task placed on the cloud (DPES-1296) with the reason it was placed with, for the operator views.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlacedTask {
    /// The task record.
    pub record: TaskRecord,
    /// The stored placement reason as JSON text. `None` only when the row holds no reason.
    pub reason_json: Option<String>,
}

/// Why a placement is taken back. Once a cloud request row exists the store refuses either, because a run may exist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlacementRevert {
    /// The machine stopped being over its limits before any cloud request was made.
    PressureCleared,
    /// The cloud refused the task before any run existed. The task stays local and is never offered overflow again.
    Refused { refusal: String },
    /// The owner's GitHub connection is missing or expired, so the cloud refused the run before any run existed. The
    /// task returns to the local queue, stays eligible for overflow, and waits for the connection (DPES-1292).
    GithubWait { reason: String },
}

impl SqliteStore {
    /// How many tasks in `state` target the cloud, stopped at `cap + 1`. The count is exact up to
    /// `cap`, and `cap + 1` means more than `cap`. The query visits at most `cap + 1` index entries.
    pub fn count_cloud_tasks(&self, state: TaskState, cap: usize) -> Result<usize, StoreError> {
        self.call(move |pool| async move {
            let mut connection = pool.acquire().await?;
            count_cloud_tasks_on(&mut connection, state, cap).await
        })
    }

    /// Up to `limit` `(rowid, id)` pairs of cloud-target tasks in `state` with `rowid` above
    /// `after_rowid`, oldest first. Keyset paging: pass the last rowid of a page as the next cursor.
    pub fn cloud_task_page(
        &self,
        state: TaskState,
        after_rowid: i64,
        limit: usize,
    ) -> Result<Vec<(i64, String)>, StoreError> {
        let state = encode(&state)?;
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.call(move |pool| async move {
            Ok(sqlx::query_as::<_, (i64, String)>(CLOUD_TASK_PAGE_SQL)
                .bind(state)
                .bind(after_rowid)
                .bind(limit)
                .fetch_all(&pool)
                .await?)
        })
    }

    /// The persisted journal sequence of the current cloud placement, or `None` for an explicitly
    /// cloud-targeted task. This remains available after audit rotation; a legacy placement whose
    /// event was already rotated cannot be safely identified and returns an error.
    pub fn cloud_placement_generation(&self, task_id: &str) -> Result<Option<i64>, StoreError> {
        let task_id = task_id.to_owned();
        self.call_read(move |pool| async move {
            let (placed, generation): (bool, Option<i64>) = sqlx::query_as(
                "SELECT COALESCE(t.placement = 'cloud', 0), t.placement_generation \
                 FROM tasks t WHERE t.id = ?",
            )
            .bind(&task_id)
            .fetch_one(&pool)
            .await?;
            if placed {
                generation.map(Some).ok_or_else(|| {
                    std::io::Error::other("cloud placement has no generation").into()
                })
            } else {
                Ok(None)
            }
        })
    }

    /// The request uuid every submit of `task_id` replays, or `None` before its first submit.
    pub fn cloud_request_uuid(&self, task_id: &str) -> Result<Option<String>, StoreError> {
        let task_id = task_id.to_owned();
        self.call(move |pool| async move {
            Ok(sqlx::query_scalar::<_, String>(
                "SELECT request_uuid FROM cloud_requests WHERE task_id = ?",
            )
            .bind(task_id)
            .fetch_optional(&pool)
            .await?)
        })
    }

    /// Sets or clears the record that an earlier send under `task_id`'s request id may have started a run the record
    /// does not hold. A missing row is an error, as `start_cloud_run` treats it: the record must not be a silent no-op.
    pub fn set_cloud_outcome_unknown(
        &self,
        task_id: &str,
        unknown: bool,
    ) -> Result<(), StoreError> {
        let task_id = task_id.to_owned();
        self.call(move |pool| async move {
            let stored =
                sqlx::query("UPDATE cloud_requests SET outcome_unknown = ? WHERE task_id = ?")
                    .bind(i64::from(unknown))
                    .bind(task_id.clone())
                    .execute(&pool)
                    .await?;
            if stored.rows_affected() != 1 {
                return Err(StoreError::RecordNotFound {
                    entity: "cloud_request",
                    id: task_id,
                });
            }
            Ok(())
        })
    }

    /// Whether an earlier send under `task_id`'s request id may have started a run the record does not hold.
    pub fn cloud_outcome_unknown(&self, task_id: &str) -> Result<bool, StoreError> {
        let task_id = task_id.to_owned();
        self.call(move |pool| async move {
            let flag = sqlx::query_scalar::<_, i64>(
                "SELECT outcome_unknown FROM cloud_requests WHERE task_id = ?",
            )
            .bind(task_id.clone())
            .fetch_optional(&pool)
            .await?;
            match flag {
                Some(flag) => Ok(flag != 0),
                None => Err(StoreError::RecordNotFound {
                    entity: "cloud_request",
                    id: task_id,
                }),
            }
        })
    }

    /// The run id the task's cloud run was started as, or `None` before its start.
    pub fn cloud_run_id(&self, task_id: &str) -> Result<Option<String>, StoreError> {
        let task_id = task_id.to_owned();
        self.call(move |pool| async move {
            Ok(sqlx::query_scalar::<_, Option<String>>(
                "SELECT run_id FROM cloud_requests WHERE task_id = ?",
            )
            .bind(task_id)
            .fetch_optional(&pool)
            .await?
            .flatten())
        })
    }

    /// Reads the request and its journaled start together. The journal also preserves the run after request retention.
    pub fn task_cloud_run(&self, task_id: &str) -> Result<TaskCloudRun, StoreError> {
        let task_id = task_id.to_owned();
        self.call(move |pool| async move {
            let (run_id, started_at, outcome_unknown, orchestrator) =
                sqlx::query_as::<_, (Option<String>, Option<String>, bool, String)>(
                    "SELECT COALESCE(request.run_id, json_extract(started.payload, '$.run_id')), \
                            started.created_at, COALESCE(request.outcome_unknown, 0), \
                            COALESCE(workstream.title, 'Global orchestrator') \
                     FROM (SELECT ? AS task_id) AS task \
                     LEFT JOIN workstream_tasks AS link ON link.task_id = task.task_id \
                     LEFT JOIN workstreams AS workstream ON workstream.id = link.workstream_id \
                     LEFT JOIN cloud_requests AS request ON request.task_id = task.task_id \
                     LEFT JOIN durable_events AS started ON started.sequence = ( \
                         SELECT history.sequence FROM durable_events AS history \
                         WHERE history.task_id = task.task_id AND history.session_id IS NULL \
                           AND history.kind = 'task.transition' \
                           AND json_extract(history.payload, '$.audit') = 'ExecutionStarted' \
                           AND json_type(history.payload, '$.run_id') = 'text' \
                           AND (request.run_id IS NULL OR json_extract(history.payload, '$.run_id') = request.run_id) \
                         ORDER BY history.sequence DESC LIMIT 1 \
                     )",
                )
                .bind(task_id)
                .fetch_one(&pool)
                .await?;
            Ok(TaskCloudRun {
                run_id,
                started_at: started_at.map(crate::instant::utc_instant),
                outcome_unknown,
                orchestrator,
            })
        })
    }

    /// The task's state with the request uuid and the run id its request row holds, read in one statement so the three
    /// agree. `None` when the task does not exist.
    pub fn cloud_submit_snapshot(
        &self,
        task_id: &str,
    ) -> Result<Option<(TaskState, Option<String>, Option<String>)>, StoreError> {
        let task_id = task_id.to_owned();
        self.call(move |pool| async move {
            let row: Option<(String, Option<String>, Option<String>)> =
                sqlx::query_as(CLOUD_SUBMIT_SNAPSHOT_SQL)
                    .bind(task_id)
                    .fetch_optional(&pool)
                    .await?;
            match row {
                Some((state, uuid, run_id)) => Ok(Some((decode(&state)?, uuid, run_id))),
                None => Ok(None),
            }
        })
    }

    /// Creates the request row for `task_id` with `candidate_uuid` unless one exists, then returns the
    /// stored uuid. The first uuid wins, so a restarted daemon replays it (DPES-882 decision 002-3).
    /// Refuses `candidate_uuid` if it is already used by another task's pending cloud request or an
    /// existing attempt's correlation id, so a collision is rejected before any remote submission.
    pub fn ensure_cloud_request(
        &self,
        task_id: &str,
        candidate_uuid: &str,
    ) -> Result<String, StoreError> {
        let task_id = task_id.to_owned();
        let candidate_uuid = candidate_uuid.to_owned();
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            require_cloud_task(&mut transaction, &task_id).await?;
            crate::sqlite_questions::refuse_open_task_question(&mut transaction, &task_id).await?;
            if has_pending_decision_answer(&mut transaction, &task_id).await? {
                return Err(WaitError::QuestionOpen.into());
            }
            if let Some(existing) = sqlx::query_scalar::<_, String>(
                "SELECT request_uuid FROM cloud_requests WHERE task_id = ?",
            )
            .bind(task_id.clone())
            .fetch_optional(&mut *transaction)
            .await?
            {
                transaction.commit().await?;
                return Ok(existing);
            }
            let has_messages: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM tasks JOIN task_messages ON task_messages.task_id = tasks.id \
                 WHERE tasks.id = ? AND tasks.placement = 'cloud' \
                 AND json_extract(tasks.placement_reason_json, '$.source') = 'cloud_first' \
                 AND task_messages.delivered_session_id IS NULL)",
            )
            .bind(&task_id)
            .fetch_one(&mut *transaction)
            .await?;
            if has_messages {
                return Err(StoreError::InvalidPlacement {
                    field: "task_messages",
                    reason: "queued messages need a local agent",
                });
            }
            let collision: Option<i64> = sqlx::query_scalar(
                "SELECT 1 FROM cloud_requests WHERE request_uuid = ? \
                 UNION ALL \
                 SELECT 1 FROM attempts WHERE correlation_id = ? \
                 LIMIT 1",
            )
            .bind(candidate_uuid.clone())
            .bind(candidate_uuid.clone())
            .fetch_optional(&mut *transaction)
            .await?;
            if collision.is_some() {
                return Err(StoreError::AlreadyExists(candidate_uuid));
            }
            sqlx::query("INSERT INTO cloud_requests (task_id, request_uuid) VALUES (?, ?)")
                .bind(task_id.clone())
                .bind(candidate_uuid.clone())
                .execute(&mut *transaction)
                .await?;
            transaction.commit().await?;
            Ok(candidate_uuid)
        })
    }

    /// Counts one attempt against `task_id` durably, before the attempt is made, and returns the new count.
    pub fn begin_cloud_attempt(&self, task_id: &str) -> Result<u32, StoreError> {
        let task_id = task_id.to_owned();
        self.call(move |pool| async move {
            let attempts: Option<i64> = sqlx::query_scalar(
                "UPDATE cloud_requests SET attempts = attempts + 1 WHERE task_id = ? RETURNING attempts",
            )
            .bind(task_id.clone())
            .fetch_optional(&pool)
            .await?;
            let attempts = attempts.ok_or(StoreError::RecordNotFound {
                entity: "cloud_request",
                id: task_id,
            })?;
            Ok(u32::try_from(attempts).unwrap_or(u32::MAX))
        })
    }

    /// Replaces the stored uuid `expired` with `fresh` after an `idempotency_expired` refusal. Returns
    /// `false` when the stored uuid has already moved on, so the caller re-reads it.
    pub fn rotate_cloud_request_uuid(
        &self,
        task_id: &str,
        expired: &str,
        fresh: &str,
    ) -> Result<bool, StoreError> {
        let task_id = task_id.to_owned();
        let expired = expired.to_owned();
        let fresh = fresh.to_owned();
        self.call(move |pool| async move {
            let updated = sqlx::query(
                "UPDATE cloud_requests SET request_uuid = ? WHERE task_id = ? AND request_uuid = ?",
            )
            .bind(fresh)
            .bind(task_id)
            .bind(expired)
            .execute(&pool)
            .await?;
            Ok(updated.rows_affected() == 1)
        })
    }

    /// Releases the request rows of finished tasks (`Succeeded` or `Cancelled`, the states `TaskState::is_terminal`
    /// names) whose run is recorded, in one page of a sweep over the table, and returns how many it deleted. A call
    /// reads at most `limit` rows, from where the last call stopped; past the last row the sweep starts again from the
    /// first. A row with no run is an unresolved submit and stays, and so does a row of an unfinished task, so a
    /// restarted daemon still resumes it.
    pub fn release_finished_cloud_requests(&self, limit: usize) -> Result<usize, StoreError> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let cursor = self.cloud_sweep_cursor.load(Ordering::Relaxed);
        let pass_end = self.cloud_sweep_pass_end.load(Ordering::Relaxed);
        let succeeded = encode(&TaskState::Succeeded)?;
        let cancelled = encode(&TaskState::Cancelled)?;
        let (cursor, pass_end, deleted) = self.call(move |pool| async move {
            // A pass covers the rows that exist when it starts. A row that arrives later has a higher rowid, so it
            // waits for the next pass and cannot keep this pass from ending.
            let (after, end) = if pass_end == 0 {
                let max: Option<i64> = sqlx::query_scalar(CLOUD_REQUEST_MAX_ROWID_SQL)
                    .fetch_one(&pool)
                    .await?;
                (0, max.unwrap_or(0))
            } else {
                (cursor, pass_end)
            };
            if end == 0 {
                return Ok((0, 0, 0));
            }
            let page_end: Option<i64> = sqlx::query_scalar(CLOUD_REQUEST_PAGE_END_SQL)
                .bind(after)
                .bind(end)
                .bind(limit)
                .fetch_one(&pool)
                .await?;
            // No row is left in this pass: it is over, and the next call starts another.
            let Some(page_end) = page_end else {
                return Ok((0, 0, 0));
            };
            let deleted = sqlx::query(RELEASE_FINISHED_CLOUD_REQUESTS_SQL)
                .bind(after)
                .bind(page_end)
                .bind(succeeded)
                .bind(cancelled)
                .execute(&pool)
                .await?
                .rows_affected();
            // The page reaching the boundary ends the pass; otherwise the next call continues from the page's end.
            let pass_end = if page_end >= end { 0 } else { end };
            Ok((page_end, pass_end, deleted))
        })?;
        self.cloud_sweep_cursor.store(cursor, Ordering::Relaxed);
        self.cloud_sweep_pass_end.store(pass_end, Ordering::Relaxed);
        Ok(usize::try_from(deleted).unwrap_or(usize::MAX))
    }

    /// Starts a cloud task as `run_id`: `Queued -> Running`, journaled as `ExecutionStarted` with the
    /// run id. The run id lands on the request row, which also clears its record of a possibly unknown outcome
    /// (DPES-881). The task's cloud attempt is recorded as `Running`, all in one transaction with the state change
    /// (DPES-882).
    pub fn start_cloud_run(&self, task_id: &str, run_id: &str) -> Result<AuditEvent, StoreError> {
        self.start_run(task_id, run_id, false)
    }

    /// Starts a cloud task like [`Self::start_cloud_run`], and binds the started attempt's audit correlation id to the
    /// task's request uuid (DPES-741). The run's create named that uuid to the worker as its correlation id, so the commit
    /// the worker returns carries the attempt's id. A start sets the row's run id and the attempt in one transaction, and
    /// needs that run id unset, so one request uuid never backs two attempts.
    pub fn start_attributed_cloud_run(
        &self,
        task_id: &str,
        run_id: &str,
    ) -> Result<AuditEvent, StoreError> {
        self.start_run(task_id, run_id, true)
    }

    fn start_run(
        &self,
        task_id: &str,
        run_id: &str,
        attributed: bool,
    ) -> Result<AuditEvent, StoreError> {
        let task_id = task_id.to_owned();
        let run_id = run_id.to_owned();
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let stored = sqlx::query(
                "UPDATE cloud_requests SET run_id = ?, outcome_unknown = 0 WHERE task_id = ?",
            )
            .bind(run_id.clone())
            .bind(task_id.clone())
            .execute(&mut *transaction)
            .await?;
            if stored.rows_affected() != 1 {
                return Err(StoreError::RecordNotFound {
                    entity: "cloud_request",
                    id: task_id,
                });
            }
            let correlation_id = if attributed {
                let request_uuid = sqlx::query_scalar::<_, String>(
                    "SELECT request_uuid FROM cloud_requests WHERE task_id = ?",
                )
                .bind(task_id.clone())
                .fetch_one(&mut *transaction)
                .await?;
                Some(request_uuid)
            } else {
                None
            };
            record_cloud_attempt(
                &mut transaction,
                &task_id,
                AttemptState::Running,
                None,
                correlation_id.as_deref(),
            )
            .await?;
            let audit = apply_task_event_with_fields_in(
                &mut transaction,
                &task_id,
                TaskEvent::ExecutionStarted,
                &[("run_id", run_id.as_str())],
            )
            .await?;
            transaction.commit().await?;
            Ok(audit)
        })
    }

    /// Records a cloud run's imported candidate in one transaction: its running attempt becomes
    /// `CandidateReady` and the task `Running -> Verifying`, journaled with `run_id` and
    /// `candidate_commit`. It is refused unless `run_id` is the run the task started. Returns the
    /// candidate attempt's id.
    pub fn record_cloud_candidate(
        &self,
        task_id: &str,
        run_id: &str,
        sha: &str,
    ) -> Result<String, StoreError> {
        let task_id = task_id.to_owned();
        let run_id = run_id.to_owned();
        let sha = sha.to_owned();
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let started = sqlx::query_scalar::<_, Option<String>>(
                "SELECT run_id FROM cloud_requests WHERE task_id = ?",
            )
            .bind(task_id.clone())
            .fetch_optional(&mut *transaction)
            .await?
            .flatten();
            if started.as_deref() != Some(run_id.as_str()) {
                return Err(StoreError::RecordNotFound {
                    entity: "cloud_run",
                    id: run_id,
                });
            }
            let attempt_id = running_attempt_id(&mut transaction, &task_id)
                .await?
                .ok_or_else(|| StoreError::RecordNotFound {
                    entity: "cloud_attempt",
                    id: task_id.clone(),
                })?;
            update_attempt_state_in(
                &mut transaction,
                &task_id,
                &attempt_id,
                AttemptState::CandidateReady,
            )
            .await?;
            apply_task_event_with_fields_in(
                &mut transaction,
                &task_id,
                TaskEvent::CandidateReady,
                &[
                    ("run_id", run_id.as_str()),
                    ("candidate_commit", sha.as_str()),
                ],
            )
            .await?;
            transaction.commit().await?;
            Ok(attempt_id)
        })
    }

    /// Fails a cloud task: `Queued -> Failed`, or `Running -> Failed` with its running attempt
    /// settled `Failed` in the same transaction. The journal records the `reason` and, when one
    /// exists, the request uuid the task was submitted under (DPES-882).
    pub fn fail_cloud_task(
        &self,
        task_id: &str,
        reason: &str,
        request_uuid: Option<&str>,
    ) -> Result<AuditEvent, StoreError> {
        let task_id = task_id.to_owned();
        let reason = reason.to_owned();
        let mut fields = vec![("reason", reason.clone())];
        if let Some(request_uuid) = request_uuid {
            fields.push(("request_uuid", request_uuid.to_owned()));
        }
        self.call(move |pool| async move {
            let borrowed: Vec<(&str, &str)> = fields
                .iter()
                .map(|(key, value)| (*key, value.as_str()))
                .collect();
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            require_cloud_task(&mut transaction, &task_id).await?;
            let event = match running_attempt_id(&mut transaction, &task_id).await? {
                Some(attempt_id) => {
                    update_attempt_state_in(
                        &mut transaction,
                        &task_id,
                        &attempt_id,
                        AttemptState::Failed,
                    )
                    .await?;
                    sqlx::query(
                        "UPDATE attempts SET failure_reason = ? WHERE task_id = ? AND id = ?",
                    )
                    .bind(&reason)
                    .bind(&task_id)
                    .bind(&attempt_id)
                    .execute(&mut *transaction)
                    .await?;
                    TaskEvent::ExecutionFailed
                }
                // A launch that failed before its run started still counts one attempt against the retry bound.
                None => {
                    record_cloud_attempt(
                        &mut transaction,
                        &task_id,
                        AttemptState::Failed,
                        Some(&reason),
                        None,
                    )
                    .await?;
                    TaskEvent::CloudLaunchFailed
                }
            };
            let audit =
                apply_task_event_with_fields_in(&mut transaction, &task_id, event, &borrowed)
                    .await?;
            transaction.commit().await?;
            Ok(audit)
        })
    }

    /// Cancels a queued cloud task whose grant was revoked: `Queued -> Cancelled`, journaled with the
    /// refusal `reason` (DPES-882 dispatch step 1).
    pub fn cancel_cloud_task(&self, task_id: &str, reason: &str) -> Result<AuditEvent, StoreError> {
        self.transition_cloud(
            task_id,
            TaskEvent::CancelRequested,
            vec![("reason", reason.to_owned())],
        )
    }

    /// Admits a cloud task, journaling the guard verdict beside the admit (DPES-882). The verdict is
    /// the caller's: the daemon passes it only after its pre-submission guard has passed.
    pub fn admit_cloud_task(&self, task_id: &str, guard: &str) -> Result<AuditEvent, StoreError> {
        self.transition_cloud(task_id, TaskEvent::Admit, vec![("guard", guard.to_owned())])
    }

    /// Queues a cloud task again, `Failed | VerificationFailed -> Queued`, journaling the guard verdict
    /// and the target beside the retry (DPES-882). A request with a recorded run is refused: the run belongs
    /// to the service, and a requeue would start a second one. Otherwise the new submits count their attempts
    /// from zero, and the request uuid stays, so a lost reply replays it.
    pub fn retry_cloud_task(&self, task_id: &str, guard: &str) -> Result<AuditEvent, StoreError> {
        let task_id = task_id.to_owned();
        let guard = guard.to_owned();
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            require_cloud_task(&mut transaction, &task_id).await?;
            // A recorded run belongs to the service: a requeue would start a second run for the task.
            let run_id = sqlx::query_scalar::<_, Option<String>>(
                "SELECT run_id FROM cloud_requests WHERE task_id = ?",
            )
            .bind(&task_id)
            .fetch_optional(&mut *transaction)
            .await?
            .flatten();
            if run_id.is_some() {
                return Err(StoreError::CloudRunRecorded { task_id });
            }
            // The new submits count their attempts from zero; the request uuid stays, so a lost reply replays it.
            sqlx::query("UPDATE cloud_requests SET attempts = 0 WHERE task_id = ?")
                .bind(&task_id)
                .execute(&mut *transaction)
                .await?;
            let audit = apply_task_event_with_fields_in(
                &mut transaction,
                &task_id,
                TaskEvent::RetryRequested,
                &[("guard", guard.as_str()), ("execution_target", "cloud")],
            )
            .await?;
            transaction.commit().await?;
            Ok(audit)
        })
    }

    /// Reads the recorded cloud placement for `task_id`, or `None` when the task is not placed on the cloud.
    pub fn cloud_placement(&self, task_id: &str) -> Result<Option<CloudPlacement>, StoreError> {
        validate_task_id(task_id)?;
        let task_id = task_id.to_owned();
        self.call(move |pool| async move {
            let row: Option<(Option<String>, Option<String>, Option<String>)> = sqlx::query_as(
                "SELECT placement, placement_base, placement_reason_json FROM tasks WHERE id = ?",
            )
            .bind(&task_id)
            .fetch_optional(&pool)
            .await?;
            match row {
                Some((Some(p), Some(base_commit), Some(reason_json))) if p == "cloud" => {
                    Ok(Some(CloudPlacement {
                        base_commit,
                        reason_json,
                    }))
                }
                _ => Ok(None),
            }
        })
    }

    /// Placed tasks in one of `states`, in task-id order (DPES-1296). The local scheduler reads only local-target
    /// records, so the queue snapshot reads placed tasks here, bounded to the states it shows.
    pub fn placed_tasks_in(&self, states: &[TaskState]) -> Result<Vec<PlacedTask>, StoreError> {
        if states.is_empty() {
            return Ok(Vec::new());
        }
        let states = states
            .iter()
            .map(encode)
            .collect::<Result<Vec<String>, StoreError>>()?;
        let placeholders = vec!["?"; states.len()].join(", ");
        // Safe to assert: `placeholders` holds only `?` marks, and every state is bound.
        let sql = sqlx::AssertSqlSafe(format!(
            "SELECT id, placement_reason_json FROM tasks \
             WHERE COALESCE(placement, json_extract(contract_json, '$.execution_target')) = 'cloud' \
             AND placement IS NOT NULL AND state IN ({placeholders}) ORDER BY id"
        ));
        self.call(move |pool| async move {
            let mut query = sqlx::query_as::<_, (String, Option<String>)>(sql);
            for state in states {
                query = query.bind(state);
            }
            let rows = query.fetch_all(&pool).await?;
            let mut transaction = pool.begin().await?;
            let mut placed = Vec::with_capacity(rows.len());
            for (task_id, reason_json) in rows {
                placed.push(PlacedTask {
                    record: load_record(&mut transaction, &task_id).await?,
                    reason_json,
                });
            }
            transaction.commit().await?;
            Ok(placed)
        })
    }

    /// The stored placement reason of every task placed on the cloud, keyed by task id (DPES-1296). `tasks.list` and
    /// the CLI show placement for every task, so this reads the two columns that carry it and no task record.
    pub fn placement_reasons(&self) -> Result<BTreeMap<String, Option<String>>, StoreError> {
        self.call(move |pool| async move {
            let rows: Vec<(String, Option<String>)> = sqlx::query_as(
                "SELECT id, placement_reason_json FROM tasks \
                 WHERE COALESCE(placement, json_extract(contract_json, '$.execution_target')) = 'cloud' \
                 AND placement IS NOT NULL ORDER BY id",
            )
            .fetch_all(&pool)
            .await?;
            Ok(rows.into_iter().collect())
        })
    }

    /// Records the GitHub connection a queued local task waits for before overflow can place it, or clears it with
    /// `None` (DPES-1292). Returns false when nothing changed.
    pub fn set_placement_wait(
        &self,
        task_id: &str,
        reason: Option<&str>,
    ) -> Result<bool, StoreError> {
        validate_task_id(task_id)?;
        if let Some(reason) = reason {
            if !is_valid_wait_code(reason) {
                return Err(StoreError::InvalidPlacement {
                    field: "reason",
                    reason: "must be a GitHub wait code",
                });
            }
        }
        let task_id = task_id.to_owned();
        let reason = reason.map(str::to_owned);
        let queued = encode(&TaskState::Queued)?;
        self.call(move |pool| async move {
            let changed = sqlx::query(
                "UPDATE tasks SET placement_wait = ? WHERE id = ? AND state = ? AND placement IS NULL \
                 AND placement_wait IS NOT ?",
            )
            .bind(reason.as_deref())
            .bind(&task_id)
            .bind(queued)
            .bind(reason.as_deref())
            .execute(&pool)
            .await?;
            Ok(changed.rows_affected() == 1)
        })
    }
    /// Clears every queued placement wait (for example when cloud overflow is disabled).
    pub fn clear_placement_waits(&self) -> Result<u64, StoreError> {
        self.call(move |pool| async move {
            let cleared = sqlx::query(
                "UPDATE tasks SET placement_wait = NULL WHERE placement_wait IS NOT NULL",
            )
            .execute(&pool)
            .await?;
            Ok(cleared.rows_affected())
        })
    }

    /// The GitHub connection each queued local task waits for, keyed by task id (DPES-1292). One query reads them all.
    pub fn placement_waits(&self) -> Result<BTreeMap<String, String>, StoreError> {
        self.call(move |pool| async move {
            let rows: Vec<(String, String)> = sqlx::query_as(
                "SELECT id, placement_wait FROM tasks WHERE placement_wait IS NOT NULL ORDER BY id",
            )
            .fetch_all(&pool)
            .await?;
            Ok(rows.into_iter().collect())
        })
    }

    /// Reverts a placement the owner's GitHub connection refused before any run existed (DPES-1292). The task returns
    /// to the local queue, stays eligible for overflow, and waits for `reason`. The request row goes in the same
    /// transaction, and only when it holds no run and no unknown outcome.
    pub fn revert_placement_waiting_for_github(
        &self,
        task_id: &str,
        reason: &str,
    ) -> Result<bool, StoreError> {
        validate_task_id(task_id)?;
        let task_id = task_id.to_owned();
        let revert = PlacementRevert::GithubWait {
            reason: reason.to_owned(),
        };
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            sqlx::query(
                "DELETE FROM cloud_requests WHERE task_id = ? AND run_id IS NULL AND outcome_unknown = 0",
            )
            .bind(&task_id)
            .execute(&mut *transaction)
            .await?;
            let reverted = Self::unplace_in(&mut transaction, &task_id, &revert).await?;
            if reverted {
                transaction.commit().await?;
            }
            Ok(reverted)
        })
    }

    /// Places a queued local task and commits its placement event atomically. The setting and
    /// repository grant must still authorize it, and tasks with an open or undelivered decision stay local.
    pub fn place_on_cloud(
        &self,
        task_id: &str,
        placement: &CloudPlacement,
    ) -> Result<bool, StoreError> {
        validate_task_id(task_id)?;
        if !is_valid_sha(&placement.base_commit) {
            return Err(StoreError::InvalidPlacement {
                field: "base_commit",
                reason: "must be a 40-character lowercase hex commit id",
            });
        }
        let task_id = task_id.to_owned();
        let placement = placement.clone();
        let cloud_first = placement.is_cloud_first();
        let queued = encode(&TaskState::Queued)?;
        let pending = encode(&AttemptState::Pending)?;
        let running = encode(&AttemptState::Running)?;
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            if has_pending_decision_answer(&mut transaction, &task_id).await? {
                return Ok(false);
            }
            let placed = sqlx::query(
                "UPDATE tasks SET placement = 'cloud', placement_base = ?, placement_reason_json = ?, \
                 placement_wait = NULL \
                 WHERE id = ? AND state = ? AND placement IS NULL AND overflow_ineligible = 0 \
                 AND json_extract(contract_json, '$.execution_target') = 'local' \
                 AND CASE WHEN ? THEN \
                     orchestrator_proposed = 1 AND json_extract(contract_json, '$.kind') = 'Implement' \
                     AND NOT EXISTS (SELECT 1 FROM task_messages WHERE task_messages.task_id = tasks.id \
                         AND task_messages.delivered_session_id IS NULL) \
                     ELSE json_type(contract_json, '$.cloud_overflow') = 'object' END \
                 AND NOT EXISTS (SELECT 1 FROM attempts WHERE attempts.task_id = tasks.id AND attempts.state IN (?, ?)) \
                 AND NOT EXISTS (SELECT 1 FROM decision_holds h WHERE h.subject_id = tasks.id \
                     AND h.subject_kind = 'question' AND h.state = 'active') \
                 AND EXISTS (SELECT 1 FROM orchestrator_settings WHERE id = 1 \
                     AND CASE WHEN ? THEN cloud_first ELSE cloud_overflow_enabled END = 1) \
                 AND EXISTS (SELECT 1 FROM effective_project_defaults d WHERE d.project_id = tasks.project_id \
                     AND d.cloud_execution = 1 AND d.mode != 'local-only' \
                     AND (? OR d.cloud_overflow = 1))",
            )
            .bind(&placement.base_commit)
            .bind(&placement.reason_json)
            .bind(&task_id)
            .bind(queued)
            .bind(cloud_first)
            .bind(pending)
            .bind(running)
            .bind(cloud_first)
            .bind(cloud_first)
            .execute(&mut *transaction)
            .await?;
            if placed.rows_affected() != 1 {
                return Ok(false);
            }
            let payload = json!({
                "execution_target": "cloud",
                "base_commit": placement.base_commit,
                "reason": placement.reason_json,
            });
            append_durable_event(
                &mut transaction,
                &task_id,
                None,
                if cloud_first {
                    "placement.cloud_first"
                } else {
                    "placement.overflowed"
                },
                &payload,
            )
            .await?;
            let generation: i64 = sqlx::query_scalar(
                "SELECT sequence FROM durable_events WHERE task_id = ? AND kind = ? \
                 ORDER BY sequence DESC LIMIT 1",
            )
            .bind(&task_id)
            .bind(if cloud_first {
                "placement.cloud_first"
            } else {
                "placement.overflowed"
            })
            .fetch_one(&mut *transaction)
            .await?;
            let recorded = sqlx::query(
                "UPDATE tasks SET placement_generation = ? WHERE id = ? AND placement = 'cloud'",
            )
            .bind(generation)
            .bind(&task_id)
            .execute(&mut *transaction)
            .await?;
            if recorded.rows_affected() != 1 {
                return Err(
                    std::io::Error::other("cloud placement generation was not recorded").into(),
                );
            }
            transaction.commit().await?;
            Ok(true)
        })
    }

    /// Takes a placed task back to the local queue (DPES-1296), in one transaction with its `placement.reverted` row.
    /// It returns `false` and writes nothing once the task has a cloud request row, because a run may exist, and for a
    /// task that is not placed or is no longer queued. A refusal by the cloud also makes the task ineligible.
    pub fn unplace_from_cloud(
        &self,
        task_id: &str,
        revert: &PlacementRevert,
    ) -> Result<bool, StoreError> {
        validate_task_id(task_id)?;
        let task_id = task_id.to_owned();
        let revert = revert.clone();
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let reverted = Self::unplace_in(&mut transaction, &task_id, &revert).await?;
            if reverted {
                transaction.commit().await?;
            }
            Ok(reverted)
        })
    }

    /// Reverts a placement the cloud refused before any run existed (DPES-1296). The task stays queued and local and is
    /// never offered overflow again. The request row goes in the same transaction, and only when it holds no run and no
    /// unknown outcome, so a failed revert leaves the row in place.
    pub fn revert_refused_placement(
        &self,
        task_id: &str,
        refusal: &str,
    ) -> Result<bool, StoreError> {
        validate_task_id(task_id)?;
        let task_id = task_id.to_owned();
        let revert = PlacementRevert::Refused {
            refusal: refusal.to_owned(),
        };
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            sqlx::query(
                "DELETE FROM cloud_requests WHERE task_id = ? AND run_id IS NULL AND outcome_unknown = 0",
            )
            .bind(&task_id)
            .execute(&mut *transaction)
            .await?;
            let reverted = Self::unplace_in(&mut transaction, &task_id, &revert).await?;
            if reverted {
                transaction.commit().await?;
            }
            Ok(reverted)
        })
    }

    /// Keeps a queued local task from overflow for `refusal`, journaled as `placement.reverted` (DPES-1296). It
    /// returns false for a placed task, a task already kept local, or a task that is not queued.
    pub fn mark_overflow_ineligible(
        &self,
        task_id: &str,
        refusal: &str,
    ) -> Result<bool, StoreError> {
        validate_task_id(task_id)?;
        if !is_valid_refusal_code(refusal) {
            return Err(StoreError::InvalidPlacement {
                field: "refusal",
                reason: "must be a bounded lowercase identifier (1..=64 of [a-z0-9_])",
            });
        }
        let task_id = task_id.to_owned();
        let refusal = refusal.to_owned();
        let queued = encode(&TaskState::Queued)?;
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let marked = sqlx::query(
                "UPDATE tasks SET overflow_ineligible = 1, placement_wait = NULL \
                 WHERE id = ? AND state = ? AND placement IS NULL AND overflow_ineligible = 0",
            )
            .bind(&task_id)
            .bind(queued)
            .execute(&mut *transaction)
            .await?;
            if marked.rows_affected() != 1 {
                return Ok(false);
            }
            let payload =
                json!({"execution_target": "local", "cause": "ineligible", "refusal": refusal});
            append_durable_event(
                &mut transaction,
                &task_id,
                None,
                "placement.reverted",
                &payload,
            )
            .await?;
            transaction.commit().await?;
            Ok(true)
        })
    }

    /// The queued tasks a refusal or a pre-placement check keeps local (DPES-1296).
    pub fn overflow_ineligible_tasks(&self) -> Result<BTreeSet<String>, StoreError> {
        let queued = encode(&TaskState::Queued)?;
        self.call(move |pool| async move {
            let ids: Vec<String> = sqlx::query_scalar(
                "SELECT id FROM tasks WHERE overflow_ineligible = 1 AND state = ?",
            )
            .bind(queued)
            .fetch_all(&pool)
            .await?;
            Ok(ids.into_iter().collect())
        })
    }

    /// One keyset page of unsubmitted load-based placements to take back when local pressure clears.
    pub fn unrequested_placed_page(
        &self,
        after_rowid: i64,
        limit: usize,
    ) -> Result<Vec<(i64, String)>, StoreError> {
        let queued = encode(&TaskState::Queued)?;
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.call(move |pool| async move {
            Ok(sqlx::query_as::<_, (i64, String)>(
                "SELECT rowid, id FROM tasks \
                 WHERE COALESCE(placement, json_extract(contract_json, '$.execution_target')) = 'cloud' \
                 AND state = ? AND placement IS NOT NULL AND rowid > ? \
                 AND COALESCE(json_extract(placement_reason_json, '$.source'), '') != 'cloud_first' \
                 AND NOT EXISTS (SELECT 1 FROM cloud_requests WHERE cloud_requests.task_id = tasks.id) \
                 ORDER BY rowid LIMIT ?",
            )
            .bind(queued)
            .bind(after_rowid)
            .bind(limit)
            .fetch_all(&pool)
            .await?)
        })
    }

    /// Records a user's cancel of a running placed task and returns the run to cancel in the cloud (DPES-1296). The
    /// reconciler then settles that run's cancelled answer as `Cancelled`. `None` when the task has no placed run.
    pub fn request_placed_run_cancel(&self, task_id: &str) -> Result<Option<String>, StoreError> {
        validate_task_id(task_id)?;
        let task_id = task_id.to_owned();
        let running = encode(&TaskState::Running)?;
        self.call(move |pool| async move {
            Ok(sqlx::query_scalar::<_, String>(
                "UPDATE cloud_requests SET cancel_requested = 1 \
                 WHERE task_id = ? AND run_id IS NOT NULL \
                 AND EXISTS (SELECT 1 FROM tasks WHERE tasks.id = cloud_requests.task_id \
                     AND tasks.state = ? AND tasks.placement IS NOT NULL) \
                 RETURNING run_id",
            )
            .bind(task_id)
            .bind(running)
            .fetch_optional(&pool)
            .await?)
        })
    }

    /// Whether a user asked to cancel the task's run (DPES-1296). A task with no request row was never asked.
    pub fn cloud_cancel_requested(&self, task_id: &str) -> Result<bool, StoreError> {
        let task_id = task_id.to_owned();
        self.call(move |pool| async move {
            let flag = sqlx::query_scalar::<_, i64>(
                "SELECT cancel_requested FROM cloud_requests WHERE task_id = ?",
            )
            .bind(task_id)
            .fetch_optional(&pool)
            .await?;
            Ok(flag.is_some_and(|flag| flag != 0))
        })
    }

    /// Settles a placed task's user-requested cancel: `Running -> Cancelled`, with its running attempt cancelled in the
    /// same transaction (DPES-1296).
    pub fn cancel_placed_run(
        &self,
        task_id: &str,
        run_id: &str,
        reason: &str,
    ) -> Result<AuditEvent, StoreError> {
        let task_id = task_id.to_owned();
        let run_id = run_id.to_owned();
        let reason = reason.to_owned();
        self.call(move |pool| async move {
            let fields = [("reason", reason.as_str()), ("run_id", run_id.as_str())];
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            require_cloud_task(&mut transaction, &task_id).await?;
            let matches: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM cloud_requests WHERE task_id = ? AND run_id = ?)",
            )
            .bind(&task_id)
            .bind(&run_id)
            .fetch_one(&mut *transaction)
            .await?;
            if !matches {
                return Err(StoreError::RecordNotFound {
                    entity: "cloud_run",
                    id: run_id,
                });
            }
            if let Some(attempt_id) = running_attempt_id(&mut transaction, &task_id).await? {
                update_attempt_state_in(
                    &mut transaction,
                    &task_id,
                    &attempt_id,
                    AttemptState::Cancelled,
                )
                .await?;
            }
            let audit = apply_task_event_with_fields_in(
                &mut transaction,
                &task_id,
                TaskEvent::CancellationConfirmed,
                &fields,
            )
            .await?;
            transaction.commit().await?;
            Ok(audit)
        })
    }

    /// Reads the exact run's confirmation even after its cloud request row is swept.
    pub fn placed_run_is_cancelled(&self, task_id: &str, run_id: &str) -> Result<bool, StoreError> {
        let (task_id, run_id) = (task_id.to_owned(), run_id.to_owned());
        self.call(move |pool| async move {
            Ok(sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM durable_events WHERE task_id = ? AND kind = 'task.transition' \
                 AND json_extract(payload, '$.audit') = 'TaskCancelled' \
                 AND json_extract(payload, '$.run_id') = ?)",
            )
            .bind(task_id)
            .bind(run_id)
            .fetch_one(&pool)
            .await?)
        })
    }

    /// The unplace transaction every revert shares (DPES-1296). It returns false and writes nothing when the task has a
    /// cloud request row, is not placed, or is no longer queued.
    async fn unplace_in(
        transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        task_id: &str,
        revert: &PlacementRevert,
    ) -> Result<bool, StoreError> {
        let (cause, refusal, ineligible, wait) = match revert {
            PlacementRevert::PressureCleared => ("pressure_cleared", None, 0_i64, None),
            PlacementRevert::Refused { refusal } => {
                if !is_valid_refusal_code(refusal) {
                    return Err(StoreError::InvalidPlacement {
                        field: "refusal",
                        reason: "must be a bounded lowercase identifier (1..=64 of [a-z0-9_])",
                    });
                }
                ("refused", Some(refusal.clone()), 1_i64, None)
            }
            PlacementRevert::GithubWait { reason } => {
                if !is_valid_wait_code(reason) {
                    return Err(StoreError::InvalidPlacement {
                        field: "reason",
                        reason: "must be a GitHub wait code",
                    });
                }
                ("github", None, 0_i64, Some(reason.clone()))
            }
        };
        let queued = encode(&TaskState::Queued)?;
        let reverted = sqlx::query(
            "UPDATE tasks SET placement = NULL, placement_base = NULL, placement_reason_json = NULL, \
             placement_wait = ?, overflow_ineligible = MAX(overflow_ineligible, ?) \
             WHERE id = ? AND state = ? AND placement IS NOT NULL \
             AND NOT EXISTS (SELECT 1 FROM cloud_requests WHERE cloud_requests.task_id = tasks.id)",
        )
        .bind(wait)
        .bind(ineligible)
        .bind(task_id)
        .bind(queued)
        .execute(&mut **transaction)
        .await?;
        if reverted.rows_affected() != 1 {
            return Ok(false);
        }
        let mut payload = json!({"execution_target": "local", "cause": cause});
        if let Some(refusal) = refusal {
            payload["refusal"] = json!(refusal);
        }
        append_durable_event(transaction, task_id, None, "placement.reverted", &payload).await?;
        Ok(true)
    }

    /// One transition with its journal fields, in one transaction with the state change.
    fn transition_cloud(
        &self,
        task_id: &str,
        event: TaskEvent,
        fields: Vec<(&'static str, String)>,
    ) -> Result<AuditEvent, StoreError> {
        let task_id = task_id.to_owned();
        self.call(move |pool| async move {
            let borrowed: Vec<(&str, &str)> = fields
                .iter()
                .map(|(key, value)| (*key, value.as_str()))
                .collect();
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            require_cloud_task(&mut transaction, &task_id).await?;
            let audit =
                apply_task_event_with_fields_in(&mut transaction, &task_id, event, &borrowed)
                    .await?;
            transaction.commit().await?;
            Ok(audit)
        })
    }

    /// Pins the repository used to submit a GitHub-sourced task. Replaying the same GitHub name
    /// succeeds without changing the pin; a different repository or missing task returns `false`.
    pub fn record_delivery_repository(
        &self,
        task_id: &str,
        repository: &str,
    ) -> Result<bool, StoreError> {
        validate_task_id(task_id)?;
        let valid = repository.split_once('/').is_some_and(|(owner, name)| {
            (1..=39).contains(&owner.len())
                && owner
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                && (1..=100).contains(&name.len())
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
                && !matches!(name, "." | "..")
        });
        if !valid {
            return Err(StoreError::InvalidPlacement {
                field: "delivery_repository",
                reason: "must be a GitHub owner/name",
            });
        }
        let (task_id, repository) = (task_id.to_owned(), repository.to_owned());
        self.call(move |pool| async move {
            let pinned = sqlx::query(
                "UPDATE tasks SET delivery_repository = COALESCE(delivery_repository, ?1) \
                 WHERE id = ?2 AND (delivery_repository IS NULL OR delivery_repository = ?1 COLLATE NOCASE)",
            )
            .bind(repository)
            .bind(task_id)
            .execute(&pool)
            .await?;
            Ok(pinned.rows_affected() == 1)
        })
    }

    /// The first repository a GitHub-sourced task was submitted against, if recorded.
    pub fn delivery_repository(&self, task_id: &str) -> Result<Option<String>, StoreError> {
        validate_task_id(task_id)?;
        let task_id = task_id.to_owned();
        self.call_read(move |pool| async move {
            Ok(sqlx::query_scalar::<_, Option<String>>(
                "SELECT delivery_repository FROM tasks WHERE id = ?",
            )
            .bind(task_id)
            .fetch_optional(&pool)
            .await?
            .flatten())
        })
    }

    /// Records the commit a finished run's result says it pushed, and starts its check as `pending` (DPES-1292). Returns
    /// false when no task has `task_id`.
    pub fn record_delivery_claim(
        &self,
        task_id: &str,
        claim: &DeliveryClaim,
    ) -> Result<bool, StoreError> {
        validate_task_id(task_id)?;
        if !is_valid_sha(&claim.pushed_sha) {
            return Err(StoreError::InvalidPlacement {
                field: "pushed_sha",
                reason: "must be a 40-character lowercase hex commit id",
            });
        }
        let task_id = task_id.to_owned();
        let claim = claim.clone();
        self.call(move |pool| async move {
            let opened = claim.opened_pr.as_ref();
            let recorded = sqlx::query(
                "UPDATE tasks SET delivery_branch = ?, delivery_pushed_sha = ?, delivery_check = 'pending', \
                 delivery_check_attempts = 0, delivery_pr_number = CASE \
                   WHEN delivery_repository = ? COLLATE NOCASE THEN ? END WHERE id = ? \
                 AND (delivery_repository IS NULL OR ? IS NULL OR delivery_repository = ? COLLATE NOCASE)",
            )
            .bind(&claim.branch)
            .bind(&claim.pushed_sha)
            .bind(opened.map(|(repository, _)| repository.as_str()))
            .bind(opened.and_then(|(_, number)| i64::try_from(*number).ok()))
            .bind(&task_id)
            .bind(opened.map(|(repository, _)| repository.as_str()))
            .bind(opened.map(|(repository, _)| repository.as_str()))
            .execute(&pool)
            .await?;
            Ok(recorded.rows_affected() == 1)
        })
    }

    /// The delivery checks still pending, in task-id order, at most `limit` of them (DPES-1292). Each names the project
    /// root its branch is read from.
    pub fn pending_delivery_checks(
        &self,
        limit: usize,
    ) -> Result<Vec<PendingDelivery>, StoreError> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.call(move |pool| async move {
            let rows: Vec<(String, String, String, String, i64)> = sqlx::query_as(
                "SELECT tasks.id, projects.root_path, tasks.delivery_branch, tasks.delivery_pushed_sha, \
                 tasks.delivery_check_attempts FROM tasks JOIN projects ON projects.id = tasks.project_id \
                 WHERE tasks.delivery_check = 'pending' ORDER BY tasks.delivery_check_attempts ASC, tasks.id LIMIT ?",
            )
            .bind(limit)
            .fetch_all(&pool)
            .await?;
            Ok(rows
                .into_iter()
                .map(|(task_id, root_path, branch, pushed_sha, attempts)| PendingDelivery {
                    task_id,
                    root_path,
                    branch,
                    pushed_sha,
                    attempts: u32::try_from(attempts).unwrap_or(u32::MAX),
                })
                .collect())
        })
    }

    /// Settles a pending delivery check as `check`, and records the failed reads it took (DPES-1292). Returns false when
    /// the check is not pending.
    pub fn settle_delivery_check(
        &self,
        task_id: &str,
        check: DeliveryCheck,
        attempts: u32,
    ) -> Result<bool, StoreError> {
        validate_task_id(task_id)?;
        let task_id = task_id.to_owned();
        let stored = check.as_str();
        let attempts = i64::from(attempts);
        self.call(move |pool| async move {
            let settled = sqlx::query(
                "UPDATE tasks SET delivery_check = ?, delivery_check_attempts = ? \
                 WHERE id = ? AND delivery_check = 'pending'",
            )
            .bind(stored)
            .bind(attempts)
            .bind(&task_id)
            .execute(&pool)
            .await?;
            Ok(settled.rows_affected() == 1)
        })
    }

    /// The delivery a task's result recorded and what its check found so far (DPES-1292). `None` when none was recorded.
    pub fn delivery_record(&self, task_id: &str) -> Result<Option<DeliveryRecord>, StoreError> {
        validate_task_id(task_id)?;
        let task_id = task_id.to_owned();
        self.call(move |pool| async move {
            let row: Option<(Option<String>, Option<String>, Option<String>, Option<i64>)> = sqlx::query_as(
                "SELECT delivery_branch, delivery_pushed_sha, delivery_check, delivery_pr_number FROM tasks WHERE id = ?",
            )
            .bind(&task_id)
            .fetch_optional(&pool)
            .await?;
            Ok(match row {
                Some((Some(branch), Some(pushed_sha), Some(check), pr_number)) => {
                    DeliveryCheck::parse(&check).map(|check| DeliveryRecord {
                        branch,
                        pushed_sha,
                        check,
                        pr_number: pr_number.and_then(|number| u64::try_from(number).ok()),
                    })
                }
                _ => None,
            })
        })
    }
}

/// The commit a finished run's result says it pushed, and the branch it went to (DPES-1292). The check compares the
/// branch on the remote with `pushed_sha`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveryClaim {
    pub branch: String,
    pub pushed_sha: String,
    pub opened_pr: Option<(String, u64)>,
}

/// What a delivery check found (DPES-1292). `NotFound` is a branch that is missing or does not hold the commit.
/// `Unreadable` is a check whose reads all failed. `Pending` holds until a read settles the check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryCheck {
    Pending,
    Verified,
    NotFound,
    Unreadable,
}

impl DeliveryCheck {
    /// The stored and the wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Verified => "verified",
            Self::NotFound => "not_found",
            Self::Unreadable => "unreadable",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "pending" => Some(Self::Pending),
            "verified" => Some(Self::Verified),
            "not_found" => Some(Self::NotFound),
            "unreadable" => Some(Self::Unreadable),
            _ => None,
        }
    }
}

/// A delivery check still pending: the branch and commit it compares, the project root it reads, and the failed reads
/// so far (DPES-1292).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingDelivery {
    pub task_id: String,
    pub root_path: String,
    pub branch: String,
    pub pushed_sha: String,
    pub attempts: u32,
}

/// A task's recorded delivery and what its check found (DPES-1292).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveryRecord {
    pub branch: String,
    pub pushed_sha: String,
    pub check: DeliveryCheck,
    pub pr_number: Option<u64>,
}

pub(crate) fn is_valid_sha(sha: &str) -> bool {
    sha.len() == 40 && sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_valid_refusal_code(code: &str) -> bool {
    (1..=64).contains(&code.len())
        && code
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn is_valid_wait_code(code: &str) -> bool {
    matches!(
        code,
        "github_not_connected" | "github_authorization_expired"
    )
}

/// [`SqliteStore::count_cloud_tasks`] on a connection the caller holds, so a transaction counts the rows it
/// has already written. The count is bounded by `cap` as there.
pub(crate) async fn count_cloud_tasks_on(
    connection: &mut sqlx::SqliteConnection,
    state: TaskState,
    cap: usize,
) -> Result<usize, StoreError> {
    let state = encode(&state)?;
    let limit = i64::try_from(cap.saturating_add(1)).unwrap_or(i64::MAX);
    let count: i64 = sqlx::query_scalar(COUNT_CLOUD_TASKS_SQL)
        .bind(state)
        .bind(limit)
        .fetch_one(connection)
        .await?;
    Ok(usize::try_from(count).unwrap_or(0))
}

/// The id of the task's running attempt, if it has one: the newest attempt in `Running`.
async fn running_attempt_id(
    transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    task_id: &str,
) -> Result<Option<String>, StoreError> {
    Ok(sqlx::query_scalar::<_, String>(
        "SELECT id FROM attempts WHERE task_id = ? AND state = ? \
         ORDER BY attempt_number DESC LIMIT 1",
    )
    .bind(task_id)
    .bind(encode(&AttemptState::Running)?)
    .fetch_optional(&mut **transaction)
    .await?)
}

/// Refuses a local start of a task the cloud overflow placed (DPES-1296). It runs first in the local start's
/// `BEGIN IMMEDIATE` transaction, so a placement and a local start cannot both win.
pub(crate) async fn refuse_placed_task(
    transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    task_id: &str,
) -> Result<(), StoreError> {
    let placement =
        sqlx::query_scalar::<_, Option<String>>("SELECT placement FROM tasks WHERE id = ?")
            .bind(task_id)
            .fetch_optional(&mut **transaction)
            .await?;
    match placement {
        Some(Some(_)) => Err(StoreError::PlacedOnCloud {
            task_id: task_id.to_owned(),
        }),
        _ => Ok(()),
    }
}

/// Refuses `task_id` unless its effective target is the cloud: a cloud writer never touches a local task (DPES-882).
/// It runs first in the writer's `BEGIN IMMEDIATE` transaction, so it checks the target the write lands on.
async fn require_cloud_task(
    transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    task_id: &str,
) -> Result<(), StoreError> {
    let target = sqlx::query_scalar::<_, Option<String>>(
        "SELECT COALESCE(placement, json_extract(contract_json, '$.execution_target')) FROM tasks WHERE id = ?",
    )
    .bind(task_id)
    .fetch_optional(&mut **transaction)
    .await?;
    match target {
        None => Err(StoreError::NotFound(task_id.to_owned())),
        Some(Some(target)) if target == "cloud" => Ok(()),
        Some(_) => Err(StoreError::RecordNotFound {
            entity: "cloud task",
            id: task_id.to_owned(),
        }),
    }
}

/// Records a cloud attempt numbered after the task's last one, journaled as `attempt.created`. A started run records a
/// `Running` attempt; a launch that fails before its run records a `Failed` one with its reason (DPES-882).
/// An attributed start passes the request uuid as `correlation_id`, which becomes the attempt's audit id (DPES-741).
async fn record_cloud_attempt(
    transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    task_id: &str,
    state: AttemptState,
    failure_reason: Option<&str>,
    correlation_id: Option<&str>,
) -> Result<(), StoreError> {
    let number = sqlx::query_scalar::<_, i64>(
        "SELECT COALESCE(MAX(attempt_number), 0) + 1 FROM attempts WHERE task_id = ?",
    )
    .bind(task_id)
    .fetch_one(&mut **transaction)
    .await?;
    let attempt_id = format!("{task_id}-cloud-a{number}");
    sqlx::query(
        "INSERT INTO attempts (id, task_id, attempt_number, state, failure_reason, correlation_id) VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(&attempt_id)
    .bind(task_id)
    .bind(number)
    .bind(encode(&state)?)
    .bind(failure_reason)
    .bind(correlation_id)
    .execute(&mut **transaction)
    .await?;
    bump_task_version(transaction, task_id).await?;
    let payload = serde_json::json!({
        "attempt_id": &attempt_id,
        "attempt_number": number,
        "state": state,
    });
    append_durable_event(transaction, task_id, None, "attempt.created", &payload).await
}

#[cfg(test)]
mod tests {
    use super::{CLOUD_TASK_PAGE_SQL, COUNT_CLOUD_TASKS_SQL};
    use crate::sqlite_ops::encode;
    use crate::{SqliteStore, StoreError};
    use orchestrator_core::task::TaskState;

    /// `EXPLAIN QUERY PLAN` rows; the plan step is the `detail` column.
    type PlanRow = (i64, i64, i64, String);

    /// The plan steps of the count SQL, bound as `count_cloud_tasks` binds it.
    fn count_plan(store: &SqliteStore) -> Vec<String> {
        let state = encode(&TaskState::Queued).unwrap();
        store
            .call(|pool| async move {
                let rows: Vec<PlanRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
                    "EXPLAIN QUERY PLAN {COUNT_CLOUD_TASKS_SQL}"
                )))
                .bind(state)
                .bind(256_i64)
                .fetch_all(&pool)
                .await?;
                Ok(rows.into_iter().map(|row| row.3).collect::<Vec<String>>())
            })
            .unwrap()
    }

    /// The plan steps of the keyset page SQL, bound as `cloud_task_page` binds it.
    fn page_plan(store: &SqliteStore) -> Vec<String> {
        let state = encode(&TaskState::Queued).unwrap();
        store
            .call(|pool| async move {
                let rows: Vec<PlanRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
                    "EXPLAIN QUERY PLAN {CLOUD_TASK_PAGE_SQL}"
                )))
                .bind(state)
                .bind(0_i64)
                .bind(256_i64)
                .fetch_all(&pool)
                .await?;
                Ok(rows.into_iter().map(|row| row.3).collect::<Vec<String>>())
            })
            .unwrap()
    }

    #[test]
    fn the_count_and_the_keyset_page_read_through_the_target_state_index() {
        let directory = tempfile::tempdir().unwrap();
        let store = SqliteStore::new(&directory.path().join("store.sqlite")).unwrap();
        let count = count_plan(&store);
        let page = page_plan(&store);
        for (name, plan) in [("count", &count), ("page", &page)] {
            assert!(
                plan.iter()
                    .any(|step| step.contains("tasks_by_effective_target_state")),
                "the {name} plan does not use the target-state index: {plan:?}"
            );
            assert!(
                !plan.iter().any(|step| step.starts_with("SCAN tasks")),
                "the {name} plan scans every task: {plan:?}"
            );
        }
        assert!(
            !page.iter().any(|step| step.contains("TEMP B-TREE")),
            "the page sorts its matches instead of reading them in rowid order: {page:?}"
        );
    }

    #[test]
    fn a_very_large_cloud_queue_stays_bounded() {
        let directory = tempfile::tempdir().unwrap();
        let store = SqliteStore::new(&directory.path().join("store.sqlite")).unwrap();
        let state = encode(&TaskState::Queued).unwrap();
        store
            .call(|pool| async move {
                let mut transaction = pool.begin().await?;
                sqlx::query(
                    "INSERT INTO projects (id, root_path, settings) \
                     VALUES ('p1', '/work/p1', '{}')",
                )
                .execute(&mut *transaction)
                .await?;
                for index in 0..5_000 {
                    sqlx::query(
                        "INSERT INTO tasks (id, project_id, state, contract_json, version) \
                         VALUES (?, 'p1', ?, ?, 1)",
                    )
                    .bind(format!("task-{index:05}"))
                    .bind(state.as_str())
                    .bind(r#"{"execution_target":"cloud"}"#)
                    .execute(&mut *transaction)
                    .await?;
                }
                transaction.commit().await?;
                Ok(())
            })
            .unwrap();

        assert_eq!(
            store.count_cloud_tasks(TaskState::Queued, 100).unwrap(),
            101
        );

        let first = store.cloud_task_page(TaskState::Queued, 0, 50).unwrap();
        let cursor = first.last().unwrap().0;
        let second = store
            .cloud_task_page(TaskState::Queued, cursor, 50)
            .unwrap();
        assert_eq!(first.len(), 50);
        assert_eq!(second.len(), 50);
        let rows: Vec<(i64, String)> = first.into_iter().chain(second).collect();
        assert!(
            rows.windows(2).all(|pair| pair[0].0 < pair[1].0),
            "the pages are not in rowid order"
        );
        // Rowids follow insertion order, so the two pages read task-00000..task-00099 exactly.
        let ids: Vec<String> = rows.into_iter().map(|(_, id)| id).collect();
        let expected: Vec<String> = (0..100).map(|index| format!("task-{index:05}")).collect();
        assert_eq!(ids, expected);
    }

    #[test]
    fn the_cloud_writers_refuse_a_local_task_before_any_write() {
        let directory = tempfile::tempdir().unwrap();
        let store = SqliteStore::new(&directory.path().join("store.sqlite")).unwrap();
        let queued = encode(&TaskState::Queued).unwrap();
        store
            .call(|pool| async move {
                sqlx::query(
                    "INSERT INTO projects (id, root_path, settings) \
                     VALUES ('p1', '/work/p1', '{}')",
                )
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO tasks (id, project_id, state, contract_json, version) \
                     VALUES ('local-1', 'p1', ?, ?, 1)",
                )
                .bind(queued)
                .bind(r#"{"execution_target":"local"}"#)
                .execute(&pool)
                .await?;
                Ok(())
            })
            .unwrap();

        let refusals = [
            store
                .fail_cloud_task("local-1", "run lost", None)
                .unwrap_err(),
            store.cancel_cloud_task("local-1", "revoked").unwrap_err(),
            store.admit_cloud_task("local-1", "admitted").unwrap_err(),
            store.retry_cloud_task("local-1", "admitted").unwrap_err(),
        ];
        for refusal in &refusals {
            assert!(
                matches!(
                    refusal,
                    StoreError::RecordNotFound {
                        entity: "cloud task",
                        ..
                    }
                ),
                "{refusal:?}"
            );
        }
        let (state, attempts): (String, i64) = store
            .call(|pool| async move {
                let row: (String, i64) = sqlx::query_as(
                    "SELECT state, (SELECT COUNT(*) FROM attempts WHERE task_id = 'local-1') \
                     FROM tasks WHERE id = 'local-1'",
                )
                .fetch_one(&pool)
                .await?;
                Ok(row)
            })
            .unwrap();
        assert_eq!((state, attempts), (encode(&TaskState::Queued).unwrap(), 0));
    }

    #[test]
    fn an_upgraded_request_with_no_run_starts_unknown_and_a_new_row_does_not() {
        use sqlx::migrate::Migrator;
        use std::borrow::Cow;

        static MIGRATIONS: Migrator = sqlx::migrate!("./migrations");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let pool = sqlx::sqlite::SqlitePoolOptions::new()
                .max_connections(1)
                .connect("sqlite::memory:")
                .await
                .unwrap();
            // The schema as migration 0096 leaves it: one request whose answer was lost, and one that ran.
            let before_0097 = Migrator {
                migrations: Cow::Owned(
                    MIGRATIONS
                        .iter()
                        .filter(|m| m.version < 97)
                        .cloned()
                        .collect(),
                ),
                ..Migrator::DEFAULT
            };
            before_0097.run(&pool).await.unwrap();
            sqlx::raw_sql(
                "INSERT INTO projects (id, root_path, settings) VALUES ('p', '/repo', '{}');
                 INSERT INTO tasks (id, project_id, state, contract_json, version) VALUES
                    ('lost', 'p', '\"Queued\"', '{}', 1),
                    ('ran', 'p', '\"Running\"', '{}', 1);
                 INSERT INTO cloud_requests (task_id, request_uuid, attempts, run_id) VALUES
                    ('lost', 'uuid-lost', 1, NULL),
                    ('ran', 'uuid-ran', 1, 'run-1');",
            )
            .execute(&pool)
            .await
            .unwrap();
            MIGRATIONS.run(&pool).await.unwrap();
            sqlx::raw_sql(
                "INSERT INTO tasks (id, project_id, state, contract_json, version)
                    VALUES ('new', 'p', '\"Queued\"', '{}', 1);
                 INSERT INTO cloud_requests (task_id, request_uuid) VALUES ('new', 'uuid-new');",
            )
            .execute(&pool)
            .await
            .unwrap();
            let flags: Vec<(String, i64)> = sqlx::query_as(
                "SELECT task_id, outcome_unknown FROM cloud_requests ORDER BY task_id",
            )
            .fetch_all(&pool)
            .await
            .unwrap();
            assert_eq!(
                flags,
                vec![
                    ("lost".to_owned(), 1),
                    ("new".to_owned(), 0),
                    ("ran".to_owned(), 0),
                ]
            );
        });
    }
}
