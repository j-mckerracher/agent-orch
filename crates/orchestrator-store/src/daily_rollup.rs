//! Daily activity rollups over the durable journal (DPES-745).
//!
//! A rollup counts one home's journal events per calendar day. Days are UTC, so a rollup joins
//! gh-aw activity on one key: the human's GitHub login, lowercased, and the UTC date
//! `YYYY-MM-DD`. A day with journal activity yields a row whether or not a pull request opened or
//! merged that day. A day with no rows yields none. Rollups are metadata only: counts and event
//! kind names, never payloads.
//!
//! The fold keeps memory proportional to days, kinds and distinct tasks per day. The store reads
//! the journal in bounded pages, so a long-lived home is read in constant space per page.

use std::collections::{BTreeMap, HashSet};
use std::str::FromStr;

use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::Timestamp;
use serde::Serialize;
use thiserror::Error;

use crate::instant::utc_instant;
use crate::{SqliteStore, StoreError};

/// Journal rows read per page. Bounds what one store read holds in memory.
const ROLLUP_PAGE_ROWS: usize = 1024;

/// The zone of every rollup day. The gh-aw key is the UTC calendar date.
const ROLLUP_TIME_ZONE: &str = "UTC";

/// Minimal journal row projection needed for daily activity rollups.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalRow {
    pub created_at: String,
    pub task_id: String,
    pub kind: String,
}

/// Activity summary for one calendar day (`YYYY-MM-DD`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DailyRollup {
    pub day: String,
    pub event_count: u64,
    pub task_count: u64,
    pub kinds: BTreeMap<String, u64>,
    pub pr_event_count: u64,
}

/// One day of one home's activity for one human. `human` and `day` are the gh-aw correlation key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HomeDailyRollup {
    pub home_id: String,
    pub human: String,
    #[serde(flatten)]
    pub rollup: DailyRollup,
}

/// Failure computing daily activity rollups. Rollups fail closed rather than skipping rows.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RollupError {
    #[error("invalid timezone: {0}")]
    InvalidTimezone(String),
    #[error("invalid timestamp at row {index}: {value}")]
    InvalidTimestamp { index: usize, value: String },
    #[error("the GitHub login is not a valid login")]
    InvalidLogin,
}

#[derive(Default)]
struct DayAccumulator {
    event_count: u64,
    task_ids: HashSet<String>,
    kinds: BTreeMap<String, u64>,
    pr_event_count: u64,
}

/// Folds journal rows into daily rollups one row at a time.
pub struct DailyRollupBuilder {
    zone: TimeZone,
    rows: usize,
    by_day: BTreeMap<Date, DayAccumulator>,
}

impl DailyRollupBuilder {
    /// A builder whose days are calendar days in `timezone`, an IANA zone name.
    pub fn new(timezone: &str) -> Result<Self, RollupError> {
        let zone = TimeZone::get(timezone)
            .map_err(|_| RollupError::InvalidTimezone(timezone.to_owned()))?;
        Ok(Self {
            zone,
            rows: 0,
            by_day: BTreeMap::new(),
        })
    }

    /// Counts one journal row. `created_at` is the row's RFC 3339 instant.
    pub fn push(&mut self, created_at: &str, task_id: &str, kind: &str) -> Result<(), RollupError> {
        let instant =
            Timestamp::from_str(created_at).map_err(|_| RollupError::InvalidTimestamp {
                index: self.rows,
                value: created_at.to_owned(),
            })?;
        self.rows += 1;
        let day = self.zone.to_datetime(instant).date();

        let acc = self.by_day.entry(day).or_default();
        acc.event_count += 1;
        if !acc.task_ids.contains(task_id) {
            acc.task_ids.insert(task_id.to_owned());
        }
        if let Some(count) = acc.kinds.get_mut(kind) {
            *count += 1;
        } else {
            acc.kinds.insert(kind.to_owned(), 1);
        }
        if kind.starts_with("pr.") {
            acc.pr_event_count += 1;
        }
        Ok(())
    }

