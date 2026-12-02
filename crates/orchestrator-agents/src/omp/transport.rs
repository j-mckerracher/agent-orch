//! OMP RPC v2 transport helpers: `ready` parsing, `negotiate_protocol`,
//! base64 `rpc_chunk` reassembly with bounded buffers, request-id correlation,
//! and `extension_ui_request` / `host_tool_call` classification.

use std::collections::HashMap;

use serde_json::{json, Map, Value};

use crate::omp::REQUIRED_PROTOCOL_VERSION;

/// Hard ceiling on a single reassembled chunked frame (16 MiB).
pub const MAX_REASSEMBLED_BYTES: usize = 16 * 1024 * 1024;
/// Hard ceiling on concurrent in-flight chunk assemblies.
pub const MAX_IN_FLIGHT_CHUNKS: usize = 8;
/// Hard ceiling on chunk count per assembly.
pub const MAX_CHUNK_COUNT: usize = 1024;

/// Parsed `ready` frame emitted by OMP at startup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadyFrame {
    pub protocol_version: u32,
    pub supported_protocol_versions: Vec<u32>,
    pub max_frame_bytes: Option<usize>,
}

impl ReadyFrame {
    pub fn supports_v2(&self) -> bool {
        self.supported_protocol_versions
            .contains(&REQUIRED_PROTOCOL_VERSION)
    }
}

/// Correlated RPC response frame (`type: "response"`).
#[derive(Debug, Clone, PartialEq)]
pub struct OmpRpcResponse {
    pub id: String,
    pub command: String,
    pub success: bool,
    pub data: Option<Value>,
    pub error: Option<String>,
}

/// Inbound `extension_ui_request` frame.
#[derive(Debug, Clone, PartialEq)]
pub struct ExtensionUiRequest {
    pub id: String,
    pub method: String,
    pub title: Option<String>,
    pub message: Option<String>,
    pub raw: Map<String, Value>,
}

impl ExtensionUiRequest {
    /// Dialog methods that block the child until `extension_ui_response` is sent.
    pub fn is_dialog(&self) -> bool {
        matches!(
            self.method.as_str(),
            "select" | "confirm" | "input" | "editor"
        )
    }

    /// True when this `confirm` dialog is a plan-approval prompt.
    pub fn is_plan_confirm(&self) -> bool {
        if self.method != "confirm" {
            return false;
        }
        let kind = self
            .raw
            .get("kind")
            .or_else(|| self.raw.get("category"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if kind.eq_ignore_ascii_case("plan") {
            return true;
        }
        self.title
            .as_deref()
            .is_some_and(|t| t.to_ascii_lowercase().contains("plan"))
    }
}

/// Inbound `host_tool_call` frame for in-process daemon tools.
#[derive(Debug, Clone, PartialEq)]
pub struct HostToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

/// Build the `negotiate_protocol` v2 request JSON line.
pub fn negotiate_v2_command(request_id: &str) -> String {
    json!({
        "id": request_id,
        "type": "negotiate_protocol",
        "protocolVersion": REQUIRED_PROTOCOL_VERSION,
    })
    .to_string()
}

/// Build an auto-cancel `extension_ui_response` line so headless runs never deadlock.
pub fn extension_ui_cancel_response(request_id: &str) -> String {
    json!({
        "type": "extension_ui_response",
        "id": request_id,
        "cancelled": true,
    })
    .to_string()
}

/// Build a `confirm` `extension_ui_response` line (`confirmed: true|false`).
pub fn extension_ui_confirm_response(
    request_id: &str,
    confirmed: bool,
    reason: Option<&str>,
) -> String {
    let mut payload = json!({
        "type": "extension_ui_response",
        "id": request_id,
        "confirmed": confirmed,
    });
    if let Some(reason) = reason.filter(|r| !r.is_empty()) {
        payload["reason"] = json!(reason);
    }
    payload.to_string()
}

/// Parse a `ready` object if `type == "ready"`.
pub fn parse_ready(object: &Map<String, Value>) -> Option<ReadyFrame> {
    if object.get("type").and_then(Value::as_str) != Some("ready") {
        return None;
    }
    let protocol_version = object
        .get("protocolVersion")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(1);
    let supported_protocol_versions = object
        .get("supportedProtocolVersions")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_u64)
                .filter_map(|v| u32::try_from(v).ok())
                .collect()
        })
        .unwrap_or_else(|| vec![protocol_version]);
    let max_frame_bytes = object
        .get("maxFrameBytes")
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok());
    Some(ReadyFrame {
        protocol_version,
        supported_protocol_versions,
        max_frame_bytes,
    })
}

/// Parse a `response` object.
pub fn parse_response(object: &Map<String, Value>) -> Option<OmpRpcResponse> {
    Some(OmpRpcResponse {
        id: object.get("id")?.as_str()?.to_owned(),
        command: object.get("command")?.as_str()?.to_owned(),
        success: object.get("success")?.as_bool()?,
        data: object.get("data").cloned(),
        error: object
            .get("error")
            .and_then(Value::as_str)
            .map(str::to_owned),
    })
}

