//! The dependency bundle of a commit. `mao-cloud prepare` builds it from a disposable clone of the pinned commit, and
//! the client checks the record and archive it writes before anything is uploaded.
//!
//! The clone is a shallow snapshot of the commit, even when no ref names it. The user's repository is only read.
//! The child gets a cleared environment and never `--allow-install-scripts`: prepare
//! runs the repository's own package managers on this machine, so enabling scripts is a separate decision.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::error::{Error, Result};
use crate::source::{check_commit, sha256_hex, Git, Scratch};
use crate::toolchain::needs_dependency_bundle;

/// The largest dependency archive the cloud admits (`MAX_ADMITTED_DEPENDENCY_BYTES` in motif-mcao-cloud).
pub const MAX_DEPENDENCY_BYTES: u64 = 200 * 1024 * 1024;

const PROGRAM_ENV: &str = "AGENT_ORCH_MAO_CLOUD";
const TOOLCHAIN_ENV: &str = "AGENT_ORCH_MAO_CLOUD_TOOLCHAIN";
const DEFAULT_PROGRAM: &str = "mao-cloud";
/// The budget prepare's container timeouts use. The child is killed `KILL_GRACE_SECONDS` after it.
const DEFAULT_TIMEOUT_SECONDS: u64 = 1800;
const KILL_GRACE_SECONDS: u64 = 60;
const POLL_INTERVAL: Duration = Duration::from_millis(100);
/// Prepare takes a branch name, never a SHA, so the clone's commit is named by this branch.
const SNAPSHOT_BRANCH: &str = "mao-snapshot";
const RECORD_SCHEMA: &str = "mao-prepared-package/v1";
const RECORD_NAME: &str = "prepared.json";
const ARCHIVE_NAME: &str = "dependencies.tar";
const REFUSED_PREFIX: &str = "mao-cloud: refused: ";
/// Bytes of the child's stderr read for its refusal line. The line is short, so the cap only bounds a runaway child.
const DIAGNOSTIC_MAX_BYTES: u64 = 64 * 1024;
const TAR_BLOCK: usize = 512;
/// Credential files, by basename in any case. An archive member with one of these names would hand the worker a
/// registry or service credential, so the archive is refused.
const CREDENTIAL_MEMBERS: &[&str] = &[
    ".npmrc",
    ".yarnrc",
    ".yarnrc.yml",
    ".pypirc",
    "pip.conf",
    "pip.ini",
    ".netrc",
    "_netrc",
    ".git-credentials",
    "settings.xml",
    "nuget.config",
    "credentials",
    "credentials.toml",
];

/// The program and the toolchain manifest of one `mao-cloud prepare` run, and its budget in seconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrepareSettings {
    pub program: PathBuf,
    pub toolchain_manifest: PathBuf,
    pub timeout_seconds: u64,
}

impl PrepareSettings {
    /// `AGENT_ORCH_MAO_CLOUD` names the program and defaults to `mao-cloud`. `AGENT_ORCH_MAO_CLOUD_TOOLCHAIN` names the
    /// toolchain manifest and is required: when it is unset, the refusal names it.
    pub fn from_env() -> Result<Self> {
        settings_from(
            std::env::var_os(PROGRAM_ENV),
            std::env::var_os(TOOLCHAIN_ENV),
        )
    }
}

/// The settings for the two environment values. An empty value counts as unset.
fn settings_from(
    program: Option<OsString>,
    toolchain: Option<OsString>,
) -> Result<PrepareSettings> {
    let present = |value: OsString| (!value.is_empty()).then(|| PathBuf::from(value));
    let toolchain_manifest = toolchain.and_then(present).ok_or_else(|| {
        refused(format!(
            "{TOOLCHAIN_ENV} is not set; name the toolchain.json that mao-cloud prepare reads"
        ))
    })?;
    Ok(PrepareSettings {
        program: program
            .and_then(present)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_PROGRAM)),
        toolchain_manifest,
        timeout_seconds: DEFAULT_TIMEOUT_SECONDS,
    })
}

/// One child to run: its program and arguments, the only environment it gets, where its output goes, and how long it
/// may run.
pub struct Invocation<'a> {
    pub program: &'a Path,
    pub args: &'a [OsString],
    pub env: &'a [(&'static str, OsString)],
    pub stdout: &'a Path,
    pub stderr: &'a Path,
    pub timeout: Duration,
}

/// How a child ended. `code` is None when it was killed or stopped by a signal, a deadline kill included.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Outcome {
    pub code: Option<i32>,
}

/// Runs one child. Production uses `SystemRunner`; tests inject a fake, so no test runs mao-cloud.
pub trait ProcessRunner {
    /// An `Err` means the child could not be started. A child that ran and ended is `Ok`, whatever its code.
    fn run(&self, invocation: &Invocation<'_>) -> io::Result<Outcome>;
}

/// Runs a child with `std::process::Command`. Output goes to files rather than pipes, so a chatty child cannot block on
/// a full pipe, and a poll kills the child at its deadline.
pub struct SystemRunner;

impl ProcessRunner for SystemRunner {
    fn run(&self, invocation: &Invocation<'_>) -> io::Result<Outcome> {
        let mut command = Command::new(invocation.program);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        command
            .args(invocation.args)
            .env_clear()
            .stdin(Stdio::null())
            .stdout(File::create(invocation.stdout)?)
            .stderr(File::create(invocation.stderr)?);
        for (name, value) in invocation.env {
            command.env(name, value);
        }
        let mut child = command.spawn()?;
        let deadline = Instant::now() + invocation.timeout;
        loop {
            if let Some(status) = child.try_wait()? {
                return Ok(Outcome {
                    code: status.code(),
                });
            }
            if Instant::now() >= deadline {
                // A child that finished in the race keeps its status; one still running is killed and has none.
                let _ = child.kill();
                return Ok(Outcome {
                    code: child.wait()?.code(),
                });
            }
            thread::sleep(POLL_INTERVAL);
        }
    }
}

/// A dependency archive that `mao-cloud prepare` built, checked against the record it wrote.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DependencyBundle {
    /// The archive on disk, under the caller's scratch directory.
    pub archive: PathBuf,
    /// Lowercase hex SHA-256 of the archive bytes.
    pub sha256: String,
    pub size_bytes: u64,
    /// The SHA-256 of the archive's own manifest.json, as the record names it.
    pub manifest_digest: String,
}

