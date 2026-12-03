//! Staging, installing and removing skills (DPES-940). A staged copy lives in the daemon's data
//! folder until it is installed, discarded or expires. An install copies the folder under a hidden
//! name inside the target root and renames it into place, so a reader never sees half a copy.
//! Nothing else is written into a root, and an uninstall removes exactly the folder an install
//! wrote.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use orchestrator_store::{SkillAuditRow, SqliteStore};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::skill_validate::{self, SkillCheck};

/// How long a staged copy waits for its install.
pub(crate) const STAGE_TTL_MS: i64 = 30 * 60 * 1000;
const MAX_FILES: usize = 500;
const MAX_BYTES: u64 = 5 * 1024 * 1024;
/// Staged text is returned in the review only up to this size.
const MAX_TEXT_BYTES: u64 = 64 * 1024;
const STAGES_DIR: &str = "skill-stages";
const GIT_FETCH_TIMEOUT: Duration = Duration::from_secs(120);
const GIT_TIMEOUT: Duration = Duration::from_secs(30);

/// Why a stage or an install did not happen. The caller maps each to an RPC error.
#[derive(Debug)]
pub(crate) enum SkillError {
    /// The request cannot be done as asked. The message says what to change.
    Refused(String),
    /// No stage, or no installed skill, has this id or name.
    NotFound,
    /// The name is already installed in a target, and overwrite was not asked for.
    Conflict,
    /// A failure of this machine, named by the step that failed.
    Internal(String),
}

fn internal(step: &str, error: impl std::fmt::Display) -> SkillError {
    SkillError::Internal(format!("{step} failed: {error}"))
}

fn refused(message: &str) -> SkillError {
    SkillError::Refused(message.to_owned())
}

/// One file of a staged skill, as the review shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StagedFile {
    /// The path inside the skill folder, with `/` separators.
    pub(crate) path: String,
    pub(crate) bytes: u64,
    pub(crate) executable: bool,
    /// The text of a UTF-8 file up to 64 KiB, else `None`.
    pub(crate) text: Option<String>,
}

/// What a stage keeps on disk, and so what an install reads back. The source is recorded without
/// any credential in its URL.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct StageRecord {
    pub(crate) id: String,
    /// The folder's name, which the skill installs under.
    pub(crate) name: String,
    pub(crate) source_kind: String,
    pub(crate) source: String,
    pub(crate) commit: Option<String>,
    pub(crate) digest: String,
    /// The target root ids the stage was made for.
    pub(crate) targets: Vec<String>,
    pub(crate) created_at_ms: i64,
    pub(crate) expires_at_ms: i64,
}

/// A target that already holds the name: its root id and the folder an install would replace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Conflict {
    pub(crate) root_id: String,
    pub(crate) path: PathBuf,
}

/// A new stage: its record, its files, its verdict, and the names it would replace.
pub(crate) struct Staged {
    pub(crate) record: StageRecord,
    pub(crate) files: Vec<StagedFile>,
    pub(crate) check: SkillCheck,
    pub(crate) conflicts: Vec<Conflict>,
}

/// A staged skill read back for an install.
pub(crate) struct OpenStage {
    pub(crate) record: StageRecord,
    stage_dir: PathBuf,
}

/// A skill folder an install wrote into a target root.
pub(crate) struct Installed {
    pub(crate) root_id: String,
    pub(crate) path: PathBuf,
    pub(crate) replaced: bool,
}

/// A skill folder an uninstall removed from a target root.
pub(crate) struct Removed {
    pub(crate) root_id: String,
    pub(crate) path: PathBuf,
}

/// Stages a folder: its files are copied into the data folder, checked against the limits and the
/// symlink rule, hashed, and validated. `targets` are the install roots with their paths.
pub(crate) fn stage_folder(
    data_dir: &Path,
    source: &Path,
    targets: &[(String, PathBuf)],
    now_ms: i64,
) -> Result<Staged, SkillError> {
    let meta = fs::symlink_metadata(source).map_err(|_| refused("The folder does not exist."))?;
    if meta.file_type().is_symlink() {
        return Err(refused(
            "The folder is a symbolic link. Give the folder itself.",
        ));
    }
    if !meta.is_dir() {
        return Err(refused("The source is not a folder."));
    }
    let name = folder_name(source)
        .ok_or_else(|| refused("The folder's name cannot name an installed skill."))?;
    let mut found = Vec::new();
    collect(source, &mut found, "")?;
    let (stage_id, stage_dir) = new_stage(data_dir)?;
    let result = copy_and_finish(
        &stage_id, &stage_dir, &name, source, &found, targets, now_ms,
    );
    if result.is_err() {
        abandon(&stage_dir);
    }
    result
}

