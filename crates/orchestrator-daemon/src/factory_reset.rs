//! Offline reset. The normal daemon and the reset sidecar use the same data-directory lock.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, Metadata};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

use orchestrator_core::identity::ProcessObservation;
use orchestrator_core::task::TaskState;
use orchestrator_git::branch_push::{head_commit, is_ancestor, worktree_is_clean};
use orchestrator_git::{Repository, SlotStatus, Treehouse};
use orchestrator_private_fs::{
    is_owner_only, restrict_to_owner, FactoryResetAccess, DESKTOP_FACTORY_RESET_PENDING,
    FACTORY_RESET_PENDING,
};
use orchestrator_runtime::reconcile::{
    observe_owner_process, observe_process, ProcessClassification,
};
use orchestrator_store::{siem_export, SqliteStore};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::{Uuid, Variant, Version};

pub(super) const FLAG: &str = "--factory-reset";
const USAGE: &str = "usage: orchestrator-daemon --factory-reset --data-dir PATH";
const COMPLETED: &str = ".factory-reset-completed";
const ARCHIVE_PREFIX: &str = "mcao-audit-reset-";
const ARCHIVE_FILE: &str = "audit.sqlite";
const STORE: &str = "store.sqlite";
const SQLITE_SIDECARS: &[&str] = &[
    "store.sqlite-wal",
    "store.sqlite-shm",
    "store.sqlite-journal",
    "store.sqlite-open-lock",
];
const LOCK: &str = ".orchestrator.lock";
const WORK_CLASSES: &str = "work-classes.json";
const WORKTREES: &str = "worktrees";
const CONVERSATION_AGENTS: &str = "conversation-agents";
const POOL: &str = ".treehouse";
const POOL_STATE: &[&str] = &[
    "treehouse-state.json",
    "treehouse-state.key",
    "treehouse-state.lock",
];

