//! Source export: one committed commit and its task text, packed as the archive the worker's intake
//! accepts. Mirrors `m1c_source.py` and the tree, task, and archive rules of `trusted_bundle.py`.
//!
//! Committed history only: the working tree, the index, and untracked files never enter the archive.
//! Every refusal happens before anything is written. Git runs argv-only in a clean environment whose
//! HOME is a fresh scratch directory.

use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::LazyLock;

use orchestrator_git::slot_git_command;
use regex::Regex;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{Error, Result};

/// A commit exported to an archive on disk, with the digests a run binds to.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SourceExport {
    pub base_sha: String,
    /// Lowercase hex SHA-256 of the bundle bytes, or for a GitHub reference the digest that names its commit.
    pub source_digest: String,
    /// Lowercase hex SHA-256 of the task file bytes.
    pub task_digest: String,
    pub archive_path: PathBuf,
    /// Lowercase hex SHA-256 of the archive file.
    pub archive_sha256: String,
    pub archive_size: u64,
}

/// Exports `commit` (a full lowercase SHA-1) and the task text in `task_file` as one archive in
/// `out_dir`, named by its SHA-256. An archive already at that name is refused, never replaced.
pub const MAX_AGENT_CONTEXT_BYTES: usize = 4 * 1024 * 1024;

pub fn agent_context_text_is_safe(text: &str) -> bool {
    validate_no_secrets(text).is_ok()
}

pub fn agent_context_is_safe(context: &[u8]) -> bool {
    if context.len() > MAX_AGENT_CONTEXT_BYTES {
        return false;
    }

    match std::str::from_utf8(context) {
        Ok(text) => agent_context_text_is_safe(text),
        Err(_) => false,
    }
}

pub fn export(repo: &Path, commit: &str, task_file: &Path, out_dir: &Path) -> Result<SourceExport> {
    export_with_context(repo, commit, task_file, out_dir, None)
}

pub fn export_with_context(
    repo: &Path,
    commit: &str,
    task_file: &Path,
    out_dir: &Path,
    agent_context: Option<&[u8]>,
) -> Result<SourceExport> {
    let task = read_task(task_file)?;
    if let Some(context) = agent_context {
        if !agent_context_is_safe(context) {
            return Err(refused("agent context failed validation"));
        }
    }
    check_commit(commit)?;
    let home = Scratch::create()?;
    let git = Git {
        repo,
        home: home.path(),
    };
    git.require_commit(commit)?;
    git.check_tree(commit)?;
    git.scan_tree(commit)?;
    git.check_unpacked(commit)?;
    let bundle = git.bundle(commit)?;
    let mut members = vec![
        (SOURCE_MEMBER, bundle.as_slice()),
        (TASK_MEMBER, task.as_slice()),
    ];
    if let Some(context) = agent_context {
        members.push((AGENT_CONTEXT_MEMBER, context));
    }
    let archive = tar_archive(&members);
    if archive.len() as u64 > ARCHIVE_MAX_BYTES {
        return Err(refused(format!(
            "the source archive exceeds the source limit of {} bytes; this commit packs to {} bytes",
            ARCHIVE_MAX_BYTES,
            archive.len()
        )));
    }
    let archive_sha256 = sha256_hex(&archive);
    let archive_path = write_archive(out_dir, &archive, &archive_sha256)?;
    Ok(SourceExport {
        base_sha: commit.to_owned(),
        source_digest: sha256_hex(&bundle),
        task_digest: sha256_hex(&task),
        archive_path,
        archive_sha256,
        archive_size: archive.len() as u64,
    })
}

/// Writes the task text in `task_file` as the archive of a GitHub-sourced run (DPES-1292). Nothing of the repository is
/// exported: the cloud clones `base_sha` with the owner's GitHub grant, and the source digest names that commit.
pub fn export_reference(
    repository: &str,
    base_sha: &str,
    task_file: &Path,
    out_dir: &Path,
) -> Result<SourceExport> {
    export_reference_with_context(repository, base_sha, task_file, out_dir, None)
}

pub fn export_reference_with_context(
    repository: &str,
    base_sha: &str,
    task_file: &Path,
    out_dir: &Path,
    agent_context: Option<&[u8]>,
) -> Result<SourceExport> {
    let task = read_task(task_file)?;
    if let Some(context) = agent_context {
        if !agent_context_is_safe(context) {
            return Err(refused("agent context failed validation"));
        }
    }
    check_commit(base_sha)?;
    let mut members = vec![(TASK_MEMBER, task.as_slice())];
    if let Some(context) = agent_context {
        members.push((AGENT_CONTEXT_MEMBER, context));
    }
    let archive = tar_archive(&members);
    let archive_sha256 = sha256_hex(&archive);
    let archive_path = write_archive(out_dir, &archive, &archive_sha256)?;
    Ok(SourceExport {
        base_sha: base_sha.to_owned(),
        source_digest: crate::submit::reference_digest(repository, base_sha),
        task_digest: sha256_hex(&task),
        archive_path,
        archive_sha256,
        archive_size: archive.len() as u64,
    })
}