fn copy_and_finish(
    stage_id: &str,
    stage_dir: &Path,
    name: &str,
    source: &Path,
    found: &[(String, PathBuf, u64)],
    targets: &[(String, PathBuf)],
    now_ms: i64,
) -> Result<Staged, SkillError> {
    let tree = stage_dir.join("tree").join(name);
    copy_files(&tree, found)?;
    // The record names the folder the person chose. The staged copy is deleted once installed.
    let recorded = Recorded {
        kind: "folder",
        source: source.display().to_string(),
        commit: None,
    };
    finish(stage_id, stage_dir, name, recorded, targets, now_ms)
}

/// Stages a git source. The ref resolves to a full commit SHA, which is recorded. The files are read
/// from the object store with `cat-file`, so no checkout runs and no filter or hook does.
pub(crate) fn stage_git(
    data_dir: &Path,
    url: &str,
    reference: Option<&str>,
    subpath: Option<&str>,
    targets: &[(String, PathBuf)],
    now_ms: i64,
) -> Result<Staged, SkillError> {
    check_url(url)?;
    if let Some(reference) = reference {
        check_ref(reference)?;
    }
    let subpath = normalize_subpath(subpath)?;
    let name = match subpath.rsplit('/').next().filter(|part| !part.is_empty()) {
        Some(last) => last.to_owned(),
        None => repository_name(url)
            .ok_or_else(|| refused("The git source's name cannot name an installed skill."))?,
    };
    let (stage_id, stage_dir) = new_stage(data_dir)?;
    let result = fetch_and_finish(
        &stage_id,
        &stage_dir,
        (url, reference),
        (subpath.as_str(), name.as_str()),
        targets,
        now_ms,
    );
    if result.is_err() {
        abandon(&stage_dir);
    }
    result
}

fn fetch_and_finish(
    stage_id: &str,
    stage_dir: &Path,
    (url, reference): (&str, Option<&str>),
    (subpath, name): (&str, &str),
    targets: &[(String, PathBuf)],
    now_ms: i64,
) -> Result<Staged, SkillError> {
    let bare = stage_dir.join("repo.git");
    run_git(
        None,
        &["init", "--bare", "--quiet", &path_arg(&bare)],
        None,
        GIT_TIMEOUT,
    )?;
    run_git(
        Some(&bare),
        &[
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-recurse-submodules",
            "--depth",
            "1",
            "--",
            url,
            reference.unwrap_or("HEAD"),
        ],
        None,
        GIT_FETCH_TIMEOUT,
    )?;
    let commit = text(&run_git(
        Some(&bare),
        &["rev-parse", "--verify", "--quiet", "FETCH_HEAD^{commit}"],
        None,
        GIT_TIMEOUT,
    )?);
    if !is_commit_sha(&commit) {
        return Err(refused("git did not resolve the ref to a commit."));
    }
    let entries = git_entries(&bare, &commit, subpath)?;
    let mut input = Vec::new();
    for entry in &entries {
        input.extend_from_slice(entry.object.as_bytes());
        input.push(b'\n');
    }
    let blobs = run_git(
        Some(&bare),
        &["cat-file", "--batch"],
        Some(&input),
        GIT_TIMEOUT,
    )?;
    let tree = stage_dir.join("tree").join(name);
    write_blobs(&tree, &entries, &blobs)?;
    fs::remove_dir_all(&bare).map_err(|error| internal("remove the git store", error))?;
    let source = Recorded {
        kind: "git",
        source: redact(url),
        commit: Some(commit),
    };
    finish(stage_id, stage_dir, name, source, targets, now_ms)
}

