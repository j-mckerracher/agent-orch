//! Per-period counts of pull request outcomes (DPES-748, slice 2).
//!
//! Reviewers ask whether agent-authored work survives review and merge. This module answers the
//! first part from data the daemon already stores: `pull_requests.merged_at` and `closed_at`
//! (migration 0101). It writes nothing and keeps no snapshot.
//!
//! # Definitions
//!
//! These are provisional defaults chosen by the coordinator. A metrics owner may revise them.
//! DPES-748 still lists the approved definitions as an open question, and the counts must not
//! be read as an approved acceptance rate.
//!
//! - **Metrics.** `merged` counts pull requests GitHub reports as merged. `closed_unmerged`
//!   counts pull requests closed without a merge. Open pull requests are excluded, so no
//!   rate is computed here.
//! - **Cohort.** Every row of `pull_requests`, plus the settled outcomes kept in
//!   `pull_request_outcome_history` (migration 0121). A retried task replaces its closed row, and
//!   the history keeps that outcome by pull request, so the count does not drop. A row exists
//!   only for a task MCAO recorded, either because MCAO opened the pull request for that task or
//!   because it adopted the pull request a worker opened for it. Human-authored pull requests
//!   have no task and no row, so they are excluded by construction.
//! - **Period.** The UTC calendar day of the outcome time: `merged_at` for a merged pull request
//!   and `closed_at` for a closed one. A week is the UTC Monday-to-Sunday span that contains that
//!   day, named by its Monday as `YYYY-MM-DD`. Days and weeks come from the same rows, so each
//!   sums to the same totals.
//! - **Unknown time.** A merged or closed row with no usable outcome time is counted under
//!   `unknown_time` and in no period. Rows that settled before migration 0101 are in this group,
//!   because nothing backfilled them. They are never counted as zero or placed on a guessed day.
//! - **Late data.** Counts are computed on every read from the stored times. A pull request whose
//!   state changes late lands in the period of its own event time, and earlier periods may
//!   change between reads. Settled rows are final, so a row never moves between periods.

use jiff::civil::Date;
use jiff::{Span, Timestamp};
use orchestrator_core::landing::PrState;
use serde::Serialize;

use crate::{SqliteStore, StoreError};

/// Merged and closed-unmerged pull requests of one period.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct OutcomeCounts {
    pub merged: u64,
    pub closed_unmerged: u64,
}

impl OutcomeCounts {
    fn add(&mut self, state: PrState) {
        match state {
            PrState::Merged => self.merged += 1,
            PrState::Closed => self.closed_unmerged += 1,
            PrState::Open => {}
        }
    }
}

/// The counts of one period. `period` is a UTC day, or the Monday that starts a week, as
/// `YYYY-MM-DD`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PeriodOutcomes {
    pub period: String,
    #[serde(flatten)]
    pub counts: OutcomeCounts,
}

/// Outcome counts by UTC day and by UTC week, oldest first.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct PullRequestOutcomes {
    pub days: Vec<PeriodOutcomes>,
    pub weeks: Vec<PeriodOutcomes>,
    /// Settled pull requests with no usable outcome time. In no day and no week.
    pub unknown_time: OutcomeCounts,
}

/// What the counts read of one stored pull request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutcomeRow {
    pub state: PrState,
    pub merged_at: Option<String>,
    pub closed_at: Option<String>,
}

impl OutcomeRow {
    /// The UTC day of the outcome this row's state describes, or `None` when that time is
    /// missing or not RFC 3339. The column of the other state is ignored.
    fn outcome_day(&self) -> Option<Date> {
        let text = match self.state {
            PrState::Merged => self.merged_at.as_deref(),
            PrState::Closed => self.closed_at.as_deref(),
            PrState::Open => None,
        }?;
        let instant: Timestamp = text.parse().ok()?;
        Some(instant.to_zoned(jiff::tz::TimeZone::UTC).date())
    }
}

/// The Monday of the week that contains `day`.
fn week_start(day: Date) -> Option<Date> {
    let since_monday = i64::from(day.weekday().to_monday_zero_offset());
    day.checked_sub(Span::new().days(since_monday)).ok()
}

/// Counts the settled rows by period. Open rows are skipped. Pure: the same rows in any order
/// give the same result.
pub fn count_outcomes(rows: &[OutcomeRow]) -> PullRequestOutcomes {
    let mut days = std::collections::BTreeMap::<Date, OutcomeCounts>::new();
    let mut weeks = std::collections::BTreeMap::<Date, OutcomeCounts>::new();
    let mut unknown_time = OutcomeCounts::default();
    for row in rows {
        if row.state == PrState::Open {
            continue;
        }
        match row
            .outcome_day()
            .and_then(|day| Some((day, week_start(day)?)))
        {
            Some((day, monday)) => {
                days.entry(day).or_default().add(row.state);
                weeks.entry(monday).or_default().add(row.state);
            }
            None => unknown_time.add(row.state),
        }
    }
    let periods = |map: std::collections::BTreeMap<Date, OutcomeCounts>| {
        map.into_iter()
            .map(|(date, counts)| PeriodOutcomes {
                period: date.to_string(),
                counts,
            })
            .collect()
    };
    PullRequestOutcomes {
        days: periods(days),
        weeks: periods(weeks),
        unknown_time,
    }
}

