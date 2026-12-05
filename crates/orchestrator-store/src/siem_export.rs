//! Exports the SIEM spool to the receiver as signed `motif.audit.signed-batch/v2` batches.
//!
//! Disabled unless the data directory's `siem-export.json` sets `"enabled": true`. When disabled,
//! no key is read and no connection is opened. A 200 must carry a checksummed receipt that reports
//! `accepted` or `duplicate` for every record in the batch; only then does the acknowledged cursor
//! move. Any other answer leaves the records in place, so the next run resends them in order.
//!
//! Every spool record carries the `signing_key_id` configured when it was written, and a batch is
//! signed only with the key whose ID the records carry. A record stamped with another key ID is
//! never re-signed: signing stops and the export worker exits, and the spool stays armed. After the
//! configuration is changed to name the key the record was written under, the daemon must restart,
//! because the configuration is read once at start.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use ed25519_dalek::SigningKey;
use orchestrator_diagnostics::Diagnostics;
use orchestrator_private_fs::is_owner_only;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use thiserror::Error;
use uuid::Uuid;

use crate::audit_batch::{self, BatchError, BatchHeader};
use crate::audit_canonical::{self, Json};
use crate::audit_envelope::{
    validate_context, AgentRole, IdentitySource, ProjectionError, ResolvedIdentity, TrustedContext,
};
use crate::siem_spool::{AssumedKeyRows, QuarantinedEvent, SpooledEvent};
use crate::{AuditChainBreak, SqliteStore, StoreError};

pub const CONFIG_FILE: &str = "siem-export.json";
const RECEIPT_SCHEMA: &str = "motif.audit.signed-batch-receipt/v2";
/// Records per signed batch, well under the receiver's 1000-event limit.
const BATCH_EVENTS: usize = 500;
/// Bytes the frame's fixed members and one array separator per record can take: about 1 KiB of
/// identifiers, timestamps, day, signature and member names, plus one separator for each record.
const FRAME_OVERHEAD_BYTES: usize = 4096;
/// Canonical record bytes one batch may carry, so its signed body stays within the contract's
/// 4 MiB limit. A record is never split to fit.
const BATCH_BODY_BUDGET: usize = audit_canonical::MAX_BODY_BYTES - FRAME_OVERHEAD_BYTES;
const MAX_RECEIPT_BYTES: u64 = 1 << 20;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_RETRY_SECONDS: u64 = 30;
const MAX_RETRY_SECONDS: u64 = 120;
/// How long an idle cycle waits before it looks for new journal rows. Delivery latency on the
/// accept path is set by this wait.
pub const IDLE_POLL: Duration = Duration::from_secs(5);
/// Minimum interval between full local audit chain scans so backlog catch-up and idle polls
/// do not re-hash the entire retained journal on every 500-row batch or 5-second tick.
const CHAIN_VERIFY_INTERVAL: Duration = Duration::from_secs(60);
/// Pause after an error that needs an operator, such as a bad key or a rejected receipt.
const REFUSED_PAUSE: Duration = Duration::from_secs(300);

/// Why export cannot run. Messages name structure only, never endpoint, key, or event values.
#[derive(Debug, Error)]
pub enum ExportError {
    #[error("siem-export.json is invalid at line {0}")]
    Config(usize),
    #[error("siem export endpoint must be https, or http to a loopback address, without userinfo")]
    Endpoint,
    #[error("signing key file {0}")]
    KeyFile(&'static str),
    #[error("file access failed: {0}")]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Batch(#[from] BatchError),
    #[error(transparent)]
    Context(#[from] ProjectionError),
    #[error("receiver answered HTTP {0}")]
    Http(u16),
    #[error("receipt rejected: {0}")]
    Receipt(&'static str),
    /// The spool holds a record written under another `signing_key_id`. Signing it with the key
    /// held now would present it as signed under the new key, so signing stops instead. The spool stays
    /// armed.
    #[error(
        "spool record {seq} was written under a different signing_key_id than the configured one; \
         signing stopped and the spool stays armed; restore the previous signing_key_id and key_path, \
         then restart the daemon so the exporter drains the spool"
    )]
    SigningKeyMismatch { seq: i64 },
    /// One spool record is larger than a signed batch body can carry. It is never split or
    /// skipped, so export pauses at it.
    #[error(
        "spool record {seq} is larger than one signed batch body can carry; export pauses at it"
    )]
    RecordTooLarge { seq: i64 },
}

/// Trusted home context for the projection: stable home ID, runtime user identity and timezone,
/// and the agent role. The journal records none of these values.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HomeConfig {
    pub home_id: String,
    pub timezone: String,
    pub user_id: String,
    pub identity_source: IdentitySource,
    pub role: AgentRole,
}

