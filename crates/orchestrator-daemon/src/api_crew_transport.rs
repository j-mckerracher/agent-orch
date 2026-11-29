//! Form B forced-command SSH stdio crew transport and `crew_hosts.*` RPCs (firstmate cutover step 10).
//!
//! Follows `docs/design/orchestrator-actions-remote-hosts.md` requirements R1–R18:
//! - Forced-command `ssh -T` channel without shell, agent forwarding, or port forwarding.
//! - Fixed versioned protocol (`hello`, `start_turn`, `start_worker`, `command`, `events`,
//!   `candidate`, `ack`) with strict `#[serde(deny_unknown_fields)]`, 1 MiB frame cap, fresh
//!   bidirectional nonces, exact protocol/build version check, and SHA-256 idempotency keys.
//! - Authority stays on the home daemon: remote hosts never receive daemon tokens, approver
//!   secrets, or local filesystem paths.

use std::io::{BufRead, Write};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::*;

pub const CREW_STDIO_FLAG: &str = "--crew-stdio";
pub const CREW_PROTOCOL_VERSION: u32 = 1;
pub const MAX_CREW_FRAME_BYTES: usize = 1024 * 1024;
pub const MAX_CREW_CHANNELS_PER_HOST: usize = 1;
pub const MAX_CREW_CHANNELS_FLEET: usize = 4;
pub const MAX_CREW_MSGS_PER_SEC: u32 = 10;
pub const MIN_SUPPORTED_CREW_BUILD: &str = "0.1.64";

/// Validates an SSH alias or host/project alias: ASCII letters/digits, `.`, `_`, `-`,
/// first character alphanumeric, never leading `-`, no shell metacharacters.
pub fn is_valid_alias(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Builds the forced-command Form B `ssh -T` argv for an enrolled host (no shell, no forwarding,
/// strict known_hosts, identities-only, batch mode, 5s connect timeout).
pub fn build_form_b_ssh_argv(
    ssh_alias: &str,
    known_hosts_file: &str,
    identity_file: &str,
) -> Result<Vec<String>, &'static str> {
    if !is_valid_alias(ssh_alias) {
        return Err("invalid_ssh_alias");
    }
    if known_hosts_file.is_empty()
        || known_hosts_file.starts_with('-')
        || identity_file.is_empty()
        || identity_file.starts_with('-')
    {
        return Err("invalid_ssh_path");
    }
    Ok(vec![
        "ssh".to_owned(),
        "-T".to_owned(),
        "-o".to_owned(),
        "BatchMode=yes".to_owned(),
        "-o".to_owned(),
        "ForwardAgent=no".to_owned(),
        "-o".to_owned(),
        "ClearAllForwardings=yes".to_owned(),
        "-o".to_owned(),
        "IdentitiesOnly=yes".to_owned(),
        "-o".to_owned(),
        "StrictHostKeyChecking=yes".to_owned(),
        "-o".to_owned(),
        "ConnectTimeout=5".to_owned(),
        "-o".to_owned(),
        format!("UserKnownHostsFile={known_hosts_file}"),
        "-i".to_owned(),
        identity_file.to_owned(),
        "--".to_owned(),
        ssh_alias.to_owned(),
    ])
}

/// Handshake frame sent in both directions before any work (`hello`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CrewHello {
    pub host_id: String,
    pub version: u32,
    pub build: String,
    pub nonce: String,
}

/// Strict tagged envelope for all non-hello frames.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CrewFrame {
    pub version: u32,
    pub home_nonce: String,
    pub crew_nonce: String,
    pub sequence: u64,
    #[serde(flatten)]
    pub payload: CrewFramePayload,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "body", rename_all = "snake_case")]
