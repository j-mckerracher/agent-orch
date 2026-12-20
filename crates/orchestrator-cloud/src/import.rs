//! Result import: verify a finished run's returned archive, then create its local review ref.
//!
//! The archive comes from a remote worker, so every byte is hostile. `fetch` reads the run over the
//! control API and downloads each archive part through its signed GET, checking the recorded size
//! and sha256 before use. The result, the manifest, the source, the base, and the bundle header must
//! all describe one attempt. `create_review_ref` then brings the bundle's objects into a repository
//! with fsck on, applies the strict tree profile, stamps the commits through a `ReviewStamp`, and creates the branch
//! create-only at the stamped commit. Neither step makes a worktree.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::Command;

use orchestrator_git::{is_safe_branch_name, slot_git_command};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::api::Client;
use crate::error::{Error, Result};

const ARCHIVE_SCHEMA: &str = "mao-result-archive/v1";
const MANIFEST: &str = "manifest.json";
const BUNDLE: &str = "return.bundle";
const TESTS: &str = "tests.json";
/// The five parts a result archive lists. Only these names are ever requested.
const PARTS: [&str; 5] = ["agent-final.json", MANIFEST, BUNDLE, "run.log", TESTS];
/// The largest part a result may record, and the return bundle's own cap. A larger recorded size is
/// refused before any GET, so a hostile size cannot make a download allocate more than this.
const MAX_PART_BYTES: u64 = 200 * 1024 * 1024;
/// A bundle header is a magic line, one prerequisite, one ref, and a blank line. Reading stops here.
const MAX_HEADER_BYTES: u64 = 64 * 1024;
const HEADER_MAGIC: &[u8] = b"# v2 git bundle\n";
const ZERO_OID: &str = "0000000000000000000000000000000000000000";
/// Limits on the returned tree: the source-intake defaults, applied to what a worker returns.
const MAX_TREE_ENTRIES: usize = 50_000;
const MAX_TREE_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_PATH_BYTES: usize = 1024;
/// A `.gitattributes` token that names a driver: `filter`, `diff` or `merge`, bare or with a value.
/// Git reads an attribute after whitespace, or directly after the closing quote of a quoted pattern.
const DRIVER_ATTRIBUTE: &str = r#"(^|[[:space:]"])(filter|diff|merge)([[:space:]=]|$)"#;
/// Every attributes file at any depth, in any letter case. A case-insensitive volume reads
/// `.GITATTRIBUTES` as `.gitattributes`, so the match ignores case.
const ATTRIBUTES_FILES: &str = ":(glob,icase)**/.gitattributes";

/// A verified result. `bundle` is the verified return bundle, written under the destination.
/// `result` is the RunResultDocument JSON as the service sent it.
#[derive(Debug, Clone)]
pub struct FetchedResult {
    pub run_id: String,
    pub attempt: u32,
    pub base_sha: String,
    pub final_sha: String,
    pub bundle: PathBuf,
    pub result: Value,
}

/// A local review branch and the commit it names. `branch` is `cloud-review/<run_id>-a<attempt>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewRef {
    pub branch: String,
    pub sha: String,
    pub base_sha: String,
}

/// The run facts from `GET /v1/runs/{id}` and from the downloads reply.
#[derive(Deserialize)]
struct RunView {
    run_id: String,
    owner_id: String,
    state: String,
    attempt: u32,
}

/// One archive part as the result document and the manifest list it.
#[derive(Deserialize, PartialEq)]
struct Part {
    name: String,
    sha256: String,
    size_bytes: u64,
}

#[derive(Deserialize)]
struct SignedGet {
    url: String,
}

/// `GET /v1/runs/{id}/artifacts`. `downloads` is empty, or holds one signed GET per part.
#[derive(Deserialize)]
struct Downloads {
    run: RunView,
    result: Value,
    base_sha: String,
    source_sha256: String,
    #[serde(default)]
    downloads: HashMap<String, SignedGet>,
}

/// The RunResultDocument fields the import checks.
#[derive(Deserialize)]
struct ResultDoc {
    run_id: String,
    attempt: u32,
    fence: u64,
    claim_id: String,
    outcome: String,
    commit_sha: Option<String>,
    artifacts: Vec<Part>,
}

/// The archive manifest, `mao-result-archive/v1`.
#[derive(Deserialize)]
struct Manifest {
    schema: String,
    run_id: String,
    attempt: u32,
    fence: u64,
    claim_id: String,
    repository: String,
    base_sha: String,
    final_sha: Option<String>,
    complete: bool,
    independent_verification: bool,
    tests: Value,
    artifacts: Vec<Part>,
}

struct ReturnHeader {
    tip: String,
    ref_name: String,
}