/// `siem-export.json`. Holds the key file path, never key material. Not `Debug`, so the endpoint
/// and paths cannot be logged by accident.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportConfig {
    #[serde(default)]
    pub enabled: bool,
    /// Holds pull request delivery until the spool is armed and writable. See `delivery_sink_ready`.
    #[serde(default)]
    pub required: bool,
    /// Sets aside a journal row that cannot be projected and exports the rows after it, instead
    /// of stalling export at that row. The receiver never sees the row. See `siem_quarantined`.
    #[serde(default)]
    pub quarantine_poison_rows: bool,
    pub endpoint: String,
    pub signing_principal_id: String,
    pub signing_key_id: String,
    pub key_path: PathBuf,
    pub home: HomeConfig,
}

/// Just the switch, so a disabled file needs no other field and never stops the daemon starting.
#[derive(Deserialize)]
struct EnabledSwitch {
    #[serde(default)]
    enabled: bool,
}

/// Reads `siem-export.json` from `data_dir`. Returns `None` when the file is absent or disabled.
/// `enabled` is read first, so the other fields are required only when export is on.
pub fn load_config(data_dir: &Path) -> Result<Option<ExportConfig>, ExportError> {
    let text = match std::fs::read_to_string(data_dir.join(CONFIG_FILE)) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let invalid = |error: serde_json::Error| ExportError::Config(error.line());
    let switch: EnabledSwitch = serde_json::from_str(&text).map_err(invalid)?;
    if !switch.enabled {
        return Ok(None);
    }
    serde_json::from_str(&text).map(Some).map_err(invalid)
}

/// The `user.id` the running exporter would carry for the home's user, checked as `Exporter::new` checks it, or None
/// when export is off (DPES-741). It reads the config only: no spool, key or endpoint is touched.
pub fn configured_user_id(data_dir: &Path) -> Result<Option<String>, ExportError> {
    let Some(config) = load_config(data_dir)? else {
        return Ok(None);
    };
    let HomeConfig {
        home_id,
        timezone,
        user_id,
        identity_source,
        role,
    } = config.home;
    let context = TrustedContext {
        home_id,
        identity: Some(ResolvedIdentity {
            user_id,
            source: identity_source,
        }),
        timezone,
        role,
    };
    let identity = validate_context(&context)?;
    Ok(Some(identity.user_id.clone()))
}

/// Why a pull request delivery is held because the audit sink it must reach is not ready.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SinkUnavailable {
    /// The exporter has not armed the spool on this home, so there is no spool for the delivery's evidence.
    NotArmed,
    /// The store could not confirm the spool: a read, or the write probe at a commit point, failed.
    NotWritable,
    /// The file cannot be read or parsed, or a switch is not a boolean or is repeated while export may be on, so
    /// whether the sink is required is unknown.
    ConfigUnknown,
}

/// Whether a pull request delivery may push or open one now. It waits only while export is on and `required`
/// is set, and then only until the spool is armed. This reads the config and the armed flag and writes nothing,
/// so it runs on every pass. An absent file, or one that says export is off, holds nothing. A file that cannot be
/// read or parsed holds delivery as unknown, because an unknown policy must not read as safe.
pub fn delivery_sink_ready(store: &SqliteStore, data_dir: &Path) -> Result<(), SinkUnavailable> {
    sink_hold(store, data_dir, false)
}

/// `delivery_sink_ready` plus the store's writable probe. Call it only where a receipt is issued, or a branch or
/// pull request is written, so the probe runs for work that needs it. Records, cursors and the armed flag are
/// unchanged.
pub fn delivery_sink_commit_ready(
    store: &SqliteStore,
    data_dir: &Path,
) -> Result<(), SinkUnavailable> {
    sink_hold(store, data_dir, true)
}

fn sink_hold(store: &SqliteStore, data_dir: &Path, probe: bool) -> Result<(), SinkUnavailable> {
    let text = match std::fs::read_to_string(data_dir.join(CONFIG_FILE)) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err(SinkUnavailable::ConfigUnknown),
    };
    let Ok(serde_json::Value::Object(_)) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Err(SinkUnavailable::ConfigUnknown);
    };
    let switch: EnabledSwitch =
        serde_json::from_str(&text).map_err(|_| SinkUnavailable::ConfigUnknown)?;
    if !switch.enabled {
        return Ok(());
    }
    #[derive(Deserialize)]
    struct RequiredSwitch {
        #[serde(default)]
        required: bool,
    }
    let requirement: RequiredSwitch =
        serde_json::from_str(&text).map_err(|_| SinkUnavailable::ConfigUnknown)?;
    if !requirement.required {
        return Ok(());
    }
    if probe {
        return match store.siem_spool_probe() {
            Ok(true) => Ok(()),
            Ok(false) => Err(SinkUnavailable::NotArmed),
            Err(_) => Err(SinkUnavailable::NotWritable),
        };
    }
    match store.siem_armed() {
        Ok(true) => Ok(()),
        Ok(false) => Err(SinkUnavailable::NotArmed),
        Err(_) => Err(SinkUnavailable::NotWritable),
    }
}

/// Outcome of one export step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Nothing is waiting in the spool.
    Idle,
    /// This many records were acknowledged.
    Acked(usize),
    /// The receiver or the network asked for a retry after this delay.
    RetryAfter(Duration),
}

