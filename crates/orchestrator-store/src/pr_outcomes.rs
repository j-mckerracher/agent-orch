//! Per-period counts of pull request outcomes (DPES-748).
//!
//! Reviewers ask whether agent-authored work survives review and merge. This module answers from
//! data the daemon already stores: `pull_requests.merged_at` and `closed_at` (migration 0101), the
//! outcomes kept after a task retries (migration 0123), and the merge commits, reverts and revert
//! scan records of migration 0138. It writes nothing that the counts read back.
//!
//! # Definitions
//!
//! These are the first-release definitions for DPES-748. A metrics owner may revise them.
//!
//! - **Metrics.** `merged` counts pull requests GitHub reports as merged, reverted ones included.
//!   `closed_unmerged` counts pull requests closed without a merge. `reverted` counts the merged
//!   pull requests that a later change on the same base branch reverted, so it never exceeds
//!   `merged` in a period. Open pull requests are excluded, so no rate is computed here.
//! - **Reverted.** A merged pull request is reverted when a revert the forge reports names it, on
//!   the base branch it merged into. A revert names a pull request of its repository by `#number`,
//!   unqualified or qualified with that repository. A reference qualified with another repository
//!   names nothing here. A revert also names a pull request when a commit message says that it
//!   reverts the pull request's merge commit, by its full id. A merged pull request moved to the
//!   outcome history before migration 0138 has no recorded base branch, so no revert matches it.
//! - **Coverage.** Each base branch of a project has a revert scan record. `complete` means that the
//!   last finished scan read every list to its end. `incomplete` means that a bound stopped it, so
//!   a revert may be missing. `not_scanned` means that no scan has finished, so the `reverted`
//!   count of that base is unknown, not zero. A project that is local-only, or whose stored pull
//!   requests belong to another repository, is not scanned. An archived project is not scanned
//!   either, but its last finished scan stays in the coverage, so the age of its counts shows.
//! - **Cohort.** Every row of `pull_requests`, plus the settled outcomes kept in
//!   `pull_request_outcome_history`. A retried task replaces its closed row, and the history keeps
//!   that outcome by pull request, so the count does not drop. A pull request with a row of its own
//!   counts from that row, and its history row is ignored. A row exists only for a task MCAO
//!   recorded, either because MCAO opened the pull request for that task or because it adopted the
//!   pull request a worker opened for it. Human-authored pull requests have no task and no row, so
//!   they are excluded by construction.
//! - **Period.** The UTC calendar day of the outcome time: `merged_at` for a merged pull request
//!   and `closed_at` for a closed one. A week is the UTC Monday-to-Sunday span that contains that
//!   day, named by its Monday as `YYYY-MM-DD`. Days and weeks come from the same rows, so each sums
//!   to the same totals. A reverted pull request is counted in the period of its merge, not of its
//!   revert, so `reverted` and `merged` describe the same pull requests.
//! - **Unknown time.** A merged or closed row with no usable outcome time is counted under
//!   `unknown_time` and in no period. Rows that settled before migration 0101 are in this group,
//!   because nothing backfilled them. They are never counted as zero or placed on a guessed day.
//! - **Late data.** Counts are computed on every read from the stored rows, reverts and coverage. A
//!   pull request whose state changes late lands in the period of its own event time, and a revert
//!   found later raises `reverted` for an earlier period. Settled rows are final, so a row never
//!   moves between periods.

use jiff::civil::Date;
use jiff::{Span, Timestamp};
use orchestrator_core::landing::{PrState, RevertFact};
use serde::Serialize;

use crate::{SqliteStore, StoreError};

/// Merged, closed-unmerged and reverted pull requests of one period. `reverted` counts the merged
/// pull requests that a later change reverted, so it is part of `merged`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct OutcomeCounts {
    pub merged: u64,
    pub closed_unmerged: u64,
    pub reverted: u64,
}

