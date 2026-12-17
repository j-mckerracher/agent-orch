//! The run lifecycle on the control API: submit, status, logs, and cancel. A request id names one
//! request, so submit is retry-safe: a lost answer is retried with the same id, never a new one.

use std::collections::BTreeMap;

use orchestrator_core::contract::{CLOUD_HARNESSES, CLOUD_MODELS, CLOUD_THINKING_LEVELS};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::api::Client;
use crate::dependencies::{DependencyBundle, MAX_DEPENDENCY_BYTES};
use crate::error::{Error, Result};
use crate::limits::CLOUD_SOURCE_MAX_BYTES;
use crate::source::SourceExport;
use crate::transport::{retryable_status, Reply};

const MEDIA_TYPE: &str = "application/x-tar";
/// The only resource class the protocol defines; every run requests it.
const CAPACITY: &str = "standard";
const MIN_RUNTIME_SECONDS: u64 = 60;
const MAX_RUNTIME_SECONDS: u64 = 7200;
const MAX_LOG_LIMIT: u32 = 500;
/// The longest requester the create accepts, in bytes: the protocol's `MAX_REQUESTER_LENGTH`.
const MAX_REQUESTER_BYTES: usize = 128;
const MAX_TARGET_BRANCH_BYTES: usize = 200;
const DELIVERY_MODES: [&str; 2] = ["no-mistakes", "direct-PR"];
const HELPER_ALLOWANCES: [&str; 2] = ["read-only-checks", "isolated-scratch"];
/// Run states a submit replay answers with the run's receipt: those after an accepted start, and the terminal
/// ones, whose receipt is the run's original result. Any other state did not start.
const STARTED_STATES: [&str; 10] = [
    "queued",
    "dispatching",
    "starting",
    "running",
    "collecting",
    "reconciling",
    "succeeded",
    "failed",
    "timed_out",
    "cancelled",
];
/// Attempts at the start. A lost or transient answer is retried with the identical body, which the
/// service answers from the recorded receipt while the source generation is still held.
const START_ATTEMPTS: u32 = 3;
const WORK_SUBMISSION_UNCONFIRMED: &str = "submission_unconfirmed";

/// The service's code for a request id past its seven-day window. A submit that gets it takes a new id.
pub const IDEMPOTENCY_EXPIRED: &str = "idempotency_expired";

/// Where a run's source comes from. An archive exports the repository and the task text. A reference names a commit
/// pushed to GitHub, which the cloud clones with the owner's GitHub grant, so only the task text is uploaded (DPES-1292).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum SubmitSource {
    Bundle(SourceExport),
    /// `export` is the task text alone. Its base commit and source digest name the commit on `repository`.
    Reference {
        repository: String,
        export: SourceExport,
        publication: ReferencePublication,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReferencePublication {
    NewPullRequest,
    CandidateOnly { merge_from_sha: Option<String> },
}

/// Managed HVE v2 assignment fields. Protocol v2 requires all three together.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedAssignment {
    pub target_branch: String,
    pub delivery_mode: String,
    pub helper_allowance: Vec<String>,
}

/// One exported source, submitted as one run. Keep `request_uuid` to retry a submit whose answer was
/// lost. Without one, a fresh id is minted, so a lost answer cannot be retried safely.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubmitRequest {
    pub source: SubmitSource,
    pub target: String,
    pub harness: String,
    pub model: String,
    pub thinking: String,
    pub toolchain_profile: String,
    pub max_runtime_seconds: u64,
    /// The task this run belongs to. The create requires it.
    pub task_id: String,
    pub workflow_correlation: String,
    pub origin_repository: String,
    /// Optional managed HVE v2 assignment fields (target branch, delivery mode, helper allowance).
    pub managed_assignment: Option<ManagedAssignment>,
    /// Optional lookup id for `GET /v1/assignments/{id}`, bound to this request.
    pub assignment_id: Option<String>,
    pub request_uuid: Option<String>,
    /// The home requester the run names (DPES-741). The create then also names this request's id as the audit correlation
    /// id, and the worker writes `Task`, `Requester` and `Correlation-Id` trailers on the commit it returns. Send it only to
    /// a controller that accepts those fields.
    pub requester: Option<String>,
    /// The dependency bundle `mao-cloud prepare` built for `source`, uploaded as the run's second object. None when the
    /// tree needs no bundle or reference dependency preparation is disabled.
    pub dependencies: Option<DependencyBundle>,
}

/// Builds the validated create body, including its canonical digest, without sending it.
pub fn create_body(request: &SubmitRequest) -> Result<Value> {
    Ok(plan(request)?.body)
}

/// Creates the run, uploads its source and any dependency bundle, and starts it. Returns `{run_id, request_uuid, status}`.
///
/// Retry with the same `request_uuid` and unchanged create fields and artifacts after `Error::NoAnswer`.
/// This function does not persist the request; callers are responsible for restart-safe replay.
pub fn submit(client: &Client, request: &SubmitRequest) -> Result<Value> {
    let plan = plan(request)?;
    let export = match &request.source {
        SubmitSource::Bundle(export) | SubmitSource::Reference { export, .. } => export,
    };
    submit_archive(client, &plan, export, request.dependencies.as_ref())
}

/// Creates the run, uploads its archive and any dependency bundle, and starts it.
fn submit_archive(
    client: &Client,
    plan: &Plan,
    export: &SourceExport,
    dependencies: Option<&DependencyBundle>,
) -> Result<Value> {
    // Both objects are read and checked before any network call, so a changed file never reaches the service.
    let archive = load_archive(export)?;
    let bundle = match dependencies {
        Some(bundle) => Some((bundle, load_dependencies(bundle)?)),
        None => None,
    };
    let mut run = create(client, plan)?;
    // A bundle the run awaits needs its own capability, so a missing one is refused before the source is sent.
    if bundle.is_some() && run.upload.is_some() && run.dependency_upload.is_none() {
        return Err(missing_dependency_upload(run.status));
    }
    let Some(reply) = put_object(client, plan, &mut run, |run| run.upload.take(), &archive)? else {
        return accepted(&plan.request_id, &run);
    };
    let object_generation = generation(&reply, "source")?;
    let dependency_upload = match &bundle {
        Some((dependency, bytes)) => {
            Some(put_dependencies(client, plan, &mut run, dependency, bytes)?)
        }
        None => None,
    };
    let receipt: StartReceipt = start(
        client,
        plan,
        &run.run_id,
        "source_upload",
        json!({
            "object_generation": object_generation,
            "sha256": export.archive_sha256,
            "size_bytes": export.archive_size,
        }),
        dependency_upload,
    )?;
    Ok(receipt_json(&run.run_id, &plan.request_id, &receipt.state))
}

/// Creates or replays an owner work run without constructing repository or managed-assignment fields.
pub(crate) fn submit_work_archive(
    client: &Client,
    work: &Value,
    archive: &[u8],
    archive_sha256: &str,
    request_id: &str,
    target: &str,
    profile: &str,
) -> Result<(String, &'static str)> {
    rule(is_target(target), "cloud work target is invalid")?;
    rule(
        is_toolchain_profile(profile),
        "cloud work toolchain profile is invalid",
    )?;
    let identity = canonical_request_id(Some(request_id))?;
    rule(
        identity == request_id,
        "cloud work request UUID is not canonical",
    )?;
    let consent = orchestrator_core::contract::CloudOverflowConsent::standing();
    let mut body = json!({
        "protocol_version": "v1",
        "request_uuid": identity,
        "harness": consent.agent,
        "model": consent.model,
        "thinking": consent.thinking,
        "toolchain_profile": profile,
        "target": {"id": target},
        "work": work,
        "budget": {"max_runtime_seconds": crate::limits::CLOUD_RUNTIME_SECONDS},
        "capacity": CAPACITY,
        "assignment": {"task_id": format!("work-{identity}"), "workflow_correlation": identity},
        "source_upload": {
            "size_bytes": archive.len(),
            "sha256": archive_sha256,
            "media_type": MEDIA_TYPE,
        },
    });
    let digest = canonical_digest(&body);
    body["canonical_digest"] = json!(digest);
    let plan = Plan {
        request_id: identity,
        digest,
        body,
    };
    let (status, body) = create_reply(client, &plan)?;
    // Retain a valid run ID even if the rest of the create receipt cannot be used.
    let run_id = body["run"]["run_id"]
        .as_str()
        .filter(|id| crate::import::is_run_id(id))
        .ok_or(Error::NoAnswer)?
        .to_owned();
    let outcome = (|| -> Result<&'static str> {
        let mut run = parse_run(status, body)?;
        let mut may_refresh = true;
        let mut may_put = true;
        let object_generation = loop {
            if run.run_id != run_id || run.dependency_upload.is_some() {
                return Err(mismatch());
            }
            if run.state != "awaiting_upload" {
                return Ok(work_submission_state(&run.state));
            }
            if let Some(generation) = run.work_upload_generation {
                rule(
                    run.status == 200 && generation > 0,
                    "invalid work upload generation",
                )?;
                break generation;
            }
            let Some(upload) = run.upload.as_ref().filter(|_| may_put) else {
                return Ok(WORK_SUBMISSION_UNCONFIRMED);
            };
            let reply = put(client, upload, archive)?;
            if may_refresh && matches!(reply.status, 401 | 403 | 412) {
                // A create-only conflict needs a verified generation, not another PUT.
                may_put = reply.status != 412;
                may_refresh = false;
                run = create(client, &plan)?;
                continue;
            }
            break generation(&reply, "work archive")?;
        };
        let started: Result<WorkStartReceipt> = start(
            client,
            &plan,
            &run_id,
            "source_upload",
            json!({
                "object_generation": object_generation,
                "sha256": archive_sha256,
                "size_bytes": archive.len(),
            }),
            None,
        );
        Ok(match started {
            Ok(receipt) if receipt.run_id == run_id => work_submission_state(&receipt.state),
            // Auth and timeout responses cannot settle an admitted run; a direct start refusal can.
            Err(Error::Http {
                status: status @ 400..=499,
                retryable: false,
                ..
            }) if !matches!(status, 401 | 403 | 408 | 412) => "start_not_accepted",
            _ => WORK_SUBMISSION_UNCONFIRMED,
        })
    })();
    Ok((run_id, outcome.unwrap_or(WORK_SUBMISSION_UNCONFIRMED)))
}