/// The paths in `commit`'s tree, as `git ls-tree -r` names them, in tree order. They are read from the commit, not a
/// checkout, so they describe what the worker runs. A non-UTF-8 path is converted lossily: that changes only its
/// non-ASCII bytes, and the names callers match are ASCII.
pub fn commit_paths(repo: &Path, commit: &str) -> Result<Vec<String>> {
    check_commit(commit)?;
    let home = Scratch::create()?;
    let git = Git {
        repo,
        home: home.path(),
    };
    let listing = git.stdout(
        &["ls-tree", "-r", "-z", "--name-only", commit],
        Stdio::null(),
    )?;
    Ok(listing
        .split(|&byte| byte == 0)
        .filter(|path| !path.is_empty())
        .map(|path| String::from_utf8_lossy(path).into_owned())
        .collect())
}

const TASK_MAX_BYTES: u64 = 64 * 1024;
/// The source limit (`SOURCE_LIMIT_BYTES`): the bundle and the archive each stay within it.
const ARCHIVE_MAX_BYTES: u64 = 200 * 1024 * 1024;
const TREE_MAX_ENTRIES: usize = 50_000;
const UNPACKED_MAX_BYTES: u64 = 1024 * 1024 * 1024;
const PATH_MAX_BYTES: usize = 1024;
const SOURCE_MEMBER: &str = "source.bundle";
const TASK_MEMBER: &str = "task.txt";
const AGENT_CONTEXT_MEMBER: &str = "agent-context.json";
/// A v2 bundle header must name a ref, and `git bundle create` refuses a bare commit, so the header
/// is written here. The worker reads only the SHA.
const BUNDLE_REF: &str = "refs/heads/source";
const LFS_FILTER: &[u8] = b"filter=lfs";
const TAR_BLOCK: usize = 512;
/// Python's `tarfile` pads the archive to whole records of 20 blocks.
const TAR_RECORD: usize = 20 * TAR_BLOCK;
#[cfg(windows)]
const NULL_DEVICE: &str = "NUL";
#[cfg(not(windows))]
const NULL_DEVICE: &str = "/dev/null";

/// The secret shapes of `SECRET_PATTERNS` in `trusted_bundle.py`, unchanged. The tree is searched
/// with `git grep -E`, as Python does; the task text is searched with `regex`.
const SECRET_PATTERNS: &[(&str, &str)] = &[
    ("private-key", r"-----BEGIN [A-Z ]*PRIVATE KEY"),
    ("aws-access-key-id", r"AKIA[0-9A-Z]{16}"),
    ("aws-session-key-id", r"ASIA[0-9A-Z]{16}"),
    (
        "aws-secret-access-key",
        r#"(aws_secret_access_key|AWS_SECRET_ACCESS_KEY)[\"']?[ ]*[:=][ ]*[\"']?[A-Za-z0-9/+=]{40}"#,
    ),
    ("github-token", r"gh[pousr]_[A-Za-z0-9]{36,}"),
    ("github-fine-grained-token", r"github_pat_[A-Za-z0-9_]{22,}"),
    ("gitlab-token", r"glpat-[A-Za-z0-9_-]{20,}"),
    ("google-api-key", r"AIza[0-9A-Za-z_-]{35}"),
    ("google-oauth-token", r"ya29\.[A-Za-z0-9_-]{20,}"),
    ("openai-project-key", r"sk-proj-[A-Za-z0-9_-]{20,}"),
    ("anthropic-key", r"sk-ant-[A-Za-z0-9_-]{20,}"),
    ("openai-legacy-key", r"(^|[^A-Za-z0-9])sk-[A-Za-z0-9]{32,}"),
    ("stripe-live-key", r"(sk|rk)_live_[A-Za-z0-9]{24,}"),
    ("npm-token", r"npm_[A-Za-z0-9]{36,}"),
    ("slack-token", r"xox[baprs]-[A-Za-z0-9-]{10,}"),
    (
        "slack-webhook",
        r"hooks\.slack\.com/services/T[A-Za-z0-9]{8,}/B[A-Za-z0-9]{8,}/[A-Za-z0-9]{24,}",
    ),
    (
        "jwt",
        r"(^|[^A-Za-z0-9_-])eyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}",
    ),
    (
        "bearer-authorization",
        r"[Aa]uthorization: *[Bb]earer +[A-Za-z0-9._~+/=-]{16,}",
    ),
    (
        "url-credentials",
        r"(^|[^A-Za-z0-9+.-])[A-Za-z][A-Za-z0-9+.-]*://[^/ :@]*:[^/ @]+@",
    ),
    (
        "password-assignment",
        r#"(password|passwd|secret|PASSWORD|PASSWD|SECRET|Password|Secret)(=[\"']?|[ ]+=[ ]*[\"'])[A-Za-z0-9!#%^&*+/_@=-]{8,}"#,
    ),
    ("azure-storage-key", r"AccountKey=[A-Za-z0-9+/]{64,}"),
    ("atlassian-api-token", r"ATATT3[A-Za-z0-9_=-]{20,}"),
];

/// Validates task text bytes against size, NUL, UTF-8, non-empty, leading `-`/`@`, and secret patterns.
/// Reused by both bundle export (`read_task`) and reference submission (`check_source`).
pub(crate) fn validate_task_bytes(data: &[u8]) -> Result<()> {
    if data.len() as u64 > TASK_MAX_BYTES {
        return Err(refused("the task text exceeds 64 KiB"));
    }
    if data.contains(&0) {
        return Err(refused("the task text contains a NUL byte"));
    }
    let text =
        std::str::from_utf8(data).map_err(|_| refused("the task text is not valid UTF-8"))?;
    if text.trim().is_empty() {
        return Err(refused("the task text is empty"));
    }
    if text.starts_with(['-', '@']) {
        return Err(refused(
            "the task text starts with - or @, which an agent reads as an option or file",
        ));
    }
    validate_no_secrets(text)
}