/// Verified downloads for one finished run, written under `dest`. Writes no refs.
pub fn fetch(client: &Client, run_id: &str, dest: &Path) -> Result<FetchedResult> {
    if !is_run_id(run_id) {
        return Err(refused("the run id does not match the protocol pattern"));
    }
    let run: RunView = parse(client.get_run(run_id)?.into_body()?, "run reply")?;
    let (outcome, complete) = match run.state.as_str() {
        "succeeded" => ("succeeded", true),
        "failed" => ("failed", false),
        "timed_out" | "cancelled" => {
            return Err(refused("the run ended without a result to import"));
        }
        _ => {
            return Err(refused(
                "the run has not finished, so its result is not ready",
            ))
        }
    };
    let downloads: Downloads = parse(
        client.get_downloads(run_id)?.into_body()?,
        "downloads reply",
    )?;
    // The client holds no owner id. The service filters both reads by owner, and they must agree.
    if run.run_id != run_id
        || downloads.run.run_id != run_id
        || downloads.run.owner_id != run.owner_id
        || downloads.run.attempt != run.attempt
    {
        return Err(refused(
            "the run replies disagree on the run, owner, or attempt",
        ));
    }
    let result: ResultDoc = parse(downloads.result.clone(), "result")?;
    if result.run_id != run_id
        || result.attempt == 0
        || result.attempt != run.attempt
        || result.outcome != outcome
    {
        return Err(refused(
            "the stored result does not describe this finished attempt",
        ));
    }
    let final_sha = result
        .commit_sha
        .clone()
        .ok_or_else(|| refused("the result names no final commit"))?;
    if result.artifacts.len() != PARTS.len()
        || !PARTS
            .iter()
            .all(|name| result.artifacts.iter().any(|part| part.name == *name))
    {
        return Err(refused("the result names no complete result archive"));
    }

    let mut parts = HashMap::new();
    for part in &result.artifacts {
        if part.size_bytes > MAX_PART_BYTES {
            return Err(refused(
                "a result artifact is larger than the archive limit",
            ));
        }
        let signed = downloads
            .downloads
            .get(&part.name)
            .ok_or_else(|| refused("the result archive has no signed download for a part"))?;
        let data = client
            .fetch_signed(&signed.url, part.size_bytes)?
            .ok_or_else(|| refused("a result artifact is missing from storage"))?;
        if data.len() as u64 != part.size_bytes
            || !sha256_hex(&data).eq_ignore_ascii_case(&part.sha256)
        {
            return Err(refused(
                "a result artifact does not match its recorded checksum",
            ));
        }
        parts.insert(part.name.clone(), data);
    }

    let manifest_bytes = take(&mut parts, MANIFEST)?;
    let tests_bytes = take(&mut parts, TESTS)?;
    let bundle = take(&mut parts, BUNDLE)?;
    let manifest: Manifest = serde_json::from_slice(&manifest_bytes).map_err(|_| bad_manifest())?;
    let tests: Value = serde_json::from_slice(&tests_bytes).map_err(|_| bad_manifest())?;
    if manifest.schema != ARCHIVE_SCHEMA
        || manifest.independent_verification
        || tests != manifest.tests
        || manifest.tests.get("source").and_then(Value::as_str) != Some("self-reported")
    {
        return Err(bad_manifest());
    }
    if manifest.run_id != result.run_id
        || manifest.attempt != result.attempt
        || manifest.fence != result.fence
        || manifest.claim_id != result.claim_id
        || manifest.final_sha.as_deref() != Some(final_sha.as_str())
        || manifest.complete != complete
    {
        return Err(refused("the archive does not describe this result"));
    }
    if manifest.repository != downloads.source_sha256 {
        return Err(refused("the archive belongs to another repository"));
    }
    if manifest.base_sha != downloads.base_sha {
        return Err(refused("the archive was built on another base"));
    }
    let listed_parts_agree = manifest.artifacts.len() == PARTS.len() - 1
        && result
            .artifacts
            .iter()
            .filter(|part| part.name != MANIFEST)
            .all(|part| manifest.artifacts.contains(part));
    if !listed_parts_agree {
        return Err(refused("the manifest and the result disagree on a part"));
    }
    let header = read_header(&bundle[..], &downloads.base_sha)?;
    if header.tip != final_sha {
        return Err(refused(
            "the bundle does not name the archive's final commit",
        ));
    }

    fs::create_dir_all(dest).map_err(|_| local("the destination could not be created"))?;
    let bundle_path = std::path::absolute(dest)
        .map_err(|_| local("the destination path is not usable"))?
        .join(format!("{run_id}-a{}.bundle", result.attempt));
    fs::write(&bundle_path, &bundle)
        .map_err(|_| local("the returned work could not be written"))?;
    Ok(FetchedResult {
        run_id: run_id.to_owned(),
        attempt: result.attempt,
        base_sha: downloads.base_sha,
        final_sha,
        bundle: bundle_path,
        result: downloads.result,
    })
}

/// Stamps the commits of a verified review and returns the commit the review branch names (DPES-741). `base` is the
/// commit the run was built on, `tip` the verified commit, and `branch` the review branch. Each commit the stamp writes
/// is recorded before this returns, because the branch is created at the commit returned.
pub trait ReviewStamp {
    fn stamp(
        &self,
        repo: &Path,
        base: &str,
        tip: &str,
        branch: &str,
    ) -> std::result::Result<String, String>;

    /// Whether a review branch that already names `existing` stands for the review `tip` stamps. The default accepts
    /// only `tip` itself, so a branch that moved from its stamp is refused.
    fn accepts_existing(
        &self,
        _repo: &Path,
        existing: &str,
        tip: &str,
    ) -> std::result::Result<bool, String> {
        Ok(existing == tip)
    }

    /// Revalidates the chain `base..head` for review `branch`, once the review ref names its stamp. A ref another party
    /// made for a chain commit since `stamp` ran holds the chain this import writes, so an error refuses the import, and
    /// a branch this call created is taken back. The default accepts.
    fn revalidate(
        &self,
        _repo: &Path,
        _base: &str,
        _head: &str,
        _branch: &str,
    ) -> std::result::Result<(), String> {
        Ok(())
    }
}

/// A verified result, stamped, whose review ref is not yet written: the output of [`prepare_review_ref`], which
/// [`commit_review_ref`] writes.
#[derive(Debug)]
pub struct PreparedReview {
    branch: String,
    reference: String,
    base_sha: String,
    final_sha: String,
    tip: String,
}