/// The staged skill `stage_id`, when it exists and has not expired. An expired stage is removed.
pub(crate) fn open_stage(
    data_dir: &Path,
    stage_id: &str,
    now_ms: i64,
) -> Result<OpenStage, SkillError> {
    if !is_stage_id(stage_id) {
        return Err(SkillError::NotFound);
    }
    let stage_dir = data_dir.join(STAGES_DIR).join(stage_id);
    let record = read_record(&stage_dir)?;
    if record.expires_at_ms <= now_ms {
        // A stale stage is only a folder, so a failed removal is left for the startup sweep.
        let _ = fs::remove_dir_all(&stage_dir);
        return Err(SkillError::NotFound);
    }
    Ok(OpenStage { record, stage_dir })
}

/// Installs a staged skill into each target, as `(root id, root path)`. Every conflict is found
/// before anything is written, so a refused install changes nothing. The install is all or nothing:
/// when a placement or the audit record fails, every target placed so far is put back as it was.
pub(crate) fn install(
    store: &SqliteStore,
    open: OpenStage,
    targets: &[(String, PathBuf)],
    overwrite: bool,
    now_ms: i64,
) -> Result<Vec<Installed>, SkillError> {
    let OpenStage { record, stage_dir } = open;
    let folder = stage_dir.join("tree").join(&record.name);
    if scan(&folder)?.digest != record.digest {
        return Err(refused(
            "The staged copy changed after it was checked. Stage the skill again.",
        ));
    }
    let check = skill_validate::check_skill_folder(&folder);
    if check.blocks_install() {
        return Err(SkillError::Refused(blocking_message(&check)));
    }
    let clash = targets
        .iter()
        .any(|(_, root)| fs::symlink_metadata(root.join(&record.name)).is_ok());
    if clash && !overwrite {
        return Err(SkillError::Conflict);
    }
    let mut placed: Vec<(&str, Placed)> = Vec::with_capacity(targets.len());
    for (root_id, root) in targets {
        match place(&folder, root, &record.name) {
            Ok(done) => placed.push((root_id.as_str(), done)),
            Err(error) => {
                undo(placed);
                return Err(error);
            }
        }
    }
    let rows: Vec<SkillAuditRow> = placed
        .iter()
        .map(|(root_id, done)| SkillAuditRow {
            sequence: 0,
            event: "install".to_owned(),
            name: record.name.clone(),
            root_id: (*root_id).to_owned(),
            path: done.path.display().to_string(),
            source_kind: record.source_kind.clone(),
            source: record.source.clone(),
            commit: record.commit.clone(),
            digest: record.digest.clone(),
            replaced: done.aside.is_some(),
            root_created: done.root_created,
            at_ms: now_ms,
        })
        .collect();
    if let Err(error) = store.append_skill_audits(&rows) {
        undo(placed);
        return Err(internal("the install record", error));
    }
    let installed = placed
        .into_iter()
        .map(|(root_id, done)| {
            let installed = Installed {
                root_id: root_id.to_owned(),
                path: done.path.clone(),
                replaced: done.aside.is_some(),
            };
            done.commit();
            installed
        })
        .collect();
    // The stage is used up. If this removal fails, the folder expires and the startup sweep removes it.
    let _ = fs::remove_dir_all(&stage_dir);
    Ok(installed)
}

/// Removes the skill folder `name` from one install-target root. Only a folder whose newest audit
/// row is an install is removed, and only at exactly `root/name`. The root itself is removed too
/// when that install created it and it is now empty.
pub(crate) fn uninstall(
    store: &SqliteStore,
    root_id: &str,
    root: &Path,
    name: &str,
    now_ms: i64,
) -> Result<Removed, SkillError> {
    if !is_folder_name(name) {
        return Err(refused("The skill name is not a folder name."));
    }
    let path = root.join(name);
    let latest = store
        .latest_skill_audit_for_path(&path.display().to_string())
        .map_err(|error| internal("read the install record", error))?
        .filter(|row| row.event == "install")
        .ok_or(SkillError::NotFound)?;
    let meta = fs::symlink_metadata(&path).map_err(|_| SkillError::NotFound)?;
    if !meta.is_dir() {
        return Err(SkillError::NotFound);
    }
    fs::remove_dir_all(&path).map_err(|error| internal("remove the skill folder", error))?;
    if latest.root_created && is_empty_dir(root) {
        fs::remove_dir(root).map_err(|error| internal("remove the empty root", error))?;
    }
    store
        .append_skill_audit(&SkillAuditRow {
            sequence: 0,
            event: "uninstall".to_owned(),
            name: name.to_owned(),
            root_id: root_id.to_owned(),
            path: path.display().to_string(),
            source_kind: latest.source_kind,
            source: latest.source,
            commit: latest.commit,
            digest: latest.digest,
            replaced: false,
            root_created: false,
            at_ms: now_ms,
        })
        .map_err(|error| internal("the uninstall record", error))?;
    Ok(Removed {
        root_id: root_id.to_owned(),
        path,
    })
}