impl OutcomeCounts {
    fn add(&mut self, state: PrState, reverted: bool) {
        match state {
            PrState::Merged => {
                self.merged += 1;
                if reverted {
                    self.reverted += 1;
                }
            }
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

/// What the last finished revert scan of one (project, base branch) pair read, and when. A pair
/// that no scan has finished is `NotScanned`: its `reverted` count is unknown, not zero.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RevertCoverage {
    pub project_id: String,
    pub base_branch: String,
    pub state: RevertCoverageState,
    /// When that scan ran, RFC 3339 UTC. Absent before the first finished scan.
    pub scanned_at: Option<String>,
}

/// Whether the last finished revert scan of a base branch read every list to its end.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RevertCoverageState {
    /// No revert scan of this base branch has finished.
    NotScanned,
    /// The last finished scan stopped at a bound, so a revert may be missing.
    Incomplete,
    /// The last finished scan read every list to its end.
    Complete,
}

/// Outcome counts by UTC day and by UTC week, oldest first, with the revert scan coverage of the
/// base branches the counts read.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct PullRequestOutcomes {
    pub days: Vec<PeriodOutcomes>,
    pub weeks: Vec<PeriodOutcomes>,
    /// Settled pull requests with no usable outcome time. In no day and no week.
    pub unknown_time: OutcomeCounts,
    pub revert_coverage: Vec<RevertCoverage>,
}

/// What the counts read of one stored pull request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutcomeRow {
    pub state: PrState,
    pub merged_at: Option<String>,
    pub closed_at: Option<String>,
    /// A revert on the same base branch names this pull request.
    pub reverted: bool,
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
/// give the same result. The coverage is not part of the rows, so it is empty here.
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
                days.entry(day).or_default().add(row.state, row.reverted);
                weeks
                    .entry(monday)
                    .or_default()
                    .add(row.state, row.reverted);
            }
            None => unknown_time.add(row.state, row.reverted),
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
        revert_coverage: Vec::new(),
    }
}

impl SqliteStore {
    /// Outcome counts of the pull requests of one project, or of all, with the revert scan coverage
    /// of their base branches. Writes nothing.
    pub fn pull_request_outcomes(
        &self,
        project_id: Option<&str>,
    ) -> Result<PullRequestOutcomes, StoreError> {
        let revert_coverage = self.pull_request_revert_coverage(project_id)?;
        let project_id = project_id.map(str::to_owned);
        let rows = self.call(move |pool| async move {
            let stored = sqlx::query_as::<_, (String, Option<String>, Option<String>, i64)>(
                "WITH outcomes AS ( \
                   SELECT p.project_id, p.number, p.state, p.merged_at, p.closed_at, p.base_branch \
                   FROM pull_requests p \
                   WHERE p.state != 'open' AND (?1 IS NULL OR p.project_id = ?1) \
                   UNION ALL \
                   SELECT h.project_id, h.number, h.state, h.merged_at, h.closed_at, h.base_branch \
                   FROM pull_request_outcome_history h \
                   WHERE (?1 IS NULL OR h.project_id = ?1) \
                    AND NOT EXISTS (SELECT 1 FROM pull_requests p \
                                    WHERE p.project_id = h.project_id AND p.number = h.number AND p.state != 'open')) \
                 SELECT o.state, o.merged_at, o.closed_at, EXISTS ( \
                   SELECT 1 FROM pull_request_reverts r \
                   WHERE r.project_id = o.project_id AND r.base_branch = o.base_branch \
                     AND (r.reverted = 'pull:' || o.number \
                       OR r.reverted = (SELECT 'commit:' || m.merge_sha FROM pull_request_merge_shas m \
                                        WHERE m.project_id = o.project_id AND m.number = o.number))) \
                 FROM outcomes o",
            )
            .bind(&project_id)
            .fetch_all(&pool)
            .await?;
            stored
                .into_iter()
                .map(|(state, merged_at, closed_at, reverted)| {
                    let state = PrState::parse(&state).ok_or_else(|| {
                        crate::sqlite_conversations::corrupt(
                            "a stored pull request state is unknown".to_owned(),
                        )
                    })?;
                    Ok(OutcomeRow {
                        state,
                        merged_at,
                        closed_at,
                        reverted: reverted != 0,
                    })
                })
                .collect::<Result<Vec<_>, StoreError>>()
        })?;
        let mut outcomes = count_outcomes(&rows);
        outcomes.revert_coverage = revert_coverage;
        Ok(outcomes)
    }