/// Builds the dependency bundle for `commit` when its tree has a lockfile that prepare turns into a project. `tree` is
/// the commit's file list as `source::commit_paths` gives it. Otherwise returns `Ok(None)` and runs nothing: `settings`
/// is read only when a bundle is needed.
///
/// The output lands in `scratch/dependencies`, which the caller removes with the rest of its scratch once the upload has
/// returned.
pub fn prepare_for_commit(
    runner: &dyn ProcessRunner,
    repo: &Path,
    commit: &str,
    tree: &[String],
    settings: impl FnOnce() -> Result<PrepareSettings>,
    scratch: &Path,
) -> Result<Option<DependencyBundle>> {
    if !needs_dependency_bundle(tree.iter().map(String::as_str)) {
        return Ok(None);
    }
    // The commit becomes a git argument below, so it must be a full SHA before any git or process runs.
    check_commit(commit)?;
    let settings = settings()?;
    let work = scratch.join("dependencies");
    let out = work.join("out");
    let home = work.join("home");
    for dir in [&work, &out, &home] {
        new_dir(dir)?;
    }
    let git_scratch = Scratch::create()?;
    let clone = snapshot_clone(repo, commit, &git_scratch)?;
    let args = [
        OsString::from("prepare"),
        OsString::from("--repo"),
        clone.into_os_string(),
        OsString::from("--ref"),
        OsString::from(SNAPSHOT_BRANCH),
        OsString::from("--out"),
        out.as_os_str().to_owned(),
        OsString::from("--toolchain-manifest"),
        settings.toolchain_manifest.into_os_string(),
        OsString::from("--timeout-seconds"),
        OsString::from(settings.timeout_seconds.to_string()),
    ];
    let mut env = vec![("HOME", home.as_os_str().to_owned())];
    if let Some(path) = std::env::var_os("PATH") {
        env.push(("PATH", path));
    }
    if let Some(host) = std::env::var_os("DOCKER_HOST") {
        env.push(("DOCKER_HOST", host));
    }
    let stderr = work.join("stderr.txt");
    let outcome = runner
        .run(&Invocation {
            program: &settings.program,
            args: &args,
            env: &env,
            stdout: &work.join("stdout.txt"),
            stderr: &stderr,
            timeout: Duration::from_secs(
                settings.timeout_seconds.saturating_add(KILL_GRACE_SECONDS),
            ),
        })
        .map_err(|_| {
            refused(format!(
                "mao-cloud could not be started; check {PROGRAM_ENV} names an executable"
            ))
        })?;
    match outcome.code {
        Some(0) => read_bundle(&out, commit).map(Some),
        Some(1) => Err(match refusal_line(&stderr) {
            Some(reason) => refused(reason),
            None => local("mao-cloud prepare failed with status 1; no refusal line was written"),
        }),
        Some(2) => Err(refused(format!(
            "mao-cloud prepare cannot read its inputs; check {TOOLCHAIN_ENV} names a readable toolchain.json"
        ))),
        Some(code) => Err(local(format!("mao-cloud prepare exited with status {code}"))),
        None => Err(local("mao-cloud prepare was killed or stopped before it finished")),
    }
}

/// A shallow clone of `commit` on `SNAPSHOT_BRANCH`, including an unreferenced commit but not its history.
fn snapshot_clone(repo: &Path, commit: &str, scratch: &Scratch) -> Result<PathBuf> {
    let home = scratch.path();
    let clone = home.join("clone");
    Git { repo, home }.check_checkout_size(commit)?;
    let repo = fs::canonicalize(repo)
        .map_err(|error| local(format!("cannot resolve the repository path: {error}")))?;
    Git { repo: home, home }.stdout(
        &["init", "--quiet", "--", path_text(&clone)?],
        Stdio::null(),
    )?;
    Git { repo: &clone, home }.stdout(
        &[
            "fetch",
            "--quiet",
            "--depth=1",
            "--no-tags",
            "--no-recurse-submodules",
            "--",
            path_text(&repo)?,
            commit,
        ],
        Stdio::null(),
    )?;
    Git { repo: &clone, home }.stdout(
        &["checkout", "--quiet", "-b", SNAPSHOT_BRANCH, commit],
        Stdio::null(),
    )?;
    Ok(clone)
}

/// Creates a new directory that only its owner can enter, so the output prepare writes into it stays private.
fn new_dir(path: &Path) -> Result<()> {
    #[cfg(unix)]
    let created = {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(path)
    };
    #[cfg(not(unix))]
    let created = fs::create_dir(path);
    created.map_err(|error| local(format!("cannot create {}: {error}", path.display())))
}

fn path_text(path: &Path) -> Result<&str> {
    path.to_str()
        .ok_or_else(|| local("a scratch path is not UTF-8"))
}