/// Verifies and stamps a fetched result without moving any ref. It writes objects and, through `stamp`, the task's
/// records; it never writes a ref, so a caller need not hold the review checkout lock for it.
pub fn prepare_review_ref(
    repo: &Path,
    fetched: &FetchedResult,
    stamp: &dyn ReviewStamp,
) -> Result<PreparedReview> {
    if !is_run_id(&fetched.run_id)
        || fetched.attempt == 0
        || !is_oid(&fetched.base_sha)
        || !is_oid(&fetched.final_sha)
    {
        return Err(refused("the fetched result does not match the protocol"));
    }
    let branch = format!("cloud-review/{}-a{}", fetched.run_id, fetched.attempt);
    if !is_safe_branch_name(&branch) {
        return Err(refused("the review branch name is not a safe branch name"));
    }
    let reference = format!("refs/heads/{branch}");
    let bundle = std::path::absolute(&fetched.bundle)
        .map_err(|_| local("the returned work path is not usable"))?;
    let file = File::open(&bundle).map_err(|_| local("the returned work could not be read"))?;
    let header = read_header(file, &fetched.base_sha)?;
    if header.tip != fetched.final_sha {
        return Err(refused("the bundle does not name the fetched final commit"));
    }
    if !has_commit(repo, &fetched.base_sha)? {
        return Err(refused("the base commit is not in this repository"));
    }
    run(
        slot_git_command(repo)
            .args(["bundle", "verify"])
            .arg(&bundle),
        "bundle verify",
    )?;
    run(
        slot_git_command(repo)
            .args([
                "-c",
                "transfer.fsckObjects=true",
                "-c",
                "fetch.fsckObjects=true",
                "fetch",
                "--quiet",
                "--no-write-fetch-head",
                "--no-tags",
                "--no-recurse-submodules",
            ])
            .arg(&bundle)
            .arg(&header.ref_name),
        "fetch",
    )?;
    if !has_commit(repo, &fetched.final_sha)? {
        return Err(refused(
            "the fetched objects do not hold the bundle's final commit",
        ));
    }
    check_returned_tree(repo, &fetched.final_sha)?;
    let tip = stamp
        .stamp(repo, &fetched.base_sha, &fetched.final_sha, &branch)
        .map_err(|reason| local(&reason))?;
    Ok(PreparedReview {
        branch,
        reference,
        base_sha: fetched.base_sha.clone(),
        final_sha: fetched.final_sha.clone(),
        tip,
    })
}

/// Creates the prepared review's ref at its stamped tip, or accepts the branch that already names it. Create-only: a
/// branch at another commit is refused. A branch this call creates is taken back when `stamp` refuses the chain once it
/// exists. Callers hold the review checkout lock across this call and no longer: it is the ref writes, their
/// revalidation and their rollback.
pub fn commit_review_ref(
    repo: &Path,
    prepared: &PreparedReview,
    stamp: &dyn ReviewStamp,
) -> Result<ReviewRef> {
    let review = ReviewRef {
        branch: prepared.branch.clone(),
        sha: prepared.tip.clone(),
        base_sha: prepared.base_sha.clone(),
    };
    if let Some(current) = ref_sha(repo, &prepared.reference)? {
        let accepted = stamp
            .accepts_existing(repo, &current, &prepared.tip)
            .map_err(|reason| local(&reason))?;
        if !accepted {
            return Err(refused(
                "the review branch already points at another commit",
            ));
        }
        // The branch predates this call, so a refused chain leaves it where it is.
        stamp
            .revalidate(
                repo,
                &prepared.base_sha,
                &prepared.final_sha,
                &prepared.branch,
            )
            .map_err(|reason| local(&reason))?;
        return Ok(ReviewRef {
            sha: current,
            ..review
        });
    }

    // shortcut: no import journal or lock; a crash after the fetch and before update-ref leaves
    // unreferenced objects and no ref, and a rerun repairs it, so upgrade before the import writes
    // a worktree or a receipt.
    run(
        slot_git_command(repo).args([
            "update-ref",
            prepared.reference.as_str(),
            prepared.tip.as_str(),
            ZERO_OID,
        ]),
        "update-ref",
    )?;
    if let Err(reason) = stamp.revalidate(
        repo,
        &prepared.base_sha,
        &prepared.final_sha,
        &prepared.branch,
    ) {
        run(
            slot_git_command(repo).args([
                "update-ref",
                "-d",
                prepared.reference.as_str(),
                prepared.tip.as_str(),
            ]),
            "update-ref",
        )?;
        return Err(local(&reason));
    }
    Ok(review)
}

/// [`prepare_review_ref`] then [`commit_review_ref`], for a caller that holds no lock of its own across the two.
pub fn create_review_ref(
    repo: &Path,
    fetched: &FetchedResult,
    stamp: &dyn ReviewStamp,
) -> Result<ReviewRef> {
    let prepared = prepare_review_ref(repo, fetched, stamp)?;
    commit_review_ref(repo, &prepared, stamp)
}

/// Reads a service reply or document into its typed view. A shape mismatch is a refusal.
fn parse<T: DeserializeOwned>(value: Value, what: &str) -> Result<T> {
    serde_json::from_value(value)
        .map_err(|_| refused(&format!("the {what} does not match the protocol")))
}

fn take(parts: &mut HashMap<String, Vec<u8>>, name: &str) -> Result<Vec<u8>> {
    parts
        .remove(name)
        .ok_or_else(|| refused("a result archive part is missing"))
}

fn bad_manifest() -> Error {
    refused("the result archive manifest is malformed")
}

fn malformed_listing() -> Error {
    local("the returned tree listing is malformed")
}

fn refused(message: &str) -> Error {
    Error::Refused(message.to_owned())
}

fn local(message: &str) -> Error {
    Error::Local(message.to_owned())
}