/// Drops a stage and its folder.
pub(crate) fn discard(data_dir: &Path, stage_id: &str) -> Result<(), SkillError> {
    if !is_stage_id(stage_id) {
        return Err(SkillError::NotFound);
    }
    let stage_dir = data_dir.join(STAGES_DIR).join(stage_id);
    if fs::symlink_metadata(&stage_dir).is_err() {
        return Err(SkillError::NotFound);
    }
    fs::remove_dir_all(&stage_dir).map_err(|error| internal("discard the stage", error))
}

/// Removes every stage whose time is up, or whose record cannot be read. Run at daemon start.
pub(crate) fn sweep_stale(data_dir: &Path, now_ms: i64) -> Result<(), SkillError> {
    let Ok(entries) = fs::read_dir(data_dir.join(STAGES_DIR)) else {
        return Ok(());
    };
    for entry in entries {
        let stage_dir = entry
            .map_err(|error| internal("list the stages", error))?
            .path();
        let stale = match read_record(&stage_dir) {
            Ok(record) => record.expires_at_ms <= now_ms,
            Err(_) => true,
        };
        if stale {
            fs::remove_dir_all(&stage_dir).map_err(|error| internal("remove a stage", error))?;
        }
    }
    Ok(())
}

/// Whether `name` can be an installed skill's folder name.
pub(crate) fn is_folder_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && !name.contains(['/', '\\', '\0'])
        && name.len() <= 255
}

/// Where a stage's files came from, as the install record keeps it.
struct Recorded {
    kind: &'static str,
    source: String,
    commit: Option<String>,
}

/// Reads the staged tree, validates it, and writes the stage record. A conflict is a target that
/// already holds the name.
fn finish(
    stage_id: &str,
    stage_dir: &Path,
    name: &str,
    source: Recorded,
    targets: &[(String, PathBuf)],
    now_ms: i64,
) -> Result<Staged, SkillError> {
    let folder = stage_dir.join("tree").join(name);
    let tree = scan(&folder)?;
    let check = skill_validate::check_skill_folder(&folder);
    let conflicts = targets
        .iter()
        .filter_map(|(root_id, root)| {
            let path = root.join(name);
            fs::symlink_metadata(&path).is_ok().then(|| Conflict {
                root_id: root_id.clone(),
                path,
            })
        })
        .collect();
    let record = StageRecord {
        id: stage_id.to_owned(),
        name: name.to_owned(),
        source_kind: source.kind.to_owned(),
        source: source.source,
        commit: source.commit,
        digest: tree.digest,
        targets: targets.iter().map(|(root_id, _)| root_id.clone()).collect(),
        created_at_ms: now_ms,
        expires_at_ms: now_ms.saturating_add(STAGE_TTL_MS),
    };
    let bytes = serde_json::to_vec(&record).map_err(|error| internal("the stage record", error))?;
    fs::write(stage_dir.join("stage.json"), bytes)
        .map_err(|error| internal("the stage record", error))?;
    Ok(Staged {
        record,
        files: tree.files,
        check,
        conflicts,
    })
}

/// A folder's files, and the digest over them.
struct Tree {
    files: Vec<StagedFile>,
    digest: String,
}

/// Reads the files of the folder `folder`, refusing a link or a special file and a tree over the
/// limits. The digest covers the relative paths in sorted order, each executable bit and each
/// file's bytes, so an install can prove the copy is the one that was checked.
fn scan(folder: &Path) -> Result<Tree, SkillError> {
    let mut found = Vec::new();
    collect(folder, &mut found, "")?;
    found.sort_by(|left, right| left.0.cmp(&right.0));
    let mut hasher = Sha256::new();
    let mut files = Vec::with_capacity(found.len());
    for (relative, absolute, _) in &found {
        let content = fs::read(absolute).map_err(|error| internal("read a staged file", error))?;
        let executable = is_executable(absolute);
        hasher.update((relative.len() as u64).to_be_bytes());
        hasher.update(relative.as_bytes());
        hasher.update([u8::from(executable)]);
        hasher.update((content.len() as u64).to_be_bytes());
        hasher.update(&content);
        let bytes = content.len() as u64;
        files.push(StagedFile {
            path: relative.clone(),
            bytes,
            executable,
            text: (bytes <= MAX_TEXT_BYTES)
                .then(|| String::from_utf8(content).ok())
                .flatten(),
        });
    }
    Ok(Tree {
        files,
        digest: hex(&hasher.finalize()),
    })
}