pub(crate) fn validate_no_secrets(text: &str) -> Result<()> {
    let patterns = TASK_SECRET_REGEXES.as_ref().map_err(|name| {
        refused(format!(
            "the {name} secret pattern does not compile; the export refuses rather than skip it"
        ))
    })?;
    for (name, pattern) in patterns {
        if pattern.is_match(text) {
            return Err(refused(format!(
                "the task text contains a {name} pattern; remove it (the matched text is not shown)"
            )));
        }
    }
    Ok(())
}

/// The task text rules of `check_task`, in its order. A refusal names the rule, never the text.
fn read_task(path: &Path) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    File::open(path)
        .and_then(|file| file.take(TASK_MAX_BYTES + 1).read_to_end(&mut data))
        .map_err(|error| local(format!("cannot read the task file: {error}")))?;
    validate_task_bytes(&data)?;
    Ok(data)
}

type SecretRegexes = std::result::Result<Vec<(&'static str, Regex)>, &'static str>;

static TASK_SECRET_REGEXES: LazyLock<SecretRegexes> = LazyLock::new(|| {
    SECRET_PATTERNS
        .iter()
        .map(|&(name, pattern)| {
            Regex::new(pattern)
                .map(|regex| (name, regex))
                .map_err(|_| name)
        })
        .collect()
});

/// Only a full lowercase SHA-1 names a commit. Branch names, tags, and short ids are refused, so the
/// caller resolves its ref first.
pub(crate) fn check_commit(commit: &str) -> Result<()> {
    let full = commit.len() == 40
        && commit
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    if full {
        Ok(())
    } else {
        Err(refused(
            "the commit must be a full 40-character lowercase SHA-1; branch names, tags, short SHAs, and SHA-256 ids are refused",
        ))
    }
}

/// The HOME every git call runs with: a fresh directory, removed when the export returns.
pub(crate) struct Scratch(PathBuf);

impl Scratch {
    pub(crate) fn create() -> Result<Self> {
        let path =
            std::env::temp_dir().join(format!("orchestrator-cloud-export-{}", Uuid::now_v7()));
        #[cfg(unix)]
        let created = {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new().mode(0o700).create(&path)
        };
        #[cfg(not(unix))]
        let created = fs::create_dir(&path);
        created.map_err(|error| {
            local(format!(
                "cannot create the export scratch directory: {error}"
            ))
        })?;
        Ok(Self(path))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Git for one repository. Every call is argv-only and runs in a clean environment with the scratch
/// HOME, so no caller variable, user config, replace ref, or lazy fetch can change what is read.
pub(crate) struct Git<'a> {
    pub(crate) repo: &'a Path,
    pub(crate) home: &'a Path,
}

impl Git<'_> {
    fn command(&self) -> Command {
        let mut command = slot_git_command(self.repo);
        command
            .env_clear()
            .env("HOME", self.home)
            .env("LC_ALL", "C")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", NULL_DEVICE)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_NO_REPLACE_OBJECTS", "1");
        if let Some(path) = std::env::var_os("PATH") {
            command.env("PATH", path);
        }
        #[cfg(windows)]
        {
            if let Some(root) = std::env::var_os("SYSTEMROOT") {
                command.env("SYSTEMROOT", root);
            }
        }
        command
    }

    /// Runs git and returns its raw output. stderr is discarded: it can name paths or hold
    /// credentials, so no error in this module echoes it.
    fn run(&self, args: &[&str], stdin: Stdio) -> io::Result<Output> {
        self.command()
            .args(args)
            .stdin(stdin)
            .stderr(Stdio::null())
            .output()
    }

    /// The stdout of a git call that must succeed.
    pub(crate) fn stdout(&self, args: &[&str], stdin: Stdio) -> Result<Vec<u8>> {
        let output = self
            .run(args, stdin)
            .map_err(|error| local(format!("could not run git: {error}")))?;
        if !output.status.success() {
            return Err(local(format!("git {} failed ({})", args[0], output.status)));
        }
        Ok(output.stdout)
    }

    pub(crate) fn check_checkout_size(&self, commit: &str) -> Result<()> {
        let listing = self.stdout(&["ls-tree", "-r", "-l", "-z", commit], Stdio::null())?;
        let mut unpacked = 0u64;
        for entry in parse_listing(&listing)? {
            if entry.kind == b"commit" {
                continue;
            }
            unpacked = unpacked.saturating_add(parse_size(entry.size)?);
            if unpacked > UNPACKED_MAX_BYTES {
                return Err(refused("the unpacked checkout content exceeds the limit"));
            }
        }
        Ok(())
    }

    /// The repository must be readable and must hold `commit` as a commit object.
    fn require_commit(&self, commit: &str) -> Result<()> {
        let readable = self
            .run(&["rev-parse", "--git-dir"], Stdio::null())
            .is_ok_and(|output| output.status.success());
        if !readable {
            return Err(local(format!(
                "{} is not a readable git repository",
                self.repo.display()
            )));
        }
        let object = self
            .run(&["cat-file", "-t", commit], Stdio::null())
            .ok()
            .filter(|output| output.status.success());
        match object {
            Some(output) if String::from_utf8_lossy(&output.stdout).trim() == "commit" => Ok(()),
            Some(_) => Err(refused(format!("{commit} is not a commit"))),
            None => Err(refused(format!(
                "commit {commit} is not in this repository"
            ))),
        }
    }

    /// The tree's entries against the tree rules, read from `ls-tree` of the commit, not a checkout.
    fn check_tree(&self, commit: &str) -> Result<()> {
        let listing = self.stdout(&["ls-tree", "-r", "-l", "-z", commit], Stdio::null())?;
        let entries = parse_listing(&listing)?;
        if entries.len() > TREE_MAX_ENTRIES {
            return Err(refused("the tree has more entries than the limit"));
        }
        let mut unpacked = 0u64;
        for entry in &entries {
            if entry.mode == b"120000" {
                return Err(refused(format!(
                    "{} is a symlink; symlinks are refused, replace it with a file",
                    lossy(entry.path)
                )));
            }
            if entry.mode == b"160000" || entry.kind == b"commit" {
                return Err(refused(format!(
                    "{} is a gitlink (submodule); gitlinks are refused, vendor its files instead",
                    lossy(entry.path)
                )));
            }
            if entry.mode != b"100644" && entry.mode != b"100755" {
                return Err(refused(
                    "the tree contains an entry with an unexpected mode",
                ));
            }
            check_path(entry.path)?;
            if entry.path.rsplit(|&byte| byte == b'/').next() == Some(b".gitattributes".as_slice())
            {
                let oid = lossy(entry.oid);
                let attributes = self.stdout(&["cat-file", "blob", oid.as_str()], Stdio::null())?;
                if attributes
                    .windows(LFS_FILTER.len())
                    .any(|window| window == LFS_FILTER)
                {
                    return Err(refused(format!(
                        "the tree uses Git LFS in {} (filter=lfs), which is refused; commit the files directly or vendor them",
                        lossy(entry.path)
                    )));
                }
            }
            unpacked = unpacked.saturating_add(parse_size(entry.size)?);
            if unpacked > UNPACKED_MAX_BYTES {
                return Err(refused("the unpacked checkout content exceeds the limit"));
            }
        }
        Ok(())
    }

    /// The commit's tree is searched with `git grep -E`, one pattern at a time, as Python does. A hit
    /// refuses with the path and the pattern name only; a search that cannot run refuses too.
    fn scan_tree(&self, commit: &str) -> Result<()> {
        for &(name, pattern) in SECRET_PATTERNS {
            let output = self
                .run(
                    &["grep", "-I", "-z", "-l", "-E", "-e", pattern, commit, "--"],
                    Stdio::null(),
                )
                .map_err(|_| {
                    refused("the secret scan could not run; the export refuses rather than skip it")
                })?;
            match output.status.code() {
                Some(1) => {}
                Some(0) => {
                    let record = output
                        .stdout
                        .split(|&byte| byte == 0)
                        .next()
                        .unwrap_or_default();
                    let prefix = format!("{commit}:");
                    let path = record.strip_prefix(prefix.as_bytes()).unwrap_or(record);
                    return Err(refused(format!(
                        "{} contains a {name} pattern; remove it from the commit before export (the matched text is not shown)",
                        lossy(path)
                    )));
                }
                _ => {
                    return Err(refused(
                        "the secret scan could not run; the export refuses rather than skip it",
                    ));
                }
            }
        }
        Ok(())
    }

    /// The unpacked size of every object the bundle carries, summed as the worker sums them.
    fn check_unpacked(&self, commit: &str) -> Result<()> {
        let listing = self.stdout(&["rev-list", "--objects", commit], Stdio::null())?;
        let mut ids = Vec::new();
        for line in listing.split(|&byte| byte == b'\n') {
            if let Some(id) = line
                .split(|&byte| byte == b' ')
                .next()
                .filter(|id| !id.is_empty())
            {
                ids.extend_from_slice(id);
                ids.push(b'\n');
            }
        }
        let list = self.home.join("objects");
        fs::write(&list, &ids)
            .map_err(|error| local(format!("cannot write the object list: {error}")))?;
        let input = File::open(&list)
            .map_err(|error| local(format!("cannot read the object list: {error}")))?;
        let sizes = self.stdout(
            &["cat-file", "--batch-check=%(objectsize)"],
            Stdio::from(input),
        )?;
        let mut total = 0u64;
        for line in sizes
            .split(|&byte| byte == b'\n')
            .filter(|line| !line.is_empty())
        {
            let size = std::str::from_utf8(line)
                .ok()
                .and_then(|text| text.parse::<u64>().ok());
            let size = size.ok_or_else(|| local("git cat-file printed an unexpected size"))?;
            total = total.saturating_add(size);
        }
        if total > UNPACKED_MAX_BYTES {
            return Err(refused("the unpacked content exceeds the limit"));
        }
        Ok(())
    }

    /// The commit's full history as a v2 bundle: `pack-objects` writes the objects, and the header
    /// names the commit under `BUNDLE_REF`.
    pub(crate) fn bundle(&self, commit: &str) -> Result<Vec<u8>> {
        let mut child = self
            .command()
            .args(["pack-objects", "--revs", "--stdout"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| local(format!("could not run git pack-objects: {error}")))?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| local("git pack-objects has no input"))?;
        let written = stdin.write_all(format!("{commit}\n").as_bytes());
        drop(stdin);
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| local("git pack-objects has no output"))?;
        let mut pack = Vec::new();
        // One byte past the limit is enough to refuse; dropping the pipe then ends pack-objects.
        let read = stdout.take(ARCHIVE_MAX_BYTES + 1).read_to_end(&mut pack);
        let status = child.wait();
        written.map_err(|error| {
            local(format!(
                "cannot send the commit to git pack-objects: {error}"
            ))
        })?;
        read.map_err(|error| local(format!("cannot read git pack-objects output: {error}")))?;
        let header = format!("# v2 git bundle\n{} {}\n\n", commit, BUNDLE_REF);
        if (header.len() + pack.len()) as u64 > ARCHIVE_MAX_BYTES {
            return Err(refused(format!(
                "the source archive exceeds the source limit of {} bytes",
                ARCHIVE_MAX_BYTES
            )));
        }
        let status =
            status.map_err(|error| local(format!("cannot wait for git pack-objects: {error}")))?;
        if !status.success() {
            return Err(local(format!("git pack-objects failed ({status})")));
        }
        let mut bundle = header.into_bytes();
        bundle.extend_from_slice(&pack);
        Ok(bundle)
    }
}

