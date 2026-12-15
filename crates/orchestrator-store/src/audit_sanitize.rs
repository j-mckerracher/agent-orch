//! Allowlist sanitizer for durable audit payloads. `append_durable_event` passes
//! every payload through [`durable_payload`] before the row is written, so the
//! local audit store never holds prompts, tool output, contact details or
//! credentials. Only keys in [`KEPT_KEYS`] keep their values. Any other string
//! becomes its byte length, and any other value is dropped. Cloud PR repair receipts
//! also keep the bound repository and branch, replacing a credential-shaped name
//! with its digest. Only explicitly named text fields run through the redactor.

use orchestrator_diagnostics::redact;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::sqlite_cloud_pr_repairs::repair_audit_outcome;

/// Ids, kinds, states, flags, counts and hashes, plus the text in
/// [`REDACTED_TEXT_KEYS`], kept with credentials masked.
const KEPT_KEYS: &[&str] = &[
    "action_kind",
    "actor_kind",
    "allowlist_entry",
    "approval_id",
    "attempt_id",
    "attempt_number",
    "audit",
    "base_commit",
    "by",
    "candidate_commit",
    "cause",
    "change_request_id",
    "command_summary",
    "dedupe_key",
    "duration_ms",
    "event",
    "execution_target",
    "failure_code",
    "failure_reason_available",
    "generation",
    "guard",
    "id",
    "kind",
    "kinds",
    "new_value",
    "outcome",
    "policy_digest",
    "pr_number",
    "previous_value",
    "process_exit_confirmed_by_operator",
    "reason",
    "refusal",
    "replacement_task_id",
    "request_status",
    "request_uuid",
    "run_id",
    "scope_id",
    "scope_kind",
    "session_id",
    "session_process_classification",
    "setting",
    "state",
    "step_id",
    "subject_id",
    "subject_kind",
    "success",
    "task_id",
    "tool_id",
    "tool_name",
    "until_date",
    "workspace_id",
];

/// Kept text fields run through `redact`: the operator's `reason`, and the adapter's tool name
/// and command summary.
const REDACTED_TEXT_KEYS: &[&str] = &["command_summary", "reason", "tool_name"];

/// Returns the payload to persist for one audit row.
pub(crate) fn durable_payload(payload: &Value) -> Value {
    sanitize(payload)
}

pub(crate) fn durable_event_payload(kind: &str, payload: &Value) -> Value {
    match payload {
        Value::Object(fields) => Value::Object(sanitize_fields(
            fields,
            repair_audit_outcome(kind).is_some(),
        )),
        other => sanitize(other),
    }
}

fn sanitize(value: &Value) -> Value {
    match value {
        Value::Object(fields) => Value::Object(sanitize_fields(fields, false)),
        Value::Array(items) => Value::Array(items.iter().map(sanitize).collect()),
        other => other.clone(),
    }
}