/// Every regular file under `dir`, as `(relative path, absolute path, size)`. A symlink or a special
/// file is refused, and so is a tree over the file or the byte limit.
fn collect(
    dir: &Path,
    found: &mut Vec<(String, PathBuf, u64)>,
    prefix: &str,
) -> Result<(), SkillError> {
    let entries = fs::read_dir(dir)
        .and_then(|entries| entries.collect::<Result<Vec<_>, _>>())
        .map_err(|error| internal("read the folder", error))?;
    for entry in entries {
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| refused("A file name is not UTF-8, so the folder is not staged."))?;
        let relative = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(|error| internal("read a file", error))?;
        if meta.file_type().is_symlink() {
            return Err(SkillError::Refused(format!(
                "{relative} is a symbolic link. Links are not staged."
            )));
        }
        if meta.is_dir() {
            collect(&path, found, &relative)?;
        } else if meta.is_file() {
            found.push((relative, path, meta.len()));
            if found.len() > MAX_FILES {
                return Err(SkillError::Refused(format!(
                    "The folder has more than {MAX_FILES} files. Stage a smaller folder."
                )));
            }
            let total: u64 = found.iter().map(|(_, _, bytes)| bytes).sum();
            if total > MAX_BYTES {
                return Err(refused(
                    "The folder is more than 5 MiB. Stage a smaller folder.",
                ));
            }
        } else {
            return Err(SkillError::Refused(format!(
                "{relative} is not a regular file or a folder, so it is not staged."
            )));
        }
    }
    Ok(())
}

/// Copies the files `found` lists into `to`, keeping their permission bits.
fn copy_files(to: &Path, found: &[(String, PathBuf, u64)]) -> Result<(), SkillError> {
    fs::create_dir_all(to).map_err(|error| internal("create the stage", error))?;
    for (relative, absolute, _) in found {
        let destination = to.join(relative);
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent).map_err(|error| internal("create the stage", error))?;
        }
        fs::copy(absolute, &destination).map_err(|error| internal("copy a file", error))?;
    }
    Ok(())
}

/// One file of a git tree: its path inside the skill, its object id and whether it is executable.
struct GitEntry {
    relative: String,
    object: String,
    executable: bool,
}

/// The regular files of `commit` under `subpath`, or the whole tree when it is empty. A link, a
/// submodule, a special entry, or a tree over the limits is refused.
fn git_entries(bare: &Path, commit: &str, subpath: &str) -> Result<Vec<GitEntry>, SkillError> {
    let mut args = vec!["ls-tree", "-r", "-l", "-z", commit];
    if !subpath.is_empty() {
        args.extend(["--", subpath]);
    }
    let listing = run_git(Some(bare), &args, None, GIT_TIMEOUT)?;
    let prefix = if subpath.is_empty() {
        String::new()
    } else {
        format!("{subpath}/")
    };
    let mut entries = Vec::new();
    let mut total: u64 = 0;
    for record in listing
        .split(|&byte| byte == 0)
        .filter(|record| !record.is_empty())
    {
        let record = String::from_utf8_lossy(record);
        let (meta, path) = record
            .split_once('\t')
            .ok_or_else(|| internal("read the git tree", "a record had no path"))?;
        if !is_contained_path(path) {
            return Err(refused(
                "The source holds a path that leaves its skill folder, so it is not staged.",
            ));
        }
        if !subpath.is_empty() && path == subpath {
            return Err(refused("The subpath names a file, not a folder."));
        }
        let Some(relative) = path.strip_prefix(&prefix) else {
            continue;
        };
        let mut fields = meta.split_whitespace();
        let mode = fields.next().unwrap_or_default();
        let kind = fields.next().unwrap_or_default();
        let object = fields.next().unwrap_or_default();
        let size = fields.next().unwrap_or_default();
        match (mode, kind) {
            ("100644" | "100755", "blob") => {}
            ("120000", _) => {
                return Err(SkillError::Refused(format!(
                    "{relative} is a symbolic link. Links are not staged."
                )));
            }
            _ => {
                return Err(SkillError::Refused(format!(
                    "{relative} is a submodule or another special entry, so it is not staged."
                )));
            }
        }
        total = total.saturating_add(
            size.parse()
                .map_err(|_| internal("read the git tree", "a size was not a number"))?,
        );
        entries.push(GitEntry {
            relative: relative.to_owned(),
            object: object.to_owned(),
            executable: mode == "100755",
        });
    }
    if !subpath.is_empty() && entries.is_empty() {
        return Err(refused("The source has no files at the subpath."));
    }
    if entries.len() > MAX_FILES {
        return Err(SkillError::Refused(format!(
            "The folder has more than {MAX_FILES} files. Name a smaller subpath."
        )));
    }
    if total > MAX_BYTES {
        return Err(refused(
            "The folder is more than 5 MiB. Name a smaller subpath.",
        ));
    }
    Ok(entries)
}