fn work_submission_state(state: &str) -> &'static str {
    match crate::work::safe_state(state) {
        "awaiting_upload" | "unknown" => WORK_SUBMISSION_UNCONFIRMED,
        known => known,
    }
}

/// The service's status snapshot for a run.
pub fn status(client: &Client, run_id: &str) -> Result<Value> {
    client.get_status(run_id)?.into_body()
}

/// Reads log pages from `cursor`, following each `next_cursor` until the reads reach the watermark or
/// `max_pages` pages have been read. `caught_up` says which, and `next_cursor` resumes a later read.
pub fn logs(
    client: &Client,
    run_id: &str,
    cursor: Option<&str>,
    limit: u32,
    max_pages: u32,
) -> Result<Value> {
    rule(
        (1..=MAX_LOG_LIMIT).contains(&limit),
        "limit must be 1 to 500",
    )?;
    rule(max_pages >= 1, "max_pages must be at least 1")?;
    let mut next = cursor.map(str::to_owned);
    let mut entries = Vec::new();
    let mut gaps = Vec::new();
    // The highest seq read or reported as trimmed. The read has caught up once it reaches the watermark.
    let mut reached = 0;
    let (mut attempt, mut watermark, mut caught_up) = (0, 0, false);
    for _ in 0..max_pages {
        let page: LogPage = parse(
            client
                .get_logs(run_id, next.as_deref(), limit)?
                .into_body()?,
        )?;
        if page.run_id != run_id {
            return Err(Error::Local(
                "the service returned a page for a different run".to_owned(),
            ));
        }
        if let Some(gap) = page.gap.filter(|gap| gap.to_seq > reached) {
            reached = gap.to_seq;
            gaps.push(gap);
        }
        // An empty page means the cursor is past the durable watermark: the contract keeps such a
        // cursor in place (docs_protocol-v1.md section 7), so another read would return the same page.
        if page.entries.is_empty() {
            reached = reached.max(page.watermark);
        }
        for entry in page.entries {
            if entry.seq > reached {
                reached = entry.seq;
                entries.push(entry);
            }
        }
        (attempt, watermark) = (page.attempt, page.watermark);
        caught_up = reached >= watermark;
        next = Some(page.next_cursor);
        if caught_up {
            break;
        }
    }
    Ok(json!({
        "attempt": attempt,
        "entries": entries,
        "gaps": gaps,
        "next_cursor": next,
        "caught_up": caught_up,
        "watermark": watermark,
    }))
}

/// Requests cancellation. Returns the run view the service answers with.
pub fn cancel(client: &Client, run_id: &str) -> Result<Value> {
    client.cancel_run(run_id)?.into_body()
}

/// The create body and the request id it names. Every protocol field is checked before a send.
struct Plan {
    request_id: String,
    digest: String,
    body: Value,
}

fn plan(request: &SubmitRequest) -> Result<Plan> {
    check(request)?;
    let request_id = canonical_request_id(request.request_uuid.as_deref())?;
    let config = json!({
        "harness": request.harness,
        "model": request.model,
        "target": request.target,
        "thinking": request.thinking,
        "toolchain_profile": request.toolchain_profile,
    });
    let mut body = json!({
        "protocol_version": "v1",
        "request_uuid": request_id,
        "origin_repository": request.origin_repository,
        "harness": request.harness,
        "model": request.model,
        "thinking": request.thinking,
        "toolchain_profile": request.toolchain_profile,
        "target": {"id": request.target},
        "source": source_create_json(&request.source, &canonical_digest(&config)),
        "budget": {"max_runtime_seconds": request.max_runtime_seconds},
        "capacity": CAPACITY,
        "assignment": assignment_json(request),
    });
    let archive = match &request.source {
        SubmitSource::Bundle(export) => export,
        SubmitSource::Reference {
            repository,
            export,
            publication,
        } => {
            body["source_reference"] =
                json!({"repository": repository, "base_sha": export.base_sha});
            if let ReferencePublication::CandidateOnly { merge_from_sha } = publication {
                body["source_reference"]["publication"] = json!("candidate_only");
                if let Some(merge_from_sha) = merge_from_sha {
                    rule(
                        is_hex(merge_from_sha, 40) && merge_from_sha != &export.base_sha,
                        "merge_from_sha must be a distinct 40-character lower-case hex commit",
                    )?;
                    body["source_reference"]["merge_from_sha"] = json!(merge_from_sha);
                }
            }
            export
        }
    };
    body["source_upload"] = json!({
        "size_bytes": archive.archive_size,
        "sha256": archive.archive_sha256,
        "media_type": MEDIA_TYPE,
    });
    if let Some(bundle) = &request.dependencies {
        body["dependencies"] = json!({
            "size_bytes": bundle.size_bytes,
            "sha256": bundle.sha256,
            "media_type": MEDIA_TYPE,
            "manifest_digest": bundle.manifest_digest,
        });
    }
    if let Some(assignment_id) = &request.assignment_id {
        body["assignment_id"] = json!(assignment_id);
    }
    if let Some(requester) = &request.requester {
        body["requester"] = json!(requester);
        body["correlation_id"] = json!(request_id);
    }
    let digest = canonical_digest(&body);
    body["canonical_digest"] = json!(digest);
    Ok(Plan {
        request_id,
        digest,
        body,
    })
}

/// Every field the protocol's models would reject, refused before any byte is sent.
fn check(request: &SubmitRequest) -> Result<()> {
    one_of("harness", &request.harness, &CLOUD_HARNESSES)?;
    one_of("model", &request.model, &CLOUD_MODELS)?;
    one_of("thinking", &request.thinking, &CLOUD_THINKING_LEVELS)?;
    rule(
        is_target(&request.target),
        "target must be 3 to 63 characters: a lower-case letter, then lower-case letters, digits, or hyphens",
    )?;
    rule(
        is_toolchain_profile(&request.toolchain_profile),
        "toolchain_profile must be 2 to 63 characters: a lower-case letter, then lower-case letters, digits, or hyphens",
    )?;
    rule(
        is_repository(&request.origin_repository),
        "origin_repository must be owner/name on GitHub",
    )?;
    rule(
        is_task_id(&request.task_id),
        "task_id must be 1 to 128 characters: a letter, then letters, digits, or _.:-",
    )?;
    rule(
        is_correlation(&request.workflow_correlation),
        "workflow_correlation must be 1 to 128 letters, digits, or _.:/-",
    )?;
    rule(
        request.assignment_id.as_deref().is_none_or(is_task_id),
        "assignment_id must be 1 to 128 characters: a letter, then letters, digits, or _.:-",
    )?;
    if let Some(managed) = &request.managed_assignment {
        rule(
            is_target_branch(&managed.target_branch),
            "target_branch is not a valid git branch name",
        )?;
        one_of("delivery_mode", &managed.delivery_mode, &DELIVERY_MODES)?;
        rule(
            managed.helper_allowance.len() <= HELPER_ALLOWANCES.len(),
            "helper_allowance must not repeat an entry",
        )?;
        let mut seen = std::collections::HashSet::with_capacity(managed.helper_allowance.len());
        for entry in &managed.helper_allowance {
            one_of("helper_allowance", entry, &HELPER_ALLOWANCES)?;
            rule(
                seen.insert(entry.as_str()),
                "helper_allowance must not repeat an entry",
            )?;
        }
    }
    if let Some(requester) = &request.requester {
        rule(
            is_requester(requester),
            "requester must be 1 to 128 printable characters with no space",
        )?;
    }
    rule(
        (MIN_RUNTIME_SECONDS..=MAX_RUNTIME_SECONDS).contains(&request.max_runtime_seconds),
        "max_runtime_seconds must be 60 to 7200",
    )?;
    if let Some(bundle) = &request.dependencies {
        check_dependencies(bundle)?;
    }
    check_source(&request.source)
}