fn sha256_hex(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

fn is_lower_hex(byte: u8) -> bool {
    matches!(byte, b'0'..=b'9' | b'a'..=b'f')
}

/// A 40-character lowercase SHA-1 object id, the form the protocol's GitSha takes.
fn is_oid(value: &str) -> bool {
    value.len() == 40 && value.bytes().all(is_lower_hex)
}

/// `run_` followed by 32 lowercase hex digits, the protocol's RUN_ID_PATTERN.
pub(crate) fn is_run_id(value: &str) -> bool {
    value
        .strip_prefix("run_")
        .is_some_and(|hex| hex.len() == 32 && hex.bytes().all(is_lower_hex))
}

/// Reads the bundle header, from at most `MAX_HEADER_BYTES`: the v2 magic, exactly one prerequisite
/// equal to `base_sha`, and exactly one branch ref. The pack is never read here.
fn read_header(source: impl Read, base_sha: &str) -> Result<ReturnHeader> {
    let malformed = || refused("the returned work has a malformed bundle header");
    let mut reader = BufReader::new(source.take(MAX_HEADER_BYTES));
    let mut line = Vec::new();
    reader
        .read_until(b'\n', &mut line)
        .map_err(|_| malformed())?;
    if line != HEADER_MAGIC {
        return Err(refused("the returned work is not a v2 git bundle"));
    }
    let mut prerequisites: Vec<String> = Vec::new();
    let mut refs: Vec<(String, String)> = Vec::new();
    loop {
        line.clear();
        reader
            .read_until(b'\n', &mut line)
            .map_err(|_| malformed())?;
        if line.pop() != Some(b'\n') {
            return Err(malformed());
        }
        if line.is_empty() {
            break;
        }
        if let Some(entry) = line.strip_prefix(b"-") {
            let sha = entry.split(|byte| *byte == b' ').next().unwrap_or_default();
            let sha = std::str::from_utf8(sha)
                .ok()
                .filter(|sha| is_oid(sha))
                .ok_or_else(malformed)?;
            prerequisites.push(sha.to_owned());
        } else if line.starts_with(b"@") {
            return Err(refused(
                "the bundle declares capabilities this import does not accept",
            ));
        } else {
            let text = std::str::from_utf8(&line).map_err(|_| malformed())?;
            let (sha, name) = text
                .split_once(' ')
                .filter(|(sha, name)| is_oid(sha) && name.starts_with("refs/heads/"))
                .ok_or_else(malformed)?;
            refs.push((sha.to_owned(), name.to_owned()));
        }
    }
    if refs.len() != 1 {
        return Err(refused("the bundle must name exactly one branch ref"));
    }
    if prerequisites != [base_sha] {
        return Err(refused("the bundle is not built on the recorded base"));
    }
    let (tip, ref_name) = refs.pop().ok_or_else(malformed)?;
    Ok(ReturnHeader { tip, ref_name })
}

/// The strict profile for a returned tree, applied before any ref exists. Symlinks and gitlinks are
/// refused, as are unsafe or non-ASCII paths, names that collide under ASCII case folding, and trees
/// over the limits. The profile is fixed because the import names no filesystem to check against.
fn check_tree(listing: &[u8]) -> Result<()> {
    let mut files: HashSet<String> = HashSet::new();
    let mut directories: HashMap<String, String> = HashMap::new();
    let mut entries = 0usize;
    let mut bytes = 0u64;
    for record in listing
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty())
    {
        let tab = record
            .iter()
            .position(|byte| *byte == b'\t')
            .ok_or_else(malformed_listing)?;
        let (meta, raw_path) = record.split_at(tab);
        let meta = std::str::from_utf8(meta).map_err(|_| malformed_listing())?;
        let path = std::str::from_utf8(&raw_path[1..])
            .map_err(|_| refused("a returned name is not printable ASCII"))?;
        let fields: Vec<&str> = meta.split_ascii_whitespace().collect();
        let (mode, size) = match fields.as_slice() {
            [mode, _, _, size] => (*mode, *size),
            _ => return Err(malformed_listing()),
        };
        check_path(path)?;
        check_printable(path)?;
        match mode {
            "100644" | "100755" => {}
            "120000" => return Err(refused("a returned entry is a symlink, which is refused")),
            "160000" => return Err(refused("a returned entry is a gitlink, which is refused")),
            _ => return Err(refused("a returned entry has an unexpected mode")),
        }
        entries += 1;
        bytes = bytes.saturating_add(size.parse::<u64>().map_err(|_| malformed_listing())?);
        if entries > MAX_TREE_ENTRIES || bytes > MAX_TREE_BYTES {
            return Err(refused("the returned tree is larger than the limit"));
        }
        if !files.insert(path.to_ascii_lowercase()) {
            return Err(refused("two returned names collide on the strict profile"));
        }
        let components: Vec<&str> = path.split('/').collect();
        for depth in 1..components.len() {
            let directory = components[..depth].join("/");
            let spelling = directories
                .entry(directory.to_ascii_lowercase())
                .or_insert_with(|| directory.clone());
            if *spelling != directory {
                return Err(refused("two returned names collide on the strict profile"));
            }
        }
    }
    if files.iter().any(|file| directories.contains_key(file)) {
        return Err(refused(
            "a returned file and directory share one name on the strict profile",
        ));
    }
    Ok(())
}

/// Refuses a returned tree whose `.gitattributes` names a `filter=`, `diff=` or `merge=` driver.
/// Git runs such a driver from the laptop's own config when it checks out or diffs the tree, so an
/// attribute that names one must never reach a checkout. Unset and unspecified forms (`-diff`,
/// `!filter`) name no driver and pass. Git searches the blobs without a checkout.
fn check_attribute_drivers(repo: &Path, sha: &str) -> Result<()> {
    let output = read_git(repo)
        .args([
            "grep",
            "--quiet",
            "--text",
            "--extended-regexp",
            "-e",
            DRIVER_ATTRIBUTE,
            sha,
            "--",
            ATTRIBUTES_FILES,
        ])
        .output()
        .map_err(|_| local("git could not be started"))?;
    match output.status.code() {
        Some(0) => Err(refused(
            "the returned work sets a git filter, diff or merge driver in .gitattributes",
        )),
        Some(1) => Ok(()),
        _ => Err(local("git grep failed on the local repository")),
    }
}

