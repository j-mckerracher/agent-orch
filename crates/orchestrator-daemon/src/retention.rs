//! Retention passes (DPES-1220): the background thread that applies the stored retention settings
//! at start and then every day, and the pass a `storage.cleanup` request runs.
//!
//! A pass runs three steps in order. The store prunes its own rows under the stored settings. The
//! status folders of pruned tasks go. Then each idle worktree slot loses its dependency folders, or
//! is destroyed, one slot at a time.
//!
//! A slot is touched only while the slot gate is held, which task starts also take to lease a slot,
//! and only when the store still lists it as idle and treehouse lists it available with no lease.
//! Dependency folders are removed once idle even if the slot holds unlanded work; slot destruction
//! additionally requires an empty `git status` and no unlanded candidate. A leased slot is never
//! touched, and a slot cannot be leased in the middle of cleanup.
//!
//! Time comes only from the injected [`Clock`] or the `now_ms` a caller passes, so a test runs a pass
//! at the time it chooses.

use std::fs;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use orchestrator_core::retention::{RetentionSettings, StorageCleanupReport, DAY_MS};
use orchestrator_core::supervision::Clock;
use orchestrator_diagnostics::Diagnostics;
use orchestrator_git::maintenance::{dir_size_bytes, measure_worktree_usage, remove_dep_dirs};
use orchestrator_git::{slot_git_command, SlotStatus, Treehouse, TreehouseSlotStatus};
use orchestrator_store::{SqliteStore, WorktreeBytes};

use crate::executor::worker_status::STATUS_DIR;
use crate::executor::{serving, ExecutorConfig, SlotGate, StopGate};

const LOG: &str = "retention";
/// How long the thread waits between passes, after the pass it runs at start.
const PASS_EVERY: Duration = Duration::from_secs(24 * 60 * 60);

