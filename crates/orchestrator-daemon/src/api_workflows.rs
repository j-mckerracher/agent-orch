//! Workflows API (DPES-940):
//! - `workflows.jira.projects`, `workflows.jira.project_metadata`,
//!   `workflows.jira.code_context`, `workflows.jira.publish`
//! - `workflows.capture_lessons.run`
//! - `workflows.lessons_audit.start`, `workflows.lessons_audit.pending`,
//!   `workflows.lessons_audit.apply`
//!
//! All eight methods are user-only (`Capability::Workflows` + `USER_ONLY_METHODS`).

use std::collections::HashMap;
use std::path::Path;

use orchestrator_agents::modes::ModeRequest;
use orchestrator_core::memory::{
    check_entry, is_stale, MemoryKind, MemoryScope, LEARNING_STALE_AFTER_DAYS,
};
use orchestrator_core::permission::PermissionLevel;
use orchestrator_core::workstream::WorkstreamState;
use orchestrator_store::{
    ConversationTarget, LessonAuditBatchRecord, MemoryCasOutcome, MemoryWriteOutcome, MemoryWriter,
};

use crate::github_context::{GitHubContextCli, GitHubContextError};
use crate::jira_cli::{validate_project_key, CreateJiraItemRequest, JiraCliError, TwgJiraCli};

use super::conversations::map_conversation_error;
use super::workstreams::map_workstream_error;
use super::*;

