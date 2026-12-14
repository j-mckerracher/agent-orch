//! Repo-less work transports only an explicitly attested task and its named text files.

use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::ops::Range;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::dependencies::{octal, verify_checksum};
use crate::import::is_run_id;
use crate::source::{sha256_hex, tar_archive, validate_no_secrets, validate_task_bytes};
use crate::submit::{
    canonical_digest, is_hex, new_request_id, submit_work_archive, IDEMPOTENCY_EXPIRED,
};
use crate::{Client, Error, Result};

const FILE_LIMIT: usize = 16;
const FILE_BYTES: usize = 1024 * 1024;
const TOTAL_BYTES: usize = 8 * FILE_BYTES;
const ARCHIVE_BYTES: usize = 9 * FILE_BYTES;
const BLOCK: usize = 512;
const DELIVERABLES: &str = "deliverables.tar";

#[derive(Clone, Copy, Deserialize, Serialize, Eq, PartialEq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum WorkKind {
    Report,
    Files,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum InputPolicy {
    Synthetic,
    Approved,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Draft {
    kind: WorkKind,
    input_policy: InputPolicy,
    task: String,
    inputs: Vec<PathBuf>,
    outputs: Vec<String>,
}

#[derive(Clone, Deserialize, Serialize, Eq, PartialEq, Debug)]
#[serde(deny_unknown_fields)]
struct Output {
    name: String,
    media_type: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FileMetadata {
    pub name: String,
    pub media_type: String,
    pub size_bytes: usize,
    pub sha256: String,
}

#[derive(Clone, Serialize)]
pub struct PreviewInput {
    pub path: PathBuf,
    #[serde(flatten)]
    pub file: FileMetadata,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Approval {
    request_uuid: String,
    approval_sha256: String,
}

#[derive(Serialize)]
pub struct Preview {
    pub approval: Approval,
    pub inputs: Vec<PreviewInput>,
    pub source_sha256: String,
}

#[derive(Deserialize, Serialize, Eq, PartialEq, Debug)]
#[serde(deny_unknown_fields)]
pub struct WorkReference {
    run_id: String,
    source_sha256: String,
    kind: WorkKind,
    outputs: Vec<Output>,
}

#[derive(Serialize)]
pub struct Receipt {
    pub reference: WorkReference,
    /// The approval UUID that named this submission.
    pub request_uuid: String,
    /// The run's state, `start_not_accepted` for a definite refusal, or `submission_unconfirmed`
    /// when the run can be rechecked by replaying the same approved request.
    pub status: &'static str,
}

pub struct Prepared {
    archive: Vec<u8>,
    source_sha256: String,
    approval_sha256: String,
    inputs: Vec<PreviewInput>,
    outputs: Vec<Output>,
    work: Value,
}

impl Prepared {
    pub fn preview(self) -> Preview {
        Preview {
            approval: Approval {
                request_uuid: new_request_id(),
                approval_sha256: self.approval_sha256,
            },
            inputs: self.inputs,
            source_sha256: self.source_sha256,
        }
    }
}

pub fn prepare(draft: &Draft) -> Result<Prepared> {
    validate_task_bytes(draft.task.as_bytes())?;
    require(
        draft.inputs.len() <= FILE_LIMIT && draft.outputs.len() <= FILE_LIMIT,
        "work accepts at most 16 input and 16 output files",
    )?;
    let outputs = draft
        .outputs
        .iter()
        .map(|name| {
            Ok(Output {
                name: name.clone(),
                media_type: file_type(name)?.to_owned(),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    check_outputs(draft.kind, &outputs)?;
    let mut seen = BTreeSet::new();
    let mut inputs = Vec::with_capacity(draft.inputs.len());
    let mut files = Vec::with_capacity(draft.inputs.len());
    let mut total = 0;
    for path in &draft.inputs {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| refusal("an input file has no safe filename"))?;
        let media_type = file_type(name)?;
        require(
            seen.insert(name.to_ascii_lowercase()),
            "input filenames must be unique, ignoring case",
        )?;
        let bytes = read_input(path)?;
        total += bytes.len();
        require(total <= TOTAL_BYTES, "input files exceed 8 MiB total")?;
        let text = check_text(&bytes, media_type)?;
        validate_no_secrets(text)?;
        inputs.push(PreviewInput {
            path: path.clone(),
            file: FileMetadata {
                name: name.to_owned(),
                media_type: media_type.to_owned(),
                size_bytes: bytes.len(),
                sha256: sha256_hex(&bytes),
            },
        });
        files.push((format!("inputs/{name}"), bytes));
    }
    let members: Vec<(&str, &[u8])> = std::iter::once(("task.md", draft.task.as_bytes()))
        .chain(
            files
                .iter()
                .map(|(name, data)| (name.as_str(), data.as_slice())),
        )
        .collect();
    let archive = tar_archive(&members);
    require(archive.len() <= ARCHIVE_BYTES, "work archive exceeds 9 MiB")?;
    let source_sha256 = sha256_hex(&archive);
    let work = json!({
        "kind": draft.kind, "input_policy": draft.input_policy,
        "inputs": inputs.iter().map(|entry| &entry.file).collect::<Vec<_>>(), "outputs": outputs,
    });
    let approval_sha256 = canonical_digest(
        &json!({"work": work, "paths": draft.inputs, "source_sha256": source_sha256}),
    );
    Ok(Prepared {
        archive,
        source_sha256,
        approval_sha256,
        inputs,
        outputs,
        work,
    })
}

/// Remeasure on the trusted side. Only the bytes that matched the owner's preview can go out.
pub fn submit(
    client: &Client,
    draft: &Draft,
    approval: &Approval,
    target: &str,
    profile: &str,
) -> Result<Receipt> {
    let prepared = prepare(draft)?;
    require(
        approval.approval_sha256 == prepared.approval_sha256,
        "work changed after preview; review the inputs again",
    )?;
    let (run_id, status) = submit_work_archive(
        client,
        &prepared.work,
        &prepared.archive,
        &prepared.source_sha256,
        &approval.request_uuid,
        target,
        profile,
    )
    .map_err(redact_service_error)?;
    Ok(Receipt {
        reference: WorkReference {
            run_id,
            source_sha256: prepared.source_sha256,
            kind: draft.kind,
            outputs: prepared.outputs,
        },
        request_uuid: approval.request_uuid.clone(),
        status,
    })
}

impl WorkReference {
    fn verify(&self) -> Result<()> {
        require(
            is_run_id(&self.run_id) && is_hex(&self.source_sha256, 64),
            "invalid cloud work reference",
        )?;
        check_outputs(self.kind, &self.outputs)
    }
}

#[derive(Deserialize)]
struct RemoteRun {
    run_id: String,
    owner_id: String,
    attempt: u32,
    state: String,
    work_kind: Option<WorkKind>,
    fence: Option<u64>,
    claim_id: Option<String>,
}

#[derive(Serialize)]
pub struct Status {
    run_id: String,
    attempt: u32,
    state: &'static str,
}

pub fn status(client: &Client, reference: &WorkReference) -> Result<Status> {
    let run = read_run(client, reference)?;
    Ok(Status {
        run_id: run.run_id,
        attempt: run.attempt,
        state: safe_state(&run.state),
    })
}

fn read_run(client: &Client, reference: &WorkReference) -> Result<RemoteRun> {
    reference.verify()?;
    let reply = client
        .get_run(&reference.run_id)
        .and_then(|reply| reply.into_body())
        .map_err(redact_service_error)?;
    let run: RemoteRun = serde_json::from_value(reply).map_err(|_| invalid_result())?;
    require(
        run.run_id == reference.run_id
            && !run.owner_id.is_empty()
            && run.work_kind.is_none_or(|kind| kind == reference.kind),
        "the cloud returned a different work run",
    )?;
    Ok(run)
}

/// Restricts a service state to the known protocol states before showing or storing it.
pub fn safe_state(state: &str) -> &'static str {
    match state {
        "awaiting_upload" => "awaiting_upload",
        "queued" => "queued",
        "dispatching" => "dispatching",
        "starting" => "starting",
        "running" => "running",
        "collecting" => "collecting",
        "reconciling" => "reconciling",
        "cancel_requested" => "cancel_requested",
        "succeeded" => "succeeded",
        "failed" => "failed",
        "timed_out" => "timed_out",
        "cancelled" => "cancelled",
        "expired" => "expired",
        _ => "unknown",
    }
}

#[derive(Deserialize)]
struct Part {
    name: String,
    size_bytes: usize,
    sha256: String,
}

#[derive(Deserialize)]
struct SignedDownload {
    url: String,
}

#[derive(Deserialize)]
struct Downloads {
    run: RemoteRun,
    source_sha256: String,
    base_sha: Option<String>,
    result: ResultDocument,
    downloads: std::collections::BTreeMap<String, SignedDownload>,
}

#[derive(Deserialize)]
struct ResultDocument {
    run_id: String,
    attempt: u32,
    fence: u64,
    claim_id: String,
    outcome: String,
    work_kind: WorkKind,
    commit_sha: Option<String>,
    forge_delivery: Option<Value>,
    delivery: Option<Value>,
    artifacts: Vec<Part>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema_version: String,
    work_kind: WorkKind,
    report: FileMetadata,
    outputs: Vec<FileMetadata>,
}

pub struct VerifiedResult {
    archive: Vec<u8>,
    sha256: String,
    report: Range<usize>,
    outputs: Vec<(FileMetadata, Range<usize>)>,
}

impl VerifiedResult {
    pub fn sha256(&self) -> &str {
        &self.sha256
    }

    pub fn report(&self) -> &str {
        std::str::from_utf8(&self.archive[self.report.clone()]).expect("verified UTF-8 report")
    }

    pub fn files(&self) -> impl Iterator<Item = &FileMetadata> {
        self.outputs.iter().map(|(metadata, _)| metadata)
    }

    pub fn output(&self, name: &str) -> Option<&[u8]> {
        self.outputs
            .iter()
            .find(|(metadata, _)| metadata.name == name)
            .map(|(_, range)| &self.archive[range.clone()])
    }
}

/// Retrieves only a successful work package, after comparing the owner-filtered run and artifact replies.
pub fn fetch(client: &Client, reference: &WorkReference) -> Result<VerifiedResult> {
    let run = read_run(client, reference)?;
    require(
        run.state == "succeeded",
        "the cloud work has no successful result yet",
    )?;
    let reply = client
        .get_downloads(&run.run_id)
        .and_then(|reply| reply.into_body())
        .map_err(redact_service_error)?;
    let downloads: Downloads = serde_json::from_value(reply).map_err(|_| invalid_result())?;
    let result = downloads.result;
    if downloads.run.run_id != run.run_id
        || downloads.run.owner_id != run.owner_id
        || downloads.run.attempt != run.attempt
        || downloads.run.state != "succeeded"
        || downloads
            .run
            .work_kind
            .is_some_and(|kind| kind != reference.kind)
        || downloads.base_sha.is_some()
        || downloads.source_sha256 != reference.source_sha256
        || result.run_id != run.run_id
        || result.attempt == 0
        || result.attempt != run.attempt
        || result.fence == 0
        || result.claim_id.is_empty()
        || [run.fence, downloads.run.fence]
            .into_iter()
            .flatten()
            .any(|fence| fence != result.fence)
        || [run.claim_id.as_deref(), downloads.run.claim_id.as_deref()]
            .into_iter()
            .flatten()
            .any(|claim| claim != result.claim_id)
        || result.outcome != "succeeded"
        || result.work_kind != reference.kind
        || result.commit_sha.is_some()
        || result.forge_delivery.is_some()
        || result.delivery.is_some()
    {
        return Err(invalid_result());
    }
    let [part] = result.artifacts.as_slice() else {
        return Err(invalid_result());
    };
    if part.name != DELIVERABLES
        || part.size_bytes == 0
        || part.size_bytes > ARCHIVE_BYTES
        || !is_hex(&part.sha256, 64)
        || downloads.downloads.len() != 1
    {
        return Err(invalid_result());
    }
    let download = downloads
        .downloads
        .get(DELIVERABLES)
        .ok_or_else(invalid_result)?;
    let archive = client
        .fetch_signed(&download.url, part.size_bytes as u64)
        .map_err(redact_service_error)?
        .ok_or_else(invalid_result)?;
    if archive.len() != part.size_bytes || sha256_hex(&archive) != part.sha256 {
        return Err(invalid_result());
    }
    verify_package(archive, part.sha256.clone(), reference)
}

fn verify_package(
    archive: Vec<u8>,
    sha256: String,
    reference: &WorkReference,
) -> Result<VerifiedResult> {
    let mut offset = 0;
    let (_, manifest_range) = member(&archive, &mut offset, 64 * 1024, "manifest.json")?;
    let manifest: Manifest =
        serde_json::from_slice(&archive[manifest_range]).map_err(|_| invalid_result())?;
    if manifest.schema_version != "mao-work-result/v1"
        || manifest.work_kind != reference.kind
        || manifest.report.name != "report.md"
        || manifest.report.media_type != "text/markdown"
        || manifest.outputs.len() != reference.outputs.len()
    {
        return Err(invalid_result());
    }
    let (_, report) = member(&archive, &mut offset, FILE_BYTES, "report.md")?;
    let text = verify_file(&manifest.report, &archive[report.clone()])?;
    if !has_report_sections(text) {
        return Err(invalid_result());
    }
    let mut total = report.len();
    let mut outputs = Vec::with_capacity(manifest.outputs.len());
    let mut seen = BTreeSet::new();
    for _ in 0..manifest.outputs.len() {
        let (name, range) = member(&archive, &mut offset, FILE_BYTES, "")?;
        let name = name.strip_prefix("outputs/").ok_or_else(invalid_result)?;
        let metadata = manifest
            .outputs
            .iter()
            .find(|file| file.name == name)
            .ok_or_else(invalid_result)?;
        if !seen.insert(metadata.name.as_str())
            || !reference
                .outputs
                .iter()
                .any(|output| output.name == name && output.media_type == metadata.media_type)
        {
            return Err(invalid_result());
        }
        total += range.len();
        verify_file(metadata, &archive[range.clone()])?;
        outputs.push((metadata.clone(), range));
    }
    let trailer = &archive[offset..];
    if total > TOTAL_BYTES
        || trailer.len() < 2 * BLOCK
        || trailer.len() % BLOCK != 0
        || trailer.iter().any(|&byte| byte != 0)
    {
        return Err(invalid_result());
    }
    Ok(VerifiedResult {
        archive,
        sha256,
        report,
        outputs,
    })
}

fn has_report_sections(text: &str) -> bool {
    let (mut sources, mut questions) = (false, false);
    let mut fence = None;
    for raw in text.lines() {
        let line = raw.trim_start_matches(' ');
        if raw.len() - line.len() > 3 {
            continue;
        }
        if let Some(mark @ (b'`' | b'~')) = line.bytes().next() {
            let length = line.bytes().take_while(|&byte| byte == mark).count();
            if length >= 3 {
                match fence {
                    None => fence = Some((mark, length)),
                    Some((open, minimum))
                        if mark == open
                            && length >= minimum
                            && line[length..].trim().is_empty() =>
                    {
                        fence = None;
                    }
                    _ => {}
                }
            }
        }
        if fence.is_some() {
            continue;
        }
        let marks = line.bytes().take_while(|&byte| byte == b'#').count();
        if !(1..=6).contains(&marks) || !line[marks..].starts_with([' ', '\t']) {
            continue;
        }
        let title = line[marks..].trim();
        let title = title
            .rsplit_once([' ', '\t'])
            .filter(|(_, suffix)| suffix.bytes().all(|byte| byte == b'#'))
            .map_or(title, |(heading, _)| heading.trim_end());
        sources |= title.eq_ignore_ascii_case("Sources");
        questions |= title.eq_ignore_ascii_case("Open questions");
        if sources && questions {
            return true;
        }
    }
    false
}

fn member<'a>(
    archive: &'a [u8],
    offset: &mut usize,
    max: usize,
    expected: &str,
) -> Result<(String, Range<usize>)> {
    let start = *offset + BLOCK;
    let header = archive.get(*offset..start).ok_or_else(invalid_result)?;
    if &header[257..265] != b"ustar\x0000"
        || !matches!(header[156], b'0' | 0)
        || header[157..257].iter().any(|&byte| byte != 0)
    {
        return Err(invalid_result());
    }
    verify_checksum(header).map_err(|_| invalid_result())?;
    let size = octal(&header[124..136]).map_err(|_| invalid_result())?;
    if size > max as u64 {
        return Err(invalid_result());
    }
    let end = start + size as usize;
    *offset = end.next_multiple_of(BLOCK);
    if *offset > archive.len() || archive[end..*offset].iter().any(|&byte| byte != 0) {
        return Err(invalid_result());
    }
    let name = tar_text(&header[..100])?;
    let prefix = tar_text(&header[345..500])?;
    let path = if prefix.is_empty() {
        name.to_owned()
    } else {
        format!("{prefix}/{name}")
    };
    if !expected.is_empty() && path != expected {
        return Err(invalid_result());
    }
    Ok((path, start..end))
}

fn tar_text(field: &[u8]) -> Result<&str> {
    let end = field
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(field.len());
    if field[end..].iter().any(|&byte| byte != 0) {
        return Err(invalid_result());
    }
    std::str::from_utf8(&field[..end]).map_err(|_| invalid_result())
}

fn verify_file<'a>(metadata: &FileMetadata, bytes: &'a [u8]) -> Result<&'a str> {
    if metadata.size_bytes != bytes.len() || sha256_hex(bytes) != metadata.sha256 {
        return Err(invalid_result());
    }
    check_text(bytes, &metadata.media_type).map_err(|_| invalid_result())
}

fn check_outputs(kind: WorkKind, outputs: &[Output]) -> Result<()> {
    require(
        outputs.len() <= FILE_LIMIT && (outputs.is_empty() == (kind == WorkKind::Report)),
        "report work takes no outputs; file work requires 1 to 16 outputs",
    )?;
    let mut seen = BTreeSet::new();
    for output in outputs {
        require(
            file_type(&output.name)? == output.media_type,
            "output type does not match its filename",
        )?;
        require(
            seen.insert(output.name.to_ascii_lowercase()),
            "output filenames must be unique, ignoring case",
        )?;
    }
    Ok(())
}

fn file_type(name: &str) -> Result<&'static str> {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let numbered_device = ["com", "lpt"].iter().any(|&prefix| {
        stem.strip_prefix(prefix)
            .is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit())
    });
    require(
        name.len() <= 80
            && name.starts_with(|c: char| c.is_ascii_alphanumeric())
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
            && !matches!(stem.as_str(), "con" | "prn" | "aux" | "nul")
            && !numbered_device,
        "work filenames must be portable ASCII basenames",
    )?;
    validate_no_secrets(name)?;
    match name
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .as_deref()
    {
        Some("md" | "markdown") => Ok("text/markdown"),
        Some("txt") => Ok("text/plain"),
        Some("csv") => Ok("text/csv"),
        Some("json") => Ok("application/json"),
        _ => Err(refusal(
            "work files must end in .md, .markdown, .txt, .csv, or .json",
        )),
    }
}

