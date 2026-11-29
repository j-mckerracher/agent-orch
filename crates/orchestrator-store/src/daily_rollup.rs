//! Pure daily activity rollup computation per local calendar day from journal rows.

use std::collections::{BTreeMap, HashSet};
use std::str::FromStr;

use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::Timestamp;
use thiserror::Error;

/// Minimal journal row projection needed for daily activity rollups.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalRow {
    pub created_at: String,
    pub task_id: String,
    pub kind: String,
}

/// Activity summary for a single local calendar day (`YYYY-MM-DD`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DailyRollup {
    pub day: String,
    pub event_count: u64,
    pub task_count: u64,
    pub kinds: BTreeMap<String, u64>,
    pub pr_event_count: u64,
}

/// Failure computing daily activity rollups. Rollups fail closed rather than skipping rows.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RollupError {
    #[error("invalid timezone: {0}")]
    InvalidTimezone(String),
    #[error("invalid timestamp at row {index}: {value}")]
    InvalidTimestamp { index: usize, value: String },
}

#[derive(Default)]
struct DayAccumulator<'a> {
    event_count: u64,
    task_ids: HashSet<&'a str>,
    kinds: BTreeMap<String, u64>,
    pr_event_count: u64,
}

/// Computes one [`DailyRollup`] per local calendar day that has at least one row, sorted
/// ascending by `day` (`YYYY-MM-DD`) in `timezone`.
///
/// Fails closed if `timezone` is unknown or if any row has an unparsable or out-of-range
/// `created_at` instant.
pub fn daily_rollups(rows: &[JournalRow], timezone: &str) -> Result<Vec<DailyRollup>, RollupError> {
    let zone =
        TimeZone::get(timezone).map_err(|_| RollupError::InvalidTimezone(timezone.to_owned()))?;

    let mut by_day: BTreeMap<Date, DayAccumulator<'_>> = BTreeMap::new();

    for (index, row) in rows.iter().enumerate() {
        let instant =
            Timestamp::from_str(&row.created_at).map_err(|_| RollupError::InvalidTimestamp {
                index,
                value: row.created_at.clone(),
            })?;
        let day = zone.to_datetime(instant).date();

        let acc = by_day.entry(day).or_default();
        acc.event_count += 1;
        acc.task_ids.insert(&row.task_id);
        if let Some(count) = acc.kinds.get_mut(row.kind.as_str()) {
            *count += 1;
        } else {
            acc.kinds.insert(row.kind.clone(), 1);
        }
        if row.kind.starts_with("pr.") {
            acc.pr_event_count += 1;
        }
    }

    Ok(by_day
        .into_iter()
        .map(|(day, acc)| DailyRollup {
            day: day.to_string(),
            event_count: acc.event_count,
            task_count: acc.task_ids.len() as u64,
            kinds: acc.kinds,
            pr_event_count: acc.pr_event_count,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{daily_rollups, DailyRollup, JournalRow, RollupError};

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
}
