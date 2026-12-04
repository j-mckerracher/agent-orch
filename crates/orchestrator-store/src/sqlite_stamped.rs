//! The commits MCAO stamped with a task's trailers (DPES-741, migration 0134).
//!
//! The daemon records each commit before the candidate's branch moves to it. Delivery accepts a commit only when a
//! record names it, because the trailers inside a commit are text a worker can write too. A record is never changed,
//! replaced or removed, and the first record of a commit is the one kept.

use std::collections::HashMap;

use sqlx::Row;

use crate::sqlite_ops::validate_task_id;
use crate::{SqliteStore, StoreError};

/// One commit MCAO stamped for a task, with the requester and audit id it wrote into the commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StampedCommit {
    /// The full commit id: 40 lowercase hexadecimal digits, or 64 in a SHA-256 repository.
    pub commit: String,
    /// The requester the commit names: a GitHub login, or an `hmac-sha256:` pseudonym.
    pub requester: String,
    /// The attempt's audit correlation id, a canonical UUIDv7.
    pub correlation_id: String,
}

impl SqliteStore {
    /// Records commits MCAO stamped for `task_id`, in one transaction. A commit that already has a record keeps it. Any
    /// row the table refuses fails the whole call, so nothing from the batch is recorded.
    pub fn record_stamped_commits(
        &self,
        task_id: &str,
        commits: &[StampedCommit],
    ) -> Result<(), StoreError> {
        validate_task_id(task_id)?;
        let task_id = task_id.to_owned();
        let commits = commits.to_vec();
        self.call(move |pool| async move {
            let mut transaction = pool.begin().await?;
            for record in &commits {
                let known = sqlx::query(
                    "SELECT 1 FROM stamped_commits WHERE task_id = ? AND commit_sha = ?",
                )
                .bind(&task_id)
                .bind(&record.commit)
                .fetch_optional(&mut *transaction)
                .await?;
                if known.is_some() {
                    continue;
                }
                sqlx::query(
                    "INSERT INTO stamped_commits \
                     (task_id, commit_sha, requester, correlation_id) VALUES (?, ?, ?, ?)",
                )
                .bind(&task_id)
                .bind(&record.commit)
                .bind(&record.requester)
                .bind(&record.correlation_id)
                .execute(&mut *transaction)
                .await?;
            }
            transaction.commit().await?;
            Ok(())
        })
    }

    /// The commits MCAO recorded for `task_id`, by commit id.
    pub fn stamped_commits(
        &self,
        task_id: &str,
    ) -> Result<HashMap<String, StampedCommit>, StoreError> {
        validate_task_id(task_id)?;
        let task_id = task_id.to_owned();
        self.call(move |pool| async move {
            let rows = sqlx::query(
                "SELECT commit_sha, requester, correlation_id FROM stamped_commits \
                 WHERE task_id = ?",
            )
            .bind(&task_id)
            .fetch_all(&pool)
            .await?;
            let mut stamped = HashMap::with_capacity(rows.len());
            for row in &rows {
                let record = StampedCommit {
                    commit: row.try_get("commit_sha")?,
                    requester: row.try_get("requester")?,
                    correlation_id: row.try_get("correlation_id")?,
                };
                stamped.insert(record.commit.clone(), record);
            }
            Ok(stamped)
        })
    }
}
