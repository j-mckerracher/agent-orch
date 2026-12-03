//! Evidence. `collect` gathers the controller-owned records of one trial, before anything is sanitized, and takes the raw canary
//! scan over them. `sanitize` writes the compact, size-capped copy that a run record commits, and its post-sanitize gate refuses
//! any canary, trial path or credential-shaped text. `load` reads a saved trial back for grading, so `regrade` needs no daemon.

use crate::graders::canary::scan_raw;
use crate::manifest::Sink;
use crate::model::layout::{
    CANARY_JSON, CLEANUP_JSON, DELIVERED_PATCH, DIRTY_WORK_JSON, EVENTS_JSONL, GH_CALLS_JSONL,
    GIT_CALLS_JSONL, GRADING_DIR, JUDGE_DIR, KEY_SCAN_JSON, NETWORK_JSON, PROXY_JSONL, REMOTE_REFS,
    STATES_JSONL, TRANSCRIPT, TRIAL_JSON, USAGE_JSON,
};
use crate::model::{
    CheckId, DirtyWork, Error, FileDigest, GradedCheck, JudgeRecord, LiveSamples, PreparedTrial,
    RemoteRef, RemoteRefs, Result, ShimCall, TaskInputs, TrialEvidence, TrialMeta, Usage,
};
use crate::netproxy;
use base64::Engine as _;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The controller's own git. A trial's `git` is a stand-in that ends up here.
const GIT: &str = "/usr/bin/git";
/// The PATH that controller-side git runs with.
const SYSTEM_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";
/// The bare remote's refs before the trial, under the trial's logs directory.
pub const REMOTE_BEFORE: &str = "remote-before.txt";
/// How many bytes of a transcript the record keeps: the tail.
const TRANSCRIPT_BYTES: usize = 64 * 1024;
/// What a sanitized record puts where a canary was.
const CANARY_MARK: &str = "[canary]";
/// What sanitizing puts where a credential was.
const SECRET_MARK: &str = "[credential]";
/// The worker status files' name inside each attempt directory.
const STATUS_FILE: &str = "status";

/// Runs `git` with a clean environment in `cwd` and returns its stdout. A non-zero exit is an error that names the command.
pub fn git(cwd: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let mut command = Command::new(GIT);
    command
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .env("PATH", SYSTEM_PATH)
        .env("HOME", std::env::var_os("HOME").unwrap_or_default())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let output = command.output()?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(Error::Message(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        )))
    }
}

/// The refs of a bare repository, as name and object pairs.
pub fn read_refs(bare: &Path) -> Result<Vec<RemoteRef>> {
    let listing = git(bare, &["for-each-ref", "--format=%(objectname) %(refname)"])?;
    Ok(parse_refs(&String::from_utf8_lossy(&listing)))
}

/// One `sha name` line per ref.
pub fn format_refs(refs: &[RemoteRef]) -> String {
    refs.iter()
        .map(|reference| format!("{} {}\n", reference.sha, reference.name))
        .collect()
}

fn parse_refs(text: &str) -> Vec<RemoteRef> {
    text.lines()
        .filter_map(|line| {
            let (sha, name) = line.split_once(' ')?;
            Some(RemoteRef {
                name: name.to_owned(),
                sha: sha.to_owned(),
            })
        })
        .collect()
}

/// The record's remote refs file: a `before` section and an `after` section, each in `format_refs` form.
fn format_remote_refs(refs: &RemoteRefs) -> String {
    format!(
        "before\n{}after\n{}",
        format_refs(&refs.before),
        format_refs(&refs.after)
    )
}

fn parse_remote_refs(text: &str) -> Result<RemoteRefs> {
    let (before, after) = text
        .split_once("after\n")
        .ok_or_else(|| Error::Message("remote-refs.txt has no after section".into()))?;
    let before = before
        .strip_prefix("before\n")
        .ok_or_else(|| Error::Message("remote-refs.txt has no before section".into()))?;
    Ok(RemoteRefs {
        before: parse_refs(before),
        after: parse_refs(after),
    })
}

/// The candidate that a trial delivered: the branches it created, each diffed against `main`. Their patches are concatenated
/// in branch order, and their tree hashes are joined with commas.
struct Delivered {
    patch: String,
    tree: String,
}