/// The fields of `prepared.json` that the client checks. The record carries more, which the worker does not read.
#[derive(Deserialize)]
struct PreparedRecord {
    schema_version: String,
    commit: String,
    dependency_sha256: String,
    dependency_size: u64,
    manifest_digest: String,
    allow_install_scripts: bool,
}

/// Checks the record and the archive prepare wrote, the way the worker will: the commit, install scripts, the size cap
/// (before the archive is read), the archive's size and digest, then its member names.
fn read_bundle(out: &Path, commit: &str) -> Result<DependencyBundle> {
    let record_bytes = fs::read(out.join(RECORD_NAME))
        .map_err(|_| local("mao-cloud prepare wrote no readable prepared.json"))?;
    let record: PreparedRecord = serde_json::from_slice(&record_bytes)
        .map_err(|_| local("the prepared record is not in the expected shape"))?;
    if record.schema_version != RECORD_SCHEMA {
        return Err(local("the prepared record names an unknown schema"));
    }
    if record.commit != commit {
        return Err(refused(
            "the prepared record names a different commit than the one submitted",
        ));
    }
    if record.allow_install_scripts {
        return Err(refused(
            "the prepared record allows install scripts, which the client does not permit",
        ));
    }
    if record.dependency_size > MAX_DEPENDENCY_BYTES {
        return Err(refused(
            "the dependency archive is larger than the 200 MiB the cloud admits",
        ));
    }
    let archive = out.join(ARCHIVE_NAME);
    let mut bytes = Vec::new();
    File::open(&archive)
        .and_then(|file| file.take(MAX_DEPENDENCY_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|_| local("mao-cloud prepare wrote no readable dependency archive"))?;
    if bytes.len() as u64 > MAX_DEPENDENCY_BYTES {
        return Err(refused(
            "the dependency archive is larger than the 200 MiB the cloud admits",
        ));
    }
    if bytes.len() as u64 != record.dependency_size
        || sha256_hex(&bytes) != record.dependency_sha256
    {
        return Err(refused(
            "the dependency archive differs from its prepared record in size or sha256",
        ));
    }
    for member in archive_member_names(&bytes)? {
        if credential_member(&member) {
            return Err(refused(format!(
                "the dependency archive holds a credential-named member, {member}; remove it from the dependency sources"
            )));
        }
    }
    Ok(DependencyBundle {
        archive,
        sha256: record.dependency_sha256,
        size_bytes: record.dependency_size,
        manifest_digest: record.manifest_digest,
    })
}

/// The reason on prepare's `mao-cloud: refused: <reason>` line, or `None` when stderr has no such line. An uncaught
/// exception in mao-cloud also exits 1, so only that line makes the exit a refusal.
fn refusal_line(stderr: &Path) -> Option<String> {
    let mut bytes = Vec::new();
    // An unreadable stderr has no refusal line, so the exit is a local failure.
    let _ =
        File::open(stderr).and_then(|file| file.take(DIAGNOSTIC_MAX_BYTES).read_to_end(&mut bytes));
    let text = String::from_utf8_lossy(&bytes);
    let reason = text
        .lines()
        .find_map(|line| line.strip_prefix(REFUSED_PREFIX));
    reason.map(str::to_owned)
}

/// Whether an archive member is a credential file: its basename, in any case, is one of `CREDENTIAL_MEMBERS`.
pub fn credential_member(name: &str) -> bool {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    CREDENTIAL_MEMBERS
        .iter()
        .any(|credential| base.eq_ignore_ascii_case(credential))
}

/// The names of every non-directory member of a tar archive, read from its headers: a USTAR name (joined to its prefix
/// when the magic is POSIX `ustar\0`), a PAX `path` record, or a GNU long name. A truncated archive, a header whose
/// checksum or number does not parse, and a global PAX header are refused; the last would rename every member after it.
pub fn archive_member_names(archive: &[u8]) -> Result<Vec<String>> {
    let mut names = Vec::new();
    // The name an extension header gave the next member.
    let mut pending: Option<String> = None;
    let mut offset = 0;
    while offset < archive.len() {
        let header = archive
            .get(offset..offset + TAR_BLOCK)
            .ok_or_else(truncated)?;
        // A zero block ends the archive, as it does for tarfile.
        if header.iter().all(|&byte| byte == 0) {
            break;
        }
        verify_checksum(header)?;
        let size = usize::try_from(octal(&header[124..136])?).map_err(|_| malformed())?;
        let start = offset + TAR_BLOCK;
        let end = start.checked_add(size).ok_or_else(truncated)?;
        let data = archive.get(start..end).ok_or_else(truncated)?;
        match header[156] {
            b'x' => {
                if let Some(path) = pax_path(data)? {
                    pending = Some(path);
                }
            }
            b'L' => pending = Some(nul_terminated(data)),
            // A long link name belongs to a link target, not to a member.
            b'K' => {}
            b'g' => {
                return Err(refused(
                    "the archive has a global PAX header, which is refused",
                ))
            }
            // A directory holds no credential, so its name is not listed.
            b'5' => pending = None,
            _ => names.push(pending.take().unwrap_or_else(|| ustar_name(header))),
        }
        offset = start + size.div_ceil(TAR_BLOCK) * TAR_BLOCK;
    }
    Ok(names)
}

/// A header's checksum: the sum of its bytes, with the checksum field counted as spaces.
pub(crate) fn verify_checksum(header: &[u8]) -> Result<()> {
    let stored = octal(&header[148..156])?;
    let summed: u64 = header
        .iter()
        .enumerate()
        .map(|(index, &byte)| {
            if (148..156).contains(&index) {
                u64::from(b' ')
            } else {
                u64::from(byte)
            }
        })
        .sum();
    if summed == stored {
        Ok(())
    } else {
        Err(refused(
            "the archive has a header whose checksum does not match",
        ))
    }
}

/// A tar number: optional leading spaces, octal digits, then only NULs or spaces. Anything else is malformed.
pub(crate) fn octal(field: &[u8]) -> Result<u64> {
    let start = field.iter().take_while(|&&byte| byte == b' ').count();
    let digits = field[start..]
        .iter()
        .take_while(|&&byte| (b'0'..=b'7').contains(&byte))
        .count();
    let rest = &field[start + digits..];
    if digits == 0 || !rest.iter().all(|&byte| byte == 0 || byte == b' ') {
        return Err(malformed());
    }
    field[start..start + digits]
        .iter()
        .try_fold(0u64, |value, &byte| {
            value.checked_mul(8)?.checked_add(u64::from(byte - b'0'))
        })
        .ok_or_else(malformed)
}

/// The `path` record of a PAX extended header. Each record is `<length> <key>=<value>` and a newline, and `<length>`
/// counts the whole record. The last `path` record wins.
fn pax_path(mut data: &[u8]) -> Result<Option<String>> {
    let mut path = None;
    while !data.is_empty() {
        let space = data
            .iter()
            .position(|&byte| byte == b' ')
            .ok_or_else(malformed)?;
        let length = std::str::from_utf8(&data[..space])
            .ok()
            .and_then(|text| text.parse::<usize>().ok())
            .ok_or_else(malformed)?;
        if length <= space + 1 || length > data.len() {
            return Err(malformed());
        }
        let record = data[space + 1..length]
            .strip_suffix(b"\n")
            .ok_or_else(malformed)?;
        if let Some(value) = record.strip_prefix(b"path=") {
            path = Some(String::from_utf8_lossy(value).into_owned());
        }
        data = &data[length..];
    }
    Ok(path)
}

/// The name a USTAR header carries. The prefix field joins the name only under the POSIX magic; GNU's magic keeps times
/// where a prefix would be.
fn ustar_name(header: &[u8]) -> String {
    let name = nul_terminated(&header[..100]);
    if &header[257..263] == b"ustar\0" {
        let prefix = nul_terminated(&header[345..500]);
        if !prefix.is_empty() {
            return format!("{prefix}/{name}");
        }
    }
    name
}

/// The bytes up to the first NUL, as text. Non-UTF-8 bytes become U+FFFD, which changes no ASCII name.
fn nul_terminated(bytes: &[u8]) -> String {
    let end = bytes
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

fn refused(message: impl Into<String>) -> Error {
    Error::Refused(message.into())
}

fn local(message: impl Into<String>) -> Error {
    Error::Local(message.into())
}

fn truncated() -> Error {
    refused("the archive is truncated")
}

fn malformed() -> Error {
    refused("the archive has a malformed header")
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use serde_json::{json, Value};
    use sha2::{Digest, Sha256};

    use super::*;
    use crate::source::commit_paths;
    use crate::source::tests::{git, repository};

    /// A runner that answers each invocation with `run`.
    struct Script<F>(F);

    impl<F> ProcessRunner for Script<F>
    where
        F: Fn(&Invocation<'_>) -> io::Result<Outcome>,
    {
        fn run(&self, invocation: &Invocation<'_>) -> io::Result<Outcome> {
            (self.0)(invocation)
        }
    }

    /// SHA-256 as lowercase hex, computed here rather than through the module under test.
    fn hex_sha256(bytes: &[u8]) -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    fn test_settings() -> PrepareSettings {
        PrepareSettings {
            program: PathBuf::from("mao-cloud"),
            toolchain_manifest: PathBuf::from("/opt/toolchain.json"),
            timeout_seconds: 1800,
        }
    }

    /// The value after `name` in a mao-cloud invocation.
    fn flag<'a>(args: &'a [OsString], name: &str) -> &'a Path {
        let index = args
            .iter()
            .position(|arg| arg.to_str() == Some(name))
            .expect("the flag is passed");
        Path::new(&args[index + 1])
    }

    /// The record `mao-cloud prepare` writes for `archive` at `commit`, with the fields the client reads.
    fn record(commit: &str, archive: &[u8]) -> Value {
        json!({
            "schema_version": "mao-prepared-package/v1",
            "commit": commit,
            "dependency_sha256": hex_sha256(archive),
            "dependency_size": archive.len(),
            "manifest_digest": hex_sha256(b"manifest.json"),
            "allow_install_scripts": false,
        })
    }

    /// A repository whose commit holds a lockfile, so a bundle is needed, with the commit and its tree as the caller
    /// lists them.
    fn locked() -> (tempfile::TempDir, String, Vec<String>) {
        let (repo, commit) = repository(&[("Cargo.lock", "version = 4\n"), ("src/lib.rs", "\n")]);
        let tree = commit_paths(repo.path(), &commit).expect("the tree is listed");
        (repo, commit, tree)
    }

    /// A stand-in for mao-cloud: it writes `record`, and `archive` when given, into its `--out` directory, and exits 0.
    fn mao_cloud(record: Value, archive: Option<Vec<u8>>) -> Box<dyn ProcessRunner> {
        Box::new(Script(
            move |invocation: &Invocation<'_>| -> io::Result<Outcome> {
                let out = flag(invocation.args, "--out");
                if let Some(bytes) = &archive {
                    fs::write(out.join("dependencies.tar"), bytes).expect("the archive is written");
                }
                fs::write(out.join("prepared.json"), record.to_string())
                    .expect("the record is written");
                Ok(Outcome { code: Some(0) })
            },
        ))
    }

    /// The refusal `prepare_for_commit` returns when mao-cloud writes `prepared` and `archive` and exits 0.
    fn refusal(
        repo: &Path,
        commit: &str,
        tree: &[String],
        prepared: Value,
        archive: Option<Vec<u8>>,
    ) -> Error {
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let runner = mao_cloud(prepared, archive);
        prepare_for_commit(
            runner.as_ref(),
            repo,
            commit,
            tree,
            || Ok(test_settings()),
            scratch.path(),
        )
        .expect_err("the record is refused")
    }

    /// PAX and GNU helpers and a USTAR writer, so the reader is tested on archives built here, not by the code under test.
    const POSIX: &[u8] = b"ustar\x0000";
    const GNU: &[u8] = b"ustar  \0";

    /// One USTAR header: name and prefix fields, the magic, the type, and the size, with a valid checksum.
    fn header(
        name: &[u8],
        prefix: &[u8],
        magic: &[u8],
        typeflag: u8,
        size: usize,
    ) -> [u8; TAR_BLOCK] {
        let mut block = [0u8; TAR_BLOCK];
        block[..name.len()].copy_from_slice(name);
        block[100..108].copy_from_slice(b"0000644\0");
        block[124..136].copy_from_slice(format!("{size:011o}\0").as_bytes());
        block[156] = typeflag;
        block[257..265].copy_from_slice(magic);
        block[345..345 + prefix.len()].copy_from_slice(prefix);
        seal(&mut block);
        block
    }

    /// Writes a header's checksum: the sum of its bytes with the checksum field counted as spaces.
    fn seal(block: &mut [u8; TAR_BLOCK]) {
        block[148..156].fill(b' ');
        let sum: u32 = block.iter().map(|&byte| u32::from(byte)).sum();
        block[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    }

    /// One entry: its header, its data, and zero padding to whole blocks.
    fn entry(name: &[u8], prefix: &[u8], magic: &[u8], typeflag: u8, data: &[u8]) -> Vec<u8> {
        let mut bytes = header(name, prefix, magic, typeflag, data.len()).to_vec();
        bytes.extend_from_slice(data);
        bytes.resize(bytes.len().next_multiple_of(TAR_BLOCK), 0);
        bytes
    }

    /// A regular POSIX USTAR member.
    fn ustar(prefix: &str, name: &str, data: &[u8]) -> Vec<u8> {
        entry(name.as_bytes(), prefix.as_bytes(), POSIX, b'0', data)
    }

    /// The entries followed by the two zero blocks that end a tar archive.
    fn tar(parts: &[Vec<u8>]) -> Vec<u8> {
        let mut archive = parts.concat();
        archive.resize(archive.len() + 2 * TAR_BLOCK, 0);
        archive
    }

    /// One PAX record: a decimal length that counts the whole record, then `key=value` and a newline.
    fn pax_record(key: &str, value: &str) -> Vec<u8> {
        let rest = format!(" {key}={value}\n");
        let mut length = rest.len();
        while length != rest.len() + length.to_string().len() {
            length = rest.len() + length.to_string().len();
        }
        format!("{length}{rest}").into_bytes()
    }

    #[test]
    fn a_tree_without_a_lockfile_runs_nothing_and_reads_no_settings() {
        let (repo, commit) = repository(&[("src/lib.rs", "pub fn f() {}\n")]);
        let tree = commit_paths(repo.path(), &commit).expect("the tree is listed");
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let runner = Script(|_: &Invocation<'_>| -> io::Result<Outcome> {
            panic!("mao-cloud must not run for a tree without a lockfile")
        });
        let bundle = prepare_for_commit(
            &runner,
            repo.path(),
            &commit,
            &tree,
            || panic!("the settings are read only when a bundle is needed"),
            scratch.path(),
        )
        .expect("no refusal");
        assert!(bundle.is_none());
        assert_eq!(
            fs::read_dir(scratch.path())
                .expect("the scratch directory")
                .count(),
            0,
            "nothing is written"
        );
    }

    #[test]
    fn a_commit_that_is_not_a_full_sha_is_refused_before_settings_or_any_process() {
        let (repo, _, tree) = locked();
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let never = Script(|_: &Invocation<'_>| -> io::Result<Outcome> {
            panic!("mao-cloud must not run for a ref name")
        });
        let err = prepare_for_commit(
            &never,
            repo.path(),
            "main",
            &tree,
            || panic!("the settings are not read for a ref name"),
            scratch.path(),
        )
        .expect_err("a ref name is refused");
        assert!(matches!(&err, Error::Refused(_)), "{err}");
    }

    #[test]
    fn preparation_refuses_an_oversized_checkout_before_running_the_child() {
        let (repo, _) = repository(&[("Cargo.lock", "version = 4\n")]);
        let blob = repo.path().join("blob");
        fs::write(&blob, vec![0; 1024 * 1024]).expect("write compressible blob");
        let oid = git(repo.path(), &["hash-object", "-w", "blob"]);
        let lockfile = git(repo.path(), &["rev-parse", "HEAD:Cargo.lock"]);
        let mut child = Command::new("git")
            .current_dir(repo.path())
            .args(["mktree"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("git mktree runs");
        let mut input = child.stdin.take().expect("mktree input");
        writeln!(input, "100644 blob {lockfile}\tCargo.lock").expect("lockfile entry");
        for index in 0..1025 {
            writeln!(input, "100644 blob {oid}\tfile{index:04}").expect("tree entry");
        }
        drop(input);
        let output = child.wait_with_output().expect("mktree finishes");
        assert!(output.status.success());
        let tree = String::from_utf8(output.stdout).expect("tree id");
        let commit = git(
            repo.path(),
            &["commit-tree", tree.trim(), "-m", "large tree"],
        );
        let paths = commit_paths(repo.path(), &commit).expect("commit paths");
        let scratch = tempfile::tempdir().expect("scratch directory");
        let runner = Script(|_: &Invocation<'_>| -> io::Result<Outcome> {
            panic!("mao-cloud must not run for an oversized checkout")
        });
        let error = prepare_for_commit(
            &runner,
            repo.path(),
            &commit,
            &paths,
            || Ok(test_settings()),
            scratch.path(),
        )
        .expect_err("oversized checkout is refused");
        assert!(
            matches!(&error, Error::Refused(message) if message.contains("unpacked checkout content exceeds")),
            "{error}"
        );
    }

    #[test]
    fn snapshot_keeps_the_pinned_commit_without_its_history() {
        let (repo, parent) = repository(&[("Cargo.lock", "version = 4\n")]);
        fs::write(repo.path().join("Cargo.lock"), "version = 5\n").unwrap();
        git(repo.path(), &["add", "Cargo.lock"]);
        git(repo.path(), &["commit", "-m", "pinned"]);
        let commit = git(repo.path(), &["rev-parse", "HEAD"]);
        git(repo.path(), &["reset", "--hard", &parent]);
        let scratch = Scratch::create().unwrap();
        let clone = snapshot_clone(repo.path(), &commit, &scratch).unwrap();
        assert_eq!(git(&clone, &["rev-parse", "HEAD"]), commit);
        assert_eq!(
            git(&clone, &["rev-parse", "--is-shallow-repository"]),
            "true"
        );
        assert!(!Command::new("git")
            .current_dir(&clone)
            .args(["cat-file", "-e", &parent])
            .status()
            .unwrap()
            .success());
    }

    #[test]
    fn a_lockfile_tree_is_prepared_from_a_clone_of_the_commit_and_returns_its_bundle() {
        let (repo, commit, tree) = locked();
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let archive = tar(&[ustar("vendor/serde", "Cargo.toml", b"[package]\n")]);
        let prepared = record(&commit, &archive);
        let runner = Script(|invocation: &Invocation<'_>| -> io::Result<Outcome> {
            assert_eq!(invocation.args[0].to_str(), Some("prepare"));
            let clone = flag(invocation.args, "--repo");
            assert_ne!(
                clone,
                repo.path(),
                "prepare never runs in the user's repository"
            );
            assert_eq!(
                git(clone, &["rev-parse", "--abbrev-ref", "HEAD"]),
                "mao-snapshot"
            );
            assert_eq!(git(clone, &["rev-parse", "HEAD"]), commit);
            assert_eq!(git(clone, &["status", "--porcelain"]), "");
            assert_eq!(
                flag(invocation.args, "--ref").to_str(),
                Some("mao-snapshot")
            );
            assert_eq!(
                flag(invocation.args, "--timeout-seconds").to_str(),
                Some("1800")
            );
            assert!(invocation
                .args
                .iter()
                .all(|arg| arg.to_str() != Some("--allow-install-scripts")));
            assert!(invocation
                .env
                .iter()
                .all(|(name, _)| ["HOME", "PATH", "DOCKER_HOST"].contains(name)));
            let out = flag(invocation.args, "--out");
            fs::write(out.join("dependencies.tar"), &archive).expect("the archive is written");
            fs::write(out.join("prepared.json"), prepared.to_string())
                .expect("the record is written");
            Ok(Outcome { code: Some(0) })
        });

        let bundle = prepare_for_commit(
            &runner,
            repo.path(),
            &commit,
            &tree,
            || Ok(test_settings()),
            scratch.path(),
        )
        .expect("the bundle is prepared")
        .expect("a bundle is needed");
        assert_eq!(
            bundle.archive,
            scratch.path().join("dependencies/out/dependencies.tar")
        );
        assert_eq!(bundle.sha256, hex_sha256(&archive));
        assert_eq!(bundle.size_bytes, archive.len() as u64);
        assert_eq!(bundle.manifest_digest, hex_sha256(b"manifest.json"));
        assert_eq!(
            fs::read(&bundle.archive).expect("the archive is on disk"),
            archive
        );
    }

    #[test]
    fn a_refused_exit_surfaces_the_reason_on_its_refusal_line() {
        let (repo, commit, tree) = locked();
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let refusing = Script(|invocation: &Invocation<'_>| -> io::Result<Outcome> {
            fs::write(
                invocation.stderr,
                "warn: noisy\nmao-cloud: refused: Cargo.toml has no Cargo.lock beside it\n",
            )
            .expect("the stderr is written");
            Ok(Outcome { code: Some(1) })
        });
        let err = prepare_for_commit(
            &refusing,
            repo.path(),
            &commit,
            &tree,
            || Ok(test_settings()),
            scratch.path(),
        )
        .expect_err("refused");
        let Error::Refused(reason) = &err else {
            panic!("expected a refusal, got {err}");
        };
        assert_eq!(reason, "Cargo.toml has no Cargo.lock beside it");
    }

    #[test]
    fn an_exit_one_without_a_refusal_line_is_a_fault() {
        let (repo, commit, tree) = locked();
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let silent =
            Script(|_: &Invocation<'_>| -> io::Result<Outcome> { Ok(Outcome { code: Some(1) }) });
        let err = prepare_for_commit(
            &silent,
            repo.path(),
            &commit,
            &tree,
            || Ok(test_settings()),
            scratch.path(),
        )
        .expect_err("the exit is a fault");
        let Error::Local(message) = &err else {
            panic!("expected a local fault, got {err}");
        };
        assert_eq!(
            message,
            "mao-cloud prepare failed with status 1; no refusal line was written"
        );
    }

    #[test]
    fn exit_two_names_the_toolchain_setting() {
        let (repo, commit, tree) = locked();
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let unreadable =
            Script(|_: &Invocation<'_>| -> io::Result<Outcome> { Ok(Outcome { code: Some(2) }) });
        let err = prepare_for_commit(
            &unreadable,
            repo.path(),
            &commit,
            &tree,
            || Ok(test_settings()),
            scratch.path(),
        )
        .expect_err("refused");
        assert!(
            matches!(&err, Error::Refused(m) if m.contains("AGENT_ORCH_MAO_CLOUD_TOOLCHAIN")),
            "{err}"
        );
    }

    #[test]
    fn a_record_over_the_cap_is_refused_before_the_archive_is_read() {
        let (repo, commit, tree) = locked();
        let mut prepared = record(&commit, b"");
        prepared["dependency_size"] = json!(MAX_DEPENDENCY_BYTES + 1);
        // No archive is written, so a read would fail as a fault; the refusal proves the size check came first.
        let err = refusal(repo.path(), &commit, &tree, prepared, None);
        assert!(
            matches!(&err, Error::Refused(m) if m.contains("200 MiB")),
            "{err}"
        );
    }

    #[test]
    fn an_archive_that_differs_from_its_record_is_refused() {
        let (repo, commit, tree) = locked();
        let archive = tar(&[ustar("", "placeholder", b"data")]);
        let mut longer = record(&commit, &archive);
        longer["dependency_size"] = json!(archive.len() + 1);
        let mut other = record(&commit, &archive);
        other["dependency_sha256"] = json!(hex_sha256(b"other bytes"));
        for prepared in [longer, other] {
            let err = refusal(repo.path(), &commit, &tree, prepared, Some(archive.clone()));
            assert!(
                matches!(&err, Error::Refused(m) if m.contains("differs")),
                "{err}"
            );
        }
    }

    #[test]
    fn a_credential_named_member_is_refused_even_under_a_pax_name() {
        let (repo, commit, tree) = locked();
        let hidden = entry(
            b"PaxHeader/member",
            b"",
            POSIX,
            b'x',
            &pax_record("path", "vendor/x/.npmrc"),
        );
        let archive = tar(&[hidden, ustar("", "placeholder", b"token=abc")]);
        let prepared = record(&commit, &archive);
        let err = refusal(repo.path(), &commit, &tree, prepared, Some(archive));
        assert!(
            matches!(&err, Error::Refused(m) if m.contains("vendor/x/.npmrc")),
            "{err}"
        );
    }

    #[test]
    fn a_record_for_another_commit_or_that_allows_install_scripts_is_refused() {
        let (repo, commit, tree) = locked();
        let archive = tar(&[ustar("", "placeholder", b"data")]);
        let mut other_commit = record(&commit, &archive);
        other_commit["commit"] = json!("f".repeat(40));
        let err = refusal(
            repo.path(),
            &commit,
            &tree,
            other_commit,
            Some(archive.clone()),
        );
        assert!(
            matches!(&err, Error::Refused(m) if m.contains("different commit")),
            "{err}"
        );

        let mut scripts = record(&commit, &archive);
        scripts["allow_install_scripts"] = json!(true);
        let err = refusal(repo.path(), &commit, &tree, scripts, Some(archive));
        assert!(
            matches!(&err, Error::Refused(m) if m.contains("install scripts")),
            "{err}"
        );
    }

    #[test]
    fn a_child_that_is_killed_is_a_fault_and_one_that_cannot_start_is_a_refusal() {
        let (repo, commit, tree) = locked();
        let killed =
            Script(|_: &Invocation<'_>| -> io::Result<Outcome> { Ok(Outcome { code: None }) });
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let err = prepare_for_commit(
            &killed,
            repo.path(),
            &commit,
            &tree,
            || Ok(test_settings()),
            scratch.path(),
        )
        .expect_err("the child is killed");
        assert!(
            matches!(&err, Error::Local(m) if m.contains("killed")),
            "{err}"
        );

        let missing = Script(|_: &Invocation<'_>| -> io::Result<Outcome> {
            Err(io::Error::new(io::ErrorKind::NotFound, "no such program"))
        });
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let err = prepare_for_commit(
            &missing,
            repo.path(),
            &commit,
            &tree,
            || Ok(test_settings()),
            scratch.path(),
        )
        .expect_err("the program cannot start");
        assert!(
            matches!(&err, Error::Refused(m) if m.contains("AGENT_ORCH_MAO_CLOUD")),
            "{err}"
        );
    }

    #[test]
    fn the_toolchain_setting_is_required_and_the_program_defaults() {
        let refusal = settings_from(None, None).expect_err("the toolchain setting is required");
        assert!(
            matches!(&refusal, Error::Refused(m) if m.contains("AGENT_ORCH_MAO_CLOUD_TOOLCHAIN")),
            "{refusal}"
        );
        let defaulted = settings_from(
            Some(OsString::new()),
            Some(OsString::from("/opt/toolchain.json")),
        )
        .expect("the settings are read");
        assert_eq!(defaulted.program, PathBuf::from("mao-cloud"));
        assert_eq!(
            defaulted.toolchain_manifest,
            PathBuf::from("/opt/toolchain.json")
        );
        assert_eq!(defaulted.timeout_seconds, 1800);
        let given = settings_from(
            Some(OsString::from("/usr/local/bin/mao-cloud")),
            Some(OsString::from("/opt/toolchain.json")),
        )
        .expect("the settings are read");
        assert_eq!(given.program, PathBuf::from("/usr/local/bin/mao-cloud"));
    }

    #[test]
    fn ustar_members_take_their_prefix_and_gnu_headers_do_not() {
        let archive = tar(&[
            ustar("vendor/serde", "lib.rs", b""),
            ustar("", "README.md", b"hi"),
            // GNU keeps access and change times where USTAR keeps a prefix, so those bytes are never read as one.
            entry(b"Cargo.toml", b"00000000000", GNU, b'0', b""),
        ]);
        assert_eq!(
            archive_member_names(&archive).expect("the archive is readable"),
            ["vendor/serde/lib.rs", "README.md", "Cargo.toml"]
        );
    }

    #[test]
    fn a_pax_path_or_a_gnu_long_name_names_the_member_that_follows() {
        let pax_name = format!("pax/{}/.npmrc", "nested/".repeat(20));
        let gnu_name = format!("gnu/{}/settings.xml", "nested/".repeat(20));
        let mut gnu_data = gnu_name.clone().into_bytes();
        gnu_data.push(0);
        let archive = tar(&[
            entry(
                b"PaxHeader/member",
                b"",
                POSIX,
                b'x',
                &pax_record("path", &pax_name),
            ),
            ustar("", "placeholder", b""),
            entry(b"././@LongLink", b"", GNU, b'L', &gnu_data),
            entry(b"placeholder", b"", GNU, b'0', b""),
        ]);
        assert_eq!(
            archive_member_names(&archive).expect("the archive is readable"),
            [pax_name, gnu_name]
        );
    }

    #[test]
    fn a_directory_named_like_a_credential_is_not_listed() {
        let archive = tar(&[
            entry(b"credentials", b"", POSIX, b'5', b""),
            ustar("creds", "credentials", b"[default]\n"),
        ]);
        assert_eq!(
            archive_member_names(&archive).expect("the archive is readable"),
            ["creds/credentials"]
        );
    }

    #[test]
    fn truncated_archives_and_malformed_headers_are_refused() {
        let rejected = |bytes: &[u8]| matches!(archive_member_names(bytes), Err(Error::Refused(_)));
        let whole = tar(&[ustar("", "a.txt", b"hello world")]);
        assert!(rejected(&whole[..TAR_BLOCK + 3]), "the data is cut short");
        assert!(rejected(&whole[..100]), "the header is cut short");

        let mut octal_size = header(b"a.txt", b"", POSIX, b'0', 0);
        octal_size[124..136].copy_from_slice(b"00000000x09\0");
        seal(&mut octal_size);
        assert!(
            rejected(&tar(&[octal_size.to_vec()])),
            "a size that is not octal"
        );

        let mut damaged = ustar("", "a.txt", b"");
        damaged[0] = b'b';
        assert!(
            rejected(&tar(&[damaged])),
            "a header whose checksum does not match"
        );

        let global = entry(
            b"pax_global_header",
            b"",
            POSIX,
            b'g',
            &pax_record("comment", "x"),
        );
        assert!(rejected(&tar(&[global])), "a global PAX header");
    }

    #[test]
    fn credential_members_are_recognized_by_basename_in_any_case() {
        for name in [
            ".npmrc",
            "packages/app/.NPMRC",
            "home/worker/.git-credentials",
            "vendor/settings.xml",
            "tools/NuGet.Config",
            "creds/credentials",
            ".cargo/credentials.toml",
            "pip.conf",
            "_netrc",
        ] {
            assert!(credential_member(name), "{name}");
        }
        for name in [
            "package.json",
            "npmrc.md",
            "credentials.txt",
            "vendor/npmrc/lib.rs",
            "src/settings.xml.bak",
        ] {
            assert!(!credential_member(name), "{name}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_system_runner_redirects_output_and_reports_the_exit_code() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let (stdout, stderr) = (dir.path().join("stdout.txt"), dir.path().join("stderr.txt"));
        let args = [OsString::from("-c"), OsString::from("printf hello; exit 7")];
        let outcome = SystemRunner
            .run(&Invocation {
                program: Path::new("/bin/sh"),
                args: &args,
                env: &[],
                stdout: &stdout,
                stderr: &stderr,
                timeout: Duration::from_secs(30),
            })
            .expect("sh runs");
        assert_eq!(outcome.code, Some(7));
        assert_eq!(fs::read_to_string(&stdout).expect("stdout"), "hello");
    }

    #[cfg(unix)]
    #[test]
    fn a_child_past_its_deadline_is_killed() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let (stdout, stderr) = (dir.path().join("stdout.txt"), dir.path().join("stderr.txt"));
        let args = [OsString::from("30")];
        let started = Instant::now();
        let outcome = SystemRunner
            .run(&Invocation {
                program: Path::new("/bin/sleep"),
                args: &args,
                env: &[],
                stdout: &stdout,
                stderr: &stderr,
                timeout: Duration::from_millis(200),
            })
            .expect("sleep runs");
        assert_eq!(outcome.code, None, "a killed child has no exit code");
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "the child is killed at its deadline"
        );
    }
}