// Only these exact app-owned paths are reset. IPC socket reclamation stays with the IPC server.
const FILES: &[&str] = &[
    "daemon.token",
    "daemon.log",
    "daemon.log.1",
    "agent-catalog-cache.json",
    "decision-notifications.json",
    "usage-local-tools.json",
    "usage-token-warnings.json",
    WORK_CLASSES,
    "config/branch-prefix",
    "local-identity.key",
    "rollup-home.key",
    siem_export::CONFIG_FILE,
    STORE,
];
const DIRECTORIES: &[&str] = &[
    "cloud-submit-replay",
    "task-status",
    "conversation-scratch",
    CONVERSATION_AGENTS,
    "copilot-runs",
    "treehouse-home",
    "cli",
    "omp",
    "omp-sessions",
    "skill-stages",
    "usage-local/cache",
];

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PendingReset {
    id: String,
    archive: Option<PublishedArchive>,
    paths: Vec<String>,
    pool: PoolLayout,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PoolLayout {
    repositories: BTreeSet<PathBuf>,
    slots: BTreeSet<PathBuf>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PublishedArchive {
    directory: String,
    sha256: String,
    store_epoch: String,
}

struct CheckedReset {
    store: Option<SqliteStore>,
    treehouse: Option<Treehouse>,
}

pub(super) fn has_completed(data_dir: &Path) -> bool {
    fs::symlink_metadata(data_dir.join(COMPLETED))
        .is_ok_and(|meta| meta.is_file() && !linked(&meta))
}

fn parse_args(mut args: impl Iterator<Item = OsString>) -> Result<PathBuf, String> {
    match (args.next(), args.next(), args.next()) {
        (Some(flag), Some(path), None) if flag == "--data-dir" && !path.is_empty() => {
            Ok(PathBuf::from(path))
        }
        _ => Err(USAGE.into()),
    }
}

pub(super) fn run(args: impl Iterator<Item = OsString>) -> Result<Option<PathBuf>, String> {
    let root = checked_root(&parse_args(args)?)?;
    validate_target(&root, LOCK, false)?;
    let _lock = super::acquire_lock(&root)
        .map_err(|error| format!("quit MCAO and stop its CLI runs, then retry: {error}"))?;
    let _cli_access = exclude_cli(&root)?;
    validate_target(&root, DESKTOP_FACTORY_RESET_PENDING, false)?;
    super::validate_desktop_reset_request(&root)?;
    if let Some(pending) = read_pending(&root)? {
        return recover(&root, &pending);
    }
    if std::env::var_os("MCAO_FACTORY_RESET_RESUME_ONLY").as_deref() == Some(OsStr::new("1")) {
        return Err("no daemon factory reset is pending".into());
    }

    let mut paths = Vec::new();
    for (names, directory) in [
        (DIRECTORIES, true),
        (FILES, false),
        (SQLITE_SIDECARS, false),
    ] {
        for name in names {
            if validate_target(&root, name, directory)? {
                paths.push((*name).to_owned());
            }
        }
    }
    for entry in fs::read_dir(&root).map_err(|error| fs_error("list", &root, error))? {
        let name = entry
            .map_err(|error| fs_error("list", &root, error))?
            .file_name();
        let Ok(name) = name.into_string() else {
            continue;
        };
        if is_work_classes_stage(&name) && validate_target(&root, &name, false)? {
            paths.push(name);
        }
    }
    validate_target(&root, COMPLETED, false)?;
    let pool = disk_pool(&root)?;
    let checked = preflight(&root, &paths, &pool, None)?;
    let named_app_dir = root
        .file_name()
        .is_some_and(|name| name == "agent-orch" || name == ".agent-orch");
    if checked.store.is_none()
        && (!pool.repositories.is_empty()
            || paths.iter().any(|name| {
                !named_app_dir || !matches!(name.as_str(), "daemon.log" | "daemon.log.1")
            }))
    {
        return Err("no MCAO store found; verify the data directory before removing files".into());
    }
    if checked.store.is_some() {
        for name in SQLITE_SIDECARS {
            if !paths.iter().any(|path| path == *name) {
                paths.push((*name).to_owned());
            }
        }
    }
    // Treehouse initialization may have created its private home during preflight.
    if checked.treehouse.is_some() && !paths.iter().any(|name| name == "treehouse-home") {
        paths.insert(0, "treehouse-home".into());
    }

    let archive = checked
        .store
        .as_ref()
        .map(|store| {
            let store_epoch = source_epoch(store)?;
            let parent = root.parent().ok_or("data directory has no parent")?;
            let staging = tempfile::Builder::new()
                .prefix(ARCHIVE_PREFIX)
                .tempdir_in(parent)
                .map_err(|error| fs_error("create an audit archive beside", &root, error))?;
            restrict_to_owner(staging.path())
                .map_err(|error| fs_error("protect", staging.path(), error))?;
            let path = staging.path().join(ARCHIVE_FILE);
            store
                .archive_for_factory_reset(&path)
                .map_err(|error| format!("cannot publish the audit archive: {error}"))?;
            let sha256 = archive_digest(&path)?;
            sync_dir(staging.path())?;
            let directory = staging
                .path()
                .file_name()
                .and_then(OsStr::to_str)
                .ok_or("temporary archive has no valid directory name")?
                .to_owned();
            let published = PublishedArchive {
                directory,
                sha256,
                store_epoch,
            };
            Ok::<_, String>((staging, path, published))
        })
        .transpose()?;
    // A failed archive leaves the live profile bootable; the marker only authorizes cleanup.
    let (archive_path, archive) = if let Some((directory, path, published)) = archive {
        drop(directory.keep());
        sync_dir(root.parent().ok_or("data directory has no parent")?)?;
        (Some(path), Some(published))
    } else {
        (None, None)
    };
    let pending = PendingReset {
        id: Uuid::new_v4().to_string(),
        archive,
        paths,
        pool,
    };
    let bytes = serde_json::to_vec(&pending).map_err(|error| error.to_string())?;
    write_marker(&root, FACTORY_RESET_PENDING, &bytes)?;
    drop(checked.store);
    finish_pending(
        &root,
        &pending,
        &pending.pool.slots,
        checked.treehouse.as_ref(),
    )?;
    Ok(archive_path)
}

pub(super) fn resume_if_pending(data_dir: &Path) -> Result<(), String> {
    if metadata(&data_dir.join(FACTORY_RESET_PENDING))?.is_none() {
        return Ok(());
    }
    let absolute =
        std::path::absolute(data_dir).map_err(|error| fs_error("resolve", data_dir, error))?;
    let root = checked_root(&absolute)?;
    let _cli_access = exclude_cli(&root)?;
    if let Some(pending) = read_pending(&root)? {
        recover(&root, &pending)?;
    }
    Ok(())
}

fn exclude_cli(root: &Path) -> Result<FactoryResetAccess, String> {
    FactoryResetAccess::for_reset(root)
        .map_err(|error| format!("close any MCAO CLI commands before resetting: {error}"))
}

fn read_pending(root: &Path) -> Result<Option<PendingReset>, String> {
    let path = root.join(FACTORY_RESET_PENDING);
    if !validate_target(root, FACTORY_RESET_PENDING, false)? {
        return Ok(None);
    }
    if !is_owner_only(&path).map_err(|error| fs_error("check permissions on", &path, error))? {
        return Err(unsafe_path(&path));
    }
    let bytes = fs::read(&path).map_err(|error| fs_error("read", &path, error))?;
    let pending = serde_json::from_slice(&bytes)
        .map_err(|error| format!("cannot read the pending reset marker: {error}"))?;
    Ok(Some(pending))
}

fn write_marker(root: &Path, name: &str, contents: &[u8]) -> Result<(), String> {
    let path = root.join(name);
    validate_target(root, name, false)?;
    let mut staged =
        tempfile::NamedTempFile::new_in(root).map_err(|error| fs_error("stage", &path, error))?;
    restrict_to_owner(staged.path()).map_err(|error| fs_error("protect", &path, error))?;
    staged
        .write_all(contents)
        .and_then(|()| staged.as_file().sync_all())
        .map_err(|error| fs_error("write", &path, error))?;
    staged
        .persist(&path)
        .map_err(|error| fs_error("publish", &path, error.error))?;
    sync_dir(root)
}

fn is_work_classes_stage(name: &str) -> bool {
    let Some(text) = name
        .strip_prefix(WORK_CLASSES)
        .and_then(|suffix| suffix.strip_prefix('.'))
        .and_then(|suffix| suffix.strip_suffix(".tmp"))
    else {
        return false;
    };
    Uuid::try_parse(text).is_ok_and(|uuid| {
        uuid.get_version() == Some(Version::Random)
            && uuid.get_variant() == Variant::RFC4122
            && text == uuid.hyphenated().encode_lower(&mut Uuid::encode_buffer())
    })
}

fn target_is_directory(name: &str) -> Result<bool, String> {
    if DIRECTORIES.contains(&name) {
        Ok(true)
    } else if FILES.contains(&name)
        || SQLITE_SIDECARS.contains(&name)
        || is_work_classes_stage(name)
    {
        Ok(false)
    } else {
        Err("unexpected path in the pending reset marker".into())
    }
}

fn preflight(
    root: &Path,
    paths: &[String],
    pool: &PoolLayout,
    pending: Option<&PendingReset>,
) -> Result<CheckedReset, String> {
    #[cfg(unix)]
    if validate_target(root, CONVERSATION_AGENTS, true)? {
        crate::api::conversation_agent::ConversationConfig::check_agents_exited(
            &root.join(CONVERSATION_AGENTS),
        )?;
    }
    check_siem_policy(root, paths, pool)?;
    let store = open_store(root, pending)?;
    check_store(store.as_ref(), &pool.slots)?;
    let treehouse = treehouse(root, &pool.slots)?;
    if let Some(treehouse) = &treehouse {
        verify_slots(root, &pool.slots, treehouse)?;
    }
    Ok(CheckedReset { store, treehouse })
}

fn recover(root: &Path, pending: &PendingReset) -> Result<Option<PathBuf>, String> {
    for name in &pending.paths {
        validate_target(root, name, target_is_directory(name)?)?;
    }
    validate_target(root, COMPLETED, false)?;
    let pool = disk_pool(root)?;
    if !pool.slots.is_subset(&pending.pool.slots)
        || !pool.repositories.is_subset(&pending.pool.repositories)
    {
        return Err("the app's worktree pool changed; inspect it before retrying".into());
    }
    let archive = pending
        .archive
        .as_ref()
        .map(|archive| find_archive(root, archive))
        .transpose()?;
    let checked = preflight(root, &pending.paths, &pool, Some(pending))?;
    drop(checked.store);
    finish_pending(root, pending, &pool.slots, checked.treehouse.as_ref())?;
    Ok(archive)
}

fn source_epoch(store: &SqliteStore) -> Result<String, String> {
    store
        .store_epoch()
        .map_err(|error| format!("cannot identify the MCAO store: {error}"))
}

fn find_archive(root: &Path, archive: &PublishedArchive) -> Result<PathBuf, String> {
    let suffix = archive
        .directory
        .strip_prefix(ARCHIVE_PREFIX)
        .unwrap_or_default();
    if suffix.is_empty() || !suffix.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        return Err("invalid audit archive location in the pending reset marker".into());
    }
    let parent = root.parent().ok_or("data directory has no parent")?;
    let directory = parent.join(&archive.directory);
    if !ordinary(&directory, true)?
        || !is_owner_only(&directory)
            .map_err(|error| fs_error("check permissions on", &directory, error))?
    {
        return Err(format!(
            "restore the private audit archive directory at {}",
            directory.display()
        ));
    }
    let path = directory.join(ARCHIVE_FILE);
    if !validate_target(&directory, ARCHIVE_FILE, false)?
        || !is_owner_only(&path).map_err(|error| fs_error("check permissions on", &path, error))?
        || archive_digest(&path)? != archive.sha256
    {
        return Err(format!(
            "restore the original private audit archive at {}",
            path.display()
        ));
    }
    Ok(path)
}

fn archive_digest(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|error| fs_error("read", path, error))?;
    let mut digest = Sha256::new();
    let mut bytes = [0_u8; 32 * 1024];
    loop {
        let len = file
            .read(&mut bytes)
            .map_err(|error| fs_error("read", path, error))?;
        if len == 0 {
            return Ok(format!("{:x}", digest.finalize()));
        }
        digest.update(&bytes[..len]);
    }
}