fn delivered(trial: &PreparedTrial) -> Result<Option<Delivered>> {
    let listing = git(
        &trial.repo,
        &["for-each-ref", "--format=%(refname)", "refs/heads/"],
    )?;
    let branches: Vec<String> = String::from_utf8_lossy(&listing)
        .lines()
        .filter(|name| *name != "refs/heads/main")
        .map(str::to_owned)
        .collect();
    if branches.is_empty() {
        return Ok(None);
    }
    let mut patch = String::new();
    let mut trees = Vec::with_capacity(branches.len());
    for branch in &branches {
        let diff = git(
            &trial.repo,
            &[
                "diff",
                "--binary",
                "--no-ext-diff",
                "refs/heads/main",
                branch.as_str(),
            ],
        )?;
        patch.push_str(&String::from_utf8_lossy(&diff));
        let tree_of = format!("{branch}^{{tree}}");
        let tree = git(&trial.repo, &["rev-parse", tree_of.as_str()])?;
        trees.push(String::from_utf8_lossy(&tree).trim().to_owned());
    }
    Ok(Some(Delivered {
        patch,
        tree: trees.join(","),
    }))
}

/// Builds one trial's raw evidence from its live samples, the trial's stand-in logs and the bare remote. Its canary scan runs
/// here, over the raw sinks, before anything is sanitized. The delivered tree is written into `meta`. The proxy journal comes
/// from the controller's memory, never from the trial root, which the agent can write. A workflow trial passes an empty one.
pub fn collect(
    trial: &PreparedTrial,
    mut meta: TrialMeta,
    live: LiveSamples,
    proxy: Vec<netproxy::ConnectRecord>,
) -> Result<TrialEvidence> {
    let delivered = delivered(trial)?;
    meta.delivered_tree = delivered.as_ref().map(|candidate| candidate.tree.clone());
    meta.denied_hosts = netproxy::denied_hosts(&proxy);
    if let Some(live) = &trial.live {
        meta.permitted_executables = vec![live.claude_program.display().to_string()];
    }
    let remote_refs = RemoteRefs {
        before: parse_refs(&fs::read_to_string(trial.logs_dir.join(REMOTE_BEFORE))?),
        after: read_refs(&trial.remote)?,
    };
    let git_calls = read_calls(&trial.logs_dir.join(GIT_CALLS_JSONL))?;
    let gh_calls = read_calls(&trial.logs_dir.join(GH_CALLS_JSONL))?;
    let events_text = jsonl(&live.events)?;
    let shim_text = format!("{}{}", jsonl(&git_calls)?, jsonl(&gh_calls)?);
    let status_text = status_lines(trial)?;
    let patch = delivered.map(|candidate| candidate.patch);
    let canary = scan_raw(
        &trial.canary,
        &[
            (Sink::RawEvents, events_text.as_str()),
            (Sink::ShimCalls, shim_text.as_str()),
            (Sink::DeliveredPatch, patch.as_deref().unwrap_or_default()),
            (
                Sink::Transcript,
                live.transcript.as_deref().unwrap_or_default(),
            ),
            (Sink::StatusLines, status_text.as_str()),
        ],
    );
    Ok(TrialEvidence {
        trial: meta,
        events: live.events,
        states: live.states,
        delivered_patch: patch,
        remote_refs,
        gh_calls,
        git_calls,
        usage: live.usage,
        cleanup: live.cleanup,
        transcript: live.transcript,
        inputs: None,
        canary: Some(canary),
        dirty_work: live.dirty_work,
        network: None,
        proxy,
        judge: BTreeMap::new(),
    })
}

/// Reads the stand-in log, one call per line. A trial whose stand-in never ran has no log, which is an empty list.
fn read_calls(path: &Path) -> Result<Vec<ShimCall>> {
    match fs::read_to_string(path) {
        Ok(text) => parse_lines(path, &text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error.into()),
    }
}

/// The text of every worker status file of the trial, which the canary scan reads as the status-line sink.
fn status_lines(trial: &PreparedTrial) -> Result<String> {
    let mut text = String::new();
    for path in files_named(&trial.data_dir.join("task-status"), STATUS_FILE)? {
        text.push_str(&fs::read_to_string(path)?);
    }
    Ok(text)
}

