//! Direct SQLite reads for append-only execution attempt history.
//!
//! Attempt state lives in `attempts`, not in the event journal.
//! Updated: 2026-11-08T09:09:22Z.

use crate::sqlite_ops::{bump_task_version, current_task_state, validate_task_id};
use orchestrator_core::task::Attempt;
use sqlx::sqlite::SqliteRow;
use sqlx::Row;
use sqlx::SqliteConnection;
use std::collections::HashMap;

use crate::{SqliteStore, StoreError};

/// Decodes one `attempts` row. The select must name `id, attempt_number, state, failure_reason,
/// summary, changed_files`. Shared by every reader of attempts so they agree on the columns.
pub(crate) fn attempt_from_row(task_id: &str, row: &SqliteRow) -> Result<Attempt, StoreError> {
    let attempt_number = u32::try_from(row.try_get::<i64, _>("attempt_number")?).map_err(|_| {
        StoreError::Corrupt {
            task_id: task_id.to_owned(),
            detail: "attempt number exceeds u32".to_owned(),
        }
    })?;
    let changed_files = row
        .try_get::<Option<i64>, _>("changed_files")?
        .map(|count| {
            u32::try_from(count).map_err(|_| StoreError::Corrupt {
                task_id: task_id.to_owned(),
                detail: "changed file count exceeds u32".to_owned(),
            })
        })
        .transpose()?;
    let encoded_state: String = row.try_get("state")?;
    Ok(Attempt {
        id: row.try_get("id")?,
        task_id: task_id.to_owned(),
        attempt_number,
        state: serde_json::from_str(&encoded_state)?,
        failure_reason: row.try_get("failure_reason")?,
        summary: row.try_get("summary")?,
        changed_files,
    })
}

/// The attempt's audit correlation id, minted and stored on its row when the row has none. The UPDATE
/// names `correlation_id IS NULL`, and the id is read back afterwards, so two first callers agree on one.
pub(crate) async fn ensure_correlation_id(
    connection: &mut SqliteConnection,
    task_id: &str,
    attempt_number: i64,
) -> Result<String, StoreError> {
    const READ: &str =
        "SELECT correlation_id FROM attempts WHERE task_id = ? AND attempt_number = ?";
    let stored: Option<String> = sqlx::query_scalar::<_, Option<String>>(READ)
        .bind(task_id)
        .bind(attempt_number)
        .fetch_optional(&mut *connection)
        .await?
        .ok_or_else(|| StoreError::RecordNotFound {
            entity: "attempt",
            id: format!("{task_id}/{attempt_number}"),
        })?;
    if let Some(id) = stored {
        return Ok(id);
    }
    let minted = uuid::Uuid::now_v7().hyphenated().to_string();
    sqlx::query(
        "UPDATE attempts SET correlation_id = ? \
         WHERE task_id = ? AND attempt_number = ? AND correlation_id IS NULL",
    )
    .bind(&minted)
    .bind(task_id)
    .bind(attempt_number)
    .execute(&mut *connection)
    .await?;
    sqlx::query_scalar::<_, Option<String>>(READ)
        .bind(task_id)
        .bind(attempt_number)
        .fetch_one(&mut *connection)
        .await?
        .ok_or_else(|| StoreError::RecordNotFound {
            entity: "attempt",
            id: format!("{task_id}/{attempt_number}"),
        })
}

impl SqliteStore {
    /// Returns durable attempts ordered by attempt number. Unknown tasks return `NotFound`.
    pub fn attempts_for_task(&self, task_id: &str) -> Result<Vec<Attempt>, StoreError> {
        let task_id = task_id.to_owned();
        self.call(move |pool| async move {
            let exists =
                sqlx::query_scalar::<_, i64>("SELECT EXISTS (SELECT 1 FROM tasks WHERE id = ?)")
                    .bind(&task_id)
                    .fetch_one(&pool)
                    .await?;
            if exists == 0 {
                return Err(StoreError::NotFound(task_id));
            }

            let rows = sqlx::query(
                "SELECT id, attempt_number, state, failure_reason, summary, changed_files \
                 FROM attempts WHERE task_id = ? ORDER BY attempt_number",
            )
            .bind(&task_id)
            .fetch_all(&pool)
            .await?;
            rows.iter()
                .map(|row| attempt_from_row(&task_id, row))
                .collect()
        })
    }

    /// The attempt's audit correlation id, minted and stored the first time it is asked for (DPES-741).
    /// A local candidate asks when it is created, so its commit trailers and its handoff receipt name
    /// the one id that every later read returns unchanged.
    pub fn ensure_attempt_correlation_id(
        &self,
        task_id: &str,
        attempt_id: &str,
    ) -> Result<String, StoreError> {
        validate_task_id(task_id)?;
        let task_id = task_id.to_owned();
        let attempt_id = attempt_id.to_owned();
        self.call(move |pool| async move {
            let mut connection = pool.acquire().await?;
            let attempt_number: i64 = sqlx::query_scalar(
                "SELECT attempt_number FROM attempts WHERE task_id = ? AND id = ?",
            )
            .bind(&task_id)
            .bind(&attempt_id)
            .fetch_optional(&mut *connection)
            .await?
            .ok_or_else(|| StoreError::RecordNotFound {
                entity: "attempt",
                id: format!("{task_id}/{attempt_id}"),
            })?;
            ensure_correlation_id(&mut connection, &task_id, attempt_number).await
        })
    }

    /// The task whose attempt carries `correlation_id`, or `None` when no attempt does (DPES-741).
    pub fn task_for_correlation_id(
        &self,
        correlation_id: &str,
    ) -> Result<Option<String>, StoreError> {
        let correlation_id = correlation_id.to_owned();
        self.call(move |pool| async move {
            Ok(sqlx::query_scalar::<_, String>(
                "SELECT task_id FROM attempts WHERE correlation_id = ?",
            )
            .bind(&correlation_id)
            .fetch_optional(&pool)
            .await?)
        })
    }

