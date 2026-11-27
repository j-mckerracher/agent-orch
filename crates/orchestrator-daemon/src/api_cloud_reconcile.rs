//! DPES-882 D3: the bounded reconciler of running cloud tasks. An executor tick only decides
//! whether a pass is due, and the pass runs on its own thread. A pass reads at most
//! `CLOUD_RECONCILE_POLLS_PER_TICK` runs, keeps a keyset cursor across passes, and starts an
//! import thread for each succeeded run. An import fetches the result, provisions the candidate
//! workspace once per attempt, records the candidate, and then verifies it. The cloud service is
//! reached only through `RunPort`, so tests run on a fake.

use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use orchestrator_cloud::import::{self, ReviewRef};
use orchestrator_cloud::limits::{
    CLOUD_IMPORT_CONCURRENCY, CLOUD_RECONCILE_INTERVAL_SECS, CLOUD_RECONCILE_PAGE_SIZE,
    CLOUD_RECONCILE_POLLS_PER_TICK,
};
use orchestrator_cloud::{submit, Client, Error as CloudError};
use orchestrator_core::records::Workspace;
use orchestrator_core::task::{AttemptState, TaskState};
use orchestrator_diagnostics::Diagnostics;
use orchestrator_git::Error as GitError;
use orchestrator_ipc::RpcError;
use orchestrator_store::{SqliteStore, Store, TaskRecord};
use serde_json::Value;

use super::{cloud_error, connect, with_scratch, UploadClaim};
use crate::executor::{Checkout, Inner};

/// The cloud service as the reconciler sees it: a run's status, and the import of its result.
/// The production port is the cloud client; tests use a fake.
pub(super) trait RunPort {
    fn status(&self, run_id: &str) -> Result<Value, CloudError>;
    fn import(&self, run_id: &str, repo: &Path) -> Result<ReviewRef, ImportError>;
}

impl RunPort for Client {
    fn status(&self, run_id: &str) -> Result<Value, CloudError> {
        submit::status(self, run_id)
    }

    fn import(&self, run_id: &str, repo: &Path) -> Result<ReviewRef, ImportError> {
        with_scratch(|scratch| {
            let fetched = import::fetch(self, run_id, scratch)?;
            Ok(import::create_review_ref(repo, &fetched)?)
        })
    }
}

/// Why an import did not record a candidate. `Retry` leaves the task Running for a later pass;
/// `Fail` fails the task with its reason.
#[derive(Debug)]
pub(super) enum ImportError {
    Retry,
    Fail(String),
}

impl From<CloudError> for ImportError {
    fn from(error: CloudError) -> Self {
        if transient(&error) {
            Self::Retry
        } else {
            Self::Fail(format!("{:?}", cloud_error(error)))
        }
    }
}

impl From<RpcError> for ImportError {
    fn from(error: RpcError) -> Self {
        Self::Fail(format!("{error:?}"))
    }
}

/// A local step's failure, as the reason its task fails with.
fn fail(error: impl std::fmt::Display) -> ImportError {
    ImportError::Fail(error.to_string())
}

/// A failure the same call may pass on: no answer, a refusal the service marks retryable, or no
/// token yet (no control call was sent).
fn transient(error: &CloudError) -> bool {
    matches!(
        error,
        CloudError::NoAnswer
            | CloudError::Credentials(_)
            | CloudError::Http {
                retryable: true,
                ..
            }
    )
}

/// What a status answer decides for a running cloud task.
enum Verdict {
    /// Still running, or a transient failure: the task stays Running and is asked again.
    Keep,
    /// The run succeeded: its result is imported next.
    Import(String),
    /// The run cannot yield a candidate: the task fails with this reason.
    Fail(String),
}