/// The worker's tree-path rules: no empty, absolute, backslashed, traversing, or `.git` component.
fn check_path(path: &[u8]) -> Result<()> {
    if path.is_empty() {
        return Err(refused("a tree entry has an empty path"));
    }
    if path.len() > PATH_MAX_BYTES {
        return Err(refused("a tree path is too long"));
    }
    if path.starts_with(b"/") || path.contains(&b'\\') {
        return Err(refused("a tree path is absolute or uses backslashes"));
    }
    for part in path.split(|&byte| byte == b'/') {
        if matches!(part, b"" | b"." | b"..") {
            return Err(refused(
                "a tree path has an empty, current, or parent component",
            ));
        }
        if part.eq_ignore_ascii_case(b".git") {
            return Err(refused("a tree path enters a .git directory"));
        }
    }
    Ok(())
}

/// One `ls-tree -r -l -z` record: `<mode> SP <type> SP <oid> SP <size> TAB <path>`.
struct Entry<'a> {
    mode: &'a [u8],
    kind: &'a [u8],
    oid: &'a [u8],
    size: &'a [u8],
    path: &'a [u8],
}

fn parse_listing(listing: &[u8]) -> Result<Vec<Entry<'_>>> {
    listing
        .split(|&byte| byte == 0)
        .filter(|record| !record.is_empty())
        .map(|record| {
            let malformed = || local("git ls-tree printed an unexpected record");
            let tab = record
                .iter()
                .position(|&byte| byte == b'\t')
                .ok_or_else(malformed)?;
            let fields: Vec<&[u8]> = record[..tab]
                .split(u8::is_ascii_whitespace)
                .filter(|field| !field.is_empty())
                .collect();
            match fields.as_slice() {
                &[mode, kind, oid, size] => Ok(Entry {
                    mode,
                    kind,
                    oid,
                    size,
                    path: &record[tab + 1..],
                }),
                _ => Err(malformed()),
            }
        })
        .collect()
}