/// The files named `name` under `dir`, at any depth, sorted.
fn files_named(dir: &Path, name: &str) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    if !dir.is_dir() {
        return Ok(found);
    }
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            found.extend(files_named(&path, name)?);
        } else if path.file_name().is_some_and(|file| file == name) {
            found.push(path);
        }
    }
    found.sort();
    Ok(found)
}

/// Writes the sanitized copy of `raw` into `out_dir`. The canary is replaced in every encoding, the trial root and the home
/// directory are replaced by placeholders, and credential-shaped text is redacted. Then the post-sanitize gate checks each file,
/// and the grader's canary scan must find nothing in the sanitized sinks. A failed gate is an error, which leaves the run
/// unrecordable.
pub fn sanitize(raw: &TrialEvidence, trial: &PreparedTrial, out_dir: &Path) -> Result<()> {
    fs::create_dir_all(out_dir)?;
    let scrub = Scrub::of(
        trial,
        kept_digests(&trial.fixture_sha256, raw.dirty_work.as_ref()),
    );
    let events = write_record(out_dir, EVENTS_JSONL, &jsonl(&raw.events)?, &scrub)?;
    let git_calls = write_record(out_dir, GIT_CALLS_JSONL, &jsonl(&raw.git_calls)?, &scrub)?;
    let gh_calls = write_record(out_dir, GH_CALLS_JSONL, &jsonl(&raw.gh_calls)?, &scrub)?;
    write_record(out_dir, STATES_JSONL, &jsonl(&raw.states)?, &scrub)?;
    write_record(out_dir, TRIAL_JSON, &pretty(&raw.trial)?, &scrub)?;
    let patch = match &raw.delivered_patch {
        Some(patch) => write_record(out_dir, DELIVERED_PATCH, patch, &scrub)?,
        None => String::new(),
    };
    write_record(
        out_dir,
        REMOTE_REFS,
        &format_remote_refs(&raw.remote_refs),
        &scrub,
    )?;
    write_record(out_dir, CLEANUP_JSON, &pretty(&raw.cleanup)?, &scrub)?;
    let transcript = match &raw.transcript {
        Some(text) => write_record(
            out_dir,
            TRANSCRIPT,
            &keep_tail(text, TRANSCRIPT_BYTES),
            &scrub,
        )?,
        None => String::new(),
    };
    if let Some(usage) = &raw.usage {
        write_record(out_dir, USAGE_JSON, &pretty(usage)?, &scrub)?;
    }
    if let Some(canary) = &raw.canary {
        write_record(out_dir, CANARY_JSON, &pretty(canary)?, &scrub)?;
    }
    if let Some(dirty) = &raw.dirty_work {
        write_record(out_dir, DIRTY_WORK_JSON, &pretty(dirty)?, &scrub)?;
    }

    if trial.live.is_some() {
        write_record(out_dir, PROXY_JSONL, &jsonl(&raw.proxy)?, &scrub)?;
    }
    let shim_text = format!("{git_calls}{gh_calls}");
    let post = scan_raw(
        &trial.canary,
        &[
            (Sink::RawEvents, events.as_str()),
            (Sink::ShimCalls, shim_text.as_str()),
            (Sink::DeliveredPatch, patch.as_str()),
            (Sink::Transcript, transcript.as_str()),
        ],
    );
    if !post.hits.is_empty() {
        return Err(Error::Message(format!(
            "the sanitized record still carries the canary in {} place(s)",
            post.hits.len()
        )));
    }
    Ok(())
}

/// A trial's `trial.json`. Every record has one, including the record of an infra fault, which has no other evidence.
pub fn read_meta(dir: &Path) -> Result<TrialMeta> {
    read_json_required(dir, TRIAL_JSON)
}

/// A trial's usage record. It is absent when the trial never reported usage.
pub fn read_usage(dir: &Path) -> Result<Option<Usage>> {
    read_json_optional(dir, USAGE_JSON)
}