pub struct Exporter {
    store: Arc<SqliteStore>,
    context: TrustedContext,
    endpoint: String,
    signing_principal_id: String,
    signing_key_id: String,
    key: SigningKey,
    agent: ureq::Agent,
    quarantine_poison_rows: bool,
    /// What the last chain verification found. `None` means the chain verified.
    chain_finding: Mutex<Option<AuditChainBreak>>,
    /// Monotonic time of the last completed chain verification. `None` before the first check.
    last_chain_check: Mutex<Option<Instant>>,
    assumed_key_rows: Option<AssumedKeyRows>,
}

impl Exporter {
    /// Validates the endpoint, the trusted context and the `signing_key_id`, then loads the key. The spool is armed only
    /// after all of them pass, so a refused start never blocks audit rotation. Nothing is sent
    /// until `run_once`.
    pub fn new(store: Arc<SqliteStore>, config: ExportConfig) -> Result<Self, ExportError> {
        validate_endpoint(&config.endpoint)?;
        let HomeConfig {
            home_id,
            timezone,
            user_id,
            identity_source,
            role,
        } = config.home;
        let context = TrustedContext {
            home_id,
            identity: Some(ResolvedIdentity {
                user_id,
                source: identity_source,
            }),
            timezone,
            role,
        };
        validate_context(&context)?;
        audit_batch::validate_signing_key_id(&config.signing_key_id)?;
        let key = load_signing_key(&config.key_path)?;
        store.siem_adopt_unstamped(&config.signing_key_id)?;
        let assumed_key_rows = store.siem_assumed_key_rows()?;
        store.siem_arm()?;
        let agent = ureq::Agent::new_with_config(
            ureq::Agent::config_builder()
                .timeout_global(Some(REQUEST_TIMEOUT))
                .http_status_as_error(false)
                .max_redirects(0)
                .build(),
        );
        Ok(Self {
            store,
            context,
            endpoint: config.endpoint,
            signing_principal_id: config.signing_principal_id,
            signing_key_id: config.signing_key_id,
            key,
            agent,
            quarantine_poison_rows: config.quarantine_poison_rows,
            chain_finding: Mutex::new(None),
            last_chain_check: Mutex::new(None),
            assumed_key_rows,
        })
    }

    /// The first break the last chain verification found, or `None` when the chain verified
    /// or no check has run. An edited or deleted `durable_events` record shows here once the next
    /// verification runs, whether or not the record was already exported.
    pub fn audit_chain_finding(&self) -> Option<AuditChainBreak> {
        self.finding_slot().clone()
    }

    fn finding_slot(&self) -> MutexGuard<'_, Option<AuditChainBreak>> {
        self.chain_finding
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn last_check_slot(&self) -> MutexGuard<'_, Option<Instant>> {
        self.last_chain_check
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Verifies the whole local audit chain and records the result. A break is a finding, not an
    /// error: export carries on, so the receiver keeps getting events while the operator is told.
    /// A store failure is an error, because an unverified chain must not read as a verified one.
    fn verify_audit_chain(&self) -> Result<Option<AuditChainBreak>, ExportError> {
        let finding = match self.store.verify_audit_chain() {
            Ok(_) => None,
            Err(StoreError::AuditChain(found)) => Some(found),
            Err(other) => return Err(other.into()),
        };
        *self.finding_slot() = finding.clone();
        *self.last_check_slot() = Some(Instant::now());
        Ok(finding)
    }

    /// Verifies the chain when `force` is set or `CHAIN_VERIFY_INTERVAL` has elapsed since the
    /// last completed check. Returns `Some(finding)` only when a check actually ran.
    fn maybe_verify_audit_chain(
        &self,
        force: bool,
    ) -> Result<Option<Option<AuditChainBreak>>, ExportError> {
        if !force {
            let due = self
                .last_check_slot()
                .is_none_or(|last| last.elapsed() >= CHAIN_VERIFY_INTERVAL);
            if !due {
                return Ok(None);
            }
        }
        self.verify_audit_chain().map(Some)
    }

    /// The spool rows that carry an assumed key ID, because they were spooled before key IDs were
    /// recorded. `None` when every row in the spool carries the key ID it was written under.
    pub fn assumed_key_rows(&self) -> Option<&AssumedKeyRows> {
        self.assumed_key_rows.as_ref()
    }

    /// Verifies the audit chain, projects new journal rows, then sends the oldest unacknowledged
    /// batch once. When projection refuses a row, the records already spooled ahead of it are
    /// delivered first, and the refusal is returned afterwards. With `quarantine_poison_rows`, a
    /// row refused for its own content is set aside instead and does not stop the step.
    pub fn run_once(&self) -> Result<Step, ExportError> {
        self.run_once_reporting(true, |_| {}, |_| {})
    }