fn parse_size(field: &[u8]) -> Result<u64> {
    std::str::from_utf8(field)
        .ok()
        .and_then(|text| text.parse::<u64>().ok())
        .ok_or_else(|| local("git ls-tree printed an unexpected size"))
}

/// A plain USTAR archive of the given root members, in order. Fixed metadata keeps equal inputs byte-identical, and the
/// padding matches Python's `tarfile`.
pub(crate) fn tar_archive(members: &[(&str, &[u8])]) -> Vec<u8> {
    let mut archive = Vec::new();
    for &(name, data) in members {
        archive.extend_from_slice(&tar_header(name, data.len()));
        archive.extend_from_slice(data);
        archive.resize(archive.len().next_multiple_of(TAR_BLOCK), 0);
    }
    archive.resize(archive.len() + 2 * TAR_BLOCK, 0);
    archive.resize(archive.len().next_multiple_of(TAR_RECORD), 0);
    archive
}

/// One USTAR header for a regular file. Device numbers stay zero, as `tarfile` writes them for
/// regular files.
fn tar_header(name: &str, size: usize) -> [u8; TAR_BLOCK] {
    let mut header = [0u8; TAR_BLOCK];
    header[..name.len()].copy_from_slice(name.as_bytes());
    header[100..108].copy_from_slice(b"0000644\0");
    header[108..116].copy_from_slice(b"0000000\0");
    header[116..124].copy_from_slice(b"0000000\0");
    header[124..136].copy_from_slice(format!("{size:011o}\0").as_bytes());
    header[136..148].copy_from_slice(b"00000000000\0");
    header[148..156].copy_from_slice(b"        ");
    header[156] = b'0';
    header[257..265].copy_from_slice(b"ustar\x0000");
    let checksum: u32 = header.iter().map(|&byte| u32::from(byte)).sum();
    header[148..156].copy_from_slice(format!("{checksum:06o}\0 ").as_bytes());
    header
}