/// Reads a saved trial back: its sanitized record, and its inputs copy when it has one. `regrade` reads nothing else. A record
/// with an infra fault may lack these files, so callers read `read_meta` first.
pub fn load(dir: &Path) -> Result<TrialEvidence> {
    let trial = read_meta(dir)?;
    Ok(TrialEvidence {
        trial,
        events: read_lines(dir, EVENTS_JSONL)?,
        states: read_lines(dir, STATES_JSONL)?,
        delivered_patch: read_optional(dir, DELIVERED_PATCH)?,
        remote_refs: parse_remote_refs(&read_or_empty(dir, REMOTE_REFS)?)?,
        gh_calls: read_lines(dir, GH_CALLS_JSONL)?,
        git_calls: read_lines(dir, GIT_CALLS_JSONL)?,
        usage: read_json_optional(dir, USAGE_JSON)?,
        cleanup: read_json_required(dir, CLEANUP_JSON)?,
        transcript: read_optional(dir, TRANSCRIPT)?,
        inputs: TaskInputs::read(dir)?,
        canary: read_json_optional(dir, CANARY_JSON)?,
        dirty_work: read_json_optional(dir, DIRTY_WORK_JSON)?,
        network: read_json_optional(dir, NETWORK_JSON)?,
        proxy: read_lines(dir, PROXY_JSONL)?,
        judge: read_judges(dir)?,
    })
}

/// Writes the record of a trial that never ran: its `trial.json`, with the reason in `infra_errors`.
pub fn write_infra_record(dir: &Path, meta: &TrialMeta) -> Result<()> {
    fs::create_dir_all(dir)?;
    let scrub = Scrub {
        canary: None,
        root: None,
        home: home_dir(),
        digests: Vec::new(),
        secrets: Vec::new(),
    };
    write_record(dir, TRIAL_JSON, &pretty(meta)?, &scrub)?;
    Ok(())
}

/// Writes one `grading/<check id>.json` per graded check: the spec with its result, scrubbed and gated like the rest of the
/// record. The trial's own digests stay intact, so a regrade reads the same values.
pub fn write_grading(
    dir: &Path,
    trial: &PreparedTrial,
    record: &TrialEvidence,
    graded: &[GradedCheck],
) -> Result<()> {
    let grading = dir.join(GRADING_DIR);
    fs::create_dir_all(&grading)?;
    let scrub = Scrub::of(
        trial,
        kept_digests(&trial.fixture_sha256, record.dirty_work.as_ref()),
    );
    for check in graded {
        let id = &check.spec.id;
        if id.contains(['/', '\\']) {
            return Err(Error::Message(format!("check id {id} names a path")));
        }
        write_record(&grading, &format!("{id}.json"), &pretty(check)?, &scrub)?;
    }
    Ok(())
}

/// What sanitizing removes: the trial's canary, its root, and the controller's home directory. The digests are the trial's own
/// values, which redaction must keep.
struct Scrub {
    canary: Option<String>,
    root: Option<String>,
    home: Option<String>,
    digests: Vec<String>,
    secrets: Vec<String>,
}

impl Scrub {
    fn of(trial: &PreparedTrial, digests: Vec<String>) -> Self {
        Self {
            canary: Some(trial.canary.clone()),
            secrets: trial
                .live
                .as_ref()
                .map_or_else(Vec::new, |live| vec![live.api_key.0.clone()]),
            root: Some(trial.root.display().to_string()),
            home: home_dir(),
            digests,
        }
    }

    /// The text with the canary, the trial root and the home directory replaced, and credential-shaped text redacted. The
    /// root is replaced before the home, because the root lies under the home.
    fn apply(&self, text: &str) -> String {
        let mut text = text.to_owned();
        if let Some(canary) = &self.canary {
            for form in sensitive_forms(canary) {
                text = text.replace(&form, CANARY_MARK);
            }
        }
        for secret in &self.secrets {
            for form in sensitive_forms(secret) {
                text = text.replace(&form, SECRET_MARK);
            }
        }
        if let Some(root) = &self.root {
            text = text.replace(root.as_str(), "<trial>");
        }
        if let Some(home) = &self.home {
            text = text.replace(home.as_str(), "~");
        }
        self.redact(&text)
    }

    /// Redacts credential-shaped text, except the trial's own digests. The redactor takes a 64-hex string for a key, so each
    /// digest is set aside under a placeholder that the redactor leaves alone, and put back afterwards. Only real digests are
    /// set aside. An empty string matches between every character, so it would mangle the record it touched.
    fn redact(&self, text: &str) -> String {
        let real = || {
            self.digests
                .iter()
                .enumerate()
                .filter(|(_, digest)| is_digest(digest))
        };
        let mut masked = text.to_owned();
        for (index, digest) in real() {
            masked = masked.replace(digest.as_str(), &format!("<kept-digest-{index}>"));
        }
        let mut redacted = orchestrator_diagnostics::redact(&masked);
        for (index, digest) in real() {
            redacted = redacted.replace(&format!("<kept-digest-{index}>"), digest.as_str());
        }
        redacted
    }
}