    fn run_once_reporting(
        &self,
        force_chain_check: bool,
        mut on_chain_check: impl FnMut(Option<AuditChainBreak>),
        mut on_quarantine: impl FnMut(&QuarantinedEvent),
    ) -> Result<Step, ExportError> {
        if let Some(finding) = self.maybe_verify_audit_chain(force_chain_check)? {
            on_chain_check(finding);
        }
        let failure = if self.quarantine_poison_rows {
            self.store
                .siem_project_pending_quarantining(
                    &self.context,
                    &self.signing_key_id,
                    &mut on_quarantine,
                )
                .failure
        } else {
            self.store
                .siem_project_pending(&self.context, &self.signing_key_id)
                .err()
        };
        if let Some(refusal) = failure {
            while let Step::Acked(_) = self.send_oldest_batch()? {}
            return Err(refusal.into());
        }
        self.send_oldest_batch()
    }

    fn send_oldest_batch(&self) -> Result<Step, ExportError> {
        let spooled = self.store.siem_unacked(BATCH_EVENTS, BATCH_BODY_BUDGET)?;
        if spooled.is_empty() {
            return Ok(Step::Idle);
        }
        let in_force = batch_head(&spooled, &self.signing_key_id)?;
        let pending = &spooled[..in_force];
        let last_seq = spooled[in_force - 1].seq;
        let batch_id = new_batch_id();
        let created_at_utc = crate::instant::observed_now();
        let header = BatchHeader {
            batch_id: &batch_id,
            created_at_utc: &created_at_utc,
            signing_principal_id: &self.signing_principal_id,
            signing_key_id: &self.signing_key_id,
        };
        let signed = audit_batch::sign_canonical_bytes(
            &header,
            pending.iter().map(|record| record.event_json.as_slice()),
            &self.key,
        )?;
        let wire_ids = wire_event_ids(pending);
        let event_ids: Vec<&str> = wire_ids.iter().map(String::as_str).collect();
        match self.send(&signed.frame)? {
            Sent::RetryAfter(delay) => Ok(Step::RetryAfter(delay)),
            Sent::Receipt(receipt) => {
                verify_receipt(&receipt, &batch_id, &signed.batch_sha256, &event_ids)?;
                self.store.siem_ack_through(last_seq)?;
                Ok(Step::Acked(pending.len()))
            }
        }
    }

    fn send(&self, body: &[u8]) -> Result<Sent, ExportError> {
        let mut response = match self
            .agent
            .post(self.endpoint.as_str())
            .header("content-type", "application/json")
            .send(body)
        {
            Ok(response) => response,
            Err(_) => return Ok(Sent::RetryAfter(Duration::from_secs(DEFAULT_RETRY_SECONDS))),
        };
        let status = response.status().as_u16();
        match status {
            200 => {
                let receipt = response
                    .body_mut()
                    .with_config()
                    .limit(MAX_RECEIPT_BYTES)
                    .read_to_vec()
                    .map_err(|_| ExportError::Receipt("receipt body is unreadable or too large"))?;
                Ok(Sent::Receipt(receipt))
            }
            500..=599 => Ok(Sent::RetryAfter(retry_after(response.headers()))),
            _ => Err(ExportError::Http(status)),
        }
    }

    fn run_forever(self, diagnostics: &Diagnostics) {
        let mut reported_finding = None;
        loop {
            let step = self.run_once_reporting(
                false,
                |finding| report_chain_finding(diagnostics, &mut reported_finding, finding),
                |row| {
                    diagnostics.error(
                        "siem_export",
                        "row_quarantined",
                        &[
                            ("journal_sequence", &row.journal_sequence.to_string()),
                            ("kind", &row.kind),
                            ("reason", &row.reason),
                        ],
                    );
                },
            );
            let pause = match step {
                Ok(Step::Acked(_)) => Duration::ZERO,
                Ok(Step::Idle) => IDLE_POLL,
                Ok(Step::RetryAfter(delay)) => {
                    diagnostics.warn(
                        "siem_export",
                        "retry",
                        &[("delay_secs", &delay.as_secs().to_string())],
                    );
                    delay
                }
                Err(error @ ExportError::SigningKeyMismatch { .. }) => {
                    diagnostics.error(
                        "siem_export",
                        "signing_stopped",
                        &[("reason", &error.to_string())],
                    );
                    return;
                }
                Err(error) => {
                    diagnostics.error("siem_export", "paused", &[("reason", &error.to_string())]);
                    REFUSED_PAUSE
                }
            };
            std::thread::sleep(pause);
        }
    }
}

/// Logs a change in the audit chain finding once, so a standing break does not repeat on every cycle.
/// `reported` is what was last logged. `audit_chain_broken` is an error with the first break's
/// structure only. `audit_chain_recovered` follows when the chain verifies again.
fn report_chain_finding(
    diagnostics: &Diagnostics,
    reported: &mut Option<AuditChainBreak>,
    current: Option<AuditChainBreak>,
) {
    if *reported == current {
        return;
    }
    match &current {
        Some(found) => diagnostics.error(
            "siem_export",
            "audit_chain_broken",
            &[("reason", &found.to_string())],
        ),
        None => diagnostics.info("siem_export", "audit_chain_recovered", &[]),
    }
    *reported = current;
}

/// What [`start`] armed: the export worker, when export is on, and the identity that worker carries for the
/// home's user. `Exporter::new` has validated that identity as a pseudonym before `start` returns it.
pub struct Started {
    /// The export loop's thread, or `None` when export is disabled.
    pub worker: Option<JoinHandle<()>>,
    /// The `user.id` the export emits for the home's user, or `None` when export is disabled.
    pub user_id: Option<String>,
}