pub enum CrewFramePayload {
    StartTurn {
        job_id: String,
        generation: u64,
        target: String,
        agent: String,
        model: Option<String>,
        effort: Option<String>,
        permission: String,
        brief: String,
        key: String,
        digest: String,
    },
    StartWorker {
        job_id: String,
        generation: u64,
        task_id: String,
        attempt_id: String,
        project_alias: String,
        base_sha: String,
        branch: String,
        agent: String,
        model: Option<String>,
        effort: Option<String>,
        permission: String,
        brief: String,
        key: String,
        digest: String,
    },
    Command {
        job_id: String,
        generation: u64,
        command: String,
        order_id: Option<String>,
        text: Option<String>,
        key: String,
        digest: String,
    },
    Events {
        job_id: String,
        generation: u64,
        after_sequence: u64,
        items: Vec<CrewEventItem>,
    },
    Candidate {
        job_id: String,
        generation: u64,
        task_id: String,
        attempt_id: String,
        base_sha: String,
        candidate_sha: String,
        bundle_bytes_b64: String,
    },
    Ack {
        sequence: u64,
        disposition: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CrewEventItem {
    pub sequence: u64,
    pub kind: String,
    pub data: String,
}

/// Computes the 64-hex SHA-256 idempotency key over `(method, host, target, job_id, generation)`.
pub fn crew_idempotency_key(
    method: &str,
    host_id: &str,
    target: &str,
    job_id: &str,
    generation: u64,
) -> String {
    let mut hasher = Sha256::new();
    for part in [method, host_id, target, job_id] {
        hasher.update(part.as_bytes());
        hasher.update([0]);
    }
    hasher.update(generation.to_le_bytes());
    hex_digest(&hasher.finalize())
}

pub fn crew_payload_digest(bytes: &[u8]) -> String {
    hex_digest(&Sha256::digest(bytes))
}

fn hex_digest(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Validates a peer `CrewHello` against expected host, protocol version, and minimum build (R18).
pub fn validate_crew_hello(expected_host_id: &str, peer: &CrewHello) -> Result<(), &'static str> {
    if peer.host_id != expected_host_id {
        return Err("host_id_mismatch");
    }
    if peer.version != CREW_PROTOCOL_VERSION {
        return Err("unsupported_protocol_version");
    }
    if peer.build != MIN_SUPPORTED_CREW_BUILD {
        return Err("unsupported_crew_build");
    }
    if peer.nonce.len() < 16 || peer.nonce.len() > 128 {
        return Err("invalid_nonce");
    }
    Ok(())
}

/// Parses and validates a raw JSON line frame against size cap, version, nonces, and strict schema.
pub fn parse_crew_frame(
    line: &[u8],
    expected_home_nonce: &str,
    expected_crew_nonce: &str,
    last_sequence: u64,
) -> Result<CrewFrame, &'static str> {
    if line.len() > MAX_CREW_FRAME_BYTES {
        return Err("frame_too_large");
    }
    let frame: CrewFrame = serde_json::from_slice(line).map_err(|_| "invalid_frame")?;
    if frame.version != CREW_PROTOCOL_VERSION {
        return Err("unsupported_protocol_version");
    }
    if frame.home_nonce != expected_home_nonce || frame.crew_nonce != expected_crew_nonce {
        return Err("nonce_mismatch");
    }
    if frame.sequence <= last_sequence {
        return Err("replayed_sequence");
    }
    if let CrewFramePayload::Command {
        command,
        order_id,
        text,
        ..
    } = &frame.payload
    {
        match command.as_str() {
            "steer" => {
                if order_id.is_none() || text.as_deref().unwrap_or("").is_empty() {
                    return Err("steer_requires_order_and_text");
                }
            }
            "interrupt" | "cancel" => {
                if order_id.is_some() || text.is_some() {
                    return Err("stop_command_forbids_steer_fields");
                }
            }
            _ => return Err("unknown_command"),
        }
    }
    Ok(frame)
}

/// Runs the `--crew-stdio` forced-command proxy loop on stdin/stdout (Form B).
/// Never opens the home daemon's data directory or reads any approver secret.
pub fn run_crew_stdio_loop<R: BufRead, W: Write>(
    host_id: &str,
    crew_nonce: &str,
    mut reader: R,
    mut writer: W,
) -> Result<(), &'static str> {
    let mut line = String::new();
    let n = reader.read_line(&mut line).map_err(|_| "io_read")?;
    if n == 0 || line.len() > MAX_CREW_FRAME_BYTES {
        return Err("invalid_hello");
    }
    let home_hello: CrewHello = serde_json::from_str(line.trim()).map_err(|_| "invalid_hello")?;
    validate_crew_hello(host_id, &home_hello)?;

    let reply = CrewHello {
        host_id: host_id.to_owned(),
        version: CREW_PROTOCOL_VERSION,
        build: MIN_SUPPORTED_CREW_BUILD.to_owned(),
        nonce: crew_nonce.to_owned(),
    };
    let mut out = serde_json::to_string(&reply).map_err(|_| "encode")?;
    out.push('\n');
    writer.write_all(out.as_bytes()).map_err(|_| "io_write")?;
    writer.flush().map_err(|_| "io_write")?;