    /// One rollup per day that has at least one row, oldest first.
    pub fn finish(self) -> Vec<DailyRollup> {
        self.by_day
            .into_iter()
            .map(|(day, acc)| DailyRollup {
                day: day.to_string(),
                event_count: acc.event_count,
                task_count: acc.task_ids.len() as u64,
                kinds: acc.kinds,
                pr_event_count: acc.pr_event_count,
            })
            .collect()
    }
}

/// Computes one [`DailyRollup`] per calendar day in `timezone` that has at least one row, sorted
/// ascending by `day` (`YYYY-MM-DD`).
///
/// Fails closed if `timezone` is unknown or if any row has an unparsable or out-of-range
/// `created_at` instant.
pub fn daily_rollups(rows: &[JournalRow], timezone: &str) -> Result<Vec<DailyRollup>, RollupError> {
    let mut builder = DailyRollupBuilder::new(timezone)?;
    for row in rows {
        builder.push(&row.created_at, &row.task_id, &row.kind)?;
    }
    Ok(builder.finish())
}

/// The correlation form of a GitHub login: lowercased, 1 to 39 ASCII letters, digits, hyphens, or
/// underscores. `None` for anything else, so a malformed login never becomes a key.
pub fn normalize_login(login: &str) -> Option<String> {
    let shaped = !login.is_empty()
        && login.len() <= 39
        && login
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_');
    shaped.then(|| login.to_ascii_lowercase())
}

/// One journal row as the store's page reader returns it, with the sequence it is read by.
#[derive(Debug, Clone, PartialEq, Eq)]
struct JournalPageRow {
    sequence: i64,
    /// The append instant, or the whole-second `created_at` of a row written before migration 0091.
    at: String,
    task_id: String,
    kind: String,
}

/// Where a paged journal read continues, and how many rows each page holds.
struct PageCursor {
    after: i64,
    limit: i64,
    page_rows: usize,
}

impl PageCursor {
    /// A cursor at the start of the journal. A page holds at least one row.
    fn new(page_rows: usize) -> Result<Self, StoreError> {
        if page_rows == 0 {
            return Err(StoreError::InvalidEventLimit);
        }
        let limit = i64::try_from(page_rows).map_err(|_| StoreError::InvalidEventLimit)?;
        Ok(Self {
            after: 0,
            limit,
            page_rows,
        })
    }

    /// Folds one page into `builder` and moves the cursor past it. Returns `false` once a short
    /// page shows that the journal has no more rows.
    fn accept(
        &mut self,
        builder: &mut DailyRollupBuilder,
        page: Vec<JournalPageRow>,
    ) -> Result<bool, RollupError> {
        let full = page.len() == self.page_rows;
        for row in page {
            self.after = row.sequence;
            builder.push(&utc_instant(row.at), &row.task_id, &row.kind)?;
        }
        Ok(full)
    }
}

/// Reads up to `limit` journal rows after `after_sequence` on `connection`, in sequence order.
async fn journal_page(
    connection: &mut sqlx::SqliteConnection,
    after_sequence: i64,
    limit: i64,
) -> Result<Vec<JournalPageRow>, StoreError> {
    let rows = sqlx::query_as::<_, (i64, String, String, String)>(
        "SELECT sequence, COALESCE(observed_at, created_at), task_id, kind \
         FROM durable_events WHERE sequence > ? ORDER BY sequence LIMIT ?",
    )
    .bind(after_sequence)
    .bind(limit)
    .fetch_all(connection)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(sequence, at, task_id, kind)| JournalPageRow {
            sequence,
            at,
            task_id,
            kind,
        })
        .collect())
}