/// Starts the export loop on its own thread when the data directory enables it. The config is read once
/// here, so the identity returned is the one the running exporter carries.
pub fn start(
    store: Arc<SqliteStore>,
    data_dir: &Path,
    diagnostics: Diagnostics,
) -> Result<Started, ExportError> {
    let Some(config) = load_config(data_dir)? else {
        return Ok(Started {
            worker: None,
            user_id: None,
        });
    };
    let user_id = config.home.user_id.clone();
    let exporter = Exporter::new(store, config)?;
    if let Some(assumed) = exporter.assumed_key_rows() {
        diagnostics.warn(
            "siem_export",
            "signing_key_assumed",
            &[
                ("rows", &assumed.count.to_string()),
                ("first_seq", &assumed.first_seq.to_string()),
                ("last_seq", &assumed.last_seq.to_string()),
                ("signing_key_id", &assumed.signing_key_id),
            ],
        );
    }
    Ok(Started {
        worker: Some(std::thread::spawn(move || {
            exporter.run_forever(&diagnostics)
        })),
        user_id: Some(user_id),
    })
}

enum Sent {
    Receipt(Vec<u8>),
    RetryAfter(Duration),
}

/// HTTPS, or HTTP only to a loopback address. Userinfo is refused so credentials never sit in the
/// endpoint string.
fn validate_endpoint(endpoint: &str) -> Result<(), ExportError> {
    let uri: ureq::http::Uri = endpoint.parse().map_err(|_| ExportError::Endpoint)?;
    if uri
        .authority()
        .is_some_and(|authority| authority.as_str().contains('@'))
    {
        return Err(ExportError::Endpoint);
    }
    let loopback = matches!(uri.host(), Some("127.0.0.1" | "localhost" | "[::1]"));
    match uri.scheme_str() {
        Some("https") => Ok(()),
        Some("http") if loopback => Ok(()),
        _ => Err(ExportError::Endpoint),
    }
}

/// Reads a base64 Ed25519 seed. The file must be owner-only; its contents are never printed.
fn load_signing_key(path: &Path) -> Result<SigningKey, ExportError> {
    if !is_owner_only(path)? {
        return Err(ExportError::KeyFile(
            "must not be readable by group or others",
        ));
    }
    let text = std::fs::read_to_string(path)?;
    let seed = STANDARD
        .decode(text.trim())
        .map_err(|_| ExportError::KeyFile("is not base64"))?;
    let seed: [u8; 32] = seed
        .try_into()
        .map_err(|_| ExportError::KeyFile("must hold a 32-byte Ed25519 seed"))?;
    Ok(SigningKey::from_bytes(&seed))
}

/// 26 Crockford Base32 characters encoding a fresh UUIDv7, as `batch_id` requires. Each attempt
/// gets its own ID; a resent record is recognised by its event ID, not its batch.
fn new_batch_id() -> String {
    const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let mut value = Uuid::now_v7().as_u128();
    let mut digits = [ALPHABET[0]; 26];
    for digit in digits.iter_mut().rev() {
        *digit = ALPHABET[(value & 31) as usize];
        value >>= 5;
    }
    digits.iter().map(|&byte| char::from(byte)).collect()
}

/// `Retry-After` in seconds, clamped to 1 to 120 so one backoff stays well inside the 5 minute
/// delivery budget.
fn retry_after(headers: &ureq::http::HeaderMap) -> Duration {
    let seconds = headers
        .get("retry-after")
        .and_then(|value| value.to_str().ok())
        .and_then(|text| text.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_RETRY_SECONDS);
    Duration::from_secs(seconds.clamp(1, MAX_RETRY_SECONDS))
}

/// The `event_id` each batch member carries on the wire, in batch order. A receipt names each
/// member by this value, not by the spool's lineage key (AEC `signed-batch-v2`).
fn wire_event_ids(pending: &[SpooledEvent]) -> Vec<String> {
    pending
        .iter()
        .map(|record| crate::audit_envelope::activity_event_id(&record.event_id))
        .collect()
}

/// The oldest records one batch carries: the leading run written under the configured key. Signing
/// stops at a run that starts under another key ID, and export pauses at an oldest record that no
/// batch body can hold. Such a record is never split or skipped. An empty spool carries nothing.
fn batch_head(spooled: &[SpooledEvent], signing_key_id: &str) -> Result<usize, ExportError> {
    let Some(oldest) = spooled.first() else {
        return Ok(0);
    };
    let run = spooled
        .iter()
        .take_while(|record| record.signing_key_id.as_deref() == Some(signing_key_id))
        .count();
    if run == 0 {
        return Err(ExportError::SigningKeyMismatch { seq: oldest.seq });
    }
    if oldest.event_json.len() > BATCH_BODY_BUDGET {
        return Err(ExportError::RecordTooLarge { seq: oldest.seq });
    }
    Ok(run)
}