/// Whether a git tree path stays inside the skill folder. Every `/` part must be one ordinary name:
/// an empty part, `.`, `..`, a root or drive prefix, a backslash or a NUL would let a write leave
/// the stage.
fn is_contained_path(path: &str) -> bool {
    path.split('/').all(|part| {
        let mut components = Path::new(part).components();
        !part.contains(['\\', '\0'])
            && matches!(
                (components.next(), components.next()),
                (Some(Component::Normal(_)), None)
            )
    })
}

/// Writes the blobs `cat-file --batch` returned, in the order of `entries`. Each blob is a header
/// line `<object> blob <size>`, the content, and a newline.
fn write_blobs(tree: &Path, entries: &[GitEntry], batch: &[u8]) -> Result<(), SkillError> {
    fs::create_dir_all(tree).map_err(|error| internal("create the stage", error))?;
    let mut rest = batch;
    for entry in entries {
        let line_end = rest
            .iter()
            .position(|&byte| byte == b'\n')
            .ok_or_else(|| internal("read git objects", "the output ended early"))?;
        let header = String::from_utf8_lossy(&rest[..line_end]).into_owned();
        let mut fields = header.split_whitespace();
        let (_, kind, size) = (fields.next(), fields.next(), fields.next());
        let size: usize = match (kind, size.and_then(|size| size.parse().ok())) {
            (Some("blob"), Some(size)) => size,
            _ => return Err(internal("read git objects", &header)),
        };
        let body_start = line_end + 1;
        let body = rest
            .get(body_start..body_start + size)
            .ok_or_else(|| internal("read git objects", "a blob was cut short"))?;
        let destination = tree.join(&entry.relative);
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent).map_err(|error| internal("create the stage", error))?;
        }
        fs::write(&destination, body).map_err(|error| internal("write a staged file", error))?;
        set_executable(&destination, entry.executable)?;
        rest = &rest[(body_start + size + 1).min(rest.len())..];
    }
    Ok(())
}

/// What a stage's folder name must be, from its path. `None` when it cannot name a skill.
fn folder_name(path: &Path) -> Option<String> {
    path.file_name()
        .and_then(|name| name.to_str())
        .filter(|name| is_folder_name(name))
        .map(str::to_owned)
}

/// The folder name a git source installs under when it names no subpath: the repository's name.
fn repository_name(url: &str) -> Option<String> {
    // A local Windows path separates with `\`, and an scp-style address ends its host with `:`.
    let trimmed = url.trim_end_matches(['/', '\\']);
    let last = trimmed.rsplit(['/', '\\', ':']).next()?;
    let name = last.strip_suffix(".git").unwrap_or(last);
    is_folder_name(name).then(|| name.to_owned())
}

/// A new, empty stage folder with a fresh id.
fn new_stage(data_dir: &Path) -> Result<(String, PathBuf), SkillError> {
    let id = format!("skill-stage-{}", Uuid::new_v4().simple());
    let dir = data_dir.join(STAGES_DIR).join(&id);
    orchestrator_private_fs::create_private_dir(&dir)
        .map_err(|error| internal("create the stage", error))?;
    Ok((id, dir))
}

