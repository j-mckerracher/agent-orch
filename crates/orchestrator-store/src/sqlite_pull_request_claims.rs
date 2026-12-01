//! The pull requests a worker reports it opened (DPES-1108, migration 0108).
//!
//! A `pr-opened` status line writes one `claimed` row per URL, under the attempt that reported
//! it. The daemon checks each claim against the forge before it adopts the pull request, and
//! a claim that fails the check is `refused` with a reason. The rows hold the URL and the head
//! branch as the worker wrote them, and nothing else from the remote.

use orchestrator_core::worker_status::PullRequestReport;

use crate::sqlite_ops::validate_task_id;
use crate::{SqliteStore, StoreError};

impl SqliteStore {
    /// Records the pull requests one run reported, as `claimed` claims of `attempt_id`. A URL the
    /// attempt already claimed keeps the row it has, so a repeated line changes nothing. Time is
    /// passed in by the caller.
    pub fn record_pull_request_claims(
        &self,
        task_id: &str,
        attempt_id: &str,
        reports: &[PullRequestReport],
        now_ms: i64,
    ) -> Result<(), StoreError> {
        validate_task_id(task_id)?;
        let (task_id, attempt_id) = (task_id.to_owned(), attempt_id.to_owned());
        let reports = reports.to_vec();
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            for report in &reports {
                sqlx::query(
                    "INSERT OR IGNORE INTO pull_request_claims \
                     (task_id, attempt_id, url, head_branch, state, created_ms) \
                     VALUES (?, ?, ?, ?, 'claimed', ?)",
                )
                .bind(&task_id)
                .bind(&attempt_id)
                .bind(&report.url)
                .bind(&report.head_branch)
                .bind(now_ms)
                .execute(&mut *transaction)
                .await?;
            }
            transaction.commit().await?;
            Ok(())
        })
    }

    /// Whether the attempt reported a pull request, whatever became of it. A clean exit of such
    /// an attempt waits for the pull request and never becomes a candidate.
    pub fn attempt_reported_pull_request(&self, attempt_id: &str) -> Result<bool, StoreError> {
        let attempt_id = attempt_id.to_owned();
        self.call(move |pool| async move {
            let reported: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pull_request_claims WHERE attempt_id = ?)",
            )
            .bind(&attempt_id)
            .fetch_one(&pool)
            .await?;
            Ok(reported)
        })
    }
}