/// Parse an `extension_ui_request` object.
pub fn parse_extension_ui_request(object: &Map<String, Value>) -> Option<ExtensionUiRequest> {
    let id = object.get("id")?.as_str()?.to_owned();
    let method = object.get("method")?.as_str()?.to_owned();
    let title = object
        .get("title")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let message = object
        .get("message")
        .or_else(|| object.get("prompt"))
        .or_else(|| object.get("plan"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    Some(ExtensionUiRequest {
        id,
        method,
        title,
        message,
        raw: object.clone(),
    })
}

/// Parse a `host_tool_call` object.
pub fn parse_host_tool_call(object: &Map<String, Value>) -> Option<HostToolCall> {
    Some(HostToolCall {
        id: object.get("id")?.as_str()?.to_owned(),
        name: object
            .get("name")
            .or_else(|| object.get("toolName"))?
            .as_str()?
            .to_owned(),
        arguments: object
            .get("arguments")
            .or_else(|| object.get("args"))
            .cloned()
            .unwrap_or(Value::Null),
    })
}

struct ChunkAssembly {
    count: usize,
    expected_bytes: Option<usize>,
    parts: Vec<Option<Vec<u8>>>,
    received: usize,
    total_bytes: usize,
}

/// Reassembles base64 `rpc_chunk` frames with strict memory and count bounds.
#[derive(Default)]
pub struct ChunkReassembler {
    in_flight: HashMap<String, ChunkAssembly>,
}

impl ChunkReassembler {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one `rpc_chunk` JSON object.
    /// Returns `Ok(Some(json_text))` when all chunks for `chunkId` have arrived,
    /// `Ok(None)` while waiting for more chunks, or `Err(reason)` on malformed/over-limit chunks.
    pub fn push(&mut self, object: &Map<String, Value>) -> Result<Option<String>, String> {
        let chunk_id = object
            .get("chunkId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "rpc_chunk missing chunkId".to_owned())?;
        let index = object
            .get("index")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .ok_or_else(|| "rpc_chunk missing valid index".to_owned())?;
        let count = object
            .get("count")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .filter(|&c| c > 0 && c <= MAX_CHUNK_COUNT)
            .ok_or_else(|| "rpc_chunk missing valid count".to_owned())?;
        if index >= count {
            return Err(format!(
                "rpc_chunk index {index} out of bounds for count {count}"
            ));
        }
        let expected_bytes = object
            .get("byteLength")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok());
        if let Some(len) = expected_bytes {
            if len > MAX_REASSEMBLED_BYTES {
                return Err(format!(
                    "rpc_chunk byteLength {len} exceeds limit {MAX_REASSEMBLED_BYTES}"
                ));
            }
        }
        let data_b64 = object
            .get("data")
            .and_then(Value::as_str)
            .ok_or_else(|| "rpc_chunk missing data".to_owned())?;
        let decoded = decode_base64(data_b64)?;

        if !self.in_flight.contains_key(chunk_id) {
            if self.in_flight.len() >= MAX_IN_FLIGHT_CHUNKS {
                return Err(format!(
                    "too many concurrent rpc_chunk assemblies (limit {MAX_IN_FLIGHT_CHUNKS})"
                ));
            }
            self.in_flight.insert(
                chunk_id.to_owned(),
                ChunkAssembly {
                    count,
                    expected_bytes,
                    parts: vec![None; count],
                    received: 0,
                    total_bytes: 0,
                },
            );
        }

        let assembly = self.in_flight.get_mut(chunk_id).expect("inserted above");
        if assembly.count != count {
            self.in_flight.remove(chunk_id);
            return Err(format!("rpc_chunk {chunk_id} changed count"));
        }
        if assembly.parts[index].is_some() {
            self.in_flight.remove(chunk_id);
            return Err(format!("duplicate rpc_chunk index {index} for {chunk_id}"));
        }
        let next_total = assembly.total_bytes.saturating_add(decoded.len());
        if next_total > MAX_REASSEMBLED_BYTES {
            self.in_flight.remove(chunk_id);
            return Err(format!(
                "rpc_chunk {chunk_id} reassembled size {next_total} exceeds limit {MAX_REASSEMBLED_BYTES}"
            ));
        }
        assembly.total_bytes = next_total;
        assembly.parts[index] = Some(decoded);
        assembly.received += 1;

        if assembly.received < assembly.count {
            return Ok(None);
        }

        let finished = self.in_flight.remove(chunk_id).expect("present");
        let mut combined = Vec::with_capacity(finished.total_bytes);
        for part in finished.parts {
            combined.extend_from_slice(&part.ok_or_else(|| "missing rpc_chunk part".to_owned())?);
        }
        if let Some(expected) = finished.expected_bytes {
            if combined.len() != expected {
                return Err(format!(
                    "rpc_chunk {chunk_id} byteLength mismatch: got {}, expected {expected}",
                    combined.len()
                ));
            }
        }
        String::from_utf8(combined)
            .map(Some)
            .map_err(|e| format!("rpc_chunk {chunk_id} invalid UTF-8: {e}"))
    }
}

/// Minimal standard base64 decoder (avoids adding a new Cargo dependency).
pub fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    let bytes: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if !bytes.len().is_multiple_of(4) {
        return Err("invalid base64 length".to_owned());
    }
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    for chunk in bytes.chunks_exact(4) {
        let mut vals = [0u8; 4];
        let mut pad = 0usize;
        for (i, &b) in chunk.iter().enumerate() {
            if b == b'=' {
                if i < 2 {
                    return Err("invalid base64 padding".to_owned());
                }
                pad += 1;
                vals[i] = 0;
            } else {
                if pad > 0 {
                    return Err("invalid base64 data after padding".to_owned());
                }
                vals[i] = match b {
                    b'A'..=b'Z' => b - b'A',
                    b'a'..=b'z' => b - b'a' + 26,
                    b'0'..=b'9' => b - b'0' + 52,
                    b'+' => 62,
                    b'/' => 63,
                    _ => return Err(format!("invalid base64 byte {b}")),
                };
            }
        }
        let n = ((vals[0] as u32) << 18)
            | ((vals[1] as u32) << 12)
            | ((vals[2] as u32) << 6)
            | (vals[3] as u32);
        out.push(((n >> 16) & 0xff) as u8);
        if pad < 2 {
            out.push(((n >> 8) & 0xff) as u8);
        }
        if pad < 1 {
            out.push((n & 0xff) as u8);
        }
    }
    Ok(out)
}

/// Minimal standard base64 encoder with padding, the inverse of `decode_base64`.
pub fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reassembles_out_of_order_chunks() {
        let payload = r#"{"type":"response","id":"req-1","command":"get_available_models","success":true,"data":{"models":[]}}"#;
        let mid = payload.len() / 2;
        let p0 = encode_base64(&payload.as_bytes()[..mid]);
        let p1 = encode_base64(&payload.as_bytes()[mid..]);

        let mut reassembler = ChunkReassembler::new();
        let c1 = json!({
            "type": "rpc_chunk",
            "chunkId": "chunk-a",
            "index": 1,
            "count": 2,
            "byteLength": payload.len(),
            "data": p1,
        });
        assert_eq!(reassembler.push(c1.as_object().unwrap()).unwrap(), None);

        let c0 = json!({
            "type": "rpc_chunk",
            "chunkId": "chunk-a",
            "index": 0,
            "count": 2,
            "byteLength": payload.len(),
            "data": p0,
        });
        let assembled = reassembler
            .push(c0.as_object().unwrap())
            .unwrap()
            .expect("reassembled");
        assert_eq!(assembled, payload);
    }

    #[test]
    fn rejects_duplicate_index_and_oversized_byte_length() {
        let mut reassembler = ChunkReassembler::new();
        let oversized = json!({
            "type": "rpc_chunk",
            "chunkId": "big",
            "index": 0,
            "count": 1,
            "byteLength": MAX_REASSEMBLED_BYTES + 1,
            "data": encode_base64(b"{}"),
        });
        assert!(reassembler.push(oversized.as_object().unwrap()).is_err());

        let c0 = json!({
            "type": "rpc_chunk",
            "chunkId": "dup",
            "index": 0,
            "count": 2,
            "data": encode_base64(b"ab"),
        });
        assert_eq!(reassembler.push(c0.as_object().unwrap()).unwrap(), None);
        assert!(reassembler.push(c0.as_object().unwrap()).is_err());
    }

    #[test]
    fn rejects_byte_length_mismatch() {
        let mut reassembler = ChunkReassembler::new();
        let c0 = json!({
            "type": "rpc_chunk",
            "chunkId": "mismatch",
            "index": 0,
            "count": 1,
            "byteLength": 99,
            "data": encode_base64(b"{}"),
        });
        assert!(reassembler.push(c0.as_object().unwrap()).is_err());
    }

    #[test]
    fn classifies_dialog_and_plan_confirm() {
        let confirm = parse_extension_ui_request(
            json!({
                "type": "extension_ui_request",
                "id": "ui-1",
                "method": "confirm",
                "title": "Approve execution plan",
                "message": "1. Edit src/lib.rs"
            })
            .as_object()
            .unwrap(),
        )
        .unwrap();
        assert!(confirm.is_dialog());
        assert!(confirm.is_plan_confirm());

        let select = parse_extension_ui_request(
            json!({
                "type": "extension_ui_request",
                "id": "ui-2",
                "method": "select",
                "title": "Pick one"
            })
            .as_object()
            .unwrap(),
        )
        .unwrap();
        assert!(select.is_dialog());
        assert!(!select.is_plan_confirm());
    }

    #[test]
    fn encodes_the_rfc4648_vectors_and_round_trips() {
        for (plain, encoded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(encode_base64(plain.as_bytes()), encoded);
            assert_eq!(decode_base64(encoded).unwrap(), plain.as_bytes());
        }
        let all: Vec<u8> = (0..=255).collect();
        assert_eq!(decode_base64(&encode_base64(&all)).unwrap(), all);
    }
}