/// The source checks: the archive and its digests, and for a reference the repository that holds its commit.
fn check_source(source: &SubmitSource) -> Result<()> {
    let export = match source {
        SubmitSource::Bundle(export) => export,
        SubmitSource::Reference {
            repository, export, ..
        } => {
            rule(
                is_repository(repository),
                "repository must be owner/name on GitHub",
            )?;
            export
        }
    };
    rule(
        is_hex(&export.base_sha, 40),
        "base_sha must be a 40-character lower-case hex commit",
    )?;
    rule(
        is_hex(&export.source_digest, 64),
        "source_digest must be a 64-character lower-case hex SHA-256",
    )?;
    rule(
        is_hex(&export.task_digest, 64),
        "task_digest must be a 64-character lower-case hex SHA-256",
    )?;
    rule(
        is_hex(&export.archive_sha256, 64),
        "archive_sha256 must be a 64-character lower-case hex SHA-256",
    )?;
    rule(
        (1..=CLOUD_SOURCE_MAX_BYTES).contains(&export.archive_size),
        "the source archive must be 1 byte to 512 MiB",
    )
}

/// Checks the dependency bundle's protocol fields before any object is sent.
fn check_dependencies(bundle: &DependencyBundle) -> Result<()> {
    rule(
        is_hex(&bundle.sha256, 64),
        "dependencies sha256 must be a 64-character lower-case hex SHA-256",
    )?;
    rule(
        is_hex(&bundle.manifest_digest, 64),
        "dependencies manifest_digest must be a 64-character lower-case hex SHA-256",
    )?;
    rule(
        (1..=MAX_DEPENDENCY_BYTES).contains(&bundle.size_bytes),
        "the dependency archive must be 1 byte to 200 MiB",
    )
}

/// The create body's `source` object: the base commit, the source digest, the task digest and the config digest. A
/// reference's source digest names its commit (DPES-1292).
fn source_create_json(source: &SubmitSource, config_digest: &str) -> Value {
    let export = match source {
        SubmitSource::Bundle(export) | SubmitSource::Reference { export, .. } => export,
    };
    json!({
        "base_sha": export.base_sha,
        "source_digest": export.source_digest,
        "task_digest": export.task_digest,
        "config_digest": config_digest,
    })
}

/// Reads the archive the export wrote and checks it against the digest and size it recorded. A
/// changed archive needs a new request id, so it is refused before any network call.
fn load_archive(source: &SourceExport) -> Result<Vec<u8>> {
    let bytes = std::fs::read(&source.archive_path)
        .map_err(|_| Error::Local("the source archive could not be read".to_owned()))?;
    rule(
        bytes.len() as u64 == source.archive_size && sha256_hex(&bytes) == source.archive_sha256,
        "the source archive does not match its export digest and size; a changed source needs a new request id",
    )?;
    Ok(bytes)
}

/// Reads the dependency archive and checks it against the size and digest its bundle names, as `load_archive` does for
/// the source. A changed bundle needs a new request id, so it is refused before any network call.
fn load_dependencies(bundle: &DependencyBundle) -> Result<Vec<u8>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(&bundle.archive)
        .and_then(|file| {
            file.take(bundle.size_bytes.saturating_add(1))
                .read_to_end(&mut bytes)
        })
        .map_err(|_| Error::Local("the dependency archive could not be read".to_owned()))?;
    rule(
        bytes.len() as u64 == bundle.size_bytes && sha256_hex(&bytes) == bundle.sha256,
        "the dependency archive does not match its prepared size and sha256; a changed bundle needs a new request id",
    )?;
    Ok(bytes)
}

/// The request id in the protocol's spelling: lower-case, hyphenated, RFC 4122 version 7.
fn canonical_request_id(value: Option<&str>) -> Result<String> {
    let Some(text) = value else {
        return Ok(Uuid::now_v7().to_string());
    };
    Uuid::parse_str(text)
        .ok()
        .filter(|parsed| {
            parsed.get_version_num() == 7 && parsed.get_variant() == uuid::Variant::RFC4122
        })
        .map(|parsed| parsed.to_string())
        .ok_or_else(|| Error::Refused("request_uuid must be an RFC 4122 version 7 UUID".to_owned()))
}

/// A fresh request id for a new submit. Persist it before the first attempt, so every retry and
/// restart replays the same run (DPES-882 decision 002-3).
pub fn new_request_id() -> String {
    Uuid::now_v7().to_string()
}

/// A create (201) or its replay (200), with an upload capability or a verified work upload generation if available.
fn create(client: &Client, plan: &Plan) -> Result<Run> {
    let (status, body) = create_reply(client, plan)?;
    parse_run(status, body)
}

fn create_reply(client: &Client, plan: &Plan) -> Result<(u16, Value)> {
    let reply = client.create_run(&plan.body)?;
    let answer_status = reply.status;
    let body = reply.into_body().map_err(|error| match error {
        Error::Http { status, code, .. } if code == IDEMPOTENCY_EXPIRED => Error::Http {
            status,
            code,
            message: "the request id is past its seven-day window; submit with a new request UUID"
                .to_owned(),
            retryable: false,
        },
        other => other,
    })?;
    Ok((answer_status, body))
}

fn parse_run(status: u16, body: Value) -> Result<Run> {
    let view: CreateView = parse(body)?;
    Ok(Run {
        status,
        run_id: view.run.run_id,
        state: view.run.state,
        failure: view.run.failure,
        upload: view.upload,
        dependency_upload: view.dependency_upload,
        work_upload_generation: view.work_upload_generation,
    })
}

fn put(client: &Client, upload: &Upload, data: &[u8]) -> Result<Reply> {
    let headers: Vec<(&str, &str)> = upload
        .headers
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    client.put_signed(&upload.url, &headers, data)
}

/// PUTs `data` to the capability `capability` takes from the run. A refused signed URL (401 or 403) takes one create
/// replay for a fresh capability, then one more PUT. `None` means the run names no capability for this object.
fn put_object(
    client: &Client,
    plan: &Plan,
    run: &mut Run,
    capability: fn(&mut Run) -> Option<Upload>,
    data: &[u8],
) -> Result<Option<Reply>> {
    let Some(upload) = capability(run) else {
        return Ok(None);
    };
    let reply = put(client, &upload, data)?;
    if !matches!(reply.status, 401 | 403) {
        return Ok(Some(reply));
    }
    let refreshed = create(client, plan)?;
    if refreshed.run_id != run.run_id {
        return Err(mismatch());
    }
    *run = refreshed;
    let Some(fresh) = capability(run) else {
        return Ok(None);
    };
    let reply = put(client, &fresh, data)?;
    if matches!(reply.status, 401 | 403) {
        return Err(Error::Http {
            status: reply.status,
            code: "upload_expired".to_owned(),
            message: "the upload URL was refused twice; submit again with the same request id"
                .to_owned(),
            retryable: true,
        });
    }
    Ok(Some(reply))
}

/// Uploads the dependency bundle to its capability and returns the receipt the start names.
fn put_dependencies(
    client: &Client,
    plan: &Plan,
    run: &mut Run,
    bundle: &DependencyBundle,
    data: &[u8],
) -> Result<Value> {
    let reply = put_object(client, plan, run, |run| run.dependency_upload.take(), data)?
        .ok_or_else(|| missing_dependency_upload(run.status))?;
    Ok(json!({
        "object_generation": generation(&reply, "dependency bundle")?,
        "sha256": bundle.sha256,
        "size_bytes": bundle.size_bytes,
    }))
}

/// The create reply names no upload for the dependency bundle the run awaits.
fn missing_dependency_upload(status: u16) -> Error {
    Error::Http {
        status,
        code: "invalid_response".to_owned(),
        message: "the create reply names no upload for the dependency bundle".to_owned(),
        retryable: false,
    }
}

/// The object generation the storage reply names. A 412 means an earlier upload already landed. `what` names the object
/// in the refusals.
fn generation(reply: &Reply, what: &str) -> Result<u64> {
    let unknown = |message: String| Error::Http {
        status: reply.status,
        code: "upload_unknown".to_owned(),
        message,
        retryable: false,
    };
    match reply.status {
        200 => {}
        412 => {
            return Err(unknown(format!(
                "the {what} already exists under this request, so an earlier upload landed; submit again with a new request id"
            )))
        }
        _ => return Err(reply.refusal()),
    }
    reply
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("x-goog-generation"))
        .map(|(_, value)| value.as_str())
        .filter(|text| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|text| text.parse::<u64>().ok())
        .filter(|generation| *generation >= 1)
        .ok_or_else(|| {
            unknown(format!(
                "the storage reply named no object generation for the {what}; submit again with a new request id"
            ))
        })
}