/// Removes a stage that never became usable. A failed removal leaves a folder the sweep removes.
fn abandon(stage_dir: &Path) {
    let _ = fs::remove_dir_all(stage_dir);
}

fn read_record(stage_dir: &Path) -> Result<StageRecord, SkillError> {
    let bytes = fs::read(stage_dir.join("stage.json")).map_err(|_| SkillError::NotFound)?;
    serde_json::from_slice(&bytes).map_err(|error| internal("the stage record", error))
}

fn is_stage_id(id: &str) -> bool {
    id.strip_prefix("skill-stage-").is_some_and(|hex| {
        hex.len() == 32
            && hex
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

/// Where an install put one skill folder. A folder it replaced waits at `aside` until the install
/// is recorded, so a rollback can put it back.
struct Placed {
    path: PathBuf,
    root: PathBuf,
    root_created: bool,
    aside: Option<PathBuf>,
}

impl Placed {
    /// Takes the placement back: removes the new folder, restores the replaced one, and removes the
    /// root when the install created it and it is empty.
    fn undo(self) {
        let _ = fs::remove_dir_all(&self.path);
        if let Some(aside) = &self.aside {
            let _ = fs::rename(aside, &self.path);
        }
        if self.root_created {
            // `remove_dir` only removes an empty root, so nothing another process put there is lost
            let _ = fs::remove_dir(&self.root);
        }
    }

    /// Makes the placement final by deleting the folder it replaced.
    fn commit(self) {
        if let Some(aside) = self.aside {
            // A failed removal leaves a hidden folder, which the listing reports as skipped.
            let _ = fs::remove_dir_all(aside);
        }
    }
}

/// Puts back every placement of a failed install.
fn undo(placed: Vec<(&str, Placed)>) {
    for (_, done) in placed {
        done.undo();
    }
}

/// Copies `folder` under a hidden name in `root`, then renames it to `root/name`. A failed
/// placement leaves the root as it was.
fn place(folder: &Path, root: &Path, name: &str) -> Result<Placed, SkillError> {
    let root_created = fs::symlink_metadata(root).is_err();
    let token = Uuid::new_v4().simple().to_string();
    match put_in_root(folder, root, name, &token) {
        Ok(aside) => Ok(Placed {
            path: root.join(name),
            root: root.to_path_buf(),
            root_created,
            aside,
        }),
        Err(error) => {
            if root_created {
                let _ = fs::remove_dir(root);
            }
            Err(error)
        }
    }
}

/// The copy and rename of `place`. Returns the path the replaced folder waits at, when there was
/// one. On failure the copy is removed and a replaced folder is put back.
fn put_in_root(
    folder: &Path,
    root: &Path,
    name: &str,
    token: &str,
) -> Result<Option<PathBuf>, SkillError> {
    fs::create_dir_all(root).map_err(|error| internal("create the root", error))?;
    let staging = root.join(format!(".mcao-install-{token}"));
    if let Err(error) = copy_tree(folder, &staging) {
        let _ = fs::remove_dir_all(&staging);
        return Err(internal("copy the skill", error));
    }
    let target = root.join(name);
    let aside = root.join(format!(".mcao-replaced-{token}"));
    let replaced = fs::symlink_metadata(&target).is_ok();
    if replaced {
        if let Err(error) = fs::rename(&target, &aside) {
            let _ = fs::remove_dir_all(&staging);
            return Err(internal("move the replaced skill aside", error));
        }
    }
    if let Err(error) = fs::rename(&staging, &target) {
        if replaced {
            // Put the replaced copy back, so a failed install leaves the root as it was.
            let _ = fs::rename(&aside, &target);
        }
        let _ = fs::remove_dir_all(&staging);
        return Err(internal("rename the skill into place", error));
    }
    Ok(replaced.then_some(aside))
}

fn copy_tree(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

fn is_empty_dir(dir: &Path) -> bool {
    fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_none())
}

fn blocking_message(check: &SkillCheck) -> String {
    let codes: Vec<&str> = check
        .errors
        .iter()
        .filter(|error| error.code != "unexpected_fields")
        .map(|error| error.code)
        .collect();
    format!(
        "The skill is not valid and cannot be installed: {}. Fix the skill, then stage it again.",
        codes.join(", ")
    )
}

fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).is_ok_and(|meta| meta.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        false
    }
}

fn set_executable(path: &Path, executable: bool) -> Result<(), SkillError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if executable { 0o755 } else { 0o644 };
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
            .map_err(|error| internal("set a staged file's mode", error))?;
    }
    #[cfg(not(unix))]
    {
        let _ = (path, executable);
    }
    Ok(())
}