    let mut last_seq = 0u64;
    loop {
        line.clear();
        let n = reader.read_line(&mut line).map_err(|_| "io_read")?;
        if n == 0 {
            break;
        }
        let frame = parse_crew_frame(
            line.trim().as_bytes(),
            &home_hello.nonce,
            crew_nonce,
            last_seq,
        )?;
        last_seq = frame.sequence;
        let ack = CrewFrame {
            version: CREW_PROTOCOL_VERSION,
            home_nonce: home_hello.nonce.clone(),
            crew_nonce: crew_nonce.to_owned(),
            sequence: frame.sequence,
            payload: CrewFramePayload::Ack {
                sequence: frame.sequence,
                disposition: "accepted".to_owned(),
            },
        };
        let mut ack_line = serde_json::to_string(&ack).map_err(|_| "encode")?;
        ack_line.push('\n');
        writer
            .write_all(ack_line.as_bytes())
            .map_err(|_| "io_write")?;
        writer.flush().map_err(|_| "io_write")?;
    }
    Ok(())
}

/// Entry point invoked from `main.rs` when `--crew-stdio` is passed before daemon startup.
pub fn run_cli(args: impl Iterator<Item = std::ffi::OsString>) -> i32 {
    let mut host_id = String::from("crew-local");
    let mut iter = args.peekable();
    while let Some(arg) = iter.next() {
        if arg == "--host-id" {
            if let Some(val) = iter.next().and_then(|v| v.into_string().ok()) {
                host_id = val;
            }
        }
    }
    let nonce = format!("crew-{:016x}", crate::executor::unix_now_ms());
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    match run_crew_stdio_loop(&host_id, &nonce, stdin.lock(), stdout.lock()) {
        Ok(()) => 0,
        Err(_) => 1,
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CrewHostRegisterParams {
    host_id: String,
    label: String,
    ssh_alias: String,
    host_public_key: String,
    identity_file: String,
    project_aliases: Vec<String>,
    idempotency_key: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CrewHostBindParams {
    host_id: String,
    target_kind: String,
    target_id: String,
    idempotency_key: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CrewHostRevokeParams {
    host_id: String,
    idempotency_key: String,
}

impl DaemonApi {
    pub(super) fn crew_hosts_list(&self, params: Value) -> Result<Value, RpcError> {
        require_empty_params(&params)?;
        let hosts = self.store.list_crew_hosts().map_err(map_store_error)?;
        Ok(json!({ "hosts": hosts }))
    }

    pub(super) fn crew_hosts_register(&self, params: Value) -> Result<Value, RpcError> {
        let req: CrewHostRegisterParams = parse_params(params)?;
        if !is_valid_alias(&req.host_id)
            || !is_valid_alias(&req.ssh_alias)
            || req.project_aliases.iter().any(|a| !is_valid_alias(a))
            || req.identity_file.trim().is_empty()
            || req.identity_file.starts_with('-')
            || req.host_public_key.trim().is_empty()
        {
            return Err(RpcError::InvalidParams);
        }
        let key = req.idempotency_key.clone();
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "crew_hosts.register",
            &key,
            &req,
            || {
                let host = self
                    .store
                    .register_crew_host(
                        &req.host_id,
                        &req.label,
                        &req.ssh_alias,
                        &req.host_public_key,
                        &req.identity_file,
                        &req.project_aliases,
                    )
                    .map_err(map_store_error)?;
                Ok(json!({ "host": host }))
            },
        )
    }

    pub(super) fn crew_hosts_bind(&self, params: Value) -> Result<Value, RpcError> {
        let req: CrewHostBindParams = parse_params(params)?;
        if !matches!(req.target_kind.as_str(), "project" | "workstream")
            || req.target_id.trim().is_empty()
        {
            return Err(RpcError::InvalidParams);
        }
        let key = req.idempotency_key.clone();
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "crew_hosts.bind",
            &key,
            &req,
            || {
                let binding = self
                    .store
                    .bind_crew_host(&req.host_id, &req.target_kind, &req.target_id)
                    .map_err(|_| RpcError::Conflict)?;
                Ok(json!({ "binding": binding }))
            },
        )
    }

    pub(super) fn crew_hosts_revoke(&self, params: Value) -> Result<Value, RpcError> {
        let req: CrewHostRevokeParams = parse_params(params)?;
        let key = req.idempotency_key.clone();
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "crew_hosts.revoke",
            &key,
            &req,
            || {
                let revoked = self
                    .store
                    .revoke_crew_host(&req.host_id)
                    .map_err(map_store_error)?;
                if !revoked {
                    return Err(RpcError::NotFound);
                }
                Ok(json!({ "host_id": req.host_id, "revoked": true }))
            },
        )
    }
}