fn start<T: DeserializeOwned>(
    client: &Client,
    plan: &Plan,
    run_id: &str,
    source_key: &str,
    source: Value,
    dependency_upload: Option<Value>,
) -> Result<T> {
    let mut body = json!({
        "protocol_version": "v1",
        "canonical_digest": plan.digest,
    });
    body[source_key] = source;
    if let Some(receipt) = dependency_upload {
        body["dependency_upload"] = receipt;
    }
    let mut answer = client.start_run(run_id, &body);
    // An earlier attempt whose answer was lost or transient may have started the run. A refusal from a later attempt
    // does not prove that it did not, so the outcome stays unknown.
    let mut earlier_unknown = false;
    for _ in 1..START_ATTEMPTS {
        let transient = match &answer {
            Err(Error::NoAnswer) => true,
            Ok(reply) => retryable_status(reply.status),
            Err(_) => false,
        };
        if !transient {
            break;
        }
        earlier_unknown = true;
        answer = client.start_run(run_id, &body);
    }
    let answer = match answer {
        Ok(reply)
            if earlier_unknown
                && !(200..300).contains(&reply.status)
                && !retryable_status(reply.status) =>
        {
            Err(Error::NoAnswer)
        }
        Err(Error::Http {
            retryable: false, ..
        }) if earlier_unknown => Err(Error::NoAnswer),
        answer => answer,
    };
    parse(answer?.into_body()?)
}

/// A run past upload is the submit's answer. Any other state means its start was not accepted.
fn accepted(request_id: &str, run: &Run) -> Result<Value> {
    if STARTED_STATES.contains(&run.state.as_str()) {
        return Ok(receipt_json(&run.run_id, request_id, &run.state));
    }
    let detail = format!("the run is {}; its start was not accepted", run.state);
    let (code, message) = match &run.failure {
        Some(failure) => (
            failure.code.clone(),
            if failure.message.is_empty() {
                detail
            } else {
                failure.message.clone()
            },
        ),
        None => ("start_not_accepted".to_owned(), detail),
    };
    Err(Error::Http {
        status: run.status,
        code,
        message,
        retryable: false,
    })
}

fn receipt_json(run_id: &str, request_id: &str, status: &str) -> Value {
    json!({"run_id": run_id, "request_uuid": request_id, "status": status})
}

fn rule(holds: bool, message: &str) -> Result<()> {
    if holds {
        Ok(())
    } else {
        Err(Error::Refused(message.to_owned()))
    }
}

fn one_of(field: &str, value: &str, allowed: &[&str]) -> Result<()> {
    rule(
        allowed.contains(&value),
        &format!("{field} must be one of {}", allowed.join(", ")),
    )
}

/// Whether `value` is a protocol `target`: 3 to 63 characters, the rule the daemon checks its configured target with.
pub fn is_target(value: &str) -> bool {
    is_lower_id(value, 3, 63)
}

/// Whether `value` is a protocol `toolchain_profile`: 2 to 63 characters, the same alphabet as a target.
pub fn is_toolchain_profile(value: &str) -> bool {
    is_lower_id(value, 2, 63)
}

/// A lower-case id: a letter, then lower-case letters, digits, or hyphens, within `min` to `max` bytes.
fn is_lower_id(value: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&value.len())
        && value.starts_with(|c: char| c.is_ascii_lowercase())
        && value
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// A task or assignment id: a letter, then letters, digits, or `_.:-`, up to 128 bytes.
fn is_task_id(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value.starts_with(|c: char| c.is_ascii_alphabetic())
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_.:-".contains(c))
}

fn assignment_json(request: &SubmitRequest) -> Value {
    let mut assignment = json!({
        "task_id": request.task_id,
        "workflow_correlation": request.workflow_correlation,
    });
    if let Some(managed) = &request.managed_assignment {
        assignment["target_branch"] = json!(managed.target_branch);
        assignment["delivery_mode"] = json!(managed.delivery_mode);
        assignment["helper_allowance"] = json!(managed.helper_allowance);
    }
    assignment
}

/// A git branch name accepted by protocol v2 `TargetBranch`.
pub fn is_target_branch(value: &str) -> bool {
    (1..=MAX_TARGET_BRANCH_BYTES).contains(&value.len())
        && value.starts_with(|c: char| c.is_ascii_alphanumeric())
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._/-".contains(c))
        && !value.contains("..")
        && !value.contains("//")
        && !value.contains("/.")
        && !value.ends_with('/')
        && !value.ends_with('.')
        && !value.ends_with(".lock")
}

/// A requester the cloud admits: 1 to `MAX_REQUESTER_BYTES` printable ASCII characters, with no space.
fn is_requester(value: &str) -> bool {
    (1..=MAX_REQUESTER_BYTES).contains(&value.len())
        && value.bytes().all(|byte| byte.is_ascii_graphic())
}

/// A workflow correlation: 1 to 128 letters, digits, or `_.:/-`.
fn is_correlation(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_.:/-".contains(c))
}

/// `owner/name`: an owner of up to 39 letters, digits, or hyphens, and a name of up to 100 characters.
pub fn is_repository(value: &str) -> bool {
    value.split_once('/').is_some_and(|(owner, name)| {
        (1..=39).contains(&owner.len())
            && owner.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
            && (1..=100).contains(&name.len())
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c))
    })
}

pub(crate) fn is_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// The protocol's canonical JSON digest: sorted keys, no whitespace, UTF-8, SHA-256 hex.
pub(crate) fn canonical_digest(value: &Value) -> String {
    sha256_hex(canonical_json(value).as_bytes())
}

/// The digest a GitHub-sourced run's source names: SHA-256 of the canonical JSON `{"base_sha", "repository"}`
/// (protocol v1, DPES-1292).
pub(crate) fn reference_digest(repository: &str, base_sha: &str) -> String {
    canonical_digest(&json!({"base_sha": base_sha, "repository": repository}))
}