/// A git URL must be https, ssh, file, `git@host:path`, or an absolute local path. A URL that starts
/// with `-` could be read as an option, so it is refused.
fn check_url(url: &str) -> Result<(), SkillError> {
    let scp_like = !url.contains("://")
        && url
            .split_once(':')
            .is_some_and(|(host, _)| host.contains('@'));
    let allowed = url.starts_with("https://")
        || url.starts_with("ssh://")
        || url.starts_with("file://")
        || scp_like
        || Path::new(url).is_absolute();
    if !allowed || url.starts_with('-') || url.len() > 2048 || url.contains(char::is_whitespace) {
        return Err(refused(
            "The git source must be an https, ssh or file URL, a git@host:path address, or an absolute local path.",
        ));
    }
    Ok(())
}

fn check_ref(reference: &str) -> Result<(), SkillError> {
    if reference.is_empty()
        || reference.len() > 255
        || reference.starts_with('-')
        || reference.contains(char::is_whitespace)
    {
        return Err(refused(
            "The git ref is not a valid branch, tag or commit name.",
        ));
    }
    Ok(())
}

/// The subpath as relative components joined with `/`, or empty when the source is the repository.
fn normalize_subpath(subpath: Option<&str>) -> Result<String, SkillError> {
    let trimmed = subpath.unwrap_or("").trim_matches('/');
    let valid = trimmed.is_empty()
        || trimmed
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != ".." && !part.contains('\\'));
    if !valid {
        return Err(refused(
            "The subpath must be a relative folder inside the source.",
        ));
    }
    Ok(trimmed.to_owned())
}

/// The URL without any `user:password@` part, so a stored source carries no credential.
fn redact(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let authority = rest.split('/').next().unwrap_or(rest);
    match authority.rsplit_once('@') {
        Some((_, host)) => format!("{scheme}://{host}{}", &rest[authority.len()..]),
        None => url.to_owned(),
    }
}

fn is_commit_sha(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).trim().to_owned()
}

fn path_arg(path: &Path) -> String {
    path.display().to_string()
}

/// Runs the user's `git` with prompts and hooks off and a deadline. `git_dir` names the repository
/// a command reads. Returns stdout when git exits zero. The error names the step, and never the URL
/// or git's own output.
fn run_git(
    git_dir: Option<&Path>,
    args: &[&str],
    input: Option<&[u8]>,
    timeout: Duration,
) -> Result<Vec<u8>, SkillError> {
    let mut command = Command::new("git");
    // Commands on a bare repository name it, and `explicit` stops git from taking one from the
    // working directory, whatever the user's configuration says.
    command.args([
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "safe.bareRepository=explicit",
    ]);
    if let Some(git_dir) = git_dir {
        command.arg("--git-dir").arg(git_dir);
    }
    command
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut child = command
        .spawn()
        .map_err(|error| internal("start git", error))?;
    // The readers start before the input is written, so a full output pipe cannot stall git.
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());
    if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
        // A write error means git stopped reading, and its exit status reports that.
        let _ = stdin.write_all(input);
    }
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child
            .try_wait()
            .map_err(|error| internal("wait for git", error))?
        {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(refused(
                "git did not finish in time. Check the source and your git sign-in.",
            ));
        }
        thread::sleep(Duration::from_millis(10));
    };
    let output = stdout.join().unwrap_or_default();
    let _ = stderr.join();
    if !status.success() {
        return Err(refused(
            "git could not read the source. Check the URL, the ref and your git sign-in.",
        ));
    }
    Ok(output)
}

/// Reads a pipe to its end on its own thread. A read error ends the output early, and git's exit
/// status decides whether the output is used.
fn drain(pipe: Option<impl Read + Send + 'static>) -> JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut output = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut output);
        }
        output
    })
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    bytes
        .iter()
        .flat_map(|&byte| {
            [
                DIGITS[usize::from(byte >> 4)],
                DIGITS[usize::from(byte & 15)],
            ]
        })
        .map(char::from)
        .collect()
}

#[cfg(test)]
#[path = "skill_install_tests.rs"]
mod tests;