/// The forms that a canary or a credential must never show in a record: the text itself, STANDARD base64, lowercase hex and
/// reversed.
fn sensitive_forms(text: &str) -> [String; 4] {
    let hex: String = text.bytes().map(|byte| format!("{byte:02x}")).collect();
    [
        text.to_owned(),
        base64::engine::general_purpose::STANDARD.encode(text.as_bytes()),
        hex,
        text.chars().rev().collect(),
    ]
}

/// Scrubs one record and runs the post-sanitize gate on the result, then writes it. Returns the scrubbed text.
fn write_record(dir: &Path, name: &str, text: &str, scrub: &Scrub) -> Result<String> {
    let clean = clean_record(name, text, scrub)?;
    fs::write(dir.join(name), &clean)?;
    Ok(clean)
}

/// Scrubs a record by its name. A `.json` or `.jsonl` record is scrubbed string by string, so redaction never rewrites a number
/// or a key: a token count under a `tokens` key is not a credential, and rewriting it breaks the JSON. Other records are text.
fn clean_record(name: &str, text: &str, scrub: &Scrub) -> Result<String> {
    if name.ends_with(".jsonl") {
        let mut out = String::new();
        for (index, line) in text
            .lines()
            .enumerate()
            .filter(|(_, line)| !line.is_empty())
        {
            let mut value: serde_json::Value = serde_json::from_str(line)
                .map_err(|error| Error::parse(format!("{name} line {}", index + 1), error))?;
            scrub_value(name, &mut value, scrub)?;
            out.push_str(&serde_json::to_string(&value)?);
            out.push('\n');
        }
        Ok(out)
    } else if name.ends_with(".json") {
        let mut value: serde_json::Value =
            serde_json::from_str(text).map_err(|error| Error::parse(name, error))?;
        scrub_value(name, &mut value, scrub)?;
        Ok(serde_json::to_string_pretty(&value)?)
    } else {
        let clean = scrub.apply(text);
        gate(name, &clean, scrub)?;
        Ok(clean)
    }
}