    /// The audit correlation ids of the attempts of `task_ids` that have one, by task and then attempt id (DPES-741).
    /// Read only: an attempt without an id keeps none, so a read never mints one. Attempt ids repeat across tasks, so
    /// the task keys each id. One query reads every listed task.
    pub fn correlation_ids_by_attempt(
        &self,
        task_ids: &[String],
    ) -> Result<HashMap<String, HashMap<String, String>>, StoreError> {
        for task_id in task_ids {
            validate_task_id(task_id)?;
        }
        let task_ids = serde_json::to_string(task_ids)?;
        self.call(move |pool| async move {
            let rows = sqlx::query_as::<_, (String, String, String)>(
                "SELECT task_id, id, correlation_id FROM attempts \
                 WHERE task_id IN (SELECT value FROM json_each(?)) AND correlation_id IS NOT NULL",
            )
            .bind(task_ids)
            .fetch_all(&pool)
            .await?;
            let mut by_task: HashMap<String, HashMap<String, String>> = HashMap::new();
            for (task_id, attempt_id, correlation_id) in rows {
                by_task
                    .entry(task_id)
                    .or_default()
                    .insert(attempt_id, correlation_id);
            }
            Ok(by_task)
        })
    }

    /// Records the worker template selected for an attempt (DPES-764). Called once per attempt,
    /// when it is prepared. Like the summary, it moves the task version.
    pub fn record_attempt_worker_template(
        &self,
        task_id: &str,
        attempt_id: &str,
        template: &str,
    ) -> Result<(), StoreError> {
        validate_task_id(task_id)?;
        let task_id = task_id.to_owned();
        let attempt_id = attempt_id.to_owned();
        let template = template.to_owned();
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            current_task_state(&mut transaction, &task_id).await?;
            let updated =
                sqlx::query("UPDATE attempts SET worker_template = ? WHERE task_id = ? AND id = ?")
                    .bind(&template)
                    .bind(&task_id)
                    .bind(&attempt_id)
                    .execute(&mut *transaction)
                    .await?
                    .rows_affected();
            if updated != 1 {
                return Err(StoreError::NoAttempt {
                    attempt_id,
                    task_id,
                });
            }
            bump_task_version(&mut transaction, &task_id).await?;
            transaction.commit().await?;
            Ok(())
        })
    }

    /// The worker template selected for an attempt, or `None` for an attempt recorded before
    /// templates existed. An unknown attempt returns `NoAttempt`.
    pub fn attempt_worker_template(
        &self,
        task_id: &str,
        attempt_id: &str,
    ) -> Result<Option<String>, StoreError> {
        let task_id = task_id.to_owned();
        let attempt_id = attempt_id.to_owned();
        self.call(move |pool| async move {
            let row =
                sqlx::query("SELECT worker_template FROM attempts WHERE task_id = ? AND id = ?")
                    .bind(&task_id)
                    .bind(&attempt_id)
                    .fetch_optional(&pool)
                    .await?;
            match row {
                Some(row) => Ok(row.try_get::<Option<String>, _>("worker_template")?),
                None => Err(StoreError::NoAttempt {
                    attempt_id,
                    task_id,
                }),
            }
        })
    }

    /// Records the bytes a workstream's instructions and knowledge index added to the attempt's
    /// first brief (DPES-1108), 0 for a task with no workstream text. Called once per attempt,
    /// when it is prepared. Like the worker template, it moves the task version.
    pub fn record_attempt_workstream_bytes(
        &self,
        task_id: &str,
        attempt_id: &str,
        bytes: u64,
    ) -> Result<(), StoreError> {
        validate_task_id(task_id)?;
        let task_id = task_id.to_owned();
        let attempt_id = attempt_id.to_owned();
        let bytes = i64::try_from(bytes).unwrap_or(i64::MAX);
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            current_task_state(&mut transaction, &task_id).await?;
            let updated = sqlx::query(
                "UPDATE attempts SET workstream_context_bytes = ? WHERE task_id = ? AND id = ?",
            )
            .bind(bytes)
            .bind(&task_id)
            .bind(&attempt_id)
            .execute(&mut *transaction)
            .await?
            .rows_affected();
            if updated != 1 {
                return Err(StoreError::NoAttempt {
                    attempt_id,
                    task_id,
                });
            }
            bump_task_version(&mut transaction, &task_id).await?;
            transaction.commit().await?;
            Ok(())
        })
    }

    /// The bytes a workstream added to each attempt's first brief, by attempt id. An attempt
    /// recorded before this was measured has no entry, so unknown never reads as zero.
    pub fn workstream_bytes_by_attempt(
        &self,
        task_id: &str,
    ) -> Result<std::collections::BTreeMap<String, u64>, StoreError> {
        let task_id = task_id.to_owned();
        self.call(move |pool| async move {
            let rows = sqlx::query(
                "SELECT id, workstream_context_bytes FROM attempts \
                 WHERE task_id = ? AND workstream_context_bytes IS NOT NULL",
            )
            .bind(&task_id)
            .fetch_all(&pool)
            .await?;
            rows.iter()
                .map(|row| {
                    let bytes = u64::try_from(row.try_get::<i64, _>("workstream_context_bytes")?)
                        .map_err(|_| StoreError::Corrupt {
                        task_id: task_id.clone(),
                        detail: "workstream context bytes are negative".to_owned(),
                    })?;
                    Ok((row.try_get::<String, _>("id")?, bytes))
                })
                .collect()
        })
    }
}