fn judge<P: RunPort>(store: &SqliteStore, diag: &Diagnostics, port: &P, task_id: &str) -> Verdict {
    let run_id = match store.cloud_run_id(task_id) {
        Ok(Some(run_id)) => run_id,
        Ok(None) => return Verdict::Fail("the running cloud task has no run id".to_owned()),
        Err(error) => {
            diag.error(
                "cloud",
                "cloud_run_unreadable",
                &[("task_id", task_id), ("error", &error.to_string())],
            );
            return Verdict::Keep;
        }
    };
    match port.status(&run_id) {
        Ok(status) => match status["state"].as_str() {
            Some("succeeded") => Verdict::Import(run_id),
            Some(state @ ("failed" | "timed_out" | "cancelled")) => {
                Verdict::Fail(run_failure(&run_id, state, &status))
            }
            _ => Verdict::Keep,
        },
        Err(error) if transient(&error) => {
            diag.warn(
                "cloud",
                "cloud_poll_retry",
                &[("task_id", task_id), ("error", &error.to_string())],
            );
            Verdict::Keep
        }
        Err(error) => Verdict::Fail(format!("{:?}", cloud_error(error))),
    }
}

/// The reason a run that ended without a candidate fails its task: the run, how it ended, and its
/// failure.
fn run_failure(run_id: &str, state: &str, status: &Value) -> String {
    let detail = match status["failure"]["code"].as_str() {
        Some(code) => format!(
            "{code}: {}",
            status["failure"]["message"].as_str().unwrap_or_default()
        ),
        None => "no failure detail".to_owned(),
    };
    format!("cloud run {run_id} ended {state}: {detail}")
}

/// One pass over the running cloud tasks (DPES-882 D3). It reads at most
/// `CLOUD_RECONCILE_POLLS_PER_TICK` runs, starting after `cursor` and wrapping to the start of the
/// set. The cursor is left at the last task read, so passes reach every task. Returns the
/// succeeded runs to import as `(task id, run id)`; failed runs fail here.
pub(super) fn reconcile_cloud_runs<P: RunPort>(
    store: &SqliteStore,
    diag: &Diagnostics,
    open: impl FnOnce() -> Result<P, RpcError>,
    cursor: &mut i64,
) -> Vec<(String, String)> {
    match store.count_cloud_tasks(TaskState::Running, 1) {
        Ok(0) => return Vec::new(),
        Ok(_) => {}
        Err(error) => {
            diag.error(
                "cloud",
                "cloud_reconcile_unreadable",
                &[("error", &error.to_string())],
            );
            return Vec::new();
        }
    }
    let port = match open() {
        Ok(port) => port,
        Err(error) => {
            diag.warn(
                "cloud",
                "cloud_reconcile_unavailable",
                &[("error", &format!("{error:?}"))],
            );
            return Vec::new();
        }
    };
    let start = *cursor;
    let mut after = start;
    let mut wrapped = false;
    let mut polls = 0;
    let mut ready = Vec::new();
    'read: loop {
        let page = match store.cloud_task_page(TaskState::Running, after, CLOUD_RECONCILE_PAGE_SIZE)
        {
            Ok(page) => page,
            Err(error) => {
                diag.error(
                    "cloud",
                    "cloud_reconcile_unreadable",
                    &[("error", &error.to_string())],
                );
                break;
            }
        };
        if page.is_empty() {
            // The end of the set: wrap once to its start, unless this pass began there.
            if wrapped || start == 0 {
                break;
            }
            wrapped = true;
            after = 0;
            continue;
        }
        for (rowid, task_id) in page {
            // A wrapped pass stops where it began, so no task is read twice in one pass.
            if (wrapped && rowid > start) || polls == CLOUD_RECONCILE_POLLS_PER_TICK {
                break 'read;
            }
            polls += 1;
            after = rowid;
            *cursor = rowid;
            match judge(store, diag, &port, &task_id) {
                Verdict::Keep => {}
                Verdict::Import(run_id) => ready.push((task_id, run_id)),
                Verdict::Fail(reason) => fail_task(store, diag, &task_id, &reason),
            }
        }
    }
    ready
}