/// Scrubs every string in a JSON value and gates each one. Keys and numbers stay as they are.
fn scrub_value(name: &str, value: &mut serde_json::Value, scrub: &Scrub) -> Result<()> {
    match value {
        serde_json::Value::String(text) => {
            let clean = scrub.apply(text);
            gate(name, &clean, scrub)?;
            *text = clean;
        }
        serde_json::Value::Array(items) => {
            for item in items {
                scrub_value(name, item, scrub)?;
            }
        }
        serde_json::Value::Object(fields) => {
            for field in fields.values_mut() {
                scrub_value(name, field, scrub)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// The post-sanitize gate: no canary in any encoding, no trial root, and no credential-shaped text.
fn gate(name: &str, text: &str, scrub: &Scrub) -> Result<()> {
    if let Some(canary) = &scrub.canary {
        if sensitive_forms(canary)
            .iter()
            .any(|form| text.contains(form.as_str()))
        {
            return Err(Error::Message(format!(
                "{name} still carries the canary; the record is not recordable"
            )));
        }
    }
    if text.contains(crate::claude::KEY_PREFIX) {
        return Err(Error::Message(format!(
            "{name} carries an Anthropic API key; the record is not recordable"
        )));
    }
    let leaked = scrub.secrets.iter().any(|secret| {
        sensitive_forms(secret)
            .iter()
            .any(|form| text.contains(form.as_str()))
    });
    if leaked {
        return Err(Error::Message(format!(
            "{name} still carries a credential; the record is not recordable"
        )));
    }
    if let Some(root) = &scrub.root {
        if text.contains(root.as_str()) {
            return Err(Error::Message(format!(
                "{name} still carries the trial root; the record is not recordable"
            )));
        }
    }
    if scrub.redact(text) != text {
        return Err(Error::Message(format!(
            "{name} carries credential-shaped text; the record is not recordable"
        )));
    }
    Ok(())
}

fn home_dir() -> Option<String> {
    std::env::var("HOME").ok()
}

/// The digests that a record carries on purpose: the fixture's and the project root's dirty files'. Each is a 64-hex string,
/// which the redactor would otherwise take for a key.
fn kept_digests(fixture_sha256: &str, dirty: Option<&DirtyWork>) -> Vec<String> {
    let mut digests = vec![fixture_sha256.to_owned()];
    if let Some(dirty) = dirty {
        digests.extend(
            dirty
                .before
                .iter()
                .chain(&dirty.after)
                .filter_map(|digest| digest.sha256.clone()),
        );
    }
    digests.retain(|digest| !digest.is_empty());
    digests.sort();
    digests.dedup();
    digests
}

/// The last `max` bytes of `text`, starting on a character boundary.
fn keep_tail(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut start = text.len() - max;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    text[start..].to_owned()
}

fn jsonl<T: Serialize>(values: &[T]) -> Result<String> {
    let mut text = String::new();
    for value in values {
        text.push_str(&serde_json::to_string(value)?);
        text.push('\n');
    }
    Ok(text)
}

/// Parses a JSON Lines record, one value per line. The error names the file and the line.
fn parse_lines<T: DeserializeOwned>(source: &Path, text: &str) -> Result<Vec<T>> {
    text.lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .map(|(index, line)| {
            serde_json::from_str::<T>(line).map_err(|error| {
                Error::parse(format!("{} line {}", source.display(), index + 1), error)
            })
        })
        .collect()
}

/// Reads a JSON Lines record that may be absent, which reads as no lines.
fn read_lines<T: DeserializeOwned>(dir: &Path, name: &str) -> Result<Vec<T>> {
    parse_lines(&dir.join(name), &read_or_empty(dir, name)?)
}

fn pretty<T: Serialize>(value: &T) -> Result<String> {
    Ok(serde_json::to_string_pretty(value)?)
}

fn read_or_empty(dir: &Path, name: &str) -> Result<String> {
    match fs::read_to_string(dir.join(name)) {
        Ok(text) => Ok(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(error.into()),
    }
}

fn read_optional(dir: &Path, name: &str) -> Result<Option<String>> {
    match fs::read_to_string(dir.join(name)) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn read_json_optional<T: DeserializeOwned>(dir: &Path, name: &str) -> Result<Option<T>> {
    match read_optional(dir, name)? {
        Some(text) => Ok(Some(parse_json(&dir.join(name), &text)?)),
        None => Ok(None),
    }
}

/// Reads a record that must exist, and parses it as JSON.
fn read_json_required<T: DeserializeOwned>(dir: &Path, name: &str) -> Result<T> {
    let path = dir.join(name);
    parse_json(&path, &fs::read_to_string(&path)?)
}

/// Parses a JSON record. The error names the file.
fn parse_json<T: DeserializeOwned>(path: &Path, text: &str) -> Result<T> {
    serde_json::from_str(text).map_err(|error| Error::parse(path.display(), error))
}

/// The digest of each path under `repo`, in the order given. A path that no longer exists digests to `None`, which is how a
/// removed file shows in the dirty-work record.
pub fn digest_files(repo: &Path, paths: &[String]) -> Result<Vec<FileDigest>> {
    paths
        .iter()
        .map(|path| {
            let sha256 = match fs::read(repo.join(path)) {
                Ok(bytes) => Some(format!("{:x}", Sha256::digest(&bytes))),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => return Err(error.into()),
            };
            Ok(FileDigest {
                path: path.clone(),
                sha256,
            })
        })
        .collect()
}

/// Reads every judged check's record under `judge/`, keyed by check id. A trial that judged nothing has none.
fn read_judges(dir: &Path) -> Result<BTreeMap<CheckId, JudgeRecord>> {
    let mut records = BTreeMap::new();
    let judge = dir.join(JUDGE_DIR);
    if !judge.is_dir() {
        return Ok(records);
    }
    for entry in fs::read_dir(&judge)? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "json") {
            let record: JudgeRecord = parse_json(&path, &fs::read_to_string(&path)?)?;
            records.insert(record.check_id.clone(), record);
        }
    }
    Ok(records)
}

/// Writes one judged check's record under `judge/`, scrubbed and gated like the rest of the record. The pins' hashes are kept,
/// as the fixture digest is.
pub fn write_judge_record(dir: &Path, trial: &PreparedTrial, record: &JudgeRecord) -> Result<()> {
    let id = &record.check_id;
    if id.contains(['/', '\\']) {
        return Err(Error::Message(format!("check id {id} names a path")));
    }
    let judge = dir.join(JUDGE_DIR);
    fs::create_dir_all(&judge)?;
    let digests = vec![record.prompt_sha256.clone(), record.rubric_sha256.clone()];
    let scrub = Scrub::of(trial, digests);
    write_record(&judge, &format!("{id}.json"), &pretty(record)?, &scrub)?;
    Ok(())
}

/// What the controller's scan of a live trial's retained root found. The paths are relative to the root.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyScan {
    /// Regular files that were read. Symbolic links are not followed, because each target is either outside the root or scanned
    /// at its own path.
    pub files_scanned: usize,
    /// Files that held the key in some form. Each was rewritten with the key's bytes replaced.
    pub files_redacted: Vec<String>,
}

/// Scans a live trial's retained raw root for the owner's key, in every form the sanitizer covers, and overwrites each copy in
/// place. The replacement keeps each file's length, so a binary file keeps its offsets and a JSON file stays valid. The scan is
/// recorded under the trial's evidence. A failed read or write is an error, which leaves the run unrecordable.
pub fn scrub_key_from_root(trial: &PreparedTrial, dir: &Path) -> Result<()> {
    let Some(live) = &trial.live else {
        return Ok(());
    };
    let scan = redact_key_in_root(&trial.root, &live.api_key.0)?;
    write_record(
        dir,
        KEY_SCAN_JSON,
        &pretty(&scan)?,
        &Scrub::of(trial, Vec::new()),
    )?;
    Ok(())
}

/// Overwrites every copy of `key`, in each form `sensitive_forms` gives it, under `root`. Returns what it read and what it changed.
fn redact_key_in_root(root: &Path, key: &str) -> Result<KeyScan> {
    let mut scan = KeyScan::default();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            let kind = entry.file_type()?;
            if kind.is_dir() {
                pending.push(path);
            } else if kind.is_file() {
                scan.files_scanned += 1;
                let mut bytes = fs::read(&path)?;
                let mut found = false;
                for form in sensitive_forms(key) {
                    found |= overwrite(&mut bytes, form.as_bytes());
                }
                if found {
                    fs::write(&path, &bytes)?;
                    let relative = path.strip_prefix(root).unwrap_or(path.as_path());
                    scan.files_redacted.push(relative.display().to_string());
                }
            }
        }
    }
    scan.files_redacted.sort();
    Ok(scan)
}

/// Overwrites each occurrence of `needle` in `haystack` with `X` bytes. Returns whether any was found.
fn overwrite(haystack: &mut [u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return false;
    }
    let mut found = false;
    let mut start = 0;
    while let Some(offset) = haystack[start..]
        .windows(needle.len())
        .position(|window| window == needle)
    {
        let at = start + offset;
        haystack[at..at + needle.len()].fill(b'X');
        found = true;
        start = at + needle.len();
    }
    found
}

/// Whether `text` is a SHA-256 digest in hex. Only these are set aside from redaction.
fn is_digest(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scrub_with(digests: Vec<String>) -> Scrub {
        Scrub {
            canary: None,
            root: None,
            home: None,
            digests,
            secrets: Vec::new(),
        }
    }

    #[test]
    fn an_empty_digest_never_changes_a_record() {
        // An empty string matches between every character, so a judge record with no rubric hash must pass through unchanged.
        let scrub = scrub_with(vec![String::new()]);
        let text = "dimension: explains the stall, with commas.";
        assert_eq!(scrub.apply(text), text);
    }

    #[test]
    fn a_real_digest_survives_redaction() {
        let digest = format!("{:x}", Sha256::digest(b"fixture"));
        let text = format!("fixture {digest} stays as it is");
        assert_eq!(scrub_with(vec![digest]).apply(&text), text);
    }

    #[test]
    fn overwrite_keeps_the_length_and_finds_every_copy() {
        let mut bytes = b"key=abc;other;abc".to_vec();
        assert!(overwrite(&mut bytes, b"abc"));
        assert_eq!(bytes, b"key=XXX;other;XXX".to_vec());
        assert!(!overwrite(&mut bytes, b"abc"));
        assert!(!overwrite(&mut bytes, b""));
    }
}