fn finish_pending(
    root: &Path,
    pending: &PendingReset,
    slots: &BTreeSet<PathBuf>,
    treehouse: Option<&Treehouse>,
) -> Result<(), String> {
    let finish = || -> Result<(), String> {
        Uuid::parse_str(&pending.id).map_err(|_| "invalid pending reset identifier")?;
        if let Some(treehouse) = treehouse {
            let worktrees = root.join(WORKTREES);
            for slot in slots {
                treehouse.destroy(&worktrees, slot).map_err(|error| {
                    format!(
                        "Treehouse kept {}; make sure it is idle, clean and merged: {error}",
                        slot.display()
                    )
                })?;
            }
        }
        clean_pool_metadata(root, &pending.pool)?;
        for name in &pending.paths {
            let directory = target_is_directory(name)?;
            if validate_target(root, name, directory)? {
                let path = root.join(name);
                let removed = if directory {
                    fs::remove_dir_all(&path)
                } else {
                    fs::remove_file(&path)
                };
                removed.map_err(|error| fs_error("remove", &path, error))?;
            }
        }
        write_marker(root, COMPLETED, format!("{}\n", pending.id).as_bytes())?;
        let marker = root.join(FACTORY_RESET_PENDING);
        fs::remove_file(&marker).map_err(|error| fs_error("remove", &marker, error))?;
        sync_dir(root)
    };
    finish().map_err(|error| format!("reset is pending; resolve the blocker and retry: {error}"))
}

fn checked_root(path: &Path) -> Result<PathBuf, String> {
    if !path.is_absolute()
        || path.components().any(|part| part == Component::ParentDir)
        || path
            .components()
            .filter(|part| matches!(part, Component::Normal(_)))
            .count()
            < 2
    {
        return Err(
            "give the absolute path to the MCAO data directory, not a system or home directory"
                .into(),
        );
    }
    // Drop trailing separators before lstat, which would otherwise dereference a final link.
    let path: PathBuf = path.components().collect();
    for ancestor in path.ancestors() {
        if !ordinary(ancestor, true)? {
            return Err(format!(
                "MCAO data directory does not exist: {}",
                path.display()
            ));
        }
    }
    let root = fs::canonicalize(&path).map_err(|error| fs_error("resolve", &path, error))?;
    if root
        .to_str()
        .is_none_or(|text| text.chars().any(char::is_control))
    {
        return Err("use an MCAO data directory with a valid, single-line Unicode path".into());
    }
    for home in ["HOME", "USERPROFILE", "LOCALAPPDATA"] {
        if std::env::var_os(home)
            .and_then(|value| fs::canonicalize(value).ok())
            .is_some_and(|home| home.starts_with(&root))
        {
            return Err(unsafe_path(&root));
        }
    }
    if metadata(&root.join(".git"))?.is_some()
        || !is_owner_only(&root).map_err(|error| fs_error("check permissions on", &root, error))?
    {
        return Err(unsafe_path(&root));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta =
            fs::symlink_metadata(&root).map_err(|error| fs_error("inspect", &root, error))?;
        // SAFETY: geteuid reads this process's effective user ID and takes no arguments.
        if meta.uid() != unsafe { libc::geteuid() } {
            return Err(unsafe_path(&root));
        }
    }
    Ok(root)
}

fn open_store(root: &Path, pending: Option<&PendingReset>) -> Result<Option<SqliteStore>, String> {
    for name in SQLITE_SIDECARS {
        validate_target(root, name, false)?;
    }
    let path = root.join(STORE);
    if !validate_target(root, STORE, false)? {
        return Ok(None);
    }
    if !SqliteStore::is_factory_reset_store(&path)
        .map_err(|error| format!("cannot confirm the MCAO store: {error}"))?
    {
        return Err("store.sqlite does not belong to MCAO; check the data directory".into());
    }
    if let Some(pending) = pending {
        let live_store = SqliteStore::open_read_only(&path)
            .map_err(|error| format!("cannot identify the MCAO store: {error}"))?;
        let expected = pending
            .archive
            .as_ref()
            .map(|archive| archive.store_epoch.as_str());
        if expected != Some(source_epoch(&live_store)?.as_str()) {
            return Err(format!(
                "a different MCAO store now occupies {}; preserve it and move it aside before retrying the old reset",
                path.display(),
            ));
        }
    }
    SqliteStore::new(&path)
        .map(Some)
        .map_err(|error| format!("cannot open the MCAO store: {error}"))
}

fn check_store(store: Option<&SqliteStore>, slots: &BTreeSet<PathBuf>) -> Result<(), String> {
    let Some(store) = store else { return Ok(()) };
    for owner in store
        .open_cancellation_owners()
        .map_err(|error| error.to_string())?
    {
        if owner.exact_process_identity().map(observe_owner_process)
            != Some(ProcessClassification::Exited)
        {
            return Err(format!(
                "task {} has an active or unconfirmed CLI owner; stop the run or recover its owner before resetting",
                owner.task_id,
            ));
        }
        if !store
            .session_process(&owner.task_id, &owner.session_id)
            .map_err(|error| error.to_string())?
            .is_some_and(|(identity, marker)| {
                // Marked descendants can survive outside their leader's process group.
                let valid_pid = |pid| (2..=i32::MAX as u32).contains(&pid);
                if cfg!(unix)
                    && (marker.is_some()
                        || !valid_pid(identity.pid)
                        || !identity.process_group.is_some_and(valid_pid))
                {
                    return false;
                }
                observe_process(identity) == ProcessObservation::Exited
            })
        {
            return Err(format!(
                "the agent process for task {} is not confirmed exited; inspect the task and recover its owner before resetting",
                owner.task_id,
            ));
        }
    }
    store
        .check_factory_reset()
        .map_err(|error| error.to_string())?;
    if store
        .count_tasks_in_states(&[TaskState::Running, TaskState::Verifying])
        .map_err(|error| error.to_string())?
        != 0
    {
        return Err(
            "tasks are still Running or Verifying; settle them in MCAO before resetting".into(),
        );
    }
    if !slots.is_empty() {
        for workspace in store.list_workspaces().map_err(|error| error.to_string())? {
            let path = Path::new(&workspace.path);
            if (slots.contains(path)
                || fs::canonicalize(path).is_ok_and(|path| slots.contains(&path)))
                && store
                    .has_unlanded_candidate(&workspace.task_id)
                    .map_err(|error| error.to_string())?
            {
                return Err(format!(
                    "land or otherwise resolve the candidate for task {} before resetting",
                    workspace.task_id
                ));
            }
        }
    }
    Ok(())
}

fn check_siem_policy(root: &Path, paths: &[String], pool: &PoolLayout) -> Result<(), String> {
    let config = root.join(siem_export::CONFIG_FILE);
    if !validate_target(root, siem_export::CONFIG_FILE, false)? {
        return Ok(());
    }
    if siem_export::load_config(root)
        .map_err(|error| format!("cannot confirm SIEM policy: {error}"))?
        .is_some()
    {
        return Err(
            "SIEM export is enabled; settle its evidence and disable it before resetting".into(),
        );
    }
    #[derive(Deserialize)]
    struct KeyPath {
        key_path: Option<PathBuf>,
    }
    let text = fs::read_to_string(&config).map_err(|error| fs_error("read", &config, error))?;
    if !text.trim_start().starts_with('{') {
        return Err("SIEM export policy must be a JSON object".into());
    }
    let policy: KeyPath =
        serde_json::from_str(&text).map_err(|_| "cannot confirm the SIEM signing key location")?;
    if let Some(key) = policy.key_path {
        if !key.is_absolute() {
            return Err("use an absolute SIEM signing key path before resetting".into());
        }
        let actual = match fs::canonicalize(&key) {
            Ok(actual) => actual,
            Err(error) if error.kind() == io::ErrorKind::NotFound => key,
            Err(error) => {
                return Err(format!(
                    "cannot verify the SIEM signing key location: {error}"
                ))
            }
        };
        if paths.iter().any(|name| actual.starts_with(root.join(name)))
            || pool.slots.iter().any(|path| actual.starts_with(path))
            || pool
                .repositories
                .iter()
                .any(|dir| POOL_STATE.iter().any(|name| actual == dir.join(name)))
        {
            return Err(
                "move the SIEM signing key outside the app-owned paths before resetting".into(),
            );
        }
    }
    Ok(())
}