/// Fails a running cloud task with `reason`, which frees its run slot (DPES-882 D3). The request
/// uuid it ran under is journaled with the failure.
fn fail_task(store: &SqliteStore, diag: &Diagnostics, task_id: &str, reason: &str) {
    let request_uuid = store.cloud_request_uuid(task_id).ok().flatten();
    diag.warn(
        "cloud",
        "cloud_run_failed",
        &[("task_id", task_id), ("error", reason)],
    );
    if let Err(error) = store.fail_cloud_task(task_id, reason, request_uuid.as_deref()) {
        diag.error(
            "cloud",
            "cloud_failure_unrecorded",
            &[("task_id", task_id), ("error", &error.to_string())],
        );
    }
}

/// Imports the succeeded run `run_id` as the candidate of the running task `task_id` (DPES-882
/// D3). It fetches the result, provisions the candidate workspace for the running attempt or
/// reuses it, points the workspace branch at the imported commit, and records the candidate.
/// Returns the candidate attempt's id, or `None` when the task is no longer running.
pub(super) fn import_candidate<P: RunPort>(
    store: &SqliteStore,
    port: &P,
    task_id: &str,
    run_id: &str,
    provision: impl FnOnce(&TaskRecord, &str, &Option<Option<String>>) -> Result<Checkout, GitError>,
) -> Result<Option<String>, ImportError> {
    let task = store.get(task_id).map_err(fail)?;
    if task.state != TaskState::Running {
        return Ok(None);
    }
    let pinned_base = task
        .assignment
        .as_ref()
        .map(|assignment| assignment.base_commit.clone());
    let Some(Some(base)) = &pinned_base else {
        return Err(ImportError::Fail(
            "the task has no pinned base commit".to_owned(),
        ));
    };
    // Provisioning opens the project id's repository; the candidate must land in that one too.
    let review = port.import(run_id, Path::new(&task.contract.project_id))?;
    if review.base_sha != *base {
        return Err(ImportError::Fail(format!(
            "the imported base {} is not the pinned base {base}",
            review.base_sha
        )));
    }
    let attempt = store
        .attempts_for_task(task_id)
        .map_err(fail)?
        .into_iter()
        .find(|attempt| attempt.state == AttemptState::Running)
        .ok_or_else(|| ImportError::Fail("the running task has no running attempt".to_owned()))?;
    let workspace_id = format!("{task_id}-cloud-workspace-{}", attempt.attempt_number);
    let existing = store
        .workspaces_for_task(task_id)
        .map_err(fail)?
        .into_iter()
        .find(|workspace| workspace.id == workspace_id);
    let workspace = match existing {
        Some(workspace) => workspace,
        None => {
            let checkout = provision(&task, workspace_id.as_str(), &pinned_base).map_err(fail)?;
            let workspace = Workspace {
                id: workspace_id,
                task_id: task_id.to_owned(),
                path: checkout.path.display().to_string(),
                branch: checkout.branch,
                base_commit: checkout.base_commit,
            };
            store.add_workspace(&workspace).map_err(fail)?;
            workspace
        }
    };
    orchestrator_git::reset_slot_to(Path::new(&workspace.path), &review.sha).map_err(fail)?;
    store
        .record_cloud_candidate(task_id, run_id, &review.sha)
        .map(Some)
        .map_err(fail)
}

/// Settles one import outcome: the candidate's attempt to verify, or `None` when the import is
/// retried or the task has failed (DPES-882 D3).
pub(super) fn settle_import(
    store: &SqliteStore,
    diag: &Diagnostics,
    task_id: &str,
    outcome: Result<Option<String>, ImportError>,
) -> Option<String> {
    match outcome {
        Ok(attempt_id) => attempt_id,
        Err(ImportError::Retry) => {
            diag.warn("cloud", "cloud_import_retry", &[("task_id", task_id)]);
            None
        }
        Err(ImportError::Fail(reason)) => {
            fail_task(store, diag, task_id, &reason);
            None
        }
    }
}