impl SqliteStore {
    /// Outcome counts of the pull requests of one project, or of all. Writes nothing.
    pub fn pull_request_outcomes(
        &self,
        project_id: Option<&str>,
    ) -> Result<PullRequestOutcomes, StoreError> {
        let project_id = project_id.map(str::to_owned);
        let rows = self.call(move |pool| async move {
            let stored = sqlx::query_as::<_, (String, Option<String>, Option<String>)>(
                "SELECT state, merged_at, closed_at FROM pull_requests p \
                 WHERE state != 'open' AND (?1 IS NULL OR project_id = ?1) \
                   AND NOT EXISTS (SELECT 1 FROM pull_request_outcome_history h \
                                   WHERE h.project_id = p.project_id AND h.number = p.number) \
                 UNION ALL \
                 SELECT state, merged_at, closed_at FROM pull_request_outcome_history \
                 WHERE ?1 IS NULL OR project_id = ?1",
            )
            .bind(&project_id)
            .fetch_all(&pool)
            .await?;
            stored
                .into_iter()
                .map(|(state, merged_at, closed_at)| {
                    let state = PrState::parse(&state).ok_or_else(|| {
                        crate::sqlite_conversations::corrupt(
                            "a stored pull request state is unknown".to_owned(),
                        )
                    })?;
                    Ok(OutcomeRow {
                        state,
                        merged_at,
                        closed_at,
                    })
                })
                .collect::<Result<Vec<_>, StoreError>>()
        })?;
        Ok(count_outcomes(&rows))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn merged(at: Option<&str>) -> OutcomeRow {
        OutcomeRow {
            state: PrState::Merged,
            merged_at: at.map(str::to_owned),
            closed_at: None,
        }
    }

    fn closed(at: Option<&str>) -> OutcomeRow {
        OutcomeRow {
            state: PrState::Closed,
            merged_at: None,
            closed_at: at.map(str::to_owned),
        }
    }

    fn period(period: &str, merged: u64, closed_unmerged: u64) -> PeriodOutcomes {
        PeriodOutcomes {
            period: period.to_owned(),
            counts: OutcomeCounts {
                merged,
                closed_unmerged,
            },
        }
    }

    #[test]
    fn the_day_is_the_utc_calendar_day_of_the_outcome_time() {
        let counted = count_outcomes(&[
            merged(Some("2026-11-26T23:59:59Z")),
            merged(Some("2026-11-27T00:00:00Z")),
            closed(Some("2026-11-27T23:59:59Z")),
        ]);
        assert_eq!(
            counted.days,
            [period("2026-11-26", 1, 0), period("2026-11-27", 1, 1)]
        );
    }

    #[test]
    fn a_week_runs_monday_to_sunday_and_is_named_by_its_monday() {
        // 2026-11-22 is a Sunday, 2026-11-23 a Monday, 2026-11-29 a Sunday.
        let counted = count_outcomes(&[
            merged(Some("2026-11-22T23:59:59Z")),
            merged(Some("2026-11-23T00:00:00Z")),
            closed(Some("2026-11-29T23:59:59Z")),
        ]);
        assert_eq!(
            counted.weeks,
            [period("2026-11-16", 1, 0), period("2026-11-23", 1, 1)]
        );
    }

    #[test]
    fn days_and_weeks_sum_to_the_same_totals() {
        let counted = count_outcomes(&[
            merged(Some("2026-01-01T10:00:00Z")),
            merged(Some("2026-01-08T10:00:00Z")),
            closed(Some("2026-01-09T10:00:00Z")),
            closed(None),
        ]);
        let total = |periods: &[PeriodOutcomes]| {
            periods.iter().fold((0, 0), |(merged, closed), p| {
                (merged + p.counts.merged, closed + p.counts.closed_unmerged)
            })
        };
        assert_eq!(total(&counted.days), (2, 1));
        assert_eq!(total(&counted.weeks), (2, 1));
    }

    #[test]
    fn open_rows_are_excluded_from_every_count() {
        let counted = count_outcomes(&[OutcomeRow {
            state: PrState::Open,
            merged_at: Some("2026-11-27T10:00:00Z".to_owned()),
            closed_at: None,
        }]);
        assert_eq!(counted, PullRequestOutcomes::default());
    }

    #[test]
    fn a_settled_row_without_a_time_is_unknown_not_zero_and_not_in_a_period() {
        let counted = count_outcomes(&[
            merged(None),
            closed(None),
            closed(Some("not a time")),
            merged(Some("2026-11-27T10:00:00Z")),
        ]);
        assert_eq!(
            counted.unknown_time,
            OutcomeCounts {
                merged: 1,
                closed_unmerged: 2
            }
        );
        assert_eq!(counted.days, [period("2026-11-27", 1, 0)]);
    }

    #[test]
    fn only_the_time_of_the_rows_own_state_places_it() {
        let counted = count_outcomes(&[OutcomeRow {
            state: PrState::Merged,
            merged_at: None,
            closed_at: Some("2026-11-27T10:00:00Z".to_owned()),
        }]);
        assert_eq!(counted.days, []);
        assert_eq!(counted.unknown_time.merged, 1);
    }

    #[test]
    fn row_order_does_not_change_the_result() {
        let rows = [
            merged(Some("2026-11-28T10:00:00Z")),
            closed(Some("2026-11-20T10:00:00Z")),
            merged(None),
        ];
        let reversed: Vec<OutcomeRow> = rows.iter().rev().cloned().collect();
        assert_eq!(count_outcomes(&rows), count_outcomes(&reversed));
    }

    #[test]
    fn the_wire_form_flattens_the_counts_into_each_period() {
        let counted = count_outcomes(&[merged(Some("2026-11-27T10:00:00Z"))]);
        assert_eq!(
            serde_json::to_value(&counted).unwrap(),
            serde_json::json!({
                "days": [{"period": "2026-11-27", "merged": 1, "closed_unmerged": 0}],
                "weeks": [{"period": "2026-11-23", "merged": 1, "closed_unmerged": 0}],
                "unknown_time": {"merged": 0, "closed_unmerged": 0}
            })
        );
    }
}
