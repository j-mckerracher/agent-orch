//! Review feedback of the watched pull requests (DPES-852, migration 0094).
//!
//! `pull_request_feedback` holds the daemon's last stored read of one pull request: its
//! schedule, the typed fault of the latest failed read, the last good view and the item keys
//! already seen. The daemon writes a row whole and reads it back; nothing here calls the forge.

use orchestrator_core::pr_feedback::FeedbackState;
use serde::de::DeserializeOwned;
use serde::Serialize;
use sqlx::sqlite::SqliteRow;
use sqlx::{Row, SqliteConnection};

use crate::sqlite_conversations::corrupt;
use crate::{SqliteStore, StoreError};

impl SqliteStore {
    /// The stored feedback state of `task_id`'s pull request; `None` before its first read.
    pub fn pull_request_feedback(
        &self,
        task_id: &str,
    ) -> Result<Option<FeedbackState>, StoreError> {
        let task_id = task_id.to_owned();
        self.call(move |pool| async move {
            let mut connection = pool.acquire().await?;
            read_feedback(&mut connection, &task_id).await
        })
    }

    /// Replaces the stored feedback state of `task_id`'s pull request.
    pub fn record_pull_request_feedback(
        &self,
        task_id: &str,
        state: &FeedbackState,
    ) -> Result<(), StoreError> {
        let task_id = task_id.to_owned();
        let next_poll = signed(state.next_poll_at_ms)?;
        let fetched = state.fetched_at_ms.map(signed).transpose()?;
        let observed = state.observed_at_ms.map(signed).transpose()?;
        let failures = i64::from(state.failures);
        let fault = state.fault.as_ref().map(encode).transpose()?;
        let feedback = encode(&state.feedback)?;
        let new_keys = encode(&state.new_keys)?;
        let seen_keys = encode(&state.seen_keys)?;
        self.call(move |pool| async move {
            let mut connection = pool.acquire().await?;
            sqlx::query(
                "INSERT INTO pull_request_feedback \
                 (task_id, next_poll_at_ms, fetched_at_ms, observed_at_ms, failures, fault, \
                  feedback, new_keys, seen_keys) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) \
                 ON CONFLICT(task_id) DO UPDATE SET \
                 next_poll_at_ms = excluded.next_poll_at_ms, \
                 fetched_at_ms = excluded.fetched_at_ms, \
                 observed_at_ms = excluded.observed_at_ms, \
                 failures = excluded.failures, \
                 fault = excluded.fault, \
                 feedback = excluded.feedback, \
                 new_keys = excluded.new_keys, \
                 seen_keys = excluded.seen_keys",
            )
            .bind(task_id)
            .bind(next_poll)
            .bind(fetched)
            .bind(observed)
            .bind(failures)
            .bind(fault)
            .bind(feedback)
            .bind(new_keys)
            .bind(seen_keys)
            .execute(&mut *connection)
            .await?;
            Ok(())
        })
    }
}

async fn read_feedback(
    connection: &mut SqliteConnection,
    task_id: &str,
) -> Result<Option<FeedbackState>, StoreError> {
    let row = sqlx::query(
        "SELECT next_poll_at_ms, fetched_at_ms, observed_at_ms, failures, fault, feedback, \
         new_keys, seen_keys FROM pull_request_feedback WHERE task_id = ?",
    )
    .bind(task_id)
    .fetch_optional(&mut *connection)
    .await?;
    row.as_ref().map(state_of).transpose()
}

fn state_of(row: &SqliteRow) -> Result<FeedbackState, StoreError> {
    let fault: Option<String> = row.try_get("fault")?;
    let failures: i64 = row.try_get("failures")?;
    let fetched: Option<i64> = row.try_get("fetched_at_ms")?;
    let observed: Option<i64> = row.try_get("observed_at_ms")?;
    Ok(FeedbackState {
        next_poll_at_ms: unsigned(row.try_get("next_poll_at_ms")?)?,
        fetched_at_ms: fetched.map(unsigned).transpose()?,
        observed_at_ms: observed.map(unsigned).transpose()?,
        failures: u32::try_from(failures).map_err(|error| corrupt(error.to_string()))?,
        fault: fault.as_deref().map(parse).transpose()?,
        feedback: parse(&row.try_get::<String, _>("feedback")?)?,
        new_keys: parse(&row.try_get::<String, _>("new_keys")?)?,
        seen_keys: parse(&row.try_get::<String, _>("seen_keys")?)?,
    })
}

fn signed(value: u64) -> Result<i64, StoreError> {
    i64::try_from(value).map_err(|error| corrupt(error.to_string()))
}

fn unsigned(value: i64) -> Result<u64, StoreError> {
    u64::try_from(value).map_err(|error| corrupt(error.to_string()))
}

fn encode(value: &impl Serialize) -> Result<String, StoreError> {
    serde_json::to_string(value).map_err(|error| corrupt(error.to_string()))
}

fn parse<T: DeserializeOwned>(text: &str) -> Result<T, StoreError> {
    serde_json::from_str(text).map_err(|error| corrupt(error.to_string()))
}