    /// The revert scan coverage of every (project, base branch) pair that stored pull requests merge
    /// into, or of one project. An archived project keeps its last scan here, so its age shows.
    /// Writes nothing.
    pub fn pull_request_revert_coverage(
        &self,
        project_id: Option<&str>,
    ) -> Result<Vec<RevertCoverage>, StoreError> {
        let project_id = project_id.map(str::to_owned);
        self.call(move |pool| async move {
            let rows = sqlx::query_as::<_, (String, String, Option<String>, Option<i64>)>(
                "SELECT t.project_id, t.base_branch, s.scanned_at, s.complete \
                 FROM (SELECT DISTINCT project_id, base_branch FROM pull_requests \
                       WHERE (?1 IS NULL OR project_id = ?1)) t \
                 LEFT JOIN pull_request_revert_scans s \
                   ON s.project_id = t.project_id AND s.base_branch = t.base_branch \
                 ORDER BY t.project_id, t.base_branch",
            )
            .bind(&project_id)
            .fetch_all(&pool)
            .await?;
            Ok(rows
                .into_iter()
                .map(
                    |(project_id, base_branch, scanned_at, complete)| RevertCoverage {
                        project_id,
                        base_branch,
                        state: match complete {
                            None => RevertCoverageState::NotScanned,
                            Some(0) => RevertCoverageState::Incomplete,
                            Some(_) => RevertCoverageState::Complete,
                        },
                        scanned_at,
                    },
                )
                .collect())
        })
    }

    /// Records the merge commit of a merged pull request, as the poller reads it. The first commit
    /// stored for a number is kept.
    pub fn record_pull_request_merge_sha(
        &self,
        project_id: &str,
        number: u64,
        merge_sha: &str,
    ) -> Result<(), StoreError> {
        let project_id = project_id.to_owned();
        let number = i64::try_from(number).unwrap_or(i64::MAX);
        let merge_sha = merge_sha.to_owned();
        self.call(move |pool| async move {
            sqlx::query(
                "INSERT INTO pull_request_merge_shas (project_id, number, merge_sha) \
                 VALUES (?1, ?2, ?3) ON CONFLICT DO NOTHING",
            )
            .bind(project_id)
            .bind(number)
            .bind(merge_sha)
            .execute(&pool)
            .await?;
            Ok(())
        })
    }