/// Writes the archive as `source-<sha256>.tar`, created new and owner-only. A file already at that
/// name is refused, so a repeated export never overwrites one.
fn write_archive(out_dir: &Path, archive: &[u8], sha256: &str) -> Result<PathBuf> {
    let name = format!("source-{sha256}.tar");
    let path = out_dir.join(&name);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = match options.open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            return Err(refused(format!(
                "{name} already exists in the output directory; export refuses to overwrite it"
            )));
        }
        Err(error) => return Err(local(format!("cannot create {name}: {error}"))),
    };
    if let Err(error) = file.write_all(archive).and_then(|()| file.sync_all()) {
        let _ = fs::remove_file(&path);
        return Err(local(format!("cannot write {name}: {error}")));
    }
    Ok(path)
}

pub(crate) fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn lossy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn refused(message: impl Into<String>) -> Error {
    Error::Refused(message.into())
}

fn local(message: impl Into<String>) -> Error {
    Error::Local(message.into())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Git in a test repository with ambient config removed and a fixed identity and date, so commit
    /// ids repeat.
    pub(crate) fn git(dir: &Path, args: &[&str]) -> String {
        let mut command = Command::new("git");
        command
            .current_dir(dir)
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_INDEX_FILE")
            .env_remove("GIT_WORK_TREE")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", NULL_DEVICE)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.test")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.test")
            .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
            .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z");
        let output = command.output().expect("git runs");
        assert!(output.status.success(), "git {args:?} failed");
        String::from_utf8(output.stdout)
            .expect("utf-8 output")
            .trim()
            .to_owned()
    }

    /// A repository whose only commit holds `files`, and that commit's id.
    pub(crate) fn repository(files: &[(&str, &str)]) -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().expect("temp dir");
        git(dir.path(), &["init", "-q"]);
        for (path, text) in files {
            let file = dir.path().join(path);
            fs::create_dir_all(file.parent().expect("a parent")).expect("directories");
            fs::write(&file, text).expect("write file");
        }
        git(dir.path(), &["add", "-A"]);
        git(dir.path(), &["commit", "-q", "-m", "snapshot"]);
        let commit = git(dir.path(), &["rev-parse", "HEAD"]);
        (dir, commit)
    }

    /// Writes `text` as the task file inside `dir`.
    fn task_file(dir: &Path, text: &[u8]) -> PathBuf {
        let path = dir.join("task.txt");
        fs::write(&path, text).expect("task file");
        path
    }

    /// SHA-256 as lowercase hex, computed here rather than through the module under test.
    fn hex_sha256(bytes: &[u8]) -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    /// The members of a USTAR archive, read the way the worker reads it: each header's checksum is
    /// verified, and the archive is padded to whole records.
    fn read_members(archive: &[u8]) -> Vec<(String, Vec<u8>)> {
        let mut members = Vec::new();
        let mut offset = 0;
        while archive[offset..offset + TAR_BLOCK]
            .iter()
            .any(|&byte| byte != 0)
        {
            let header = &archive[offset..offset + TAR_BLOCK];
            let stored = u32::from_str_radix(
                std::str::from_utf8(&header[148..154]).expect("checksum digits"),
                8,
            )
            .expect("octal checksum");
            let mut summed = header.to_vec();
            summed[148..156].fill(b' ');
            assert_eq!(
                summed.iter().map(|&byte| u32::from(byte)).sum::<u32>(),
                stored
            );
            assert_eq!(header[156], b'0', "a regular file");
            let name =
                std::str::from_utf8(header[..100].split(|&byte| byte == 0).next().expect("name"))
                    .expect("utf-8 name")
                    .to_owned();
            let size = usize::from_str_radix(
                std::str::from_utf8(&header[124..135]).expect("size digits"),
                8,
            )
            .expect("octal size");
            let start = offset + TAR_BLOCK;
            members.push((name, archive[start..start + size].to_vec()));
            offset = start + size.div_ceil(TAR_BLOCK) * TAR_BLOCK;
        }
        assert_eq!(archive.len() % TAR_RECORD, 0, "whole records");
        members
    }

    #[test]
    fn refuses_unsafe_context_before_writing_an_archive() {
        let (repo, commit) = repository(&[("src/main.rs", "fn main() {}\n")]);
        let task_dir = tempfile::tempdir().unwrap();
        let task_file = task_dir.path().join("task.txt");
        std::fs::write(&task_file, "Implement the requested change").unwrap();
        let output_dir = tempfile::tempdir().unwrap();
        let candidates = [
            format!("{}{}", "ghp_", "a".repeat(36)),
            format!("{}{}", "github_pat_", "a".repeat(82)),
            "password=not-a-real-credential".to_string(),
        ];
        let secret = candidates
            .into_iter()
            .find(|candidate| !agent_context_text_is_safe(candidate))
            .expect("one synthetic candidate should match the existing secret rules");

        assert!(export_with_context(
            repo.path(),
            &commit,
            &task_file,
            output_dir.path(),
            Some(secret.as_bytes()),
        )
        .is_err());
        assert_eq!(std::fs::read_dir(output_dir.path()).unwrap().count(), 0);

        let oversized = vec![b'a'; MAX_AGENT_CONTEXT_BYTES + 1];
        assert!(export_with_context(
            repo.path(),
            &commit,
            &task_file,
            output_dir.path(),
            Some(&oversized),
        )
        .is_err());
        assert_eq!(std::fs::read_dir(output_dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn context_is_appended_last_to_bundle_and_reference_archives_without_changing_digests() {
        let (repo, commit) = repository(&[("src/main.rs", "fn main() {}\n")]);
        let task_dir = tempfile::tempdir().unwrap();
        let task_file = task_dir.path().join("task.txt");
        std::fs::write(&task_file, "Implement the requested change").unwrap();
        let context = br#"{"format":"mcao-agent-context-v1","instructions":"test","skill":null}"#;

        let bundle_dir = tempfile::tempdir().unwrap();
        let bundle = export_with_context(
            repo.path(),
            &commit,
            &task_file,
            bundle_dir.path(),
            Some(context),
        )
        .unwrap();
        let bundle_members = read_members(&std::fs::read(&bundle.archive_path).unwrap());
        assert_eq!(
            bundle_members
                .iter()
                .map(|member| member.0.as_str())
                .collect::<Vec<_>>(),
            vec!["source.bundle", "task.txt", "agent-context.json"]
        );
        assert_eq!(bundle_members[1].1, b"Implement the requested change");
        assert_eq!(bundle_members[2].1.as_slice(), context);

        let reference_dir = tempfile::tempdir().unwrap();
        let reference = export_reference_with_context(
            "owner/repository",
            &commit,
            &task_file,
            reference_dir.path(),
            Some(context),
        )
        .unwrap();
        let reference_members = read_members(&std::fs::read(&reference.archive_path).unwrap());
        assert_eq!(
            reference_members
                .iter()
                .map(|member| member.0.as_str())
                .collect::<Vec<_>>(),
            vec!["task.txt", "agent-context.json"]
        );
        assert_eq!(reference_members[0].1, b"Implement the requested change");
        assert_eq!(reference_members[1].1.as_slice(), context);

        let plain_bundle_dir = tempfile::tempdir().unwrap();
        let plain_bundle =
            export(repo.path(), &commit, &task_file, plain_bundle_dir.path()).unwrap();
        assert_eq!(bundle.source_digest, plain_bundle.source_digest);
        assert_eq!(bundle.task_digest, plain_bundle.task_digest);

        let plain_reference_dir = tempfile::tempdir().unwrap();
        let plain_reference = export_reference(
            "owner/repository",
            &commit,
            &task_file,
            plain_reference_dir.path(),
        )
        .unwrap();
        assert_eq!(reference.source_digest, plain_reference.source_digest);
        assert_eq!(reference.task_digest, plain_reference.task_digest);
    }

    #[test]
    fn a_committed_tree_exports_an_archive_whose_digests_recompute_from_its_bytes() {
        let (repo, commit) = repository(&[("a.txt", "alpha\n"), ("dir/b.txt", "beta\n")]);
        let tasks = tempfile::tempdir().expect("temp dir");
        let task = b"Refactor the parser.\n";
        let task_path = task_file(tasks.path(), task);
        let out = tempfile::tempdir().expect("out dir");

        let exported = export(repo.path(), &commit, &task_path, out.path()).expect("export");

        let archive = fs::read(&exported.archive_path).expect("archive bytes");
        assert_eq!(exported.archive_size, archive.len() as u64);
        assert_eq!(exported.archive_sha256, hex_sha256(&archive));
        let members = read_members(&archive);
        let names: Vec<&str> = members.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["source.bundle", "task.txt"]);
        let (bundle, text) = (&members[0].1, &members[1].1);
        assert_eq!(text.as_slice(), task.as_slice());
        assert_eq!(exported.task_digest, hex_sha256(task));
        assert_eq!(exported.source_digest, hex_sha256(bundle));
        assert_eq!(exported.base_sha, commit);
        assert!(bundle
            .starts_with(format!("# v2 git bundle\n{commit} refs/heads/source\n\n").as_bytes()));
    }

    #[test]
    fn uncommitted_edits_and_untracked_files_never_enter_the_archive() {
        let (repo, commit) = repository(&[("a.txt", "committed\n")]);
        fs::write(repo.path().join("a.txt"), "edited\n").expect("edit");
        fs::write(repo.path().join("untracked.txt"), "new\n").expect("untracked file");
        let tasks = tempfile::tempdir().expect("temp dir");
        let task_path = task_file(tasks.path(), b"Refactor the parser.\n");
        let out = tempfile::tempdir().expect("out dir");

        let exported = export(repo.path(), &commit, &task_path, out.path()).expect("export");

        let archive = fs::read(&exported.archive_path).expect("archive bytes");
        let bundle = read_members(&archive).swap_remove(0).1;
        let scratch = tempfile::tempdir().expect("scratch");
        fs::write(scratch.path().join("source.bundle"), &bundle).expect("bundle file");
        git(
            scratch.path(),
            &["clone", "-q", "-b", "source", "source.bundle", "checkout"],
        );
        let checkout = scratch.path().join("checkout");
        assert_eq!(
            git(&checkout, &["ls-tree", "-r", "--name-only", "HEAD"]),
            "a.txt"
        );
        assert_eq!(git(&checkout, &["show", "HEAD:a.txt"]), "committed");
        assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), commit);
    }

    #[test]
    fn a_committed_symlink_or_git_lfs_attribute_is_refused() {
        let (linked, _) = repository(&[("a.txt", "alpha\n")]);
        fs::write(linked.path().join("target.txt"), "a.txt").expect("symlink target");
        let blob = git(linked.path(), &["hash-object", "-w", "target.txt"]);
        let cacheinfo = format!("120000,{blob},link");
        git(
            linked.path(),
            &["update-index", "--add", "--cacheinfo", cacheinfo.as_str()],
        );
        git(linked.path(), &["commit", "-q", "-m", "link"]);
        let linked_commit = git(linked.path(), &["rev-parse", "HEAD"]);
        let (lfs, lfs_commit) = repository(&[
            (
                ".gitattributes",
                "*.bin filter=lfs diff=lfs merge=lfs -text\n",
            ),
            ("model.bin", "weights\n"),
        ]);
        let tasks = tempfile::tempdir().expect("temp dir");
        let task_path = task_file(tasks.path(), b"Refactor the parser.\n");
        let out = tempfile::tempdir().expect("out dir");

        for (repo, commit, rule) in [
            (linked.path(), linked_commit.as_str(), "symlink"),
            (lfs.path(), lfs_commit.as_str(), "Git LFS"),
        ] {
            let err = export(repo, commit, &task_path, out.path()).expect_err("refused");
            assert!(
                matches!(&err, Error::Refused(message) if message.contains(rule)),
                "{err}"
            );
        }
    }

    #[test]
    fn a_task_the_worker_would_refuse_is_refused_before_git_runs() {
        // Not a repository: a git call would fail as a local error, so only a refusal proves no call ran.
        let not_a_repo = tempfile::tempdir().expect("temp dir");
        let tasks = tempfile::tempdir().expect("temp dir");
        let out = tempfile::tempdir().expect("out dir");
        let commit = "0".repeat(40);
        let cases: Vec<(Vec<u8>, &str)> = vec![
            (vec![b'a'; 64 * 1024 + 1], "64 KiB"),
            (b"plan\0step".to_vec(), "NUL byte"),
            (b"-rf /".to_vec(), "starts with - or @"),
            (b"@prompt.txt".to_vec(), "starts with - or @"),
        ];
        for (text, rule) in cases {
            let path = task_file(tasks.path(), &text);
            let err = export(not_a_repo.path(), &commit, &path, out.path()).expect_err("refused");
            assert!(
                matches!(&err, Error::Refused(message) if message.contains(rule)),
                "{err}"
            );
        }
        let token = format!("ghp_{}", "a".repeat(36));
        let text = format!("push with {token}\n");
        let path = task_file(tasks.path(), text.as_bytes());
        match export(not_a_repo.path(), &commit, &path, out.path()) {
            Err(Error::Refused(message)) => {
                assert!(message.contains("github-token pattern"), "{message}");
                assert!(!message.contains(token.as_str()), "{message}");
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
        assert_eq!(fs::read_dir(out.path()).expect("out dir").count(), 0);
    }

    #[test]
    fn exporting_twice_into_one_directory_refuses_to_overwrite() {
        let (repo, commit) = repository(&[("a.txt", "alpha\n")]);
        let tasks = tempfile::tempdir().expect("temp dir");
        let task_path = task_file(tasks.path(), b"Refactor the parser.\n");
        let out = tempfile::tempdir().expect("out dir");

        let first = export(repo.path(), &commit, &task_path, out.path()).expect("first export");
        let before = fs::read(&first.archive_path).expect("archive bytes");
        let err = export(repo.path(), &commit, &task_path, out.path()).expect_err("second export");

        assert!(
            matches!(&err, Error::Refused(message) if message.contains("overwrite")),
            "{err}"
        );
        assert_eq!(
            fs::read(&first.archive_path).expect("archive bytes"),
            before
        );
    }

    #[test]
    fn a_credential_shape_in_the_committed_tree_is_refused_by_path_and_pattern_only() {
        let token = format!("ghp_{}", "b".repeat(36));
        let config = format!("token = \"{token}\"\n");
        let (repo, commit) = repository(&[("config.toml", config.as_str())]);
        let tasks = tempfile::tempdir().expect("temp dir");
        let task_path = task_file(tasks.path(), b"Refactor the parser.\n");
        let out = tempfile::tempdir().expect("out dir");

        match export(repo.path(), &commit, &task_path, out.path()) {
            Err(Error::Refused(message)) => {
                assert!(message.contains("config.toml"), "{message}");
                assert!(message.contains("github-token pattern"), "{message}");
                assert!(!message.contains(token.as_str()), "{message}");
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[test]
    fn commit_paths_lists_the_commit_tree_and_refuses_a_ref_name() {
        let (repo, commit) =
            repository(&[("Cargo.lock", "lock\n"), ("src/lib.rs", "pub fn f() {}\n")]);
        assert_eq!(
            commit_paths(repo.path(), &commit).expect("the paths are listed"),
            ["Cargo.lock", "src/lib.rs"]
        );
        assert!(matches!(
            commit_paths(repo.path(), "main"),
            Err(Error::Refused(_))
        ));
    }
}