fn validate_target(root: &Path, name: &str, directory: bool) -> Result<bool, String> {
    let path = root.join(name);
    if let Some(parent) = Path::new(name)
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        for ancestor in parent
            .ancestors()
            .filter(|ancestor| !ancestor.as_os_str().is_empty())
        {
            ordinary(&root.join(ancestor), true)?;
        }
    }
    if !ordinary(&path, directory)? {
        return Ok(false);
    }
    let base = fs::symlink_metadata(root).map_err(|error| fs_error("inspect", root, error))?;
    check_tree(&path, &base, None)?;
    Ok(true)
}

fn disk_pool(root: &Path) -> Result<PoolLayout, String> {
    let worktrees = root.join(WORKTREES);
    let base = fs::symlink_metadata(root).map_err(|error| fs_error("inspect", root, error))?;
    let mut layout = PoolLayout::default();
    for pool in directories(&worktrees, &base)? {
        if pool.file_name() != Some(OsStr::new(POOL)) {
            return Err(unsafe_path(&pool));
        }
        for repo_pool in directories(&pool, &base)? {
            let repo = repo_pool
                .file_name()
                .and_then(OsStr::to_str)
                .and_then(|name| name.rsplit_once('-'))
                .filter(|(repo, hash)| {
                    !repo.is_empty()
                        && hash.len() == 6
                        && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
                })
                .map(|(repo, _)| repo)
                .ok_or_else(|| unsafe_path(&repo_pool))?;
            for name in POOL_STATE {
                checked_pool_file(&repo_pool.join(name), &base)?;
            }
            for slot_dir in directories(&repo_pool, &base)? {
                if slot_dir
                    .file_name()
                    .and_then(OsStr::to_str)
                    .and_then(|name| name.parse::<u32>().ok())
                    .is_none_or(|slot| slot == 0)
                {
                    return Err(unsafe_path(&slot_dir));
                }
                for slot in directories(&slot_dir, &base)? {
                    if slot.file_name() != Some(OsStr::new(repo))
                        || !ordinary(&slot.join(".git"), false)?
                    {
                        return Err(unsafe_path(&slot));
                    }
                    check_tree(&slot, &base, Some(&slot.join(".git")))?;
                    layout.slots.insert(slot);
                }
            }
            layout.repositories.insert(repo_pool);
        }
    }
    Ok(layout)
}

fn checked_pool_file(path: &Path, base: &Metadata) -> Result<bool, String> {
    let Some(meta) = metadata(path)? else {
        return Ok(false);
    };
    if linked(&meta) || !meta.is_file() {
        return Err(unsafe_path(path));
    }
    check_file_boundary(path, &meta, base, HardLinks::Reject)?;
    Ok(true)
}

fn clean_pool_metadata(root: &Path, confirmed: &PoolLayout) -> Result<(), String> {
    let current = disk_pool(root)?;
    if !current.slots.is_empty() || !current.repositories.is_subset(&confirmed.repositories) {
        return Err(
            "Treehouse still has worktrees or the app pool changed; inspect it before retrying"
                .into(),
        );
    }
    let base = fs::symlink_metadata(root).map_err(|error| fs_error("inspect", root, error))?;
    for repo_pool in current.repositories {
        for name in POOL_STATE {
            let path = repo_pool.join(name);
            if checked_pool_file(&path, &base)? {
                fs::remove_file(&path).map_err(|error| fs_error("remove", &path, error))?;
            }
        }
        for slot in directories(&repo_pool, &base)? {
            remove_if_empty(&slot)?;
        }
        remove_if_empty(&repo_pool)?;
    }
    let worktrees = root.join(WORKTREES);
    remove_if_empty(&worktrees.join(POOL))?;
    remove_if_empty(&worktrees)
}

fn remove_if_empty(path: &Path) -> Result<(), String> {
    match fs::remove_dir(path) {
        Ok(()) => Ok(()),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
            ) =>
        {
            Ok(())
        }
        Err(error) => Err(fs_error("remove the empty directory", path, error)),
    }
}

fn directories(path: &Path, base: &Metadata) -> Result<Vec<PathBuf>, String> {
    let Some(meta) = metadata(path)? else {
        return Ok(Vec::new());
    };
    if linked(&meta) || !meta.is_dir() {
        return Err(unsafe_path(path));
    }
    check_file_boundary(path, &meta, base, HardLinks::Reject)?;
    let mut dirs = Vec::new();
    for entry in fs::read_dir(path).map_err(|error| fs_error("list", path, error))? {
        let entry = entry.map_err(|error| fs_error("list", path, error))?;
        let child = entry.path();
        let meta =
            fs::symlink_metadata(&child).map_err(|error| fs_error("inspect", &child, error))?;
        if linked(&meta) || entry.file_name() == ".git" || !(meta.is_dir() || meta.is_file()) {
            return Err(unsafe_path(&child));
        }
        check_file_boundary(&child, &meta, base, HardLinks::Reject)?;
        if meta.is_dir() {
            dirs.push(child);
        }
    }
    Ok(dirs)
}

fn treehouse(root: &Path, slots: &BTreeSet<PathBuf>) -> Result<Option<Treehouse>, String> {
    if slots.is_empty() {
        return Ok(None);
    }
    validate_target(root, "treehouse-home", true)?;
    Treehouse::new(crate::executor::treehouse_program(), root)
        .map(Some)
        .map_err(|error| format!("cannot open the app's Treehouse pool: {error}"))
}

fn verify_slots(
    root: &Path,
    slots: &BTreeSet<PathBuf>,
    treehouse: &Treehouse,
) -> Result<(), String> {
    let worktrees = root.join(WORKTREES);
    let mut pools = BTreeMap::new();
    for slot in slots {
        let git_error =
            |error| format!("cannot confirm the worktree at {}: {error}", slot.display());
        let repo = Repository::new(slot).map_err(git_error)?;
        let primary = repo.main_work_tree().map_err(git_error)?;
        let primary =
            fs::canonicalize(&primary).map_err(|error| fs_error("resolve", &primary, error))?;
        if primary.starts_with(root) || !same_path(slot, repo.path()) {
            return Err(unsafe_path(slot));
        }
        if !pools.contains_key(&primary) {
            let listing = treehouse.status(&worktrees, &primary).map_err(git_error)?;
            pools.insert(primary.clone(), listing);
        }
        let slot_name = slot.parent().and_then(Path::file_name);
        let mut entries = pools[&primary]
            .iter()
            .filter(|entry| slot_name == Some(OsStr::new(&entry.name)));
        if !entries.next().is_some_and(|entry| {
            entry.status == SlotStatus::Available
                && entry.lease_holder.is_none()
                && same_path(slot, &entry.path)
        }) || entries.next().is_some()
            || !worktree_is_clean(slot).map_err(git_error)?
        {
            return Err(format!(
                "Treehouse cannot confirm that {} is idle, unleased and clean",
                slot.display()
            ));
        }
        let head = head_commit(slot).map_err(git_error)?;
        if !is_ancestor(&primary, &head, "HEAD").map_err(git_error)?
            && !is_ancestor(&primary, &head, "refs/remotes/origin/HEAD").unwrap_or(false)
        {
            return Err(format!(
                "merge the worktree at {} before resetting",
                slot.display()
            ));
        }
    }
    Ok(())
}