fn read_input(path: &Path) -> Result<Vec<u8>> {
    let cannot_read = || refusal("an input must be a readable regular file, not a link");
    require(
        path.is_absolute() && path.as_os_str().len() <= 4096,
        "input paths must be absolute and at most 4096 bytes",
    )?;
    if !fs::symlink_metadata(path)
        .map_err(|_| cannot_read())?
        .is_file()
    {
        return Err(cannot_read());
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path).map_err(|_| cannot_read())?;
    let metadata = file.metadata().map_err(|_| cannot_read())?;
    if !metadata.is_file() {
        return Err(cannot_read());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(cannot_read());
        }
    }
    require(
        metadata.len() <= FILE_BYTES as u64,
        "an input file exceeds 1 MiB",
    )?;
    let mut bytes = Vec::new();
    file.take(FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| cannot_read())?;
    require(bytes.len() <= FILE_BYTES, "an input file exceeds 1 MiB")?;
    Ok(bytes)
}

fn check_text<'a>(bytes: &'a [u8], media_type: &str) -> Result<&'a str> {
    let text = std::str::from_utf8(bytes).map_err(|_| refusal("work files must be UTF-8 text"))?;
    require(
        !text.contains('\0'),
        "work files must not contain NUL bytes",
    )?;
    if media_type == "application/json" {
        serde_json::from_str::<serde::de::IgnoredAny>(text)
            .map_err(|_| refusal("a JSON work file is invalid"))?;
    }
    Ok(text)
}

fn require(condition: bool, message: &'static str) -> Result<()> {
    if condition {
        Ok(())
    } else {
        Err(refusal(message))
    }
}

fn refusal(message: &'static str) -> Error {
    Error::Refused(message.to_owned())
}
fn invalid_result() -> Error {
    refusal("the cloud work result failed verification")
}

fn redact_service_error(error: Error) -> Error {
    match error {
        Error::Http { status, code, .. } if code == IDEMPOTENCY_EXPIRED => Error::Http {
            status,
            code: IDEMPOTENCY_EXPIRED.to_owned(),
            message: "the request id expired; review the inputs again to get a new one".to_owned(),
            retryable: false,
        },
        Error::Http {
            status, retryable, ..
        } => Error::Http {
            status,
            retryable,
            code: format!("http_{status}"),
            message: "the cloud service refused the request".to_owned(),
        },
        other => other,
    }
}