/// A git command that reads the returned objects with replacement objects off. The tree and attribute checks then read
/// the objects the stamp reads, never a replacement that a ref in the local repository names.
fn read_git(repo: &Path) -> Command {
    let mut command = slot_git_command(repo);
    command.env("GIT_NO_REPLACE_OBJECTS", "1");
    command
}

/// Applies the strict tree profile and the driver refusal to a returned commit. Every review ref
/// goes through here, including one that already exists, so a ref an earlier build left is checked.
fn check_returned_tree(repo: &Path, sha: &str) -> Result<()> {
    let listing = run(
        read_git(repo).args(["ls-tree", "-r", "-l", "-z", "--full-tree", sha]),
        "ls-tree",
    )?;
    check_tree(&listing)?;
    check_attribute_drivers(repo, sha)
}

/// Refuses empty, oversized, backslashed, drive- or stream-syntax (`:`), traversing, and `.git`
/// paths. Empty components also cover absolute paths and doubled or trailing slashes.
fn check_path(path: &str) -> Result<()> {
    let unsafe_path = || refused("a returned path is unsafe to write");
    if path.is_empty() || path.len() > MAX_PATH_BYTES || path.contains(['\\', ':']) {
        return Err(unsafe_path());
    }
    if path.split('/').any(|part| {
        part.is_empty() || part == "." || part == ".." || part.eq_ignore_ascii_case(".git")
    }) {
        return Err(unsafe_path());
    }
    Ok(())
}

fn check_printable(path: &str) -> Result<()> {
    if path.bytes().all(|byte| (0x20..=0x7e).contains(&byte)) {
        Ok(())
    } else {
        Err(refused("a returned name is not printable ASCII"))
    }
}

/// The commit a ref names, or None when the ref does not exist. Git exits 1 for a missing ref.
fn ref_sha(repo: &Path, reference: &str) -> Result<Option<String>> {
    let output = slot_git_command(repo)
        .args(["rev-parse", "--verify", "--quiet", reference])
        .output()
        .map_err(|_| local("git could not be started"))?;
    match output.status.code() {
        Some(0) => Ok(Some(
            String::from_utf8_lossy(&output.stdout).trim().to_owned(),
        )),
        Some(1) => Ok(None),
        _ => Err(local("git rev-parse failed on the local repository")),
    }
}

/// Whether the repository holds `sha` as a commit.
fn has_commit(repo: &Path, sha: &str) -> Result<bool> {
    let spec = format!("{sha}^{{commit}}");
    let output = read_git(repo)
        .args(["cat-file", "-e", spec.as_str()])
        .output()
        .map_err(|_| local("git could not be started"))?;
    Ok(output.status.success())
}