fn same_path(canonical: &Path, other: &Path) -> bool {
    canonical == other || fs::canonicalize(other).is_ok_and(|path| path == canonical)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HardLinks {
    Reject,
    UnlinkOnly,
}

fn check_tree(path: &Path, base: &Metadata, allowed_git: Option<&Path>) -> Result<(), String> {
    let meta = fs::symlink_metadata(path).map_err(|error| fs_error("inspect", path, error))?;
    let name = path.file_name().and_then(OsStr::to_str).unwrap_or_default();
    let git_pointer = name.eq_ignore_ascii_case(".git");
    // Treehouse removes worktree entries; inspection never follows tracked or ignored links.
    #[cfg(unix)]
    if allowed_git.is_some() && meta.file_type().is_symlink() && !git_pointer {
        return Ok(());
    }
    if linked(&meta) || (git_pointer && Some(path) != allowed_git) {
        return Err(unsafe_path(path));
    }
    let git_metadata = git_pointer
        || [".gitignore", ".gitattributes", ".gitmodules"]
            .iter()
            .any(|metadata| name.eq_ignore_ascii_case(metadata));
    let hard_links = if allowed_git.is_some() && !git_metadata {
        HardLinks::UnlinkOnly
    } else {
        HardLinks::Reject
    };
    check_file_boundary(path, &meta, base, hard_links)?;
    if meta.is_dir() {
        for entry in fs::read_dir(path).map_err(|error| fs_error("list", path, error))? {
            let entry = entry.map_err(|error| fs_error("list", path, error))?;
            check_tree(&entry.path(), base, allowed_git)?;
        }
    } else if !meta.is_file() {
        return Err(unsafe_path(path));
    }
    Ok(())
}

#[cfg(unix)]
fn check_file_boundary(
    path: &Path,
    meta: &Metadata,
    base: &Metadata,
    hard_links: HardLinks,
) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;

    if meta.dev() != base.dev()
        || meta.uid() != base.uid()
        || (hard_links == HardLinks::Reject && meta.is_file() && meta.nlink() != 1)
    {
        return Err(unsafe_path(path));
    }
    Ok(())
}

#[cfg(windows)]
fn check_file_boundary(
    path: &Path,
    meta: &Metadata,
    _base: &Metadata,
    hard_links: HardLinks,
) -> Result<(), String> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_READONLY,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
    };

    if !meta.is_file() {
        return Ok(());
    }
    let file = fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|error| fs_error("inspect file links at", path, error))?;
    let mut information = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `file` owns the live handle and `information` is a valid out-pointer.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut information) } == 0 {
        return Err(fs_error(
            "inspect file links at",
            path,
            io::Error::last_os_error(),
        ));
    }
    // Removing a read-only link may clear a file attribute shared with its other names.
    let must_be_single_link = hard_links == HardLinks::Reject
        || information.dwFileAttributes & FILE_ATTRIBUTE_READONLY != 0;
    if (must_be_single_link && information.nNumberOfLinks != 1)
        || information.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
    {
        return Err(unsafe_path(path));
    }
    Ok(())
}

#[cfg(not(any(unix, windows)))]
fn check_file_boundary(
    _path: &Path,
    _meta: &Metadata,
    _base: &Metadata,
    _hard_links: HardLinks,
) -> Result<(), String> {
    Ok(())
}

fn metadata(path: &Path) -> Result<Option<Metadata>, String> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(fs_error("inspect", path, error)),
    }
}

fn ordinary(path: &Path, directory: bool) -> Result<bool, String> {
    let Some(meta) = metadata(path)? else {
        return Ok(false);
    };
    if linked(&meta)
        || !(if directory {
            meta.is_dir()
        } else {
            meta.is_file()
        })
    {
        return Err(unsafe_path(path));
    }
    Ok(true)
}