/// Accepts a receipt only when it names this batch's ID and digest, carries a matching checksum,
/// and reports `accepted` or `duplicate` for every record, in batch order.
fn verify_receipt(
    raw: &[u8],
    batch_id: &str,
    batch_sha256: &str,
    event_ids: &[&str],
) -> Result<(), ExportError> {
    let mut receipt = audit_canonical::decode_object(raw)
        .map_err(|_| ExportError::Receipt("receipt is not canonical JSON"))?;
    let Some(Json::String(checksum)) = receipt.remove("receipt_sha256") else {
        return Err(ExportError::Receipt("receipt has no checksum"));
    };
    if receipt.len() != 4 || sha256_hex(&audit_canonical::canonical_members(&receipt)) != checksum {
        return Err(ExportError::Receipt(
            "receipt checksum does not match its content",
        ));
    }
    if string_member(&receipt, "schema") != Some(RECEIPT_SCHEMA) {
        return Err(ExportError::Receipt("unexpected receipt schema"));
    }
    if string_member(&receipt, "batch_id") != Some(batch_id)
        || string_member(&receipt, "batch_sha256") != Some(batch_sha256)
    {
        return Err(ExportError::Receipt("receipt names another batch"));
    }
    let Some(Json::Array(results)) = receipt.get("results") else {
        return Err(ExportError::Receipt("receipt has no results"));
    };
    if results.len() != event_ids.len() {
        return Err(ExportError::Receipt(
            "receipt result count differs from the batch",
        ));
    }
    for (result, event_id) in results.iter().zip(event_ids) {
        let Json::Object(member) = result else {
            return Err(ExportError::Receipt("receipt result is not an object"));
        };
        if string_member(member, "event_id") != Some(*event_id) {
            return Err(ExportError::Receipt(
                "receipt results are out of batch order",
            ));
        }
        if !matches!(
            string_member(member, "result"),
            Some("accepted" | "duplicate")
        ) {
            return Err(ExportError::Receipt("receipt does not accept every record"));
        }
        if member.len() != 2 {
            return Err(ExportError::Receipt(
                "receipt result carries more than event_id and result",
            ));
        }
    }
    Ok(())
}