/// Runs one git command and returns its stdout. A failure names the step, never git's output.
fn run(command: &mut Command, step: &str) -> Result<Vec<u8>> {
    let output = command
        .output()
        .map_err(|_| local(&format!("git {step} could not be started")))?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(local(&format!("git {step} failed on the local repository")))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    use orchestrator_git::slot_git_command;
    use serde_json::{json, Map};

    use super::*;
    use crate::api::Endpoints;
    use crate::auth::AuthorizedUser;
    use crate::fake::{serve, Recorded, Response};

    const RUN: &str = "run_0123456789abcdef0123456789abcdef";
    const CLAIM: &str = "claim_0123456789abcdef0123456789abcdef";
    const INVOKER: &str = "mao-invoker@test-project.iam.gserviceaccount.com";
    /// A stamp that writes no trailers and records nothing, so a ref it makes can never become a
    /// candidate. It stands in for the user checkouts the daemon used to run, whose refs these tests
    /// exercise at the run's final commit.
    struct Bare;

    /// The tree of `commit`, read with replacement objects off.
    fn tree_of(repo: &Path, commit: &str) -> std::result::Result<String, String> {
        let spec = format!("{commit}^{{tree}}");
        let output = read_git(repo)
            .args(["rev-parse", "--verify", "--quiet", spec.as_str()])
            .output()
            .map_err(|_| "git could not be started".to_owned())?;
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
        } else {
            Err("a review commit has no tree in the local repository".to_owned())
        }
    }

    impl ReviewStamp for Bare {
        fn stamp(
            &self,
            _repo: &Path,
            _base: &str,
            tip: &str,
            _branch: &str,
        ) -> std::result::Result<String, String> {
            Ok(tip.to_owned())
        }

        /// An inspection ref may name the stamped commit of the same run: the same tree is the same
        /// content.
        fn accepts_existing(
            &self,
            repo: &Path,
            existing: &str,
            tip: &str,
        ) -> std::result::Result<bool, String> {
            Ok(existing == tip || tree_of(repo, existing)? == tree_of(repo, tip)?)
        }
    }

    /// The sha256 of the empty string. The import only compares this value, so any 64-hex value does.
    const SOURCE: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

    /// Runs git in `dir` and returns its trimmed stdout. Test repositories carry their own identity.
    fn git(dir: &Path, args: &[&str]) -> String {
        let output = slot_git_command(dir)
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .output()
            .expect("git runs");
        assert!(output.status.success(), "git {args:?} failed");
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    fn path_str(path: &Path) -> &str {
        path.to_str().expect("a UTF-8 temp path")
    }

    /// A source repository with a base on `run-base` and one commit above it on `run-work`. The
    /// commit's entry `returned` has `mode`. The bundle carries that commit with the base as its
    /// prerequisite, and the local repository holds only the base.
    struct Repos {
        dir: tempfile::TempDir,
        local: PathBuf,
        base: String,
        tip: String,
        bundle: Vec<u8>,
    }

    impl Repos {
        fn new(mode: &str) -> Self {
            Self::with_entries(&[("returned", mode, "returned\n")])
        }

        /// A base, and one commit above it on `run-work` whose tree holds `entries`, each given as
        /// (path, mode, content). The bundle carries that commit with the base as its prerequisite.
        fn with_entries(entries: &[(&str, &str, &str)]) -> Self {
            let dir = tempfile::tempdir().expect("a temp dir");
            let (src, local) = (dir.path().join("src"), dir.path().join("local"));
            fs::create_dir_all(&src).expect("the source repository");
            fs::create_dir_all(&local).expect("the local repository");
            git(&src, &["init", "-q"]);
            git(&src, &["commit", "-q", "--allow-empty", "-m", "base"]);
            let base = git(&src, &["rev-parse", "HEAD"]);
            git(&src, &["update-ref", "refs/heads/run-base", &base]);
            for (path, mode, content) in entries {
                let file = src.join(path);
                fs::create_dir_all(file.parent().expect("a file has a parent"))
                    .expect("the entry's directory");
                fs::write(&file, content).expect("the returned file");
                let blob = git(&src, &["hash-object", "-w", path]);
                let entry = format!("{mode},{blob},{path}");
                git(&src, &["update-index", "--add", "--cacheinfo", &entry]);
            }
            git(&src, &["commit", "-q", "-m", "final"]);
            let tip = git(&src, &["rev-parse", "HEAD"]);
            git(&src, &["update-ref", "refs/heads/run-work", &tip]);
            let bundle_path = dir.path().join("return.bundle");
            let range = format!("^{base}");
            let bundle_arg = path_str(&bundle_path);
            git(
                &src,
                &[
                    "bundle",
                    "create",
                    bundle_arg,
                    "refs/heads/run-work",
                    &range,
                ],
            );
            let bundle = fs::read(&bundle_path).expect("the bundle");
            git(&local, &["init", "-q"]);
            git(
                &local,
                &["fetch", "-q", path_str(&src), "refs/heads/run-base"],
            );
            Self {
                dir,
                local,
                base,
                tip,
                bundle,
            }
        }

        fn out(&self) -> PathBuf {
            self.dir.path().join("out")
        }

        /// The fetched result that a verified run would give for this repository's bundle.
        fn fetched(&self) -> FetchedResult {
            FetchedResult {
                run_id: RUN.to_owned(),
                attempt: 1,
                base_sha: self.base.clone(),
                final_sha: self.tip.clone(),
                bundle: self.dir.path().join("return.bundle"),
                result: json!({"outcome": "succeeded"}),
            }
        }
    }

    /// The fake control and storage answers for one run.
    struct Remote {
        state: &'static str,
        base: String,
        result: Value,
        parts: BTreeMap<String, Vec<u8>>,
    }

    impl Remote {
        fn answer(&self, request: &Recorded) -> Response {
            let target = request.target.as_str();
            if request.method == "POST" {
                let body = if target == "/token" {
                    json!({"access_token": "ya29.test"})
                } else {
                    json!({"token": "aaa.bbb.ccc"})
                };
                return Response::json(200, body);
            }
            let origin = format!("http://{}", request.header("host").unwrap_or_default());
            if target == format!("/v1/runs/{RUN}") {
                Response::json(200, self.run())
            } else if target == format!("/v1/runs/{RUN}/artifacts") {
                Response::json(200, self.downloads(&origin))
            } else {
                match target
                    .strip_prefix("/signed/")
                    .and_then(|name| self.parts.get(name))
                {
                    Some(bytes) => Response::bytes(200, bytes.clone()),
                    None => Response::empty(404),
                }
            }
        }

        fn run(&self) -> Value {
            json!({"run_id": RUN, "owner_id": "owner-test", "state": self.state, "attempt": 1})
        }

        fn downloads(&self, origin: &str) -> Value {
            let signed: Map<String, Value> = self
                .parts
                .keys()
                .map(|name| {
                    let url = format!("{origin}/signed/{name}");
                    (
                        name.clone(),
                        json!({"method": "GET", "url": url, "headers": {}}),
                    )
                })
                .collect();
            json!({
                "protocol_version": "v1",
                "run": self.run(),
                "result": self.result,
                "base_sha": self.base,
                "source_sha256": SOURCE,
                "downloads": signed,
            })
        }
    }

    /// One listing entry of a result archive: the part's name, sha256, and size.
    fn part(name: &str, data: &[u8]) -> Value {
        json!({"name": name, "sha256": sha256_hex(data), "size_bytes": data.len()})
    }

    /// The answers for a run whose result lists the five parts. With `tamper`, the bundle served
    /// differs from the bytes its recorded checksum names.
    fn served_run(repos: &Repos, state: &'static str, commit: &str, tamper: bool) -> Remote {
        let tests = json!({"source": "self-reported", "outcomes": []});
        let mut files: Vec<(&str, Vec<u8>)> = vec![
            ("agent-final.json", b"{}".to_vec()),
            ("run.log", b"done\n".to_vec()),
            (BUNDLE, repos.bundle.clone()),
            (TESTS, tests.to_string().into_bytes()),
        ];
        let listed: Vec<Value> = files.iter().map(|(name, data)| part(name, data)).collect();
        let manifest = json!({
            "schema": ARCHIVE_SCHEMA,
            "run_id": RUN,
            "attempt": 1,
            "fence": 1,
            "claim_id": CLAIM,
            "repository": SOURCE,
            "base_sha": repos.base,
            "final_sha": commit,
            "complete": true,
            "incomplete_reason": null,
            "independent_verification": false,
            "tests": tests,
            "artifacts": listed,
        });
        files.push((MANIFEST, manifest.to_string().into_bytes()));
        let recorded: Vec<Value> = files.iter().map(|(name, data)| part(name, data)).collect();
        let result = json!({
            "protocol_version": "v1",
            "run_id": RUN,
            "attempt": 1,
            "fence": 1,
            "claim_id": CLAIM,
            "outcome": "succeeded",
            "commit_sha": commit,
            "artifacts": recorded,
            "redacted": true,
        });
        if tamper {
            let bundle = files.iter_mut().find(|(name, _)| *name == BUNDLE);
            if let Some(last) = bundle.and_then(|(_, data)| data.last_mut()) {
                *last ^= 0xff;
            }
        }
        let parts: BTreeMap<String, Vec<u8>> = files
            .into_iter()
            .map(|(name, data)| (name.to_owned(), data))
            .collect();
        Remote {
            state,
            base: repos.base.clone(),
            result,
            parts,
        }
    }

    fn client(base: &str) -> Client {
        let endpoints = Endpoints {
            token: format!("{base}/token"),
            iam: base.to_owned(),
            control: base.to_owned(),
            storage: base.to_owned(),
            bucket: Some("signed".to_owned()),
        };
        let user = AuthorizedUser::new("client-id", "client-secret", "refresh-token");
        Client::with_endpoints(endpoints, INVOKER, user).expect("a test client")
    }

    /// Serves `remote` on a loopback port and fetches the test run into `dest`.
    fn fetch_from(remote: Remote, dest: &Path) -> Result<FetchedResult> {
        let server = serve(move |request| remote.answer(request));
        fetch(&client(&server.base), RUN, dest)
    }

    /// The commit the review branch names, or None when the branch does not exist.
    fn review_sha(repo: &Path) -> Option<String> {
        let reference = format!("refs/heads/cloud-review/{RUN}-a1");
        let output = slot_git_command(repo)
            .args(["rev-parse", "--verify", "--quiet", reference.as_str()])
            .output()
            .expect("git runs");
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }

    #[test]
    fn a_verified_result_becomes_one_review_ref_and_a_repeat_returns_it() {
        let repos = Repos::new("100644");
        let remote = served_run(&repos, "succeeded", &repos.tip, false);
        let fetched = fetch_from(remote, &repos.out()).expect("a verified result");
        let review = create_review_ref(&repos.local, &fetched, &Bare).expect("the review ref");
        assert_eq!(review_sha(&repos.local), Some(repos.tip.clone()));
        assert_eq!(
            create_review_ref(&repos.local, &fetched, &Bare).expect("a repeat"),
            review
        );
    }

    #[test]
    fn a_review_ref_at_another_commit_is_refused_and_left_alone() {
        let repos = Repos::new("100644");
        let remote = served_run(&repos, "succeeded", &repos.tip, false);
        let fetched = fetch_from(remote, &repos.out()).expect("a verified result");
        create_review_ref(&repos.local, &fetched, &Bare).expect("the review ref");
        let other = FetchedResult {
            final_sha: repos.base.clone(),
            ..fetched
        };
        assert!(create_review_ref(&repos.local, &other, &Bare).is_err());
        assert_eq!(review_sha(&repos.local), Some(repos.tip.clone()));
    }

    #[test]
    fn a_part_whose_checksum_is_wrong_is_refused_and_no_ref_is_written() {
        let repos = Repos::new("100644");
        let remote = served_run(&repos, "succeeded", &repos.tip, true);
        assert!(fetch_from(remote, &repos.out()).is_err());
        assert_eq!(review_sha(&repos.local), None);
    }

    #[test]
    fn a_bundle_whose_tip_is_not_the_final_commit_is_refused_and_no_ref_is_written() {
        let repos = Repos::new("100644");
        let remote = served_run(&repos, "succeeded", &repos.base, false);
        assert!(fetch_from(remote, &repos.out()).is_err());
        assert_eq!(review_sha(&repos.local), None);
    }

    #[test]
    fn a_run_that_is_not_terminal_is_refused_and_no_ref_is_written() {
        let repos = Repos::new("100644");
        let remote = served_run(&repos, "running", &repos.tip, false);
        assert!(fetch_from(remote, &repos.out()).is_err());
        assert_eq!(review_sha(&repos.local), None);
    }

    #[test]
    fn a_returned_symlink_is_refused_by_the_strict_profile_and_no_ref_is_written() {
        let repos = Repos::new("120000");
        let remote = served_run(&repos, "succeeded", &repos.tip, false);
        let fetched = fetch_from(remote, &repos.out()).expect("a verified result");
        assert!(create_review_ref(&repos.local, &fetched, &Bare).is_err());
        assert_eq!(review_sha(&repos.local), None);
    }

    #[test]
    fn a_returned_driver_in_any_attributes_file_is_refused_and_no_ref_is_written() {
        for (path, content) in [
            (".gitattributes", "*.bin filter=lfs\n"),
            (".gitattributes", "\"a b\"filter=custom\n"),
            ("nested/.gitattributes", "*.txt diff=custom\n"),
            ("nested/.gitattributes", "*.txt merge=custom\n"),
        ] {
            let repos = Repos::with_entries(&[
                (path, "100644", content),
                ("returned", "100644", "returned\n"),
            ]);
            let refused = create_review_ref(&repos.local, &repos.fetched(), &Bare);
            assert!(
                matches!(refused, Err(Error::Refused(_))),
                "{path}: {refused:?}"
            );
            assert_eq!(review_sha(&repos.local), None);
        }
    }

    #[test]
    fn a_driver_in_an_attributes_file_of_another_letter_case_is_refused() {
        let repos = Repos::with_entries(&[
            (".GITATTRIBUTES", "100644", "*.bin filter=custom\n"),
            ("returned", "100644", "returned\n"),
        ]);
        let refused = create_review_ref(&repos.local, &repos.fetched(), &Bare);
        assert!(matches!(refused, Err(Error::Refused(_))), "{refused:?}");
        assert_eq!(review_sha(&repos.local), None);
    }

    #[test]
    fn a_returned_symlink_is_refused_even_when_the_review_ref_already_exists() {
        let repos = Repos::with_entries(&[
            ("link", "120000", "returned"),
            ("returned", "100644", "returned\n"),
        ]);
        let bundle = repos.dir.path().join("return.bundle");
        git(
            &repos.local,
            &["fetch", "-q", path_str(&bundle), "refs/heads/run-work"],
        );
        let reference = format!("refs/heads/cloud-review/{RUN}-a1");
        git(&repos.local, &["update-ref", &reference, &repos.tip]);
        let refused = create_review_ref(&repos.local, &repos.fetched(), &Bare);
        assert!(matches!(refused, Err(Error::Refused(_))), "{refused:?}");
        assert_eq!(review_sha(&repos.local), Some(repos.tip.clone()));
    }

    #[test]
    fn a_driver_is_refused_even_when_the_review_ref_already_exists() {
        // A ref an earlier build left at the same commit must not skip the tree check.
        let repos = Repos::with_entries(&[
            (".gitattributes", "100644", "*.bin filter=lfs\n"),
            ("returned", "100644", "returned\n"),
        ]);
        let bundle = repos.dir.path().join("return.bundle");
        git(
            &repos.local,
            &["fetch", "-q", path_str(&bundle), "refs/heads/run-work"],
        );
        let reference = format!("refs/heads/cloud-review/{RUN}-a1");
        git(&repos.local, &["update-ref", &reference, &repos.tip]);
        let refused = create_review_ref(&repos.local, &repos.fetched(), &Bare);
        assert!(matches!(refused, Err(Error::Refused(_))), "{refused:?}");
        assert_eq!(review_sha(&repos.local), Some(repos.tip.clone()));
    }

    #[test]
    fn attributes_that_name_no_driver_still_import() {
        let repos = Repos::with_entries(&[
            (
                ".gitattributes",
                "100644",
                "*.png binary\n*.bin -filter !diff\n",
            ),
            ("returned", "100644", "returned\n"),
        ]);
        let review =
            create_review_ref(&repos.local, &repos.fetched(), &Bare).expect("the review ref");
        assert_eq!(review.sha, repos.tip);
    }

    #[test]
    fn an_inspection_branch_at_a_commit_with_the_verified_tree_is_accepted() {
        let repos = Repos::with_entries(&[("returned", "100644", "returned\n")]);
        let bundle = repos.dir.path().join("return.bundle");
        git(
            &repos.local,
            &["fetch", "-q", path_str(&bundle), "refs/heads/run-work"],
        );
        let spec = format!("{}^{{tree}}", repos.tip);
        let tree = git(&repos.local, &["rev-parse", &spec]);
        let stamped = git(
            &repos.local,
            &["commit-tree", &tree, "-p", &repos.base, "-m", "stamped"],
        );
        let reference = format!("refs/heads/cloud-review/{RUN}-a1");
        git(&repos.local, &["update-ref", &reference, &stamped]);
        let review =
            create_review_ref(&repos.local, &repos.fetched(), &Bare).expect("the review ref");
        assert_eq!(review.sha, stamped);
    }

    /// A stamp that stamps nothing, and a chain another ref holds once the review ref exists.
    struct HeldAfterCreate;

    impl ReviewStamp for HeldAfterCreate {
        fn stamp(
            &self,
            _repo: &Path,
            _base: &str,
            tip: &str,
            _branch: &str,
        ) -> std::result::Result<String, String> {
            Ok(tip.to_owned())
        }

        fn revalidate(
            &self,
            _repo: &Path,
            _base: &str,
            _head: &str,
            _branch: &str,
        ) -> std::result::Result<(), String> {
            Err("held".to_owned())
        }
    }

    #[test]
    fn a_chain_held_after_the_review_ref_is_created_is_refused_and_the_ref_is_taken_back() {
        let repos = Repos::with_entries(&[("returned", "100644", "returned\n")]);
        let refused = create_review_ref(&repos.local, &repos.fetched(), &HeldAfterCreate);
        assert!(
            matches!(&refused, Err(Error::Local(reason)) if reason == "held"),
            "{refused:?}"
        );
        assert_eq!(review_sha(&repos.local), None);
    }

    #[test]
    fn an_existing_review_ref_is_revalidated_and_kept_when_its_chain_is_held() {
        let repos = Repos::with_entries(&[("returned", "100644", "returned\n")]);
        create_review_ref(&repos.local, &repos.fetched(), &Bare).expect("the review ref");
        let refused = create_review_ref(&repos.local, &repos.fetched(), &HeldAfterCreate);
        assert!(
            matches!(&refused, Err(Error::Local(reason)) if reason == "held"),
            "{refused:?}"
        );
        assert_eq!(review_sha(&repos.local), Some(repos.tip.clone()));
    }

    #[test]
    fn preparing_a_review_moves_no_ref_and_committing_it_writes_the_review_ref() {
        let repos = Repos::with_entries(&[("returned", "100644", "returned\n")]);
        let prepared = prepare_review_ref(&repos.local, &repos.fetched(), &Bare)
            .expect("the prepared review");
        // The prepare step runs outside the review checkout lock, so it must leave every ref where it was.
        assert_eq!(review_sha(&repos.local), None);
        let review =
            commit_review_ref(&repos.local, &prepared, &Bare).expect("the review ref");
        assert_eq!(review.sha, repos.tip);
        assert_eq!(review_sha(&repos.local), Some(repos.tip.clone()));
    }
}