fn linked(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

#[cfg(unix)]
fn sync_dir(path: &Path) -> Result<(), String> {
    File::open(path)
        .and_then(|directory| directory.sync_all())
        .map_err(|error| fs_error("sync", path, error))
}

#[cfg(not(unix))]
fn sync_dir(_path: &Path) -> Result<(), String> {
    Ok(())
}

fn fs_error(action: &str, path: &Path, error: io::Error) -> String {
    format!("cannot {action} {}: {error}", path.display())
}

fn unsafe_path(path: &Path) -> String {
    format!(
        "cannot confirm a safe MCAO-owned path at {}; inspect it before retrying",
        path.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use orchestrator_private_fs::{create_private_dir, DataDirectoryLock};

    fn fixture() -> (tempfile::TempDir, PathBuf) {
        let base = tempfile::tempdir().unwrap();
        let root = base.path().canonicalize().unwrap().join("agent-orch");
        create_private_dir(&root).unwrap();
        (base, root)
    }

    fn reset(root: &Path) -> Result<Option<PathBuf>, String> {
        super::run([OsString::from("--data-dir"), root.as_os_str().to_owned()].into_iter())
    }

    #[test]
    fn an_active_daemon_blocks_offline_reset() {
        let (_base, root) = fixture();
        let _owner = DataDirectoryLock::acquire(&root).unwrap();
        let log = root.join("daemon.log");
        fs::write(&log, "old log").unwrap();
        assert!(reset(&root).unwrap_err().contains("quit MCAO"));
        assert_eq!(fs::read_to_string(log).unwrap(), "old log");
    }

    #[test]
    fn reset_preserves_unrelated_files_and_publishes_a_sibling_audit_archive() {
        let (_base, root) = fixture();
        drop(SqliteStore::open_with_first_run_defaults(&root.join(STORE)).unwrap());
        fs::write(root.join("daemon.log"), "old log").unwrap();
        fs::write(root.join("unrelated.txt"), "leave this alone").unwrap();
        let cache = root.join("usage-local").join("cache");
        fs::create_dir_all(&cache).unwrap();
        fs::write(cache.join("cache.json"), "old cache").unwrap();
        let provider_data = root.join("usage-local").join("provider-data");
        fs::write(&provider_data, "provider-owned").unwrap();
        let archive = reset(&root).unwrap().unwrap();
        assert!(archive.is_file() && !archive.starts_with(&root));
        assert!(is_owner_only(&archive).unwrap());
        assert!(!root.join(STORE).exists());
        assert!(!root.join("daemon.log").exists());
        assert!(!cache.exists());
        assert_eq!(fs::read_to_string(provider_data).unwrap(), "provider-owned");
        assert_eq!(
            fs::read_to_string(root.join("unrelated.txt")).unwrap(),
            "leave this alone"
        );
        assert!(Uuid::parse_str(fs::read_to_string(root.join(COMPLETED)).unwrap().trim()).is_ok());
    }

    #[test]
    fn reset_removes_only_work_class_files_with_the_writer_names() {
        let (_base, root) = fixture();
        drop(SqliteStore::open_with_first_run_defaults(&root.join(STORE)).unwrap());
        let stages = [
            "work-classes.json",
            "work-classes.json.42fa62b6-2122-4991-abc0-31f2375eee75.tmp",
            "work-classes.json.8c02f5f7-0d9a-483b-bfda-5f67582701e4.tmp",
        ];
        let nearby = [
            "work-classes.json.not-a-uuid.tmp",
            "work-classes.json.42fa62b621224991abc031f2375eee75.tmp",
            "work-classes.json.A2FA62B6-2122-4991-ABC0-31F2375EEE75.tmp",
            "work-classes.json.42fa62b6-2122-1991-abc0-31f2375eee75.tmp",
            "work-classes.json.42fa62b6-2122-4991-0bc0-31f2375eee75.tmp",
            "work-classes.json.42fa62b6-2122-4991-abc0-31f2375eee75.tmp.bak",
        ];
        for name in stages.into_iter().chain(nearby) {
            fs::write(root.join(name), "contents").unwrap();
        }

        assert!(reset(&root).unwrap().unwrap().is_file());
        assert!(stages.into_iter().all(|name| !root.join(name).exists()));
        for name in nearby {
            assert_eq!(fs::read_to_string(root.join(name)).unwrap(), "contents");
        }
    }

    #[test]
    fn a_linked_work_class_stage_blocks_reset_before_removing_data() {
        let (base, root) = fixture();
        drop(SqliteStore::open_with_first_run_defaults(&root.join(STORE)).unwrap());
        let external = base.path().join("outside");
        fs::write(&external, "keep").unwrap();
        let stage = root.join(format!("work-classes.json.{}.tmp", Uuid::new_v4()));
        fs::hard_link(&external, &stage).unwrap();

        assert!(reset(&root).unwrap_err().contains("safe MCAO-owned path"));
        assert_eq!(fs::read_to_string(&external).unwrap(), "keep");
        assert!(stage.is_file());
        assert!(root.join(STORE).is_file());
        assert!(!root.join(FACTORY_RESET_PENDING).exists());
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn reset_keeps_terminal_task_recovery_records_without_proof_the_tree_exited() {
        use std::os::unix::process::CommandExt;
        use std::process::{Command, Stdio};

        use orchestrator_runtime::process_tree::RunMarker;
        use orchestrator_runtime::reconcile::capture_exact_process_identity;
        use orchestrator_store::CancellationOwner;

        let mut child = Command::new("/bin/cat")
            .stdin(Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        let identity = capture_exact_process_identity(child.id()).unwrap();
        assert!(child.wait().unwrap().success());
        let marker = RunMarker::new_unique();

        for (owner_identity, session_marker, blocker) in [
            (Some(identity), Some(marker.as_str()), Some("agent process")),
            (None, None, Some("unconfirmed CLI owner")),
            (Some(identity), None, None),
        ] {
            let (base, root) = fixture();
            let store = SqliteStore::open_with_first_run_defaults(&root.join(STORE)).unwrap();
            fixture_sql(
                &root,
                "INSERT INTO projects (id, root_path, settings) VALUES ('p1', '/work/p1', '{}');
                 INSERT INTO tasks (id, project_id, state, contract_json, version)
                 VALUES ('t1', 'p1', '\"Running\"', '{}', 1);
                 INSERT INTO attempts (task_id, id, attempt_number, state)
                 VALUES ('t1', 'a1', 1, '\"Running\"');
                 INSERT INTO sessions (task_id, id, attempt_id, adapter, state)
                 VALUES ('t1', 's1', 'a1', 'codex', '\"Running\"');",
            );
            let mut owner = CancellationOwner::new(
                "t1".into(),
                "a1".into(),
                "s1".into(),
                Uuid::new_v4().simple().to_string(),
            )
            .unwrap();
            if let Some(identity) = owner_identity {
                owner = owner.with_exact_process_identity(identity);
            }
            store.register_cancellation_owner(&owner).unwrap();
            store
                .record_session_identity_with_marker("t1", "s1", &identity.identity, session_marker)
                .unwrap();
            fixture_sql(
                &root,
                "UPDATE tasks SET state = '\"Failed\"' WHERE id = 't1';
                 UPDATE attempts SET state = '\"Failed\"' WHERE id = 'a1';
                 UPDATE sessions SET state = '\"Exited\"' WHERE id = 's1';",
            );
            drop(store);

            if let Some(blocker) = blocker {
                assert!(reset(&root).unwrap_err().contains(blocker));
                assert!(root.join(STORE).is_file());
                assert!(!root.join(FACTORY_RESET_PENDING).exists());
                assert_eq!(fs::read_dir(base.path()).unwrap().count(), 1);
                let store = SqliteStore::new(&root.join(STORE)).unwrap();
                assert!(store.open_cancellation_owners().unwrap() == [owner]);
                assert_eq!(
                    store.session_process("t1", "s1").unwrap(),
                    Some((identity.identity, session_marker.map(str::to_owned))),
                );
            } else {
                assert!(reset(&root).unwrap().unwrap().is_file());
                assert!(!root.join(STORE).exists());
            }
        }
    }

    fn fixture_sql(root: &Path, sql: &'static str) {
        use sqlx::sqlite::SqliteConnectOptions;
        use sqlx::{ConnectOptions, Connection};

        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let mut connection = SqliteConnectOptions::new()
                    .filename(root.join(STORE))
                    .connect()
                    .await
                    .unwrap();
                sqlx::raw_sql(sql).execute(&mut connection).await.unwrap();
                connection.close().await.unwrap();
            });
    }

    #[test]
    fn a_running_task_refuses_reset_without_publishing_an_archive_or_removing_data() {
        let (base, root) = fixture();
        drop(SqliteStore::open_with_first_run_defaults(&root.join(STORE)).unwrap());
        fixture_sql(
            &root,
            "INSERT INTO projects (id, root_path, settings) VALUES ('p1', '/work/p1', '{}');
             INSERT INTO tasks (id, project_id, state, contract_json, version)
             VALUES ('t1', 'p1', '\"Running\"', '{}', 1);",
        );
        assert!(reset(&root).unwrap_err().contains("Running or Verifying"));
        assert!(root.join(STORE).is_file());
        assert!(!root.join(FACTORY_RESET_PENDING).exists());
        assert_eq!(fs::read_dir(base.path()).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn reset_preserves_a_live_conversation_agent_and_its_registry() {
        use orchestrator_runtime::reconcile::capture_process_identity;

        let (base, root) = fixture();
        drop(SqliteStore::open_with_first_run_defaults(&root.join(STORE)).unwrap());
        let agents = root.join("conversation-agents");
        fs::create_dir(&agents).unwrap();
        let record = agents.join(format!("{}.json", std::process::id()));
        let identity = capture_process_identity(std::process::id()).unwrap();
        let contents = serde_json::to_vec(&identity).unwrap();
        fs::write(&record, &contents).unwrap();

        assert!(reset(&root).unwrap_err().contains("conversation agent"));
        assert_eq!(fs::read(record).unwrap(), contents);
        assert!(root.join(STORE).is_file());
        assert!(!root.join(FACTORY_RESET_PENDING).exists());
        assert_eq!(fs::read_dir(base.path()).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn reset_preserves_an_unreadable_conversation_identity() {
        let (_base, root) = fixture();
        drop(SqliteStore::open_with_first_run_defaults(&root.join(STORE)).unwrap());
        let agents = root.join("conversation-agents");
        fs::create_dir(&agents).unwrap();
        let record = agents.join("123.json");
        fs::write(&record, b"partial write").unwrap();

        assert!(reset(&root).unwrap_err().contains("conversation agent"));
        assert_eq!(fs::read(record).unwrap(), b"partial write");
        assert!(root.join(STORE).is_file());
        assert!(!root.join(FACTORY_RESET_PENDING).exists());
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn reset_requires_reconciliation_for_a_marked_record_even_after_its_leader_exits() {
        use std::os::unix::process::CommandExt;
        use std::process::Command;

        use orchestrator_runtime::process_tree::RunMarker;
        use orchestrator_runtime::reconcile::capture_process_identity;

        let (_base, root) = fixture();
        drop(SqliteStore::open_with_first_run_defaults(&root.join(STORE)).unwrap());
        let mut command = Command::new("/bin/sleep");
        command.arg("60").process_group(0);
        let mut child = command.spawn().unwrap();
        let identity = capture_process_identity(child.id());
        child.kill().unwrap();
        child.wait().unwrap();

        let identity = identity.unwrap();
        let agents = root.join("conversation-agents");
        fs::create_dir(&agents).unwrap();
        let record = agents.join(format!("{}.json", identity.pid));
        let current = serde_json::json!({
            "identity": identity,
            "run_marker": RunMarker::new_unique().as_str(),
        });
        let contents = serde_json::to_vec(&current).unwrap();
        fs::write(&record, &contents).unwrap();

        assert!(reset(&root).unwrap_err().contains("conversation agent"));
        assert_eq!(fs::read(&record).unwrap(), contents);
        assert!(root.join(STORE).is_file());
        assert!(!root.join(FACTORY_RESET_PENDING).exists());

        fs::write(&record, serde_json::to_vec(&identity).unwrap()).unwrap();
        assert!(reset(&root).unwrap().unwrap().is_file());
        assert!(!record.exists());
    }

    #[test]
    fn known_treehouse_state_is_removed_only_from_the_confirmed_app_pool() {
        let (base, root) = fixture();
        drop(SqliteStore::open_with_first_run_defaults(&root.join(STORE)).unwrap());
        let repo_pool = root.join(WORKTREES).join(POOL).join("repo-12ab34");
        fs::create_dir_all(repo_pool.join("1")).unwrap();
        for name in POOL_STATE {
            fs::write(repo_pool.join(name), "old state").unwrap();
        }
        let unknown = repo_pool.join("not-a-treehouse-state-file");
        fs::write(&unknown, "unrelated").unwrap();
        let outside = base.path().join("treehouse-state.json");
        fs::write(&outside, "manual pool").unwrap();
        let archive = reset(&root).unwrap().unwrap();
        assert!(archive.is_file());
        assert!(POOL_STATE.iter().all(|name| !repo_pool.join(name).exists()));
        assert!(!repo_pool.join("1").exists());
        assert_eq!(fs::read_to_string(unknown).unwrap(), "unrelated");
        assert_eq!(fs::read_to_string(outside).unwrap(), "manual pool");
    }

    #[test]
    fn treehouse_keeps_a_leased_slot_and_removes_it_after_return() {
        use orchestrator_git::{
            create_task_worktree, release_task_worktree, BranchPrefix, Released,
        };

        let (base, root) = fixture();
        drop(SqliteStore::open_with_first_run_defaults(&root.join(STORE)).unwrap());
        let repo = base.path().canonicalize().unwrap().join("repo");
        fs::create_dir(&repo).unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &[
                "-c",
                "user.name=Tester",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "initial",
            ],
        ] {
            let status = orchestrator_git::slot_git_command(&repo)
                .args(args)
                .status()
                .unwrap();
            assert!(status.success());
        }
        let repository = Repository::new(&repo).unwrap();
        let treehouse = Treehouse::new(crate::executor::test_treehouse_program(), &root).unwrap();
        let worktrees = root.join(WORKTREES);
        fs::create_dir(&worktrees).unwrap();
        let worktrees = worktrees.canonicalize().unwrap();
        let slot = create_task_worktree(
            &repository,
            "reset-fixture",
            "HEAD",
            &worktrees,
            &BranchPrefix::default(),
            &treehouse,
            "reset-fixture-owner",
        )
        .unwrap();
        let slot_path = slot.path().canonicalize().unwrap();
        assert!(
            slot_path.starts_with(worktrees.join(POOL)),
            "Treehouse leased {} outside {}",
            slot_path.display(),
            worktrees.display(),
        );
        assert_eq!(disk_pool(&root).unwrap().slots, BTreeSet::from([slot_path]));
        assert!(reset(&root)
            .unwrap_err()
            .contains("idle, unleased and clean"));
        assert!(slot.path().is_dir() && root.join(STORE).is_file());
        assert_eq!(
            release_task_worktree(&treehouse, &worktrees, slot.path(), "reset-fixture-owner")
                .unwrap(),
            Released::Returned,
        );
        let exclude = repo.join(".git/info/exclude");
        fs::create_dir_all(exclude.parent().unwrap()).unwrap();
        fs::write(exclude, "/target/\n").unwrap();
        let external_artifact = base.path().join("cache-object");
        fs::write(&external_artifact, "cached build output").unwrap();
        let target = slot.path().join("target");
        fs::create_dir(&target).unwrap();
        fs::hard_link(&external_artifact, target.join("output")).unwrap();

        let archive = reset(&root).unwrap().unwrap();
        assert!(archive.is_file());
        assert!(!slot.path().exists());
        assert_eq!(
            fs::read_to_string(external_artifact).unwrap(),
            "cached build output"
        );
        assert!(repo.join(".git").is_dir());
    }

    #[test]
    fn a_hard_linked_git_pointer_blocks_pool_cleanup() {
        let (base, root) = fixture();
        drop(SqliteStore::open_with_first_run_defaults(&root.join(STORE)).unwrap());
        let slot = root.join(WORKTREES).join(POOL).join("repo-12ab34/1/repo");
        fs::create_dir_all(&slot).unwrap();
        let external = base.path().join("git-pointer");
        fs::write(&external, "gitdir: outside").unwrap();
        let pointer = slot.join(".git");
        fs::hard_link(&external, &pointer).unwrap();

        let error = reset(&root).unwrap_err();
        assert!(error.contains("safe MCAO-owned path") && error.contains(".git"));
        assert_eq!(fs::read_to_string(external).unwrap(), "gitdir: outside");
        assert!(pointer.is_file());
        assert!(root.join(STORE).is_file());
        assert!(!root.join(FACTORY_RESET_PENDING).exists());
    }

    #[test]
    fn a_checkout_outside_the_managed_pool_layout_blocks_all_cleanup() {
        let (_base, root) = fixture();
        drop(SqliteStore::open_with_first_run_defaults(&root.join(STORE)).unwrap());
        let unknown = root.join(WORKTREES).join("a-checkout");
        fs::create_dir_all(&unknown).unwrap();
        fs::write(unknown.join(".git"), "gitdir: outside").unwrap();
        assert!(reset(&root).unwrap_err().contains("a-checkout"));
        assert!(root.join(STORE).is_file());
        assert!(unknown.join(".git").is_file());
        assert!(!root.join(FACTORY_RESET_PENDING).exists());
    }

    fn interrupted_reset(root: &Path, store: &SqliteStore, extra_paths: &[&str]) -> PathBuf {
        let archive = root.parent().unwrap().join("mcao-audit-reset-test");
        create_private_dir(&archive).unwrap();
        let archive_path = archive.join(ARCHIVE_FILE);
        store.archive_for_factory_reset(&archive_path).unwrap();
        let pending = PendingReset {
            id: Uuid::new_v4().to_string(),
            archive: Some(PublishedArchive {
                directory: "mcao-audit-reset-test".into(),
                sha256: archive_digest(&archive_path).unwrap(),
                store_epoch: store.store_epoch().unwrap(),
            }),
            paths: [STORE, "daemon.log.1"]
                .into_iter()
                .chain(extra_paths.iter().copied())
                .map(str::to_owned)
                .collect(),
            pool: PoolLayout::default(),
        };
        write_marker(
            root,
            FACTORY_RESET_PENDING,
            &serde_json::to_vec(&pending).unwrap(),
        )
        .unwrap();
        archive_path
    }

    #[test]
    fn startup_refuses_a_replacement_store_but_can_resume_after_the_old_store_is_gone() {
        let (_base, root) = fixture();
        let path = root.join(STORE);
        let original = SqliteStore::open_with_first_run_defaults(&path).unwrap();
        let _lock = DataDirectoryLock::acquire(&root).unwrap();
        let archive = interrupted_reset(&root, &original, &[]);
        drop(original);
        fs::remove_file(&path).unwrap();
        let replacement = SqliteStore::open_with_first_run_defaults(&path).unwrap();
        let replacement_epoch = replacement.store_epoch().unwrap();
        drop(replacement);
        fs::write(root.join("daemon.log.1"), "old log").unwrap();
        let error = resume_if_pending(&root).unwrap_err();
        assert!(error.contains("a different MCAO store"));
        assert_eq!(
            SqliteStore::new(&path).unwrap().store_epoch().unwrap(),
            replacement_epoch
        );
        assert_eq!(
            fs::read_to_string(root.join("daemon.log.1")).unwrap(),
            "old log"
        );
        assert!(root.join(FACTORY_RESET_PENDING).is_file());

        let moved = root.join("replacement.sqlite");
        fs::rename(&path, &moved).unwrap();
        resume_if_pending(&root).unwrap();
        assert!(moved.is_file());
        assert!(archive.is_file());
        assert!(!root.join("daemon.log.1").exists());
        assert!(!root.join(FACTORY_RESET_PENDING).exists());
    }

    #[test]
    fn startup_recovers_only_paths_confirmed_before_archive_publication() {
        let (_base, root) = fixture();
        let store = SqliteStore::open_with_first_run_defaults(&root.join(STORE)).unwrap();
        let old_stage = format!("work-classes.json.{}.tmp", Uuid::new_v4());
        fs::write(root.join(&old_stage), "old settings").unwrap();
        let archive_path = interrupted_reset(&root, &store, &[&old_stage]);
        let archive = archive_path.parent().unwrap();
        drop(store);
        let new_stage = root.join(format!("work-classes.json.{}.tmp", Uuid::new_v4()));
        fs::write(&new_stage, "new settings").unwrap();
        fs::write(root.join("daemon.log"), "new launch log").unwrap();
        fs::write(root.join("daemon.log.1"), "old log").unwrap();
        let _lock = DataDirectoryLock::acquire(&root).unwrap();
        let moved = archive.join("moved.sqlite");
        fs::rename(&archive_path, &moved).unwrap();
        assert!(resume_if_pending(&root)
            .unwrap_err()
            .contains("restore the original"));
        assert!(root.join(STORE).is_file());
        assert!(root.join(FACTORY_RESET_PENDING).is_file());
        fs::rename(moved, &archive_path).unwrap();
        resume_if_pending(&root).unwrap();
        assert!(archive.join(ARCHIVE_FILE).is_file());
        assert!(!root.join(STORE).exists());
        assert!(!root.join(FACTORY_RESET_PENDING).exists());
        assert!(!root.join("daemon.log.1").exists());
        assert!(!root.join(old_stage).exists());
        assert_eq!(fs::read_to_string(new_stage).unwrap(), "new settings");
        assert_eq!(
            fs::read_to_string(root.join("daemon.log")).unwrap(),
            "new launch log"
        );
    }

    #[test]
    fn startup_rejects_a_work_class_lookalike_in_the_pending_marker() {
        let (_base, root) = fixture();
        let store = SqliteStore::open_with_first_run_defaults(&root.join(STORE)).unwrap();
        let lookalike = format!("work-classes.json.{}.tmp.bak", Uuid::new_v4());
        let unrelated = root.join(&lookalike);
        fs::write(&unrelated, "keep").unwrap();
        interrupted_reset(&root, &store, &[&lookalike]);
        drop(store);
        let _lock = DataDirectoryLock::acquire(&root).unwrap();

        assert!(resume_if_pending(&root)
            .unwrap_err()
            .contains("unexpected path"));
        assert_eq!(fs::read_to_string(unrelated).unwrap(), "keep");
        assert!(root.join(STORE).is_file());
        assert!(root.join(FACTORY_RESET_PENDING).is_file());
    }

    #[cfg(windows)]
    #[test]
    fn external_hard_link_at_treehouse_config_blocks_reset() {
        let (base, root) = fixture();
        let external = base.path().join("external.toml");
        fs::write(&external, "leave this alone").unwrap();
        let config_dir = root
            .join("treehouse-home")
            .join(".config")
            .join("treehouse");
        fs::create_dir_all(&config_dir).unwrap();
        let config = config_dir.join("config.toml");
        fs::hard_link(&external, &config).unwrap();
        drop(SqliteStore::open_with_first_run_defaults(&root.join(STORE)).unwrap());

        assert!(reset(&root).unwrap_err().contains("safe MCAO-owned path"));
        assert_eq!(fs::read_to_string(&external).unwrap(), "leave this alone");
        assert_eq!(fs::read_to_string(config).unwrap(), "leave this alone");
        assert!(root.join(STORE).is_file());
        assert!(!root.join(FACTORY_RESET_PENDING).exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_in_owned_state_blocks_reset_before_removal() {
        let (base, root) = fixture();
        let external = base.path().join("outside");
        fs::write(&external, "keep").unwrap();
        let scratch = root.join("conversation-scratch");
        fs::create_dir(&scratch).unwrap();
        std::os::unix::fs::symlink(&external, scratch.join("link")).unwrap();
        assert!(reset(&root).unwrap_err().contains("safe MCAO-owned path"));
        assert_eq!(fs::read_to_string(&external).unwrap(), "keep");
        assert!(fs::symlink_metadata(scratch.join("link"))
            .unwrap()
            .file_type()
            .is_symlink());
    }
}