fn sanitize_fields(fields: &Map<String, Value>, repair_delivery: bool) -> Map<String, Value> {
    let mut kept = Map::new();
    for (key, value) in fields {
        if repair_delivery && key == "repair_task_id" {
            if let Some(id) = value.as_str() {
                kept.insert(key.clone(), Value::String(id.to_owned()));
            }
        } else if repair_delivery && matches!(key.as_str(), "repository" | "target_ref") {
            if let Some(text) = value.as_str() {
                if redact(text) == text {
                    kept.insert(key.clone(), value.clone());
                } else {
                    // Keep the exact identity bound without storing a credential-bearing name.
                    kept.insert(
                        format!("{key}_digest"),
                        Value::String(format!("sha256:{:x}", Sha256::digest(text.as_bytes()))),
                    );
                }
            }
        } else if KEPT_KEYS.contains(&key.as_str()) {
            let value = match value {
                Value::String(text) if REDACTED_TEXT_KEYS.contains(&key.as_str()) => {
                    Value::String(redact(text))
                }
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
    use sha2::{Digest, Sha256};

    use super::{durable_event_payload, durable_payload};

    /// Shaped like a GitHub token, but short enough that TruffleHog's PAT detector ignores it.
    const CREDENTIAL: &str = "ghp_0123456789abcdefghijABCDEFGHIJ";
    const PROMPT: &str = "write the migration for the audit table";
    const TOOL_OUTPUT: &str = "cat ~/.ssh/id_rsa returned key material";
    const EMAIL: &str = "reviewer@example.test";

    #[test]
    fn repair_receipt_binds_a_sensitive_ref_without_storing_its_text() {
        let target = format!("refs/heads/feat/{CREDENTIAL}");
        let payload = json!({
            "target_ref": target,
            "repository": "acme/widgets",
            "feedback": "private review text",
        });

        let receipt = durable_event_payload("delivery.cloud_pr_repair_claimed", &payload);
        assert!(receipt.get("target_ref").is_none());
        assert_eq!(
            receipt["target_ref_digest"],
            format!("sha256:{:x}", Sha256::digest(target.as_bytes()))
        );
        assert_eq!(receipt["repository"], "acme/widgets");
        assert!(receipt.get("feedback").is_none());
        assert!(
            durable_event_payload("task.created", &payload)
                .get("repository")
                .is_none()
        );
    }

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
    fn approval_actor_and_authority_keys_are_stored_verbatim() {
        let digest = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let payload = json!({
            "actor_kind": "approved",
            "allowlist_entry": "approved:reviewer-1",
            "policy_digest": digest,
        });
        assert_eq!(durable_payload(&payload), payload);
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
            "pr_number": 42,
            "attempt_id": "attempt-1",
            "attempt_number": 1,
            "session_id": "session-1",
            "state": "Running",
            "process_exit_confirmed_by_operator": true,
        });
        assert_eq!(durable_payload(&payload), payload);
    }

    #[test]
    fn tool_call_payload_keeps_ids_flags_and_counts_and_masks_its_text() {
        let kept = durable_payload(&json!({
            "tool_id": "toolu_1",
            "tool_name": format!("shell {CREDENTIAL}"),
            "command_summary": format!("curl -H 'Authorization: Bearer {CREDENTIAL}' example.test"),
            "success": false,
            "duration_ms": 42,
            "output": TOOL_OUTPUT,
        }));
        assert_eq!(kept["tool_id"], "toolu_1");
        assert_eq!(kept["success"], false);
        assert_eq!(kept["duration_ms"], 42);
        assert_eq!(kept["output_bytes"], TOOL_OUTPUT.len());
        let text = kept.to_string();
        assert!(
            !text.contains(CREDENTIAL),
            "credential survived the write: {text}"
        );
        assert!(
            !text.contains(TOOL_OUTPUT),
            "tool output survived the write: {text}"
        );
    }

    #[test]
    fn posture_and_hold_fields_keep_their_values_and_drop_what_they_do_not_name() {
        let kept = durable_payload(&json!({
            "setting": "unattended_pr_tasks",
            "previous_value": true,
            "new_value": false,
            "until_date": "2026-12-10",
            "scope_kind": "project",
            "scope_id": "project-1",
            "kinds": ["task.propose"],
            "checks": [["cargo", "check"]],
        }));
        assert_eq!(kept["setting"], "unattended_pr_tasks");
        assert_eq!(kept["previous_value"], true);
        assert_eq!(kept["new_value"], false);
        assert_eq!(kept["until_date"], "2026-12-10");
        assert_eq!(kept["scope_kind"], "project");
        assert_eq!(kept["scope_id"], "project-1");
        assert_eq!(kept["kinds"], json!(["task.propose"]));
        assert!(kept.get("checks").is_none(), "{kept}");

        let cleared = durable_payload(&json!({"new_value": null}));
        assert!(
            cleared
                .get("new_value")
                .is_some_and(|value| value.is_null()),
            "{cleared}"
        );
    }

    #[test]
    fn placement_audit_fields_are_kept_verbatim() {
        let base = "0123456789abcdef0123456789abcdef01234567";
        let kept = durable_payload(&json!({
            "execution_target": "local",
            "base_commit": base,
            "cause": "refused",
            "refusal": "origin_repository",
        }));
        assert_eq!(kept["base_commit"], base);
        assert_eq!(kept["cause"], "refused");
        assert_eq!(kept["refusal"], "origin_repository");
    }
}