impl Inner {
    /// Starts a reconcile pass when one is due and none is running (DPES-882 D3). The executor
    /// tick calls this, so it only checks the interval and claims the pass. Polls and imports run
    /// on their own threads.
    pub(crate) fn reconcile_cloud_tasks(self: &Arc<Self>) {
        let state = &self.cloud_reconcile;
        let interval = Duration::from_secs(CLOUD_RECONCILE_INTERVAL_SECS);
        let mut last = state
            .last_started
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(started) = *last {
            if started.elapsed() < interval {
                return;
            }
        }
        if state
            .polling
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        *last = Some(Instant::now());
        drop(last);
        let flag = PassFlag(Arc::clone(self));
        let spawned = thread::Builder::new()
            .name("cloud-reconcile".to_owned())
            .spawn(move || {
                let flag = flag;
                flag.0.run_cloud_pass();
            });
        if let Err(error) = spawned {
            self.config.diagnostics.error(
                "cloud",
                "cloud_reconcile_unstarted",
                &[("error", &error.to_string())],
            );
        }
    }

    /// One pass, on the pass thread: polls the running cloud tasks, then starts an import for each
    /// succeeded run that a free import slot allows (DPES-882 D3).
    fn run_cloud_pass(self: &Arc<Self>) {
        let mut cursor = self
            .cloud_reconcile
            .cursor
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let ready = reconcile_cloud_runs(
            &self.store,
            &self.config.diagnostics,
            || connect(&self.config.cloud),
            &mut cursor,
        );
        drop(cursor);
        for (task_id, run_id) in ready {
            self.start_cloud_import(task_id, run_id);
        }
    }

    /// Starts the worker that imports `run_id` into `task_id`, if an import slot is free and no
    /// worker holds the task. A task not started stays Running, and the next pass finds its run
    /// succeeded again.
    fn start_cloud_import(self: &Arc<Self>, task_id: String, run_id: String) {
        let imports = &self.cloud_reconcile.imports;
        if imports.lock().unwrap_or_else(PoisonError::into_inner).len() >= CLOUD_IMPORT_CONCURRENCY
        {
            return;
        }
        let Some(claim) = UploadClaim::take(imports, task_id) else {
            return;
        };
        let inner = Arc::clone(self);
        let spawned = thread::Builder::new()
            .name("cloud-import".to_owned())
            .spawn(move || {
                let claim = claim;
                let task_id = claim.task_id.clone();
                let outcome = inner.run_cloud_import(&task_id, &run_id);
                // The import slot is free before verification runs, so verification never holds it.
                drop(claim);
                if let Some(attempt_id) =
                    settle_import(&inner.store, &inner.config.diagnostics, &task_id, outcome)
                {
                    inner.verify_candidate(&task_id, &attempt_id);
                }
            });
        if let Err(error) = spawned {
            self.config.diagnostics.error(
                "cloud",
                "cloud_import_unstarted",
                &[("error", &error.to_string())],
            );
        }
    }

    /// The import on its own thread: connects, then imports the run into the task (DPES-882 D3).
    /// A failed connect reads no answer, so the task is retried on a later pass.
    fn run_cloud_import(
        self: &Arc<Self>,
        task_id: &str,
        run_id: &str,
    ) -> Result<Option<String>, ImportError> {
        let port = connect(&self.config.cloud).map_err(|error| {
            self.config.diagnostics.warn(
                "cloud",
                "cloud_import_unconnected",
                &[("task_id", task_id), ("error", &format!("{error:?}"))],
            );
            ImportError::Retry
        })?;
        import_candidate(
            &self.store,
            &port,
            task_id,
            run_id,
            |task, workspace_id, pinned_base| {
                self.provision_checkout(task, workspace_id, pinned_base)
            },
        )
    }
}

/// Clears the pass flag when its pass ends, or when the pass never starts (DPES-882 D3).
struct PassFlag(Arc<Inner>);

impl Drop for PassFlag {
    fn drop(&mut self) {
        self.0
            .cloud_reconcile
            .polling
            .store(false, Ordering::Release);
    }
}

#[cfg(test)]
#[path = "api_cloud_reconcile_tests.rs"]
mod tests;