const DAY_MS: u64 = 86_400_000;
const DEFAULT_CAPTURE_LOOKBACK_MS: u64 = 7 * DAY_MS;
/// Cap each audit batch so persisted JSON and IPC responses stay well under the 1 MiB frame limit.
const MAX_AUDIT_BATCH_ITEMS: usize = 200;
const MAX_AUDIT_BATCH_BYTES: usize = 512 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyParams {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JiraProjectMetadataParams {
    project_key: String,
    #[serde(default)]
    issue_type: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JiraCodeContextParams {
    repo: String,
    #[serde(default)]
    paths: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum JiraReadiness {
    ImplementationReady,
    BlockedPendingClarification,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct JiraPublishItemParam {
    issue_type: String,
    summary: String,
    description: String,
    #[serde(default)]
    parent_key: Option<String>,
    #[serde(default)]
    priority: Option<String>,
    #[serde(default)]
    labels: Vec<String>,
    readiness: JiraReadiness,
    #[serde(default)]
    open_questions: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct JiraPublishParams {
    idempotency_key: String,
    project_key: String,
    #[serde(default)]
    site: Option<String>,
    items: Vec<JiraPublishItemParam>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct JiraPublishResultItem {
    index: usize,
    summary: String,
    status: &'static str,
    key: Option<String>,
    url: Option<String>,
    error: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct IdempotentOnlyParams {
    idempotency_key: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct SweptScopeWire {
    scope: String,
    label: String,
    since_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct SkippedScopeWire {
    scope: String,
    label: String,
    reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct LessonAuditItemWire {
    pub scope: String,
    pub scope_label: String,
    pub key: String,
    pub text: String,
    pub confirmed_at_ms: u64,
    pub stale: bool,
    pub finding: String,
    pub has_evidence: bool,
    pub evidence: String,
    pub recommended_decision: String,
    pub proposed_text: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct LessonAuditBatchWire {
    pub id: String,
    pub state: String,
    pub created_at_ms: u64,
    pub applied_at_ms: Option<u64>,
    pub items: Vec<LessonAuditItemWire>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum LessonAuditDecisionKind {
    Keep,
    Verify,
    Replace,
    Archive,
}

impl LessonAuditDecisionKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Keep => "keep",
            Self::Verify => "verify",
            Self::Replace => "replace",
            Self::Archive => "archive",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct LessonAuditDecisionParam {
    scope: String,
    key: String,
    decision: LessonAuditDecisionKind,
    #[serde(default)]
    replacement_text: Option<String>,
    expected_confirmed_at_ms: u64,
    expected_text: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct LessonAuditApplyParams {
    idempotency_key: String,
    batch_id: String,
    decisions: Vec<LessonAuditDecisionParam>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct LessonAuditApplyResultWire {
    scope: String,
    key: String,
    decision: String,
    status: &'static str,
    reason: Option<String>,
}

fn parse_empty(params: Value) -> Result<(), RpcError> {
    if params.is_null() {
        return Ok(());
    }
    let _: EmptyParams = parse_params(params)?;
    Ok(())
}

fn map_jira_error(err: JiraCliError) -> RpcError {
    match err {
        JiraCliError::InvalidInput(msg) => RpcError::InvalidParamsDetail(msg.to_owned()),
        other => RpcError::InvalidParamsDetail(other.message()),
    }
}

fn map_github_context_error(err: GitHubContextError) -> RpcError {
    match err {
        GitHubContextError::InvalidInput(msg) => RpcError::InvalidParamsDetail(msg.to_owned()),
        other => RpcError::InvalidParamsDetail(other.message()),
    }
}

pub(super) fn format_publish_description(
    description: &str,
    readiness: JiraReadiness,
    open_questions: &[String],
) -> String {
    let base = description.trim();
    if readiness != JiraReadiness::BlockedPendingClarification {
        return base.to_owned();
    }
    let questions: Vec<&str> = open_questions
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .collect();
    let has_readiness = base.contains("**Readiness:** Blocked pending clarification");
    let mut out = String::new();
    if !has_readiness {
        out.push_str("**Readiness:** Blocked pending clarification\n\n");
    }
    if !base.is_empty() {
        out.push_str(base);
    }
    let existing_numbered = numbered_open_questions(base);
    let missing_questions: Vec<&str> = questions
        .iter()
        .copied()
        .filter(|q| !existing_numbered.iter().any(|existing| existing == q))
        .collect();
    if !missing_questions.is_empty() {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        if base.contains("## Open Questions") {
            out.push_str("## Approved Open Questions\n");
        } else {
            out.push_str("## Open Questions\n");
        }
        for (idx, q) in missing_questions.iter().enumerate() {
            out.push_str(&format!("{}. {}\n", idx + 1, q));
        }
    }
    out.trim_end().to_owned()
}

/// Extracts trimmed items from numbered list lines inside `## Open Questions` or
/// `## Approved Open Questions` sections so prose mentions do not bypass the required list.
fn numbered_open_questions(description: &str) -> Vec<&str> {
    let mut in_section = false;
    let mut found = Vec::new();
    for raw_line in description.lines() {
        let line = raw_line.trim();
        if let Some(heading) = line.strip_prefix("## ") {
            let name = heading.trim();
            in_section = name.eq_ignore_ascii_case("Open Questions")
                || name.eq_ignore_ascii_case("Approved Open Questions");
            continue;
        }
        if !in_section {
            continue;
        }
        let digits_len = line.bytes().take_while(u8::is_ascii_digit).count();
        if digits_len > 0 {
            let rest = &line[digits_len..];
            if let Some(item) = rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") ")) {
                let trimmed = item.trim();
                if !trimmed.is_empty() {
                    found.push(trimmed);
                }
            }
        }
    }
    found
}

fn build_scope_capture_prompt(scope: &str, label: &str, since_ms: u64) -> String {
    let bounded_label: String = label.chars().take(120).collect();
    format!(
        "Workflow: Capture lessons (incremental scope sweep).\n\n\
         Review the recent conversations and task outcomes in this scope since `since_ms={since_ms}`.\n\
         Scope: {bounded_label} (`{scope}`).\n\n\
         Save only verified, reusable operational lessons directly to this scope's `learnings` \
         document via `memory.set`.\n\n\
         Rules:\n\
         - Do NOT modify user preferences (`shared` or `local`).\n\
         - Do NOT archive or remove existing lessons.\n\
         - Do NOT publish or modify Jira items.\n\
         - Only record evidence-backed operational lessons that would prevent a repeated mistake."
    )
}

fn batch_record_to_wire(record: LessonAuditBatchRecord) -> Result<LessonAuditBatchWire, RpcError> {
    let items: Vec<LessonAuditItemWire> =
        serde_json::from_str(&record.items_json).map_err(|_| RpcError::Internal)?;
    Ok(LessonAuditBatchWire {
        id: record.id,
        state: record.state,
        created_at_ms: record.created_at_ms,
        applied_at_ms: record.applied_at_ms,
        items,
    })
}

impl DaemonApi {
    pub(super) fn workflows_jira_projects(&self, params: Value) -> Result<Value, RpcError> {
        parse_empty(params)?;
        let cli = TwgJiraCli::from_env();
        let response = cli.list_projects().map_err(map_jira_error)?;
        serde_json::to_value(response).map_err(|_| RpcError::Internal)
    }

    pub(super) fn workflows_jira_project_metadata(&self, params: Value) -> Result<Value, RpcError> {
        let request: JiraProjectMetadataParams = parse_params(params)?;
        let cli = TwgJiraCli::from_env();
        let metadata = cli
            .project_metadata(request.project_key.trim(), request.issue_type.as_deref())
            .map_err(map_jira_error)?;
        serde_json::to_value(metadata).map_err(|_| RpcError::Internal)
    }

    pub(super) fn workflows_jira_code_context(&self, params: Value) -> Result<Value, RpcError> {
        let request: JiraCodeContextParams = parse_params(params)?;
        let cli = GitHubContextCli::from_env();
        let context = cli
            .fetch_context(&request.repo, &request.paths)
            .map_err(map_github_context_error)?;
        serde_json::to_value(context).map_err(|_| RpcError::Internal)
    }

    pub(super) fn workflows_jira_publish(&self, params: Value) -> Result<Value, RpcError> {
        let request: JiraPublishParams = parse_params(params)?;
        let project_key = request.project_key.trim();
        validate_project_key(project_key).map_err(map_jira_error)?;
        if request.items.is_empty() {
            return Err(RpcError::InvalidParamsDetail(
                "At least one Jira work item is required to publish.".to_owned(),
            ));
        }
        for (idx, item) in request.items.iter().enumerate() {
            if item.issue_type.trim().is_empty() {
                return Err(RpcError::InvalidParamsDetail(format!(
                    "Item {} is missing an issue_type.",
                    idx + 1
                )));
            }
            if item.summary.trim().is_empty() {
                return Err(RpcError::InvalidParamsDetail(format!(
                    "Item {} is missing a summary.",
                    idx + 1
                )));
            }
            let has_question = item.open_questions.iter().any(|q| !q.trim().is_empty());
            if item.readiness == JiraReadiness::BlockedPendingClarification && !has_question {
                return Err(RpcError::InvalidParamsDetail(format!(
                    "Item {} is marked Blocked pending clarification and requires at least one open question.",
                    idx + 1
                )));
            }
            if item.readiness == JiraReadiness::ImplementationReady && has_question {
                return Err(RpcError::InvalidParamsDetail(format!(
                    "Item {} has unanswered open questions and must be marked Blocked pending clarification.",
                    idx + 1
                )));
            }
        }

        let key = request.idempotency_key.clone();
        idempotency::run_released(
            &self.store,
            &self.idempotency_gate,
            "workflows.jira.publish",
            &key,
            &request,
            || Ok(()),
            || {
                let cli = TwgJiraCli::from_env();
                let mut resolved_site = request
                    .site
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or_default()
                    .to_owned();
                let mut results = Vec::with_capacity(request.items.len());
                let mut cli_missing = false;

                for (index, item) in request.items.iter().enumerate() {
                    if cli_missing {
                        results.push(JiraPublishResultItem {
                            index,
                            summary: item.summary.trim().to_owned(),
                            status: "not_attempted",
                            key: None,
                            url: None,
                            error: Some("Skipped because twg CLI is unavailable.".to_owned()),
                        });
                        continue;
                    }
                    let creation_marker = format!(
                        "mcao-ref:{}",
                        idempotency::stable_id(
                            "jira-publish-item",
                            &format!("{}:{index}", request.idempotency_key)
                        )
                    );
                    let base_description = format_publish_description(
                        &item.description,
                        item.readiness,
                        &item.open_questions,
                    );
                    let description = if base_description.is_empty() {
                        creation_marker.clone()
                    } else {
                        format!("{base_description}\n\n---\n{creation_marker}")
                    };
                    let create_req = CreateJiraItemRequest {
                        site: request.site.as_deref(),
                        project_key: request.project_key.trim(),
                        issue_type: item.issue_type.trim(),
                        summary: item.summary.trim(),
                        description: &description,
                        creation_marker: &creation_marker,
                        parent_key: item.parent_key.as_deref(),
                        priority: item.priority.as_deref(),
                        labels: &item.labels,
                    };
                    match cli.create_item(&create_req) {
                        Ok(created) => {
                            if resolved_site.is_empty() && !created.site.is_empty() {
                                resolved_site = created.site;
                            }
                            let url = if created.url.is_empty() {
                                None
                            } else {
                                Some(created.url)
                            };
                            results.push(JiraPublishResultItem {
                                index,
                                summary: item.summary.trim().to_owned(),
                                status: "created",
                                key: Some(created.key),
                                url,
                                error: None,
                            });
                        }
                        Err(JiraCliError::Timeout) => {
                            results.push(JiraPublishResultItem {
                                index,
                                summary: item.summary.trim().to_owned(),
                                status: "uncertain",
                                key: None,
                                url: None,
                                error: Some(
                                    "Jira creation timed out and could not be confirmed; check Jira before retrying."
                                        .to_owned(),
                                ),
                            });
                        }
                        Err(err) => {
                            if matches!(err, JiraCliError::NotAvailable) {
                                cli_missing = true;
                            }
                            results.push(JiraPublishResultItem {
                                index,
                                summary: item.summary.trim().to_owned(),
                                status: "failed",
                                key: None,
                                url: None,
                                error: Some(err.message()),
                            });
                        }
                    }
                }

                Ok(json!({
                    "site": resolved_site,
                    "project_key": request.project_key.trim(),
                    "results": results,
                }))
            },
        )
    }

    pub(super) fn workflows_capture_lessons_run(&self, params: Value) -> Result<Value, RpcError> {
        let request: IdempotentOnlyParams = parse_params(params)?;
        let key = request.idempotency_key.clone();
        idempotency::run_released(
            &self.store,
            &self.idempotency_gate,
            "workflows.capture_lessons.run",
            &key,
            &request,
            || Ok(()),
            || {
                let now_ms = crate::executor::unix_now_ms();
                // Promote completed prior sweeps and drop failed/cancelled ones without
                // advancing `last_swept_at_ms`.
                let checkpoints: HashMap<String, orchestrator_store::LessonCheckpoint> = self
                    .store
                    .reconcile_lesson_checkpoints()
                    .map_err(map_store_error)?
                    .into_iter()
                    .map(|c| (c.scope.clone(), c))
                    .collect();

                let mut candidates: Vec<(String, String, ConversationTarget)> = vec![(
                    "global".to_owned(),
                    "Global".to_owned(),
                    ConversationTarget::Global,
                )];
                let workstreams = self
                    .store
                    .list_workstreams(None)
                    .map_err(map_workstream_error)?;
                for ws in workstreams {
                    if ws.state != WorkstreamState::Archived {
                        candidates.push((
                            format!("workstream:{}", ws.id),
                            ws.title,
                            ConversationTarget::Workstream(ws.id),
                        ));
                    }
                }

                let mut swept_scopes = Vec::new();
                let mut skipped_scopes = Vec::new();
                let mut primary_turn_id: Option<String> = None;

                for (scope, label, target) in candidates {
                    if let Some(existing) = checkpoints.get(&scope) {
                        if existing.pending_turn_id.is_some() {
                            skipped_scopes.push(SkippedScopeWire {
                                scope,
                                label,
                                reason: "A lesson capture sweep is already running for this scope."
                                    .to_owned(),
                            });
                            continue;
                        }
                    }

                    let since_ms = checkpoints
                        .get(&scope)
                        .map(|c| c.last_swept_at_ms)
                        .unwrap_or_else(|| now_ms.saturating_sub(DEFAULT_CAPTURE_LOOKBACK_MS));
                    let has_activity = self
                        .store
                        .scope_has_activity_since(&scope, since_ms)
                        .map_err(map_store_error)?;
                    if !has_activity {
                        skipped_scopes.push(SkippedScopeWire {
                            scope,
                            label,
                            reason: "No recent activity since last sweep.".to_owned(),
                        });
                        continue;
                    }

                    // Run each scope's capture turn in its own conversation so `memory.set`
                    // writes to that scope's `learnings` and every prompt stays well under 8 KiB.
                    let prompt = build_scope_capture_prompt(&scope, &label, since_ms);
                    let turn_id = idempotency::stable_id(
                        "workflow-capture-lessons",
                        &format!("{}:{scope}", request.idempotency_key),
                    );
                    // Atomically claim the scope before launching so two concurrent sweeps with
                    // different idempotency keys cannot both start turns for the same scope.
                    let claimed = self
                        .store
                        .claim_pending_lesson_sweep(&scope, since_ms, now_ms, &turn_id)
                        .map_err(map_store_error)?;
                    if !claimed {
                        skipped_scopes.push(SkippedScopeWire {
                            scope,
                            label,
                            reason: "A lesson capture sweep is already running for this scope."
                                .to_owned(),
                        });
                        continue;
                    }

                    let started = (|| -> Result<String, RpcError> {
                        let choice = self
                            .conversations
                            .turn_choice(&target, None)
                            .map_err(map_conversation_error)?;
                        self.conversations.prepare(choice.as_ref())?;
                        self.conversations.require_target(&target)?;
                        let begun = self
                            .conversations
                            .start(
                                &target,
                                &turn_id,
                                &prompt,
                                choice.as_ref(),
                                ModeRequest::Legacy(PermissionLevel::Restricted),
                                true,
                                Vec::new(),
                                Vec::new(),
                            )
                            .map_err(map_conversation_error)?;
                        Ok(begun.turn.id)
                    })();

                    match started {
                        Ok(started_turn_id) => {
                            if primary_turn_id.is_none() || scope == "global" {
                                primary_turn_id = Some(started_turn_id.clone());
                            }
                            self.store
                                .finalize_pending_lesson_sweep(&scope, &turn_id, &started_turn_id)
                                .map_err(map_store_error)?;
                            swept_scopes.push(SweptScopeWire {
                                scope,
                                label,
                                since_ms,
                            });
                        }
                        Err(_) => {
                            let _ = self.store.release_pending_lesson_sweep(&scope, &turn_id);
                            skipped_scopes.push(SkippedScopeWire {
                                scope,
                                label,
                                reason: "Scope orchestrator is currently unavailable or busy; checkpoint left unchanged."
                                    .to_owned(),
                            });
                        }
                    }
                }

                Ok(json!({
                    "turn_id": primary_turn_id,
                    "swept_scopes": swept_scopes,
                    "skipped_scopes": skipped_scopes,
                }))
            },
        )
    }

    pub(super) fn workflows_lessons_audit_start(&self, params: Value) -> Result<Value, RpcError> {
        let request: IdempotentOnlyParams = parse_params(params)?;
        let key = request.idempotency_key.clone();
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "workflows.lessons_audit.start",
            &key,
            &request,
            || {
                let now_ms = crate::executor::unix_now_ms();
                let learnings = self
                    .store
                    .list_all_learnings(MAX_AUDIT_BATCH_ITEMS)
                    .map_err(map_store_error)?;
                let workstream_labels: HashMap<String, String> = self
                    .store
                    .list_workstreams(None)
                    .map_err(map_workstream_error)?
                    .into_iter()
                    .map(|ws| (format!("workstream:{}", ws.id), ws.title))
                    .collect();
                let project_labels: HashMap<String, String> = self
                    .store
                    .list_projects()
                    .map_err(map_store_error)?
                    .into_iter()
                    .map(|project| {
                        let label = Path::new(&project.root_path)
                            .file_name()
                            .and_then(|n| n.to_str())
                            .filter(|n| !n.is_empty())
                            .unwrap_or(&project.id)
                            .to_owned();
                        (format!("project:{}", project.id), label)
                    })
                    .collect();

                let mut items = Vec::with_capacity(learnings.len());
                let mut serialized_bytes: usize = 2; // "[]"
                for (scope, entry) in learnings {
                    let scope_label = if scope == "global" {
                        "Global".to_owned()
                    } else if let Some(label) = workstream_labels.get(&scope) {
                        label.clone()
                    } else if let Some(label) = project_labels.get(&scope) {
                        label.clone()
                    } else {
                        scope.clone()
                    };
                    let stale = is_stale(MemoryKind::Learning, entry.confirmed_at_ms, now_ms);
                    let age_days = now_ms.saturating_sub(entry.confirmed_at_ms) / DAY_MS;
                    // Confirmation age prioritizes which lessons need attention, not proof that
                    // a lesson still matches current code or task history.
                    let evidence = if stale {
                        format!(
                            "Last confirmed {age_days} days ago (stale after {LEARNING_STALE_AFTER_DAYS} days); automated verification against current code and task history has not run."
                        )
                    } else {
                        format!(
                            "Last confirmed {age_days} days ago; automated verification against current code and task history has not run."
                        )
                    };
                    let (finding, has_evidence) = ("unverified".to_owned(), false);
                    let item = LessonAuditItemWire {
                        scope,
                        scope_label,
                        key: entry.key,
                        text: entry.text,
                        confirmed_at_ms: entry.confirmed_at_ms,
                        stale,
                        finding,
                        has_evidence,
                        evidence,
                        recommended_decision: "keep".to_owned(),
                        proposed_text: None,
                    };
                    let item_bytes = serde_json::to_string(&item)
                        .map_err(|_| RpcError::Internal)?
                        .len()
                        + 1;
                    if !items.is_empty() && serialized_bytes + item_bytes > MAX_AUDIT_BATCH_BYTES {
                        break;
                    }
                    serialized_bytes += item_bytes;
                    items.push(item);
                }

                let batch_id =
                    idempotency::stable_id("lesson-audit-batch", &request.idempotency_key);
                let items_json =
                    serde_json::to_string(&items).map_err(|_| RpcError::Internal)?;
                let record = self
                    .store
                    .create_lesson_audit_batch(&batch_id, now_ms, &items_json)
                    .map_err(map_store_error)?;
                let wire = batch_record_to_wire(record)?;
                serde_json::to_value(wire).map_err(|_| RpcError::Internal)
            },
        )
    }

    pub(super) fn workflows_lessons_audit_pending(&self, params: Value) -> Result<Value, RpcError> {
        parse_empty(params)?;
        let pending = self
            .store
            .pending_lesson_audit_batch()
            .map_err(map_store_error)?;
        let batch = match pending {
            Some(record) => Some(batch_record_to_wire(record)?),
            None => None,
        };
        Ok(json!({ "batch": batch }))
    }

    pub(super) fn workflows_lessons_audit_apply(&self, params: Value) -> Result<Value, RpcError> {
        let request: LessonAuditApplyParams = parse_params(params)?;
        if request.batch_id.trim().is_empty() {
            return Err(RpcError::InvalidParamsDetail(
                "batch_id is required.".to_owned(),
            ));
        }
        let key = request.idempotency_key.clone();
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "workflows.lessons_audit.apply",
            &key,
            &request,
            || {
                let pending = self
                    .store
                    .pending_lesson_audit_batch()
                    .map_err(map_store_error)?;
                let Some(batch) = pending else {
                    return Err(RpcError::Conflict);
                };
                if batch.id != request.batch_id || batch.state != "pending" {
                    return Err(RpcError::Conflict);
                }

                let saved_items: Vec<LessonAuditItemWire> =
                    serde_json::from_str(&batch.items_json).map_err(|_| RpcError::Internal)?;
                let saved_by_key: HashMap<(String, String), LessonAuditItemWire> = saved_items
                    .into_iter()
                    .map(|item| ((item.scope.clone(), item.key.clone()), item))
                    .collect();

                let mut seen = std::collections::HashSet::with_capacity(request.decisions.len());
                for decision in &request.decisions {
                    let lookup = (decision.scope.clone(), decision.key.clone());
                    if !seen.insert(lookup.clone()) {
                        return Err(RpcError::InvalidParamsDetail(format!(
                            "Duplicate audit decision for {} / {}.",
                            decision.scope, decision.key
                        )));
                    }
                    let Some(snapshot) = saved_by_key.get(&lookup) else {
                        return Err(RpcError::InvalidParamsDetail(format!(
                            "Lesson {} / {} is not part of audit batch {}.",
                            decision.scope, decision.key, batch.id
                        )));
                    };
                    if decision.expected_text != snapshot.text
                        || decision.expected_confirmed_at_ms != snapshot.confirmed_at_ms
                    {
                        return Err(RpcError::InvalidParamsDetail(format!(
                            "Decision expectations for {} / {} do not match the saved audit snapshot.",
                            decision.scope, decision.key
                        )));
                    }
                    if matches!(decision.decision, LessonAuditDecisionKind::Verify)
                        && !snapshot.has_evidence
                    {
                        return Err(RpcError::InvalidParamsDetail(format!(
                            "Mark verified requires current verification evidence for {} / {}.",
                            decision.scope, decision.key
                        )));
                    }
                }
                if seen.len() != saved_by_key.len() {
                    return Err(RpcError::InvalidParamsDetail(format!(
                        "Audit batch {} requires a decision for all {} saved lessons (received {}).",
                        batch.id,
                        saved_by_key.len(),
                        seen.len()
                    )));
                }

                let now_ms = crate::executor::unix_now_ms();
                let mut results = Vec::with_capacity(request.decisions.len());

                for decision in &request.decisions {
                    let decision_name = decision.decision.as_str().to_owned();
                    let snapshot = &saved_by_key[&(decision.scope.clone(), decision.key.clone())];
                    let Some(scope) = MemoryScope::parse(&decision.scope) else {
                        results.push(LessonAuditApplyResultWire {
                            scope: decision.scope.clone(),
                            key: decision.key.clone(),
                            decision: decision_name,
                            status: "error",
                            reason: Some("Invalid memory scope.".to_owned()),
                        });
                        continue;
                    };

                    match decision.decision {
                        LessonAuditDecisionKind::Keep => {
                            let entries = self
                                .store
                                .memory_entries(MemoryKind::Learning, &scope)
                                .map_err(map_store_error)?;
                            match entries.into_iter().find(|entry| entry.key == decision.key) {
                                None => results.push(LessonAuditApplyResultWire {
                                    scope: decision.scope.clone(),
                                    key: decision.key.clone(),
                                    decision: decision_name,
                                    status: "skipped_changed",
                                    reason: Some(
                                        "This lesson was removed after the audit started."
                                            .to_owned(),
                                    ),
                                }),
                                Some(live)
                                    if live.confirmed_at_ms != snapshot.confirmed_at_ms
                                        || live.text != snapshot.text =>
                                {
                                    results.push(LessonAuditApplyResultWire {
                                        scope: decision.scope.clone(),
                                        key: decision.key.clone(),
                                        decision: decision_name,
                                        status: "skipped_changed",
                                        reason: Some(
                                            "This lesson changed after the audit started."
                                                .to_owned(),
                                        ),
                                    });
                                }
                                Some(_) => results.push(LessonAuditApplyResultWire {
                                    scope: decision.scope.clone(),
                                    key: decision.key.clone(),
                                    decision: decision_name,
                                    status: "kept",
                                    reason: None,
                                }),
                            }
                        }
                        LessonAuditDecisionKind::Verify => {
                            match self
                                .store
                                .set_memory_entry_if_unchanged(
                                    MemoryKind::Learning,
                                    &scope,
                                    &decision.key,
                                    snapshot.confirmed_at_ms,
                                    &snapshot.text,
                                    &snapshot.text,
                                    MemoryWriter::User,
                                    now_ms,
                                )
                                .map_err(map_store_error)?
                            {
                                MemoryCasOutcome::NotFound => {
                                    results.push(LessonAuditApplyResultWire {
                                        scope: decision.scope.clone(),
                                        key: decision.key.clone(),
                                        decision: decision_name,
                                        status: "skipped_changed",
                                        reason: Some(
                                            "This lesson was removed after the audit started."
                                                .to_owned(),
                                        ),
                                    });
                                }
                                MemoryCasOutcome::Changed => {
                                    results.push(LessonAuditApplyResultWire {
                                        scope: decision.scope.clone(),
                                        key: decision.key.clone(),
                                        decision: decision_name,
                                        status: "skipped_changed",
                                        reason: Some(
                                            "This lesson changed after the audit started."
                                                .to_owned(),
                                        ),
                                    });
                                }
                                MemoryCasOutcome::Written(MemoryWriteOutcome::OverBudget(over)) => {
                                    results.push(LessonAuditApplyResultWire {
                                        scope: decision.scope.clone(),
                                        key: decision.key.clone(),
                                        decision: decision_name,
                                        status: "over_budget",
                                        reason: Some(format!(
                                            "Learnings budget exceeded ({}/{} bytes).",
                                            over.bytes, over.budget
                                        )),
                                    });
                                }
                                MemoryCasOutcome::Written(_) | MemoryCasOutcome::Removed => {
                                    results.push(LessonAuditApplyResultWire {
                                        scope: decision.scope.clone(),
                                        key: decision.key.clone(),
                                        decision: decision_name,
                                        status: "verified",
                                        reason: None,
                                    });
                                }
                            }
                        }
                        LessonAuditDecisionKind::Replace => {
                            let replacement = decision
                                .replacement_text
                                .as_deref()
                                .map(str::trim)
                                .unwrap_or_default();
                            if let Err(refusal) = check_entry(&decision.key, replacement) {
                                results.push(LessonAuditApplyResultWire {
                                    scope: decision.scope.clone(),
                                    key: decision.key.clone(),
                                    decision: decision_name,
                                    status: "error",
                                    reason: Some(format!(
                                        "Replacement text refused ({}).",
                                        refusal.code()
                                    )),
                                });
                                continue;
                            }
                            match self
                                .store
                                .set_memory_entry_if_unchanged(
                                    MemoryKind::Learning,
                                    &scope,
                                    &decision.key,
                                    snapshot.confirmed_at_ms,
                                    &snapshot.text,
                                    replacement,
                                    MemoryWriter::User,
                                    now_ms,
                                )
                                .map_err(map_store_error)?
                            {
                                MemoryCasOutcome::NotFound => {
                                    results.push(LessonAuditApplyResultWire {
                                        scope: decision.scope.clone(),
                                        key: decision.key.clone(),
                                        decision: decision_name,
                                        status: "skipped_changed",
                                        reason: Some(
                                            "This lesson was removed after the audit started."
                                                .to_owned(),
                                        ),
                                    });
                                }
                                MemoryCasOutcome::Changed => {
                                    results.push(LessonAuditApplyResultWire {
                                        scope: decision.scope.clone(),
                                        key: decision.key.clone(),
                                        decision: decision_name,
                                        status: "skipped_changed",
                                        reason: Some(
                                            "This lesson changed after the audit started."
                                                .to_owned(),
                                        ),
                                    });
                                }
                                MemoryCasOutcome::Written(MemoryWriteOutcome::OverBudget(over)) => {
                                    results.push(LessonAuditApplyResultWire {
                                        scope: decision.scope.clone(),
                                        key: decision.key.clone(),
                                        decision: decision_name,
                                        status: "over_budget",
                                        reason: Some(format!(
                                            "Learnings budget exceeded ({}/{} bytes).",
                                            over.bytes, over.budget
                                        )),
                                    });
                                }
                                MemoryCasOutcome::Written(_) | MemoryCasOutcome::Removed => {
                                    results.push(LessonAuditApplyResultWire {
                                        scope: decision.scope.clone(),
                                        key: decision.key.clone(),
                                        decision: decision_name,
                                        status: "replaced",
                                        reason: None,
                                    });
                                }
                            }
                        }
                        LessonAuditDecisionKind::Archive => {
                            match self
                                .store
                                .remove_memory_entry_if_unchanged(
                                    MemoryKind::Learning,
                                    &scope,
                                    &decision.key,
                                    snapshot.confirmed_at_ms,
                                    &snapshot.text,
                                    MemoryWriter::User,
                                    now_ms,
                                )
                                .map_err(map_store_error)?
                            {
                                MemoryCasOutcome::Removed => {
                                    results.push(LessonAuditApplyResultWire {
                                        scope: decision.scope.clone(),
                                        key: decision.key.clone(),
                                        decision: decision_name,
                                        status: "archived",
                                        reason: None,
                                    });
                                }
                                MemoryCasOutcome::NotFound => {
                                    results.push(LessonAuditApplyResultWire {
                                        scope: decision.scope.clone(),
                                        key: decision.key.clone(),
                                        decision: decision_name,
                                        status: "skipped_changed",
                                        reason: Some(
                                            "This lesson was removed after the audit started."
                                                .to_owned(),
                                        ),
                                    });
                                }
                                MemoryCasOutcome::Changed | MemoryCasOutcome::Written(_) => {
                                    results.push(LessonAuditApplyResultWire {
                                        scope: decision.scope.clone(),
                                        key: decision.key.clone(),
                                        decision: decision_name,
                                        status: "skipped_changed",
                                        reason: Some(
                                            "This lesson changed after the audit started."
                                                .to_owned(),
                                        ),
                                    });
                                }
                            }
                        }
                    }
                }

                let results_json =
                    serde_json::to_string(&results).map_err(|_| RpcError::Internal)?;
                let completed = self
                    .store
                    .complete_lesson_audit_batch(&request.batch_id, now_ms, &results_json)
                    .map_err(map_store_error)?;
                if !completed {
                    return Err(RpcError::Conflict);
                }

                Ok(json!({
                    "batch_id": request.batch_id,
                    "results": results,
                }))
            },
        )
    }
}