fn string_member<'a>(members: &'a BTreeMap<String, Json>, name: &str) -> Option<&'a str> {
    match members.get(name) {
        Some(Json::String(text)) => Some(text.as_str()),
        _ => None,
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};
    use ureq::http::{HeaderMap, HeaderValue};

    use super::*;

    const BATCH_ID: &str = "01234567890123456789ABCDEF";
    const BATCH_SHA256: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

    fn receipt(results: &[(&str, &str)]) -> Vec<u8> {
        receipt_with_results(
            results
                .iter()
                .map(|(event_id, result)| json!({"event_id": event_id, "result": result}))
                .collect(),
        )
    }

    fn receipt_with_results(results: Vec<Value>) -> Vec<u8> {
        let mut members = BTreeMap::from([
            ("schema", json!(RECEIPT_SCHEMA)),
            ("batch_id", json!(BATCH_ID)),
            ("batch_sha256", json!(BATCH_SHA256)),
            ("results", json!(results)),
        ]);
        let checksum = sha256_hex(&serde_json::to_vec(&members).expect("receipt serializes"));
        members.insert("receipt_sha256", json!(checksum));
        serde_json::to_vec(&members).expect("receipt serializes")
    }

    fn verify(raw: &[u8], event_ids: &[&str]) -> Result<(), ExportError> {
        verify_receipt(raw, BATCH_ID, BATCH_SHA256, event_ids)
    }

    fn headers(value: Option<&'static str>) -> HeaderMap {
        let mut headers = HeaderMap::new();
        if let Some(value) = value {
            headers.insert("retry-after", HeaderValue::from_static(value));
        }
        headers
    }

    #[test]
    fn a_standing_chain_break_is_logged_once_and_its_recovery_once() {
        let diagnostics = Diagnostics::memory();
        let mut reported = None;
        let broken = Some(AuditChainBreak::Hash { sequence: 4 });

        for current in [None, broken.clone(), broken.clone(), None, None] {
            report_chain_finding(&diagnostics, &mut reported, current);
        }

        let lines = diagnostics.lines();
        assert_eq!(lines.len(), 2, "{lines:?}");
        let broken: Value = serde_json::from_str(&lines[0]).unwrap();
        assert_eq!(broken["level"], "error");
        assert_eq!(broken["event"], "audit_chain_broken");
        assert_eq!(broken["reason"], "audit record hash mismatch at sequence 4");
        let recovered: Value = serde_json::from_str(&lines[1]).unwrap();
        assert_eq!(recovered["event"], "audit_chain_recovered");
    }

    #[test]
    fn chain_finding_is_reported_before_projection_or_delivery_and_paced_between_checks() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = dir.path().join("store.sqlite");
        let key_path = dir.path().join("siem-signing.key");
        orchestrator_private_fs::create_private_file(&key_path).expect("key file");
        std::fs::write(&key_path, STANDARD.encode([7u8; 32])).expect("write seed");
        let store = Arc::new(SqliteStore::new(&db).expect("open store"));
        let exporter = Exporter::new(
            store,
            ExportConfig {
                enabled: true,
                required: false,
                quarantine_poison_rows: false,
                endpoint: "http://127.0.0.1:9/v1/ingest/audit-batches".into(),
                signing_principal_id: "principal".into(),
                signing_key_id: "key-1".into(),
                key_path,
                home: HomeConfig {
                    home_id: "6f1c2a4e-9b3d-4c5e-8f60-718293a4b5c6".into(),
                    timezone: "UTC".into(),
                    user_id: format!("hmac-sha256:{}", "a".repeat(64)),
                    identity_source: IdentitySource::GithubLogin,
                    role: AgentRole::Firstmate,
                },
            },
        )
        .expect("exporter");

        // First paced cycle runs verification immediately; a second inside the interval skips it.
        let mut checks = 0usize;
        let mut saw_before_delivery = false;
        let step = exporter
            .run_once_reporting(
                false,
                |finding| {
                    checks += 1;
                    saw_before_delivery = finding.is_none();
                },
                |_| {},
            )
            .expect("first paced cycle");
        assert_eq!(step, Step::Idle);
        assert!(saw_before_delivery);

        exporter
            .run_once_reporting(false, |_| checks += 1, |_| {})
            .expect("second paced cycle inside interval");
        assert_eq!(checks, 1);

        // Expiring the interval causes the next paced cycle to verify again.
        *exporter.last_check_slot() = Some(Instant::now() - CHAIN_VERIFY_INTERVAL);
        exporter
            .run_once_reporting(false, |_| checks += 1, |_| {})
            .expect("third paced cycle after interval");
        assert_eq!(checks, 2);
    }

    #[test]
    fn receipt_names_each_event_by_its_wire_event_id() {
        let pending = [spooled_record(0, None, 8)];
        let wire = wire_event_ids(&pending);
        let wire_id = wire[0].as_str();
        assert_eq!(wire_id, "audit.activity:event-0");
        assert!(verify(&receipt(&[(wire_id, "accepted")]), &[wire_id]).is_ok());
        assert!(verify(&receipt(&[("event-0", "accepted")]), &[wire_id]).is_err());
    }

    #[test]
    fn receipt_accepts_accepted_and_duplicate_results_in_batch_order() {
        let raw = receipt(&[("event-a", "accepted"), ("event-b", "duplicate")]);
        verify(&raw, &["event-a", "event-b"]).expect("receipt accepts every record");
    }

    #[test]
    fn accepted_or_duplicate_result_with_a_reason_or_extra_member_is_refused() {
        let with_reason = receipt_with_results(vec![
            json!({"event_id": "event-a", "reason": "event_invalid", "result": "accepted"}),
        ]);
        assert!(matches!(
            verify(&with_reason, &["event-a"]),
            Err(ExportError::Receipt(
                "receipt result carries more than event_id and result"
            ))
        ));
        let with_extra_member = receipt_with_results(vec![
            json!({"event_id": "event-a", "note": "extra", "result": "duplicate"}),
        ]);
        assert!(matches!(
            verify(&with_extra_member, &["event-a"]),
            Err(ExportError::Receipt(
                "receipt result carries more than event_id and result"
            ))
        ));
    }

    fn spooled_record(seq: i64, signing_key_id: Option<&str>, bytes: usize) -> SpooledEvent {
        SpooledEvent {
            seq,
            event_id: format!("event-{seq}"),
            event_json: vec![b'{'; bytes],
            signing_key_id: signing_key_id.map(str::to_owned),
        }
    }

    #[test]
    fn batch_is_the_leading_run_under_the_configured_key() {
        let records = [
            spooled_record(0, Some("key-1"), 10),
            spooled_record(1, Some("key-1"), 10),
            spooled_record(2, Some("key-2"), 10),
        ];
        assert_eq!(batch_head(&records, "key-1").expect("leading run"), 2);
    }

    #[test]
    fn oldest_record_under_another_key_stops_signing() {
        let records = [spooled_record(4, Some("key-2"), 10)];
        assert!(matches!(
            batch_head(&records, "key-1"),
            Err(ExportError::SigningKeyMismatch { seq: 4 })
        ));
    }

    #[test]
    fn oldest_record_larger_than_a_batch_body_is_refused_not_split() {
        let records = [spooled_record(7, Some("key-1"), BATCH_BODY_BUDGET + 1)];
        assert!(matches!(
            batch_head(&records, "key-1"),
            Err(ExportError::RecordTooLarge { seq: 7 })
        ));
    }

    #[test]
    fn receipt_whose_checksum_does_not_match_its_content_is_refused() {
        let raw = String::from_utf8(receipt(&[("event-a", "accepted")]))
            .expect("receipt is UTF-8")
            .replacen("accepted", "duplicate", 1);
        assert!(matches!(
            verify(raw.as_bytes(), &["event-a"]),
            Err(ExportError::Receipt(_))
        ));
    }

    #[test]
    fn receipt_for_another_batch_is_refused() {
        let raw = receipt(&[("event-a", "accepted")]);
        assert!(matches!(
            verify_receipt(
                &raw,
                "ZZZZZZZZZZZZZZZZZZZZZZZZZZ",
                BATCH_SHA256,
                &["event-a"]
            ),
            Err(ExportError::Receipt(_))
        ));
    }

    #[test]
    fn receipt_with_results_out_of_batch_order_is_refused() {
        let raw = receipt(&[("event-b", "accepted"), ("event-a", "accepted")]);
        assert!(matches!(
            verify(&raw, &["event-a", "event-b"]),
            Err(ExportError::Receipt(_))
        ));
    }

    #[test]
    fn receipt_with_a_retryable_result_acknowledges_nothing() {
        let raw = receipt(&[("event-a", "retryable")]);
        assert!(matches!(
            verify(&raw, &["event-a"]),
            Err(ExportError::Receipt(_))
        ));
    }

    #[test]
    fn receipt_missing_a_result_for_a_record_is_refused() {
        let raw = receipt(&[("event-a", "accepted")]);
        assert!(matches!(
            verify(&raw, &["event-a", "event-b"]),
            Err(ExportError::Receipt(_))
        ));
    }

    #[test]
    fn retry_after_without_a_usable_hint_waits_thirty_seconds() {
        assert_eq!(retry_after(&headers(None)), Duration::from_secs(30));
        assert_eq!(retry_after(&headers(Some("soon"))), Duration::from_secs(30));
    }

    #[test]
    fn retry_after_hint_is_clamped_to_one_through_one_hundred_twenty_seconds() {
        assert_eq!(retry_after(&headers(Some("0"))), Duration::from_secs(1));
        assert_eq!(retry_after(&headers(Some(" 45 "))), Duration::from_secs(45));
        assert_eq!(
            retry_after(&headers(Some("9999"))),
            Duration::from_secs(120)
        );
    }

    #[test]
    fn endpoint_accepts_https_and_loopback_http() {
        for endpoint in [
            "https://ingest.example.com/v1/ingest/audit-batches",
            "http://127.0.0.1:8080/v1/ingest/audit-batches",
            "http://localhost:8080/",
            "http://[::1]:8080/",
        ] {
            assert!(validate_endpoint(endpoint).is_ok(), "{endpoint}");
        }
    }

    #[test]
    fn endpoint_refuses_plain_http_to_a_remote_host() {
        assert!(matches!(
            validate_endpoint("http://ingest.example.com/"),
            Err(ExportError::Endpoint)
        ));
    }

    #[test]
    fn endpoint_refuses_userinfo_and_other_schemes() {
        assert!(matches!(
            validate_endpoint("https://user@ingest.example.com/"),
            Err(ExportError::Endpoint)
        ));
        assert!(matches!(
            validate_endpoint("ftp://ingest.example.com/"),
            Err(ExportError::Endpoint)
        ));
    }

    #[test]
    fn batch_ids_are_twenty_six_crockford_characters() {
        let id = new_batch_id();
        assert_eq!(id.len(), 26);
        assert!(id
            .bytes()
            .all(|byte| b"0123456789ABCDEFGHJKMNPQRSTVWXYZ".contains(&byte)));
    }

    #[test]
    fn each_batch_gets_its_own_id() {
        assert_ne!(new_batch_id(), new_batch_id());
    }

    fn released_batches(relative: &str) -> Vec<u8> {
        let path = format!(
            "{}/../../docs/audit-envelope/fixtures/aec-v2.0.0/fixtures/batches/v2/{relative}",
            env!("CARGO_MANIFEST_DIR")
        );
        std::fs::read(&path).unwrap_or_else(|error| panic!("read {path}: {error}"))
    }

    #[test]
    fn released_receipt_checksum_is_the_digest_this_exporter_computes() {
        let mut members = audit_canonical::decode_object(&released_batches("receipt.json"))
            .expect("released receipt decodes");
        let Some(Json::String(checksum)) = members.remove("receipt_sha256") else {
            panic!("released receipt has a checksum");
        };
        let unsigned = audit_canonical::canonical_members(&members);
        assert_eq!(unsigned, released_batches("receipt.payload.json"));
        assert_eq!(sha256_hex(&unsigned), checksum);
    }

    #[test]
    fn released_receipt_that_quarantines_and_rejects_records_leaves_the_cursor_in_place() {
        let raw = released_batches("receipt.json");
        let receipt: Value = serde_json::from_slice(&raw).expect("released receipt is JSON");
        let event_ids: Vec<&str> = receipt["results"]
            .as_array()
            .expect("results")
            .iter()
            .map(|result| result["event_id"].as_str().expect("event_id"))
            .collect();
        let outcome = verify_receipt(
            &raw,
            receipt["batch_id"].as_str().expect("batch_id"),
            receipt["batch_sha256"].as_str().expect("batch_sha256"),
            &event_ids,
        );
        assert!(
            matches!(
                outcome,
                Err(ExportError::Receipt("receipt does not accept every record"))
            ),
            "{outcome:?}"
        );
    }
}
