//! The revert scan (DPES-748). A pass reads the reverts that a base branch of a project's stored
//! pull requests received in the last `REVERT_LOOKBACK_DAYS`, or since its last finished read when
//! that is earlier, through the operator's own `gh` (see
//! `orchestrator_git::github::RevertScan`), and stores them with the time of the read and whether
//! it was complete. The outcome counts then say which merged pull requests were reverted. The pass
//! never writes to the forge.
//!
//! It runs on the landing thread after `feedback_tick`. A pass happens at most every
//! `REVERT_TICK_MS` and scans one (project, base branch) pair: the one that is due longest. A pair
//! is scanned again `REVERT_SCAN_INTERVAL_MS` after a read, and `REVERT_RETRY_MS` after a failed
//! one. A local-only project is never read. A project whose stored pull requests belong to another
//! repository than its origin is not scanned, since its numbers would name other pull requests. A
//! `RateLimited` answer pauses the poller, as it does for the pull request reads. Only the fixed text
//! of a `GitHubError` reaches a log, never host output.

use orchestrator_git::github::GitHubError;

use super::landing::lock;
use super::monitoring::rfc3339;
use super::*;

const LOG: &str = "pr_reverts";
/// How far back a read of a base branch looks before now, or before the last finished read of it
/// when that is earlier. Every scan repeats, so a revert is found while it is inside the window.
pub(super) const REVERT_LOOKBACK_DAYS: u64 = 14;
pub(super) const REVERT_LOOKBACK_MS: u64 = REVERT_LOOKBACK_DAYS * 24 * 60 * 60 * 1000;
/// Milliseconds between two scans of one (project, base branch) pair after a read.
pub(super) const REVERT_SCAN_INTERVAL_MS: u64 = 6 * 60 * 60 * 1000;
/// Milliseconds before a failed scan of a pair is tried again.
pub(super) const REVERT_RETRY_MS: u64 = 15 * 60 * 1000;
/// Milliseconds between two scan passes. A pass scans one pair at most.
pub(super) const REVERT_TICK_MS: u64 = 60_000;

impl DaemonApi {
    /// One pass at `now_ms`, when one is due: scans the (project, base branch) pair that is due
    /// longest, and stores the reverts it found.
    pub(super) fn revert_tick(&self, now_ms: u64) {
        {
            let mut schedule = lock(&self.landing.schedule);
            if now_ms < schedule.reverts_next_ms || now_ms < schedule.paused_until_ms {
                return;
            }
            schedule.reverts_next_ms = now_ms + REVERT_TICK_MS;
        }
        let Ok(targets) = self.store.pull_request_scan_targets() else {
            self.config
                .diagnostics
                .warn(LOG, "revert_targets_failed", &[]);
            return;
        };
        // The filter reads the store, so it runs before the schedule lock is taken.
        let targets: Vec<(String, String)> = targets
            .into_iter()
            .filter(|(project_id, _)| self.on_github(project_id))
            .collect();
        let next = {
            let schedule = lock(&self.landing.schedule);
            targets
                .into_iter()
                .map(|target| {
                    let due = schedule.reverts_due.get(&target).copied().unwrap_or(0);
                    (target, due)
                })
                .min_by_key(|(_, due)| *due)
        };
        let Some(((project_id, base), due)) = next else {
            return;
        };
        if due > now_ms {
            return;
        }
        let wait = match self.scan_reverts(&project_id, &base, now_ms) {
            Ok(()) => REVERT_SCAN_INTERVAL_MS,
            Err(GitHubError::RateLimited) => {
                self.pause(now_ms);
                REVERT_RETRY_MS
            }
            Err(error) => {
                self.config.diagnostics.warn(
                    LOG,
                    "revert_scan_failed",
                    &[
                        ("project", &project_code(&project_id)),
                        ("error", &error.to_string()),
                    ],
                );
                REVERT_RETRY_MS
            }
        };
        lock(&self.landing.schedule)
            .reverts_due
            .insert((project_id, base), now_ms + wait);
    }

    /// Where a read of `base` starts: `REVERT_LOOKBACK_MS` before `now_ms`, or before the last
    /// finished read of `base` when that is earlier. A daemon that was off for longer than the
    /// lookback would otherwise never list the reverts that landed meanwhile, and its coverage would
    /// still read complete.
    fn read_start_ms(
        &self,
        project_id: &str,
        base: &str,
        now_ms: u64,
    ) -> Result<u64, GitHubError> {
        let lookback_start = now_ms.saturating_sub(REVERT_LOOKBACK_MS);
        let last_read = self
            .store
            .pull_request_revert_coverage(Some(project_id))
            .map_err(|_| GitHubError::Failed("store"))?
            .into_iter()
            .find(|entry| entry.base_branch == base)
            .and_then(|entry| entry.scanned_at)
            .and_then(|text| text.parse::<jiff::Timestamp>().ok())
            .and_then(|at| u64::try_from(at.as_millisecond()).ok());
        Ok(match last_read {
            Some(scanned_ms) => lookback_start.min(scanned_ms.saturating_sub(REVERT_LOOKBACK_MS)),
            None => lookback_start,
        })
    }

    /// Reads the reverts of `base` in the repository of `project_id` since the lookback, and stores
    /// them with the time of the read and whether it was complete. A store write holds the serving
    /// gate, so a closed gate stores nothing.
    fn scan_reverts(&self, project_id: &str, base: &str, now_ms: u64) -> Result<(), GitHubError> {
        let repo = self.repo_for_project(project_id)?;
        // Stored pull requests name the repository they were read from. A different origin would
        // reuse their numbers for other pull requests, so such a project is not scanned.
        let bound = self
            .store
            .pull_request_bound_repos(project_id)
            .map_err(|_| GitHubError::Failed("store"))?;
        if bound.iter().any(|(owner, name)| {
            !owner.eq_ignore_ascii_case(repo.owner()) || !name.eq_ignore_ascii_case(repo.name())
        }) {
            self.config.diagnostics.warn(
                LOG,
                "revert_scan_remote_mismatch",
                &[("project", &project_code(project_id))],
            );
            return Ok(());
        }
        let since = rfc3339(self.read_start_ms(project_id, base, now_ms)?);
        let scan = self.github.recent_reverts(&repo, base, &since)?;
        if !scan.complete {
            self.config.diagnostics.warn(
                LOG,
                "revert_scan_incomplete",
                &[("project", &project_code(project_id))],
            );
        }
        let Some(_serving) = crate::executor::serving(&self.stop_gate) else {
            return Ok(());
        };
        self.store
            .observe_pull_request_reverts(
                project_id,
                base,
                &scan.facts,
                scan.complete,
                &rfc3339(now_ms),
            )
            .map_err(|_| GitHubError::Failed("store"))
    }
}