/// The retention of one daemon: the thread that runs the passes, and the pass a request runs.
pub(crate) struct RetentionService {
    store: Arc<SqliteStore>,
    treehouse: Treehouse,
    worktrees_root: PathBuf,
    data_dir: PathBuf,
    slot_gate: SlotGate,
    stop_gate: StopGate,
    clock: Arc<dyn Clock>,
    /// The ids of the live agent sessions, whose activity a cleanup keeps.
    live_sessions: Arc<dyn Fn() -> Vec<String> + Send + Sync>,
    diagnostics: Diagnostics,
    /// One pass at a time: the thread's and a request's.
    pass: Mutex<()>,
    stop: Arc<(Mutex<bool>, Condvar)>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl RetentionService {
    /// Prepares the service for the daemon's data directory and worktree pools. `slot_gate` is the
    /// gate task starts take to lease a slot, and `stop_gate` is the daemon's admission gate.
    pub(crate) fn new(
        store: Arc<SqliteStore>,
        config: &ExecutorConfig,
        slot_gate: SlotGate,
        stop_gate: StopGate,
        clock: Arc<dyn Clock>,
        live_sessions: Arc<dyn Fn() -> Vec<String> + Send + Sync>,
    ) -> Result<Self, String> {
        let treehouse = Treehouse::new(&config.treehouse_program, &config.data_dir)
            .map_err(|error| format!("cannot prepare treehouse: {error}"))?;
        Ok(Self {
            store,
            treehouse,
            worktrees_root: config.worktrees_root.clone(),
            data_dir: config.data_dir.clone(),
            slot_gate,
            stop_gate,
            clock,
            live_sessions,
            diagnostics: config.diagnostics.clone(),
            pass: Mutex::new(()),
            stop: Arc::new((Mutex::new(false), Condvar::new())),
            thread: Mutex::new(None),
        })
    }

    /// The clock's time, in Unix ms.
    pub(crate) fn now_ms(&self) -> u64 {
        self.clock.now_ms()
    }

    /// Spawns the thread "retention": a pass at once, then one every [`PASS_EVERY`], until
    /// [`Self::stop`]. A pass runs under a read guard of the stop gate, so an idle shutdown waits
    /// for it. The thread holds only a weak reference, so a dropped service ends it.
    pub(crate) fn start(self: &Arc<Self>) {
        let weak: Weak<Self> = Arc::downgrade(self);
        let stop = self.stop.clone();
        let spawned = thread::Builder::new()
            .name("retention".into())
            .spawn(move || loop {
                let Some(service) = weak.upgrade() else {
                    return;
                };
                if let Some(_serving) = serving(&service.stop_gate) {
                    let now = service.clock.now_ms();
                    match catch_unwind(AssertUnwindSafe(|| service.run_pass_now(now))) {
                        Ok(Ok(report)) => service.log_pass(&report),
                        Ok(Err(reason)) => {
                            service
                                .diagnostics
                                .warn(LOG, "pass_failed", &[("reason", &reason)]);
                        }
                        Err(_) => service.diagnostics.error(LOG, "pass_panicked", &[]),
                    }
                }
                drop(service);
                let (flag, signal) = &*stop;
                let stopped = lock(flag);
                let (stopped, _) = signal
                    .wait_timeout_while(stopped, PASS_EVERY, |stopped| !*stopped)
                    .unwrap_or_else(PoisonError::into_inner);
                if *stopped {
                    return;
                }
            });
        match spawned {
            Ok(handle) => *lock(&self.thread) = Some(handle),
            Err(_) => self
                .diagnostics
                .error(LOG, "retention_thread_not_started", &[]),
        }
    }

    /// Stops the thread and waits for it. A pass that is running finishes first.
    pub(crate) fn stop(&self) {
        let (flag, signal) = &*self.stop;
        *lock(flag) = true;
        signal.notify_all();
        if let Some(handle) = lock(&self.thread).take() {
            let _ = handle.join();
        }
    }

    /// The sessions of attempts that are running now, and the live conversation sessions. A cleanup
    /// keeps their agent activity.
    pub(crate) fn active_sessions(&self) -> Result<Vec<String>, String> {
        let mut active = self
            .store
            .running_attempts()
            .map(|attempts| {
                attempts
                    .into_iter()
                    .map(|attempt| attempt.session_id)
                    .collect::<Vec<String>>()
            })
            .map_err(|error| format!("cannot list running sessions: {error}"))?;
        active.extend((self.live_sessions)());
        Ok(active)
    }

    /// One pass at `now_ms`: the store's prune, the status folders of pruned tasks, and the idle
    /// worktrees. A store failure ends the pass with an error. A worktree that cannot be cleaned is
    /// logged, and the pass goes on to the next one.
    pub(crate) fn run_pass_now(&self, now_ms: u64) -> Result<StorageCleanupReport, String> {
        let _pass = lock(&self.pass);
        let active = self.active_sessions()?;
        let mut report = self
            .store
            .storage_cleanup(now_ms, &active)
            .map_err(|error| format!("cannot clean the store: {error}"))?;
        report.freed_task_status_bytes += self.remove_pruned_status_folders();
        self.clean_idle_worktrees(now_ms, &mut report);
        Ok(report)
    }

    /// The bytes of one project's worktree pool: every slot treehouse lists for `repo`, and the part
    /// its dependency folders take. Zero when the pool cannot be listed, so a report measures what it
    /// can.
    pub(crate) fn pool_bytes(&self, project_id: &str, repo: &Path) -> WorktreeBytes {
        let mut bytes = WorktreeBytes {
            project_id: project_id.to_owned(),
            total_bytes: 0,
            deps_bytes: 0,
        };
        let Ok(root) = fs::canonicalize(&self.worktrees_root) else {
            return bytes;
        };
        let Ok(pool) = self.treehouse.status(&root, repo) else {
            self.diagnostics.warn(LOG, "pool_not_measured", &[]);
            return bytes;
        };
        for slot in pool {
            if let Ok(usage) = measure_worktree_usage(&slot.path) {
                bytes.total_bytes += usage.total_bytes;
                bytes.deps_bytes += usage.deps_bytes;
            }
        }
        bytes
    }

    /// The bytes of every task status folder.
    pub(crate) fn task_status_bytes(&self) -> u64 {
        dir_size_bytes(&self.data_dir.join(STATUS_DIR)).unwrap_or(0)
    }

    /// What a cleanup under `retention` would do to the worktrees, as (slots, bytes): the idle slots it
    /// would destroy, and the idle slots whose dependency folders it would remove. It measures the
    /// slots the store tracks and writes nothing.
    pub(crate) fn preview_worktrees(
        &self,
        retention: &RetentionSettings,
        now_ms: u64,
    ) -> Result<(u64, u64), String> {
        let idle_before =
            |days: Option<u32>| days.map(|days| now_ms.saturating_sub(u64::from(days) * DAY_MS));
        let destroy_before = idle_before(retention.idle_worktree_days);
        let deps_before = idle_before(retention.idle_deps_days);
        let (mut slots, mut bytes) = (0, 0);
        let projects = self
            .store
            .list_projects()
            .map_err(|error| format!("cannot list projects: {error}"))?;
        for project in projects.iter().filter(|project| !project.is_in_place()) {
            let tracked = self
                .store
                .worktree_slots(&project.id)
                .map_err(|error| format!("cannot list worktree slots: {error}"))?;
            for slot in tracked {
                let path = Path::new(&slot.slot_path);
                if slot.released_at_ms.is_none() || !path.exists() {
                    continue;
                }
                if destroy_before.is_some_and(|before| slot.last_used_at_ms < before) {
                    slots += 1;
                    bytes += measure_worktree_usage(path).map_or(0, |usage| usage.total_bytes);
                } else if deps_before.is_some_and(|before| slot.last_used_at_ms < before)
                    && slot.deps_cleaned_at_ms.is_none()
                {
                    slots += 1;
                    bytes += measure_worktree_usage(path).map_or(0, |usage| usage.deps_bytes);
                }
            }
        }
        Ok((slots, bytes))
    }

    /// Estimates the status-folder bytes of `tasks` finished tasks: the average folder of the archived
    /// tasks not pruned yet, times `tasks`. Writes nothing.
    pub(crate) fn estimate_task_status(&self, tasks: u64) -> Result<u64, String> {
        let archived = self
            .store
            .archived_task_ids()
            .map_err(|error| format!("cannot list archived tasks: {error}"))?;
        let (mut count, mut bytes) = (0_u64, 0_u64);
        for task_id in archived {
            let pruned = self
                .store
                .task_pruned_at_ms(&task_id)
                .map_err(|error| format!("cannot read a task: {error}"))?;
            if pruned.is_some() {
                continue;
            }
            count += 1;
            bytes += dir_size_bytes(&self.data_dir.join(STATUS_DIR).join(&task_id)).unwrap_or(0);
        }
        if count == 0 {
            return Ok(0);
        }
        // The product is taken first, so a small average is not truncated to zero.
        let total = u128::from(bytes) * u128::from(tasks) / u128::from(count);
        Ok(u64::try_from(total).unwrap_or(u64::MAX))
    }

    fn log_pass(&self, report: &StorageCleanupReport) {
        let pruned = report.tasks_pruned.to_string();
        let deps = report.deps_dirs_removed.to_string();
        let slots = report.worktree_slots_removed.to_string();
        self.diagnostics.info(
            LOG,
            "pass_done",
            &[
                ("tasks_pruned", &pruned),
                ("deps_dirs_removed", &deps),
                ("worktree_slots_removed", &slots),
            ],
        );
    }

    /// Removes the status folder of every pruned task: the ones this pass pruned, and any that an
    /// earlier pass left behind when its removal failed. A folder of a task that is not pruned stays.
    /// Returns the bytes removed.
    fn remove_pruned_status_folders(&self) -> u64 {
        let Ok(entries) = fs::read_dir(self.data_dir.join(STATUS_DIR)) else {
            return 0;
        };
        let mut freed = 0;
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(task_id) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            // A symlink is never a status folder, so it is not followed or removed.
            if !fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_dir()) {
                continue;
            }
            match self.store.task_pruned_at_ms(&task_id) {
                Ok(Some(_)) => {}
                Ok(None) => continue,
                Err(error) => {
                    self.diagnostics.warn(
                        LOG,
                        "status_folder_not_checked",
                        &[("error", &error.to_string())],
                    );
                    continue;
                }
            }
            let bytes = dir_size_bytes(&path).unwrap_or(0);
            match fs::remove_dir_all(&path) {
                Ok(()) => freed += bytes,
                Err(error) => self.diagnostics.warn(
                    LOG,
                    "status_folder_not_removed",
                    &[("error", &error.to_string())],
                ),
            }
        }
        freed
    }

    /// Cleans each slot the store lists as idle under the retention settings, project by project.
    fn clean_idle_worktrees(&self, now_ms: u64, report: &mut StorageCleanupReport) {
        let listed = match self.store.worktree_cleanup_candidates(now_ms) {
            Ok(listed) => listed,
            Err(error) => {
                self.diagnostics.warn(
                    LOG,
                    "idle_worktrees_not_listed",
                    &[("error", &error.to_string())],
                );
                return;
            }
        };
        if listed.slots.is_empty() && listed.deps.is_empty() {
            return;
        }
        // A pool is made when the first task starts, so before that there is no slot to clean.
        let Ok(root) = fs::canonicalize(&self.worktrees_root) else {
            return;
        };
        let Ok(projects) = self.store.list_projects() else {
            self.diagnostics.warn(LOG, "projects_not_listed", &[]);
            return;
        };
        for project in projects.iter().filter(|project| !project.is_in_place()) {
            let Ok(slots) = self.store.worktree_slots(&project.id) else {
                self.diagnostics.warn(LOG, "slots_not_listed", &[]);
                continue;
            };
            for slot in slots {
                let is_listed =
                    listed.slots.contains(&slot.slot_path) || listed.deps.contains(&slot.slot_path);
                if is_listed {
                    self.clean_slot(
                        &root,
                        Path::new(&project.root_path),
                        &slot.slot_path,
                        now_ms,
                        report,
                    );
                }
            }
        }
    }

    /// Cleans one slot the store listed, if it is still idle. The listing and treehouse's pool are
    /// read again under the slot gate, so what they say holds for the whole removal.
    fn clean_slot(
        &self,
        root: &Path,
        repo: &Path,
        slot_path: &str,
        now_ms: u64,
        report: &mut StorageCleanupReport,
    ) {
        let _slot = lock(&self.slot_gate);
        let listed = match self.store.worktree_cleanup_candidates(now_ms) {
            Ok(listed) => listed,
            Err(error) => {
                self.diagnostics
                    .warn(LOG, "slot_not_checked", &[("error", &error.to_string())]);
                return;
            }
        };
        let destroy = listed.slots.iter().any(|path| path == slot_path);
        let remove_deps = listed.deps.iter().any(|path| path == slot_path);
        if !destroy && !remove_deps {
            return;
        }
        let slot = Path::new(slot_path);
        if !slot.exists() {
            // Nothing is left on disk to remove, so the store stops listing the slot.
            if let Err(error) = self.store.forget_worktree_slot(slot_path) {
                self.diagnostics
                    .warn(LOG, "slot_not_forgotten", &[("error", &error.to_string())]);
            }
            return;
        }
        let pool = match self.treehouse.status(root, repo) {
            Ok(pool) => pool,
            Err(error) => {
                self.diagnostics
                    .warn(LOG, "pool_not_read", &[("error", &error.to_string())]);
                return;
            }
        };
        if !is_idle_in(&pool, slot) {
            return;
        }
        if destroy && is_clean(slot) && !self.holds_unlanded_work(slot_path) {
            self.destroy_slot(root, slot, slot_path, report);
        } else if remove_deps {
            self.remove_slot_deps(slot, slot_path, now_ms, report);
        }
    }

    /// Whether a task that used the slot has a committed candidate it has not landed. A failed read
    /// counts as yes, so the slot is kept.
    fn holds_unlanded_work(&self, slot_path: &str) -> bool {
        let Ok(workspaces) = self.store.list_workspaces() else {
            return true;
        };
        workspaces
            .iter()
            .filter(|workspace| workspace.path == slot_path)
            .any(|workspace| {
                self.store
                    .has_unlanded_candidate(&workspace.task_id)
                    .unwrap_or(true)
            })
    }

    /// Destroys an idle clean slot, which treehouse refuses unless it is merged, then forgets it. The
    /// bytes counted are the slot's whole tree, measured before the removal.
    fn destroy_slot(
        &self,
        root: &Path,
        slot: &Path,
        slot_path: &str,
        report: &mut StorageCleanupReport,
    ) {
        let bytes = measure_worktree_usage(slot).map_or(0, |usage| usage.total_bytes);
        match self.treehouse.destroy(root, slot) {
            Ok(()) => {
                report.worktree_slots_removed += 1;
                report.freed_worktree_bytes += bytes;
                if let Err(error) = self.store.forget_worktree_slot(slot_path) {
                    self.diagnostics.warn(
                        LOG,
                        "slot_not_forgotten",
                        &[("error", &error.to_string())],
                    );
                }
            }
            Err(error) => {
                self.diagnostics
                    .warn(LOG, "slot_not_destroyed", &[("error", &error.to_string())])
            }
        }
    }

    /// Removes the dependency folders of an idle clean slot, and records that they are gone. The store
    /// lists the slot again for them only once it has been used.
    fn remove_slot_deps(
        &self,
        slot: &Path,
        slot_path: &str,
        now_ms: u64,
        report: &mut StorageCleanupReport,
    ) {
        match remove_dep_dirs(slot) {
            Ok(removed) => {
                report.deps_dirs_removed +=
                    u64::try_from(removed.removed_dirs.len()).unwrap_or(u64::MAX);
                report.freed_worktree_bytes += removed.freed_bytes;
                if let Err(error) = self.store.mark_worktree_deps_cleaned(slot_path, now_ms) {
                    self.diagnostics.warn(
                        LOG,
                        "deps_not_recorded",
                        &[("error", &error.to_string())],
                    );
                }
            }
            Err(error) => {
                self.diagnostics
                    .warn(LOG, "deps_not_removed", &[("error", &error.to_string())])
            }
        }
    }
}

/// Whether treehouse lists `slot` in `pool` as available with no lease. A slot that is in use,
/// leased, dirty or damaged, or that the pool does not list, is not idle.
fn is_idle_in(pool: &[TreehouseSlotStatus], slot: &Path) -> bool {
    pool.iter().any(|entry| {
        entry.path.as_path() == slot
            && entry.status == SlotStatus::Available
            && entry.lease_holder.is_none()
    })
}

/// Whether `git status` in `slot` lists nothing: no changed tracked file and no untracked one.
/// Git-ignored folders, such as dependency folders, are not listed.
fn is_clean(slot: &Path) -> bool {
    slot_git_command(slot)
        .args(["status", "--porcelain", "--untracked-files=all"])
        .output()
        .is_ok_and(|output| output.status.success() && output.stdout.is_empty())
}
