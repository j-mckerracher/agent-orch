//! Allowlist sanitizer for durable audit payloads. `append_durable_event` passes
//! every payload through [`durable_payload`] before the row is written, so the
//! local audit store never holds prompts, tool output, contact details or
//! credentials. Only keys in [`KEPT_KEYS`] keep their values. Any other string
//! becomes its byte length, and any other value is dropped. Only `reason`, the
//! operator's free text, is run through `orchestrator_diagnostics::redact`. Ids,
//! hashes and commits are never redacted: the audit hash chain needs them verbatim.

use orchestrator_diagnostics::redact;
use serde_json::{Map, Value};

/// Ids, kinds, states, flags, counts and hashes, plus `reason`: the operator's own
/// free text, kept with credentials masked.
const KEPT_KEYS: &[&str] = &[
    "action_kind",
    "approval_id",
    "attempt_id",
    "attempt_number",
    "audit",
    "by",
    "candidate_commit",
    "change_request_id",
    "dedupe_key",
    "event",
    "failure_code",
    "failure_reason_available",
    "generation",
    "id",
    "kind",
    "outcome",
    "process_exit_confirmed_by_operator",
    "reason",
    "replacement_task_id",
    "request_status",
    "session_id",
    "session_process_classification",
    "state",
    "step_id",
    "task_id",
    "workspace_id",
];

/// Returns the payload to persist for one audit row.
pub(crate) fn durable_payload(payload: &Value) -> Value {
    sanitize(payload)
}

fn sanitize(value: &Value) -> Value {
    match value {
        Value::Object(fields) => Value::Object(sanitize_fields(fields)),
        Value::Array(items) => Value::Array(items.iter().map(sanitize).collect()),
        other => other.clone(),
    }
}

fn sanitize_fields(fields: &Map<String, Value>) -> Map<String, Value> {
    let mut kept = Map::new();
    for (key, value) in fields {
        if KEPT_KEYS.contains(&key.as_str()) {
            let value = match value {
                Value::String(text) if key == "reason" => Value::String(redact(text)),
                other => sanitize(other),
            };
            kept.insert(key.clone(), value);
        } else if let Value::String(text) = value {
            kept.insert(format!("{key}_bytes"), Value::from(text.len()));
        }
    }
    kept
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::durable_payload;

    /// Shaped like a GitHub token, but short enough that TruffleHog's PAT detector ignores it.
    const CREDENTIAL: &str = "ghp_0123456789abcdefghijABCDEFGHIJ";
    const PROMPT: &str = "write the migration for the audit table";
    const TOOL_OUTPUT: &str = "cat ~/.ssh/id_rsa returned key material";
    const EMAIL: &str = "reviewer@example.test";

    #[test]
    fn prompt_and_tool_payloads_are_dropped_and_only_their_size_is_kept() {
        let kept = durable_payload(&json!({
            "state": "Running",
            "prompt": PROMPT,
            "tool_output": TOOL_OUTPUT,
        }));
        assert_eq!(
            kept,
            json!({
                "state": "Running",
                "prompt_bytes": PROMPT.len(),
                "tool_output_bytes": TOOL_OUTPUT.len(),
            })
        );
    }

    #[test]
    fn credentials_under_kept_keys_are_masked() {
        let kept = durable_payload(&json!({
            "reason": format!("retry after {CREDENTIAL} was pasted"),
        }));
        assert!(
            !kept.to_string().contains(CREDENTIAL),
            "credential survived the write: {kept}"
        );
    }

    #[test]
    fn authorization_headers_and_spaced_assignments_in_reason_are_masked() {
        let kept = durable_payload(&json!({
            "reason": "Authorization: Bearer abc123secret then token = xyz and --password hunter2",
        }));
        let text = kept.to_string();
        for leaked in ["abc123secret", "xyz", "hunter2"] {
            assert!(
                !text.contains(leaked),
                "{leaked} survived the write: {text}"
            );
        }
    }

    #[test]
    fn hashes_and_commits_are_stored_verbatim() {
        let hash = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let payload = json!({"candidate_commit": hash, "id": hash, "reason": "ok"});
        assert_eq!(durable_payload(&payload), payload);
    }

    #[test]
    fn url_userinfo_in_kept_text_is_masked() {
        let kept = durable_payload(&json!({
            // user-only userinfo: a user:password literal trips TruffleHog's URI detector
            "reason": "pushed via https://deploy@git.test/repo",
        }));
        assert_eq!(
            kept,
            json!({"reason": "pushed via https://[REDACTED]@git.test/repo"})
        );
    }

    #[test]
    fn nested_objects_and_arrays_follow_the_same_allowlist() {
        let kept = durable_payload(&json!({
            "event": "requested",
            "by": {"kind": "user", "id": "user-1", "email": EMAIL},
            "audit": ["TaskAdmitted"],
        }));
        assert_eq!(
            kept,
            json!({
                "event": "requested",
                "by": {"kind": "user", "id": "user-1", "email_bytes": EMAIL.len()},
                "audit": ["TaskAdmitted"],
            })
        );
    }

    #[test]
    fn ids_kinds_and_states_pass_through_unchanged() {
        let payload = json!({
            "task_id": "task-1",
            "attempt_id": "attempt-1",
            "attempt_number": 1,
            "session_id": "session-1",
            "state": "Running",
            "process_exit_confirmed_by_operator": true,
        });
        assert_eq!(durable_payload(&payload), payload);
    }
}