/// Canonical JSON. Keys are sorted here rather than trusting serde_json's map order, which changes
/// when any crate in the build enables its order-preserving feature.
fn canonical_json(value: &Value) -> String {
    match value {
        Value::Object(fields) => {
            let mut sorted: Vec<(&String, &Value)> = fields.iter().collect();
            sorted.sort_by(|left, right| left.0.cmp(right.0));
            let members: Vec<String> = sorted
                .into_iter()
                .map(|(key, member)| {
                    format!("{}:{}", Value::from(key.as_str()), canonical_json(member))
                })
                .collect();
            format!("{{{}}}", members.join(","))
        }
        Value::Array(items) => {
            let elements: Vec<String> = items.iter().map(canonical_json).collect();
            format!("[{}]", elements.join(","))
        }
        scalar => scalar.to_string(),
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// A reply that does not match the protocol. The reply itself is never echoed.
fn mismatch() -> Error {
    Error::Local("the service reply does not match the protocol".to_owned())
}

fn parse<T: DeserializeOwned>(body: Value) -> Result<T> {
    serde_json::from_value(body).map_err(|_| mismatch())
}

/// What a create or its replay reported for the run. The uploads are set only while the run awaits them, so a replay
/// past upload carries neither.
struct Run {
    status: u16,
    run_id: String,
    state: String,
    failure: Option<Failure>,
    upload: Option<Upload>,
    dependency_upload: Option<Upload>,
    work_upload_generation: Option<u64>,
}

#[derive(Deserialize)]
struct CreateView {
    run: RunView,
    upload: Option<Upload>,
    dependency_upload: Option<Upload>,
    work_upload_generation: Option<u64>,
}

#[derive(Deserialize)]
struct RunView {
    run_id: String,
    state: String,
    failure: Option<Failure>,
}

#[derive(Deserialize)]
struct Failure {
    code: String,
    #[serde(default)]
    message: String,
}

#[derive(Deserialize)]
struct Upload {
    url: String,
    headers: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct StartReceipt {
    state: String,
}

#[derive(Deserialize)]
struct WorkStartReceipt {
    run_id: String,
    state: String,
}

#[derive(Deserialize, Serialize)]
struct Entry {
    seq: u64,
    lines: Vec<String>,
}

#[derive(Deserialize, Serialize)]
struct Gap {
    from_seq: u64,
    to_seq: u64,
}

#[derive(Deserialize)]
struct LogPage {
    run_id: String,
    attempt: u64,
    entries: Vec<Entry>,
    next_cursor: String,
    watermark: u64,
    gap: Option<Gap>,
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use serde_json::{json, Value};

    use super::*;
    use crate::api::Endpoints;
    use crate::auth::AuthorizedUser;
    use crate::fake::{self, Recorded, Response};

    const INVOKER: &str = "svc-test@proj-test.iam.gserviceaccount.com";
    const RUN_ID: &str = "run_0123456789abcdef0123456789abcdef";
    const REQUEST_ID: &str = "018f0000-0000-7000-8000-000000000001";
    const BASE_SHA: &str = "0123456789abcdef0123456789abcdef01234567";
    const ARCHIVE: &[u8] = b"source archive bytes";
    const DEPENDENCIES: &[u8] = b"dependency archive bytes";

    fn test_client(base: &str) -> Client {
        let endpoints = Endpoints {
            token: format!("{base}/token"),
            iam: base.to_owned(),
            control: base.to_owned(),
            storage: base.to_owned(),
            bucket: Some("storage".to_owned()),
        };
        Client::with_endpoints(
            endpoints,
            INVOKER,
            AuthorizedUser::new("id", "secret", "refresh"),
        )
        .expect("the test invoker is a service account")
    }

    /// An export whose archive file matches the digest and size it records, as a real export's does.
    fn export(dir: &tempfile::TempDir) -> SourceExport {
        let archive_path = dir.path().join("source.tar");
        std::fs::write(&archive_path, ARCHIVE).expect("the test archive is written");
        SourceExport {
            base_sha: BASE_SHA.to_owned(),
            source_digest: sha256_hex(b"source bundle"),
            task_digest: sha256_hex(b"task text"),
            archive_path,
            archive_sha256: sha256_hex(ARCHIVE),
            archive_size: ARCHIVE.len() as u64,
        }
    }

    fn submit_request(source: SourceExport, request_uuid: Option<&str>) -> SubmitRequest {
        SubmitRequest {
            source: SubmitSource::Bundle(source),
            target: "target-one".to_owned(),
            harness: "deepagents".to_owned(),
            model: "gemini-3.8-flash".to_owned(),
            thinking: "high".to_owned(),
            toolchain_profile: "rust-stable".to_owned(),
            max_runtime_seconds: 3600,
            task_id: "DPES-881".to_owned(),
            workflow_correlation: "wf.test:1".to_owned(),
            origin_repository: "mc-innersource/motif-mcao".to_owned(),
            managed_assignment: None,
            assignment_id: None,
            request_uuid: request_uuid.map(str::to_owned),
            requester: None,
            dependencies: None,
        }
    }

    #[test]
    fn plan_includes_managed_hve_assignment_fields_and_rejects_invalid_branch() {
        let dir = tempfile::tempdir().unwrap();
        let mut request =
            submit_request(export(&dir), Some("0190c4f0-0000-7000-8000-000000000009"));
        request.managed_assignment = Some(ManagedAssignment {
            target_branch: "main".to_owned(),
            delivery_mode: "direct-PR".to_owned(),
            helper_allowance: vec!["read-only-checks".to_owned()],
        });
        let planned = plan(&request).expect("managed assignment is valid");
        assert_eq!(planned.body["assignment"]["target_branch"], "main");
        assert_eq!(planned.body["assignment"]["delivery_mode"], "direct-PR");
        assert_eq!(
            planned.body["assignment"]["helper_allowance"],
            json!(["read-only-checks"])
        );

        request.managed_assignment.as_mut().unwrap().target_branch = "../bad".to_owned();
        let err = match plan(&request) {
            Err(err) => err,
            Ok(_) => panic!("invalid branch must be rejected locally"),
        };
        assert!(err.to_string().contains("target_branch"), "{err}");
    }

    #[test]
    fn a_reference_run_names_its_commit_and_uploads_only_the_task_archive() {
        let dir = tempfile::tempdir().unwrap();
        let mut request =
            submit_request(export(&dir), Some("0190c4f0-0000-7000-8000-000000000001"));
        let repository = "mc-innersource/motif-mcao";
        let base = "0123456789abcdef0123456789abcdef01234567";
        let source = SourceExport {
            base_sha: base.to_owned(),
            source_digest: reference_digest(repository, base),
            ..export(&dir)
        };
        request.source = SubmitSource::Reference {
            repository: repository.to_owned(),
            export: source.clone(),
            publication: ReferencePublication::NewPullRequest,
        };
        let planned = plan(&request).unwrap();
        assert!(planned.body["source_reference"]
            .get("publication")
            .is_none());
        let SubmitSource::Reference { publication, .. } = &mut request.source else {
            unreachable!();
        };
        *publication = ReferencePublication::CandidateOnly {
            merge_from_sha: Some("a".repeat(40)),
        };
        let candidate = plan(&request).unwrap();
        assert_eq!(
            candidate.body["source_reference"]["publication"],
            "candidate_only"
        );
        assert_eq!(
            candidate.body["source_reference"]["merge_from_sha"],
            "a".repeat(40)
        );
        assert_ne!(candidate.digest, planned.digest);
        assert_eq!(planned.body["source_reference"]["repository"], repository);
        assert_eq!(planned.body["source_reference"]["base_sha"], base);
        assert_eq!(planned.body["source"]["base_sha"], base);
        assert_eq!(
            planned.body["source"]["source_digest"],
            reference_digest(repository, base)
        );
        assert_eq!(planned.body["source"]["task_digest"], source.task_digest);
        assert_eq!(
            planned.body["source_upload"]["sha256"],
            source.archive_sha256
        );
    }

    /// The token and ID-token exchanges every control call makes before its route.
    fn auth(request: &Recorded) -> Option<Response> {
        match request.target.as_str() {
            "/token" => Some(Response::json(
                200,
                json!({"access_token": "opaque-access"}),
            )),
            target if target.contains(":generateIdToken") => {
                Some(Response::json(200, json!({"token": "aaa.bbb.ccc"})))
            }
            _ => None,
        }
    }

    /// The fake server's own address, so replies can name signed URLs on it.
    fn base_of(request: &Recorded) -> String {
        format!("http://{}", request.header("host").unwrap_or_default())
    }

    fn run_view(state: &str) -> Value {
        json!({"run_id": RUN_ID, "state": state, "failure": null})
    }

    fn upload_capability(base: &str) -> Value {
        json!({
            "object_name": "source.tar",
            "method": "PUT",
            "url": format!("{base}/storage/source.tar"),
            "headers": {
                "x-goog-if-generation-match": "0",
                "x-goog-meta-sha256": sha256_hex(ARCHIVE),
            },
            "expires_at": "2026-11-26T12:10:00Z",
        })
    }

    /// Storage's answer to an accepted upload: the object generation it stored.
    fn stored(generation: u64) -> Response {
        let mut reply = Response::empty(200);
        reply.headers = vec![("x-goog-generation".to_owned(), generation.to_string())];
        reply
    }

    fn not_found() -> Response {
        Response::json(
            404,
            json!({"error": {"code": "not_found", "message": "not found"}}),
        )
    }

    /// A log page at watermark 3 holding one entry per seq.
    fn log_page(seqs: &[u64], next_cursor: &str) -> Response {
        let entries: Vec<Value> = seqs
            .iter()
            .map(|seq| json!({"protocol_version": "v1", "seq": seq, "lines": [format!("line {seq}")]}))
            .collect();
        Response::json(
            200,
            json!({
                "run_id": RUN_ID,
                "attempt": 1,
                "entries": entries,
                "next_cursor": next_cursor,
                "watermark": 3,
                "retained_from": 1,
                "trimmed": false,
                "gap": null,
                "snapshot": {"state": "running", "version": 2, "attempt": 1, "server_time": "2026-11-26T11:00:00Z"},
            }),
        )
    }

    #[test]
    fn submit_uploads_the_source_without_credentials_and_then_starts_the_run() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let start_target = format!("/v1/runs/{RUN_ID}:start");
        let server = fake::serve(move |request| {
            if let Some(reply) = auth(request) {
                return reply;
            }
            let base = base_of(request);
            match (request.method.as_str(), request.target.as_str()) {
                ("POST", "/v1/runs") => Response::json(
                    201,
                    json!({"run": run_view("awaiting_upload"), "upload": upload_capability(&base)}),
                ),
                ("PUT", "/storage/source.tar") => stored(7),
                ("POST", target) if target == start_target => {
                    Response::json(200, json!({"run_id": RUN_ID, "state": "queued"}))
                }
                _ => not_found(),
            }
        });

        let receipt = submit(
            &test_client(&server.base),
            &submit_request(export(&dir), None),
        )
        .expect("the run starts");
        assert_eq!(receipt["run_id"], RUN_ID);
        assert_eq!(receipt["status"], "queued");

        let seen = server.requests.lock().expect("recorded requests");
        let create = seen
            .iter()
            .position(|r| r.method == "POST" && r.target == "/v1/runs")
            .expect("the run is created");
        let upload = seen
            .iter()
            .position(|r| r.method == "PUT")
            .expect("the source is uploaded");
        let start = seen
            .iter()
            .position(|r| r.target.ends_with(":start"))
            .expect("the run is started");
        assert!(
            create < upload && upload < start,
            "create, then upload, then start"
        );
        assert_eq!(seen[upload].body, ARCHIVE);
        assert!(
            seen[upload].header("authorization").is_none(),
            "the signed upload carries no credential"
        );
        assert_eq!(seen[upload].header("x-goog-if-generation-match"), Some("0"));

        let create_body: Value =
            serde_json::from_slice(&seen[create].body).expect("the create body is JSON");
        let start_body: Value =
            serde_json::from_slice(&seen[start].body).expect("the start body is JSON");
        assert_eq!(start_body["source_upload"]["object_generation"], 7);
        assert_eq!(
            start_body["canonical_digest"],
            create_body["canonical_digest"]
        );
    }

    #[test]
    fn a_typed_refusal_from_create_is_surfaced_and_not_retried() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let server = fake::serve(|request| {
            if let Some(reply) = auth(request) {
                return reply;
            }
            Response::json(
                409,
                json!({"error": {
                    "code": "assignment_conflict",
                    "message": "the assignment is bound to another request",
                    "retryable": false,
                }}),
            )
        });

        match submit(
            &test_client(&server.base),
            &submit_request(export(&dir), None),
        )
        .expect_err("the create is refused")
        {
            Error::Http {
                status,
                code,
                retryable,
                ..
            } => {
                assert_eq!(status, 409);
                assert_eq!(code, "assignment_conflict");
                assert!(!retryable);
            }
            other => panic!("expected the service's typed refusal, got {other:?}"),
        }
        let creates = server
            .requests
            .lock()
            .expect("recorded requests")
            .iter()
            .filter(|r| r.target == "/v1/runs")
            .count();
        assert_eq!(creates, 1, "a refused create is not sent again");
    }

    #[test]
    fn a_lost_create_answer_is_retried_with_the_same_request_id_and_resumes_the_run() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let source = export(&dir);
        let start_target = format!("/v1/runs/{RUN_ID}:start");
        let served_start = start_target.clone();
        let runs_created = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&runs_created);
        let mut created = false;
        let mut started = false;
        let server = fake::serve(move |request| {
            if let Some(reply) = auth(request) {
                return reply;
            }
            let base = base_of(request);
            match (request.method.as_str(), request.target.as_str()) {
                // The first create made the run, but its answer was lost.
                ("POST", "/v1/runs") if !created => {
                    created = true;
                    counted.fetch_add(1, Ordering::SeqCst);
                    Response::hang_up()
                }
                // A replay of a run still awaiting upload carries its capability.
                ("POST", "/v1/runs") if !started => Response::json(
                    200,
                    json!({"run": run_view("awaiting_upload"), "upload": upload_capability(&base)}),
                ),
                // Once started, a replay carries no capability.
                ("POST", "/v1/runs") => {
                    Response::json(200, json!({"run": run_view("queued"), "upload": null}))
                }
                ("PUT", "/storage/source.tar") => stored(7),
                ("POST", target) if target == served_start => {
                    started = true;
                    Response::json(200, json!({"run_id": RUN_ID, "state": "queued"}))
                }
                _ => not_found(),
            }
        });

        let client = test_client(&server.base);
        let lost = submit(&client, &submit_request(source.clone(), Some(REQUEST_ID)))
            .expect_err("the create answer is lost");
        assert!(
            matches!(lost, Error::NoAnswer),
            "a lost answer is NoAnswer, never a new id"
        );

        let receipt = submit(&client, &submit_request(source.clone(), Some(REQUEST_ID)))
            .expect("the retry resumes the run");
        assert_eq!(receipt["run_id"], RUN_ID);
        assert_eq!(receipt["request_uuid"], REQUEST_ID);
        assert_eq!(receipt["status"], "queued");

        let again = submit(&client, &submit_request(source, Some(REQUEST_ID)))
            .expect("a retry after the start returns the run as it is");
        assert_eq!(again["status"], "queued");
        assert_eq!(again["run_id"], RUN_ID);

        assert_eq!(
            runs_created.load(Ordering::SeqCst),
            1,
            "only the first create made a run"
        );
        let seen = server.requests.lock().expect("recorded requests");
        let creates: Vec<usize> = seen
            .iter()
            .enumerate()
            .filter(|(_, r)| r.method == "POST" && r.target == "/v1/runs")
            .map(|(index, _)| index)
            .collect();
        assert_eq!(creates.len(), 3, "the create, then two replays");
        assert_eq!(
            seen[creates[0]].body, seen[creates[1]].body,
            "a replay sends the same manifest"
        );
        assert_eq!(
            seen[creates[1]].body, seen[creates[2]].body,
            "a replay sends the same manifest"
        );
        let uploads = seen.iter().filter(|r| r.method == "PUT").count();
        let starts = seen.iter().filter(|r| r.target == start_target).count();
        assert_eq!(
            uploads, 1,
            "the source is uploaded once; a replay past upload uploads nothing"
        );
        assert_eq!(starts, 1, "the run is started once");
    }

    #[test]
    fn a_refused_start_after_a_lost_start_answer_stays_unknown() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let source = export(&dir);
        let start_target = format!("/v1/runs/{RUN_ID}:start");
        let mut starts = 0;
        let server = fake::serve(move |request| {
            if let Some(reply) = auth(request) {
                return reply;
            }
            let base = base_of(request);
            match (request.method.as_str(), request.target.as_str()) {
                ("POST", "/v1/runs") => Response::json(
                    200,
                    json!({"run": run_view("awaiting_upload"), "upload": upload_capability(&base)}),
                ),
                ("PUT", "/storage/source.tar") => stored(7),
                ("POST", target) if target == start_target => {
                    starts += 1;
                    // The first start's answer is lost, so the run may have started. The retry is refused.
                    if starts == 1 {
                        Response::hang_up()
                    } else {
                        Response::json(
                            403,
                            json!({"error": {
                                "code": "start_refused",
                                "message": "the run cannot start",
                                "retryable": false,
                            }}),
                        )
                    }
                }
                _ => not_found(),
            }
        });
        let client = test_client(&server.base);
        let outcome = submit(&client, &submit_request(source, Some(REQUEST_ID)))
            .expect_err("the start is refused");
        assert!(
            matches!(outcome, Error::NoAnswer),
            "a refusal after a lost start does not prove the run never started: {outcome:?}"
        );
    }

    #[test]
    fn a_refused_token_exchange_after_a_lost_start_answer_stays_unknown() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let source = export(&dir);
        let start_target = format!("/v1/runs/{RUN_ID}:start");
        let mut id_tokens = 0;
        let server = fake::serve(move |request| {
            if request.target.contains(":generateIdToken") {
                id_tokens += 1;
                // First two token exchanges serve create and the first start; the retry's IAM exchange fails 403.
                if id_tokens >= 3 {
                    return Response::json(403, json!({"error": {"message": "iam denied"}}));
                }
            }
            if let Some(reply) = auth(request) {
                return reply;
            }
            let base = base_of(request);
            match (request.method.as_str(), request.target.as_str()) {
                ("POST", "/v1/runs") => Response::json(
                    200,
                    json!({"run": run_view("awaiting_upload"), "upload": upload_capability(&base)}),
                ),
                ("PUT", "/storage/source.tar") => stored(7),
                ("POST", target) if target == start_target => Response::hang_up(),
                _ => not_found(),
            }
        });
        let client = test_client(&server.base);
        let outcome = submit(&client, &submit_request(source, Some(REQUEST_ID)))
            .expect_err("the retry token mint is refused");
        assert!(
            matches!(outcome, Error::NoAnswer),
            "a 403 during token mint after a lost start does not prove the run never started: {outcome:?}"
        );
    }

    #[test]
    fn a_refused_start_with_no_earlier_answer_keeps_its_typed_refusal() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let source = export(&dir);
        let start_target = format!("/v1/runs/{RUN_ID}:start");
        let server = fake::serve(move |request| {
            if let Some(reply) = auth(request) {
                return reply;
            }
            let base = base_of(request);
            match (request.method.as_str(), request.target.as_str()) {
                ("POST", "/v1/runs") => Response::json(
                    200,
                    json!({"run": run_view("awaiting_upload"), "upload": upload_capability(&base)}),
                ),
                ("PUT", "/storage/source.tar") => stored(7),
                ("POST", target) if target == start_target => Response::json(
                    403,
                    json!({"error": {
                        "code": "start_refused",
                        "message": "the run cannot start",
                        "retryable": false,
                    }}),
                ),
                _ => not_found(),
            }
        });
        let client = test_client(&server.base);
        let outcome = submit(&client, &submit_request(source, Some(REQUEST_ID)))
            .expect_err("the start is refused");
        assert!(
            matches!(
                outcome,
                Error::Http {
                    status: 403,
                    retryable: false,
                    ..
                }
            ),
            "a refusal that follows no lost answer keeps its type: {outcome:?}"
        );
    }

    #[test]
    fn a_replay_of_a_run_that_started_and_then_failed_returns_its_receipt() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let source = export(&dir);
        let start_target = format!("/v1/runs/{RUN_ID}:start");
        let served_start = start_target.clone();
        let runs_created = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&runs_created);
        let mut started = false;
        let server = fake::serve(move |request| {
            if let Some(reply) = auth(request) {
                return reply;
            }
            let base = base_of(request);
            match (request.method.as_str(), request.target.as_str()) {
                ("POST", "/v1/runs") if !started => {
                    counted.fetch_add(1, Ordering::SeqCst);
                    Response::json(
                        200,
                        json!({
                            "run": run_view("awaiting_upload"),
                            "upload": upload_capability(&base),
                        }),
                    )
                }
                // Once started, the run has failed on the service, and a replay sees the failure.
                ("POST", "/v1/runs") => Response::json(
                    200,
                    json!({
                        "run": {
                            "run_id": RUN_ID,
                            "state": "failed",
                            "failure": {"code": "agent_failed", "message": "the agent exited"},
                        },
                        "upload": null,
                    }),
                ),
                ("PUT", "/storage/source.tar") => stored(7),
                ("POST", target) if target == served_start => {
                    started = true;
                    Response::json(200, json!({"run_id": RUN_ID, "state": "queued"}))
                }
                _ => not_found(),
            }
        });

        let client = test_client(&server.base);
        // The first submit starts the run; the service then fails it before the caller retries.
        submit(&client, &submit_request(source.clone(), Some(REQUEST_ID)))
            .expect("the first submit starts the run");

        let receipt = submit(&client, &submit_request(source, Some(REQUEST_ID)))
            .expect("a replay of a started run returns its receipt, not a refusal");
        assert_eq!(receipt["run_id"], RUN_ID);
        assert_eq!(receipt["request_uuid"], REQUEST_ID);
        assert_eq!(receipt["status"], "failed");
        assert_eq!(
            runs_created.load(Ordering::SeqCst),
            1,
            "only the first create made a run"
        );
        let seen = server.requests.lock().expect("recorded requests");
        let uploads = seen.iter().filter(|r| r.method == "PUT").count();
        let starts = seen.iter().filter(|r| r.target == start_target).count();
        assert_eq!(uploads, 1, "the source is uploaded once");
        assert_eq!(starts, 1, "the run is started once");
    }

    #[test]
    fn cancel_posts_the_v1_action_body_and_returns_the_service_view() {
        let cancel_target = format!("/v1/runs/{RUN_ID}:cancel");
        let server = fake::serve(move |request| {
            if let Some(reply) = auth(request) {
                return reply;
            }
            match (request.method.as_str(), request.target.as_str()) {
                ("POST", target) if target == cancel_target => {
                    Response::json(200, run_view("cancel_requested"))
                }
                _ => not_found(),
            }
        });

        let view = cancel(&test_client(&server.base), RUN_ID).expect("the cancel is answered");
        assert_eq!(view["state"], "cancel_requested");

        let seen = server.requests.lock().expect("recorded requests");
        let sent = seen
            .iter()
            .find(|r| r.target.ends_with(":cancel"))
            .expect("the cancel is sent");
        assert_eq!(sent.method, "POST");
        let body: Value = serde_json::from_slice(&sent.body).expect("the cancel body is JSON");
        assert_eq!(body, json!({"protocol_version": "v1"}));
    }

    #[test]
    fn logs_follow_cursors_across_pages_and_stop_at_the_watermark() {
        let logs_path = format!("/v1/runs/{RUN_ID}/logs");
        let served_path = logs_path.clone();
        let server = fake::serve(move |request| {
            if let Some(reply) = auth(request) {
                return reply;
            }
            if request.method == "GET" && request.target.starts_with(served_path.as_str()) {
                return if request.target.contains("cursor=cursor-2") {
                    log_page(&[3], "cursor-3")
                } else {
                    log_page(&[1, 2], "cursor-2")
                };
            }
            not_found()
        });

        let read = logs(&test_client(&server.base), RUN_ID, None, 2, 5).expect("the logs are read");
        let seqs: Vec<u64> = read["entries"]
            .as_array()
            .expect("entries are a list")
            .iter()
            .map(|entry| entry["seq"].as_u64().expect("each entry has a seq"))
            .collect();
        assert_eq!(seqs, vec![1, 2, 3]);
        assert_eq!(read["caught_up"], true);
        assert_eq!(read["next_cursor"], "cursor-3");

        let seen = server.requests.lock().expect("recorded requests");
        let pages: Vec<&Recorded> = seen
            .iter()
            .filter(|r| r.target.starts_with(logs_path.as_str()))
            .collect();
        assert_eq!(
            pages.len(),
            2,
            "two pages, then the read stops at the watermark"
        );
        assert!(
            pages[1].target.contains("cursor=cursor-2"),
            "the second page follows the first page's cursor"
        );
    }

    #[test]
    fn an_attributed_create_names_the_requester_and_its_own_request_id() {
        let dir = tempfile::tempdir().unwrap();
        let mut request = submit_request(export(&dir), Some(REQUEST_ID));
        request.requester = Some("requester-login".to_owned());
        let planned = plan(&request).unwrap();
        assert_eq!(planned.body["requester"], "requester-login");
        assert_eq!(planned.body["correlation_id"], REQUEST_ID);
    }

    #[test]
    fn an_unattributed_create_names_neither_field() {
        let dir = tempfile::tempdir().unwrap();
        let planned = plan(&submit_request(export(&dir), Some(REQUEST_ID))).unwrap();
        assert!(planned.body.get("requester").is_none());
        assert!(planned.body.get("correlation_id").is_none());
    }

    #[test]
    fn a_requester_the_cloud_would_refuse_is_refused_before_any_send() {
        let dir = tempfile::tempdir().unwrap();
        let mut request = submit_request(export(&dir), Some(REQUEST_ID));
        request.requester = Some(String::new());
        assert!(plan(&request).is_err());
        request.requester = Some("two words".to_owned());
        assert!(plan(&request).is_err());
        request.requester = Some("r".repeat(MAX_REQUESTER_BYTES + 1));
        assert!(plan(&request).is_err());
    }

    /// A dependency bundle whose archive file matches its digest and size, as `prepare_for_commit` returns one.
    fn dependency_bundle(dir: &tempfile::TempDir) -> DependencyBundle {
        let archive = dir.path().join("dependencies.tar");
        std::fs::write(&archive, DEPENDENCIES).expect("the test bundle is written");
        DependencyBundle {
            archive,
            sha256: sha256_hex(DEPENDENCIES),
            size_bytes: DEPENDENCIES.len() as u64,
            manifest_digest: sha256_hex(b"manifest"),
        }
    }

    /// The dependency bundle's capability, as a create reply names it while the run awaits upload.
    fn dependency_capability(base: &str) -> Value {
        json!({
            "object_name": "dependencies.tar",
            "method": "PUT",
            "url": format!("{base}/storage/dependencies.tar"),
            "headers": {
                "x-goog-if-generation-match": "0",
                "x-goog-meta-sha256": sha256_hex(DEPENDENCIES),
            },
            "expires_at": "2026-11-26T12:10:00Z",
        })
    }

    #[test]
    fn submit_uploads_the_dependency_bundle_after_the_source_and_starts_with_its_receipt() {
        assert_dependency_upload_and_start(false);
    }

    #[test]
    fn a_github_reference_uploads_its_dependency_bundle_and_starts_with_both_receipts() {
        assert_dependency_upload_and_start(true);
    }

    fn assert_dependency_upload_and_start(reference: bool) {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let bundle = dependency_bundle(&dir);
        let start_target = format!("/v1/runs/{RUN_ID}:start");
        let served_start = start_target.clone();
        let server = fake::serve(move |request| {
            if let Some(reply) = auth(request) {
                return reply;
            }
            let base = base_of(request);
            match (request.method.as_str(), request.target.as_str()) {
                ("POST", "/v1/runs") => Response::json(
                    201,
                    json!({
                        "run": run_view("awaiting_upload"),
                        "upload": upload_capability(&base),
                        "dependency_upload": dependency_capability(&base),
                    }),
                ),
                ("PUT", "/storage/source.tar") => stored(7),
                ("PUT", "/storage/dependencies.tar") => stored(8),
                ("POST", target) if target == served_start => {
                    Response::json(200, json!({"run_id": RUN_ID, "state": "queued"}))
                }
                _ => not_found(),
            }
        });

        let mut request = submit_request(export(&dir), None);
        request.dependencies = Some(bundle.clone());
        if reference {
            request.source = SubmitSource::Reference {
                repository: request.origin_repository.clone(),
                publication: ReferencePublication::NewPullRequest,
                export: SourceExport {
                    source_digest: reference_digest(&request.origin_repository, BASE_SHA),
                    ..export(&dir)
                },
            };
        }
        let receipt = submit(&test_client(&server.base), &request).expect("the run starts");
        assert_eq!(receipt["status"], "queued");

        let seen = server.requests.lock().expect("recorded requests");
        let index = |method: &str, target: &str| {
            seen.iter()
                .position(|r| r.method == method && r.target == target)
                .expect("the request is sent")
        };
        let create = index("POST", "/v1/runs");
        let source = index("PUT", "/storage/source.tar");
        let dependencies = index("PUT", "/storage/dependencies.tar");
        let start = seen
            .iter()
            .position(|r| r.target == start_target)
            .expect("the run is started");
        assert!(
            create < source && source < dependencies && dependencies < start,
            "create, source, dependencies, then start"
        );
        assert_eq!(seen[dependencies].body, DEPENDENCIES);
        assert!(
            seen[dependencies].header("authorization").is_none(),
            "the signed upload carries no credential"
        );

        let create_body: Value =
            serde_json::from_slice(&seen[create].body).expect("the create body is JSON");
        if reference {
            assert_eq!(
                create_body["source_reference"],
                json!({"repository": request.origin_repository, "base_sha": BASE_SHA})
            );
        } else {
            assert!(create_body.get("source_reference").is_none());
        }
        assert_eq!(
            create_body["dependencies"],
            json!({
                "size_bytes": bundle.size_bytes,
                "sha256": bundle.sha256,
                "media_type": "application/x-tar",
                "manifest_digest": bundle.manifest_digest,
            })
        );
        let start_body: Value =
            serde_json::from_slice(&seen[start].body).expect("the start body is JSON");
        assert_eq!(
            start_body["dependency_upload"],
            json!({
                "object_generation": 8,
                "sha256": bundle.sha256,
                "size_bytes": bundle.size_bytes,
            })
        );
        assert_eq!(start_body["source_upload"]["object_generation"], 7);
        assert_eq!(
            start_body["canonical_digest"],
            create_body["canonical_digest"]
        );
    }

    #[test]
    fn refreshed_uploads_are_used_only_for_the_original_run() {
        for dependency in [false, true] {
            for same_run in [false, true] {
                let dir = tempfile::tempdir().expect("a scratch directory");
                let mut request = submit_request(export(&dir), Some(REQUEST_ID));
                request.dependencies = Some(dependency_bundle(&dir));
                let mut creates = 0;
                let mut refused = false;
                let server = fake::serve(move |request| {
                    if let Some(reply) = auth(request) {
                        return reply;
                    }
                    let base = base_of(request);
                    match (request.method.as_str(), request.target.as_str()) {
                        ("POST", "/v1/runs") => {
                            creates += 1;
                            let id = if creates == 1 || same_run {
                                RUN_ID
                            } else {
                                "run_ffffffffffffffffffffffffffffffff"
                            };
                            Response::json(
                                200,
                                json!({
                                    "run": {"run_id": id, "state": "awaiting_upload"},
                                    "upload": upload_capability(&base),
                                    "dependency_upload": dependency_capability(&base),
                                }),
                            )
                        }
                        ("PUT", target)
                            if !refused && (target.ends_with("dependencies.tar") == dependency) =>
                        {
                            refused = true;
                            Response::empty(403)
                        }
                        ("PUT", "/storage/source.tar") => stored(7),
                        ("PUT", "/storage/dependencies.tar") => stored(8),
                        ("POST", target) if target.ends_with(":start") => {
                            Response::json(200, json!({"run_id": RUN_ID, "state": "queued"}))
                        }
                        _ => not_found(),
                    }
                });

                let result = submit(&test_client(&server.base), &request);
                assert_eq!(
                    result.is_ok(),
                    same_run,
                    "dependency={dependency}: {result:?}"
                );
                let seen = server.requests.lock().expect("recorded requests");
                let creates: Vec<_> = seen.iter().filter(|r| r.target == "/v1/runs").collect();
                assert_eq!(creates.len(), 2);
                assert_eq!(creates[0].body, creates[1].body);
                let retried = if dependency {
                    "/storage/dependencies.tar"
                } else {
                    "/storage/source.tar"
                };
                assert_eq!(
                    seen.iter()
                        .filter(|r| r.method == "PUT" && r.target == retried)
                        .count(),
                    if same_run { 2 } else { 1 }
                );
                assert_eq!(
                    seen.iter().filter(|r| r.target.ends_with(":start")).count(),
                    usize::from(same_run)
                );
            }
        }
    }

    #[test]
    fn a_create_reply_without_the_dependency_capability_is_invalid_and_uploads_nothing() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let mut request = submit_request(export(&dir), None);
        request.dependencies = Some(dependency_bundle(&dir));
        let server = fake::serve(|request| {
            if let Some(reply) = auth(request) {
                return reply;
            }
            let base = base_of(request);
            match (request.method.as_str(), request.target.as_str()) {
                ("POST", "/v1/runs") => Response::json(
                    201,
                    json!({"run": run_view("awaiting_upload"), "upload": upload_capability(&base)}),
                ),
                _ => not_found(),
            }
        });

        match submit(&test_client(&server.base), &request).expect_err("the reply is invalid") {
            Error::Http { code, .. } => assert_eq!(code, "invalid_response"),
            other => panic!("expected an invalid response, got {other:?}"),
        }
        let seen = server.requests.lock().expect("recorded requests");
        assert!(
            seen.iter().all(|r| r.method != "PUT"),
            "no object is uploaded"
        );
        assert!(
            seen.iter().all(|r| !r.target.ends_with(":start")),
            "the run is not started"
        );
    }

    #[test]
    fn a_dependency_upload_that_landed_earlier_is_refused_and_the_run_is_not_started() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let mut request = submit_request(export(&dir), None);
        request.dependencies = Some(dependency_bundle(&dir));
        let server = fake::serve(|request| {
            if let Some(reply) = auth(request) {
                return reply;
            }
            let base = base_of(request);
            match (request.method.as_str(), request.target.as_str()) {
                ("POST", "/v1/runs") => Response::json(
                    201,
                    json!({
                        "run": run_view("awaiting_upload"),
                        "upload": upload_capability(&base),
                        "dependency_upload": dependency_capability(&base),
                    }),
                ),
                ("PUT", "/storage/source.tar") => stored(7),
                ("PUT", "/storage/dependencies.tar") => Response::empty(412),
                _ => not_found(),
            }
        });

        match submit(&test_client(&server.base), &request).expect_err("the bundle already landed") {
            Error::Http { code, .. } => assert_eq!(code, "upload_unknown"),
            other => panic!("expected upload_unknown, got {other:?}"),
        }
        let seen = server.requests.lock().expect("recorded requests");
        assert!(
            seen.iter().all(|r| !r.target.ends_with(":start")),
            "a 412 never starts the run"
        );
    }

    #[test]
    fn a_bundle_that_differs_from_its_record_is_refused_before_any_send() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let bundle = dependency_bundle(&dir);
        std::fs::write(&bundle.archive, b"changed bytes").expect("the bundle is changed");
        let mut request = submit_request(export(&dir), None);
        request.dependencies = Some(bundle);
        let server = fake::serve(|_| not_found());

        match submit(&test_client(&server.base), &request).expect_err("the bundle is refused") {
            Error::Refused(message) => assert!(message.contains("does not match"), "{message}"),
            other => panic!("expected a refusal, got {other:?}"),
        }
        assert!(
            server
                .requests
                .lock()
                .expect("recorded requests")
                .is_empty(),
            "nothing is sent"
        );
    }

    #[test]
    fn a_dependency_bundle_is_in_the_canonical_digest_for_both_source_types() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let plain = plan(&submit_request(export(&dir), Some(REQUEST_ID))).expect("the plan");
        let mut request = submit_request(export(&dir), Some(REQUEST_ID));
        request.dependencies = Some(dependency_bundle(&dir));
        let bundled = plan(&request).expect("the plan");
        assert!(plain.body.get("dependencies").is_none());
        assert_ne!(
            plain.digest, bundled.digest,
            "the bundle is part of the manifest"
        );

        request.source = SubmitSource::Reference {
            repository: "mc-innersource/motif-mcao".to_owned(),
            publication: ReferencePublication::NewPullRequest,
            export: SourceExport {
                base_sha: BASE_SHA.to_owned(),
                ..export(&dir)
            },
        };
        let reference = plan(&request).expect("the reference and bundle have a plan");
        assert!(reference.body.get("dependencies").is_some());
        request.dependencies = None;
        let plain_reference = plan(&request).expect("the reference has a plan");
        assert!(plain_reference.body.get("dependencies").is_none());
        assert_ne!(plain_reference.digest, reference.digest);
    }
}