    /// Stores the reverts that a read of `base` in one repository found, and records when that read
    /// ran (`scanned_at`, RFC 3339 UTC) and whether it read every list to its end. A revert already
    /// stored is kept as it is. A later finished read replaces the record of an earlier one.
    pub fn observe_pull_request_reverts(
        &self,
        project_id: &str,
        base: &str,
        facts: &[RevertFact],
        complete: bool,
        scanned_at: &str,
    ) -> Result<(), StoreError> {
        let project_id = project_id.to_owned();
        let base = base.to_owned();
        let scanned_at = scanned_at.to_owned();
        let keys: Vec<(String, String)> = facts
            .iter()
            .map(|fact| (fact.reverting.key(), fact.reverted.key()))
            .collect();
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            for (reverting, reverted) in keys {
                sqlx::query(
                    "INSERT INTO pull_request_reverts (project_id, reverting, reverted, base_branch) \
                     VALUES (?1, ?2, ?3, ?4) ON CONFLICT DO NOTHING",
                )
                .bind(&project_id)
                .bind(reverting)
                .bind(reverted)
                .bind(&base)
                .execute(&mut *transaction)
                .await?;
            }
            sqlx::query(
                "INSERT INTO pull_request_revert_scans (project_id, base_branch, scanned_at, complete) \
                 VALUES (?1, ?2, ?3, ?4) \
                 ON CONFLICT (project_id, base_branch) DO UPDATE \
                 SET scanned_at = CASE WHEN excluded.complete = 1 THEN excluded.scanned_at ELSE pull_request_revert_scans.scanned_at END, \
                     complete = excluded.complete",
            )
            .bind(&project_id)
            .bind(&base)
            .bind(&scanned_at)
            .bind(i64::from(complete))
            .execute(&mut *transaction)
            .await?;
            transaction.commit().await?;
            Ok(())
        })
    }

    /// The `(owner, name)` repositories that the stored pull requests of a project were bound to.
    /// A revert scan reads a project only when every binding names the repository it reads.
    pub fn pull_request_bound_repos(
        &self,
        project_id: &str,
    ) -> Result<Vec<(String, String)>, StoreError> {
        let project_id = project_id.to_owned();
        self.call(move |pool| async move {
            let repos = sqlx::query_as::<_, (String, String)>(
                "SELECT DISTINCT r.owner, r.name FROM pull_request_repos r \
                 JOIN pull_requests p ON p.task_id = r.task_id \
                 WHERE p.project_id = ?1",
            )
            .bind(&project_id)
            .fetch_all(&pool)
            .await?;
            Ok(repos)
        })
    }

    /// The (project, base branch) pairs that stored pull requests merge into, in projects that are
    /// not archived. A revert scan reads each pair.
    pub fn pull_request_scan_targets(&self) -> Result<Vec<(String, String)>, StoreError> {
        self.call(|pool| async move {
            let targets = sqlx::query_as::<_, (String, String)>(
                "SELECT DISTINCT project_id, base_branch FROM pull_requests \
                 WHERE project_id NOT IN (SELECT id FROM projects WHERE archived_at IS NOT NULL) \
                 ORDER BY project_id, base_branch",
            )
            .fetch_all(&pool)
            .await?;
            Ok(targets)
        })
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
            reverted: false,
        }
    }

    fn closed(at: Option<&str>) -> OutcomeRow {
        OutcomeRow {
            state: PrState::Closed,
            merged_at: None,
            closed_at: at.map(str::to_owned),
            reverted: false,
        }
    }

    fn period(period: &str, merged: u64, closed_unmerged: u64, reverted: u64) -> PeriodOutcomes {
        PeriodOutcomes {
            period: period.to_owned(),
            counts: OutcomeCounts {
                merged,
                closed_unmerged,
                reverted,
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
            [period("2026-11-26", 1, 0, 0), period("2026-11-27", 1, 1, 0)]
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
            [period("2026-11-16", 1, 0, 0), period("2026-11-23", 1, 1, 0)]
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
            reverted: false,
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
                closed_unmerged: 2,
                reverted: 0,
            }
        );
        assert_eq!(counted.days, [period("2026-11-27", 1, 0, 0)]);
    }

    #[test]
    fn only_the_time_of_the_rows_own_state_places_it() {
        let counted = count_outcomes(&[OutcomeRow {
            state: PrState::Merged,
            merged_at: None,
            closed_at: Some("2026-11-27T10:00:00Z".to_owned()),
            reverted: false,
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
    fn a_reverted_merged_row_counts_as_merged_and_as_reverted_in_its_merge_period() {
        let reverted = OutcomeRow {
            reverted: true,
            ..merged(Some("2026-11-27T10:00:00Z"))
        };
        let counted = count_outcomes(&[reverted, merged(Some("2026-11-27T11:00:00Z"))]);
        assert_eq!(counted.days, [period("2026-11-27", 2, 0, 1)]);
        assert_eq!(counted.weeks, [period("2026-11-23", 2, 0, 1)]);
    }

    #[test]
    fn a_closed_row_is_never_counted_as_reverted() {
        let counted = count_outcomes(&[OutcomeRow {
            reverted: true,
            ..closed(Some("2026-11-27T10:00:00Z"))
        }]);
        assert_eq!(counted.days, [period("2026-11-27", 0, 1, 0)]);
    }

    #[test]
    fn a_reverted_merged_row_without_a_time_is_reverted_in_unknown_time() {
        let counted = count_outcomes(&[OutcomeRow {
            reverted: true,
            ..merged(None)
        }]);
        assert_eq!(
            counted.unknown_time,
            OutcomeCounts {
                merged: 1,
                closed_unmerged: 0,
                reverted: 1,
            }
        );
        assert!(counted.days.is_empty());
    }

    #[test]
    fn the_wire_form_flattens_the_counts_into_each_period() {
        let counted = count_outcomes(&[OutcomeRow {
            reverted: true,
            ..merged(Some("2026-11-27T10:00:00Z"))
        }]);
        assert_eq!(
            serde_json::to_value(&counted).unwrap(),
            serde_json::json!({
                "days": [{"period": "2026-11-27", "merged": 1, "closed_unmerged": 0, "reverted": 1}],
                "weeks": [{"period": "2026-11-23", "merged": 1, "closed_unmerged": 0, "reverted": 1}],
                "unknown_time": {"merged": 0, "closed_unmerged": 0, "reverted": 0},
                "revert_coverage": []
            })
        );
    }

    #[test]
    fn the_coverage_state_is_written_in_snake_case() {
        assert_eq!(
            serde_json::to_value(RevertCoverageState::NotScanned).unwrap(),
            serde_json::json!("not_scanned")
        );
        assert_eq!(
            serde_json::to_value(RevertCoverageState::Incomplete).unwrap(),
            serde_json::json!("incomplete")
        );
        assert_eq!(
            serde_json::to_value(RevertCoverageState::Complete).unwrap(),
            serde_json::json!("complete")
        );
    }
}