impl SqliteStore {
    /// This journal's daily rollups for `human` on `home_id`: one row per UTC day with at least one
    /// event, oldest first. Writes nothing.
    ///
    /// Each event's day is its `observed_at` append instant. A row written before migration 0091
    /// has none, so its whole-second `created_at` stands in. A malformed login or an unparsable
    /// timestamp fails the whole read rather than dropping rows.
    ///
    /// Every page reads inside one transaction, so a rotation that deletes journal rows cannot
    /// remove rows the fold has yet to read, nor mix pre- and post-rotation counts.
    pub fn journal_daily_rollups(
        &self,
        home_id: &str,
        human: &str,
    ) -> Result<Vec<HomeDailyRollup>, StoreError> {
        let human = normalize_login(human).ok_or(RollupError::InvalidLogin)?;
        let days = self.call(move |pool| async move {
            let mut transaction = pool.begin().await?;
            let mut builder = DailyRollupBuilder::new(ROLLUP_TIME_ZONE)?;
            let mut cursor = PageCursor::new(ROLLUP_PAGE_ROWS)?;
            loop {
                let page = journal_page(&mut transaction, cursor.after, cursor.limit).await?;
                if !cursor.accept(&mut builder, page)? {
                    break;
                }
            }
            transaction.commit().await?;
            Ok(builder.finish())
        })?;
        Ok(days
            .into_iter()
            .map(|rollup| HomeDailyRollup {
                home_id: home_id.to_owned(),
                human: human.clone(),
                rollup,
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{
        daily_rollups, normalize_login, DailyRollup, DailyRollupBuilder, JournalPageRow,
        JournalRow, PageCursor, RollupError,
    };

    fn row(created_at: &str, task_id: &str, kind: &str) -> JournalRow {
        JournalRow {
            created_at: created_at.to_owned(),
            task_id: task_id.to_owned(),
            kind: kind.to_owned(),
        }
    }

    #[test]
    fn empty_rows_with_valid_timezone_returns_empty_vec() {
        let rollups = daily_rollups(&[], "UTC").expect("valid UTC timezone");
        assert!(rollups.is_empty());
    }

    #[test]
    fn rollup_for_day_without_pr_has_zero_pr_events() {
        let rows = vec![
            row("2026-03-10T09:00:00.000Z", "task-1", "task.created"),
            row("2026-03-10T09:15:00.250Z", "task-1", "tool.call_started"),
            row("2026-03-10T10:00:00.500Z", "task-2", "session.started"),
        ];

        let rollups = daily_rollups(&rows, "UTC").expect("rollup should succeed");
        assert_eq!(
            rollups,
            vec![DailyRollup {
                day: "2026-03-10".to_owned(),
                event_count: 3,
                task_count: 2,
                kinds: BTreeMap::from([
                    ("session.started".to_owned(), 1),
                    ("task.created".to_owned(), 1),
                    ("tool.call_started".to_owned(), 1),
                ]),
                pr_event_count: 0,
            }]
        );
    }

    #[test]
    fn midnight_boundary_assigns_exact_midnight_to_new_day_and_one_second_before_to_previous_day() {
        let rows = vec![
            row("2026-03-10T23:59:59.000Z", "task-1", "task.updated"),
            row("2026-03-11T00:00:00.000Z", "task-1", "pr.opened"),
        ];

        let rollups = daily_rollups(&rows, "UTC").expect("rollup should succeed");
        assert_eq!(rollups.len(), 2);
        assert_eq!(rollups[0].day, "2026-03-10");
        assert_eq!(rollups[0].event_count, 1);
        assert_eq!(rollups[0].pr_event_count, 0);
        assert_eq!(rollups[1].day, "2026-03-11");
        assert_eq!(rollups[1].event_count, 1);
        assert_eq!(rollups[1].pr_event_count, 1);
    }

    #[test]
    fn non_utc_timezone_buckets_by_local_date_when_utc_date_differs() {
        // In Pacific/Auckland during NZDT (UTC+13), 2026-03-10T11:00:00Z is 2026-03-11T00:00:00+13:00.
        let rows = vec![
            row("2026-03-10T10:59:59.000Z", "task-1", "task.created"),
            row("2026-03-10T11:00:00.000Z", "task-2", "pr.opened"),
        ];

        let rollups = daily_rollups(&rows, "Pacific/Auckland").expect("rollup should succeed");
        assert_eq!(rollups.len(), 2);
        assert_eq!(rollups[0].day, "2026-03-10");
        assert_eq!(rollups[0].event_count, 1);
        assert_eq!(rollups[0].task_count, 1);
        assert_eq!(rollups[0].pr_event_count, 0);
        assert_eq!(rollups[1].day, "2026-03-11");
        assert_eq!(rollups[1].event_count, 1);
        assert_eq!(rollups[1].task_count, 1);
        assert_eq!(rollups[1].pr_event_count, 1);
    }

    #[test]
    fn dst_spring_forward_day_in_america_new_york_spans_23_hours() {
        // 2026-03-08 in America/New_York:
        // - 00:00:00 EST (-05:00) == 2026-03-08T05:00:00Z
        // - 02:00:00 EST -> 03:00:00 EDT (-04:00) at 2026-03-08T07:00:00Z
        // - 23:59:59 EDT (-04:00) == 2026-03-09T03:59:59Z
        // - Next day 00:00:00 EDT == 2026-03-09T04:00:00Z
        let rows = vec![
            row("2026-03-08T04:59:59.000Z", "task-prev", "task.created"),
            row("2026-03-08T05:00:00.000Z", "task-dst-1", "task.created"),
            row("2026-03-08T07:00:00.000Z", "task-dst-1", "pr.opened"),
            row("2026-03-09T03:59:59.000Z", "task-dst-2", "task.completed"),
            row("2026-03-09T04:00:00.000Z", "task-next", "pr.merged"),
        ];

        let rollups = daily_rollups(&rows, "America/New_York").expect("rollup should succeed");
        assert_eq!(rollups.len(), 3);

        assert_eq!(rollups[0].day, "2026-03-07");
        assert_eq!(rollups[0].event_count, 1);
        assert_eq!(rollups[0].task_count, 1);
        assert_eq!(rollups[0].pr_event_count, 0);

        assert_eq!(rollups[1].day, "2026-03-08");
        assert_eq!(rollups[1].event_count, 3);
        assert_eq!(rollups[1].task_count, 2);
        assert_eq!(rollups[1].pr_event_count, 1);

        assert_eq!(rollups[2].day, "2026-03-09");
        assert_eq!(rollups[2].event_count, 1);
        assert_eq!(rollups[2].task_count, 1);
        assert_eq!(rollups[2].pr_event_count, 1);
    }

    #[test]
    fn rollups_are_sorted_ascending_by_day_and_kind_counts_sum_to_event_count() {
        let rows = vec![
            row("2026-03-12T12:00:00.000Z", "task-3", "pr.merged"),
            row("2026-03-10T08:00:00.000Z", "task-1", "task.created"),
            row("2026-03-11T15:00:00.000Z", "task-2", "pr.opened"),
            row("2026-03-10T08:30:00.000Z", "task-1", "pr_not_a_prefix"),
            row("2026-03-11T15:05:00.000Z", "task-2", "pr.opened"),
            row("2026-03-11T16:00:00.000Z", "task-4", "tool.call_finished"),
        ];

        let rollups = daily_rollups(&rows, "UTC").expect("rollup should succeed");
        let days: Vec<&str> = rollups.iter().map(|r| r.day.as_str()).collect();
        assert_eq!(days, vec!["2026-03-10", "2026-03-11", "2026-03-12"]);

        for rollup in &rollups {
            let kinds_sum: u64 = rollup.kinds.values().sum();
            assert_eq!(kinds_sum, rollup.event_count);
        }

        // "pr_not_a_prefix" does not start with "pr."
        assert_eq!(rollups[0].pr_event_count, 0);
        assert_eq!(rollups[1].pr_event_count, 2);
        assert_eq!(rollups[1].task_count, 2);
        assert_eq!(rollups[2].pr_event_count, 1);
    }

    #[test]
    fn unknown_timezone_returns_rollup_error() {
        let rows = vec![row("2026-03-10T09:00:00.000Z", "task-1", "task.created")];

        assert_eq!(
            daily_rollups(&rows, "Mars/Olympus_Mons"),
            Err(RollupError::InvalidTimezone("Mars/Olympus_Mons".to_owned()))
        );
        assert_eq!(
            daily_rollups(&[], "Mars/Olympus_Mons"),
            Err(RollupError::InvalidTimezone("Mars/Olympus_Mons".to_owned()))
        );
    }

    #[test]
    fn unparsable_or_out_of_range_timestamp_fails_closed() {
        let unparsable = vec![
            row("2026-03-10T09:00:00.000Z", "task-1", "task.created"),
            row("not-a-timestamp", "task-2", "pr.opened"),
        ];
        assert_eq!(
            daily_rollups(&unparsable, "UTC"),
            Err(RollupError::InvalidTimestamp {
                index: 1,
                value: "not-a-timestamp".to_owned(),
            })
        );

        let out_of_range = vec![row("9999-12-31T23:59:59Z", "task-1", "task.created")];
        assert_eq!(
            daily_rollups(&out_of_range, "UTC"),
            Err(RollupError::InvalidTimestamp {
                index: 0,
                value: "9999-12-31T23:59:59Z".to_owned(),
            })
        );
    }

    fn page_row(sequence: i64, at: &str, task_id: &str, kind: &str) -> JournalPageRow {
        JournalPageRow {
            sequence,
            at: at.to_owned(),
            task_id: task_id.to_owned(),
            kind: kind.to_owned(),
        }
    }

    /// Folds `rows` the way the store does: each page is the next run of rows after the cursor.
    fn fold_journal(rows: &[JournalPageRow], page_rows: usize) -> Vec<DailyRollup> {
        let mut builder = DailyRollupBuilder::new("UTC").expect("UTC is a zone");
        let mut cursor = PageCursor::new(page_rows).expect("a positive page size");
        loop {
            let page: Vec<JournalPageRow> = rows
                .iter()
                .filter(|row| row.sequence > cursor.after)
                .take(cursor.page_rows)
                .cloned()
                .collect();
            if !cursor
                .accept(&mut builder, page)
                .expect("fold should succeed")
            {
                break;
            }
        }
        builder.finish()
    }

    #[test]
    fn paging_folds_every_row_once_whatever_the_page_size() {
        let journal: Vec<JournalPageRow> = (1..=7_i64)
            .map(|sequence| {
                let at = format!("2026-03-{:02}T12:00:00.000Z", 9 + sequence % 3);
                let task_id = format!("task-{}", sequence % 2);
                let kind = if sequence % 4 == 0 {
                    "pr.opened"
                } else {
                    "tool.call_started"
                };
                page_row(sequence, &at, &task_id, kind)
            })
            .collect();

        let whole = fold_journal(&journal, journal.len());
        assert_eq!(whole.iter().map(|day| day.event_count).sum::<u64>(), 7);
        for page_rows in 1..=8 {
            assert_eq!(
                fold_journal(&journal, page_rows),
                whole,
                "page of {page_rows} rows"
            );
        }
    }

    #[test]
    fn an_empty_journal_folds_to_no_rollups() {
        assert!(fold_journal(&[], 3).is_empty());
    }

    #[test]
    fn a_page_size_of_zero_is_refused_so_the_read_cannot_loop() {
        assert!(PageCursor::new(0).is_err());
    }

    #[test]
    fn a_login_is_keyed_lowercased_and_anything_else_is_refused() {
        assert_eq!(normalize_login("Octo-Cat_9").as_deref(), Some("octo-cat_9"));
        assert!(normalize_login(&"a".repeat(39)).is_some());
        let too_long = "a".repeat(40);
        for login in [
            "",
            "octo cat",
            "octo.cat",
            "octo-cat[bot]",
            "octo/cat",
            too_long.as_str(),
        ] {
            assert_eq!(normalize_login(login), None, "{login:?}");
        }
    }
}
