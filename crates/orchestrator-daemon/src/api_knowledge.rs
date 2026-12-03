//! Workstream knowledge (DPES-1108): `knowledge.list`, `knowledge.get`, `knowledge.set`,
//! `knowledge.confirm`, `knowledge.remove` and `knowledge.restore`.
//!
//! A document belongs to one workstream. A reference document is material the orchestrators and
//! the user read. The instructions document reaches every worker the workstream dispatches. The
//! writes are user-only (routed user-only in the ipc crate); an orchestrator writes only through
//! an approved `knowledge.set` or `knowledge.remove` proposal (`api_actions.rs`). The store runs
//! the core rules, so a refusal is an outcome with a stable code and the field it names, never the
//! text that was refused. No reply to a write holds a title, a summary or a body, because replies
//! are cached under their idempotency key and would outlive a remove. Only `knowledge.get` returns
//! a body.

use orchestrator_core::knowledge::{
    check_key, is_stale, DocumentKind, KnowledgeRefusal, MAX_BODY_BYTES, MAX_DOCUMENTS,
    MAX_INSTRUCTIONS_BODY_BYTES, MAX_SUMMARY_BYTES, MAX_TITLE_CHARS, STALE_AFTER_DAYS,
    WORKSTREAM_BUDGET_BYTES,
};
use orchestrator_core::memory::MAX_KEY_BYTES;
use orchestrator_core::workstream::WorkstreamState;
use orchestrator_store::{
    ConfirmOutcome, DocumentInput, DocumentWriteOutcome, DocumentWriter, RemoveOutcome,
    RestoreOutcome, WorkstreamKnowledge, WorkstreamStoreError,
};

use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListParams {
    workstream_id: String,
    /// The id of the oldest archived row the last page showed. Omitted, the newest page is read.
    archive_before_id: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GetParams {
    workstream_id: String,
    key: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SetParams {
    workstream_id: String,
    key: String,
    kind: String,
    title: String,
    summary: String,
    body: String,
    idempotency_key: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ConfirmParams {
    workstream_id: String,
    key: String,
    idempotency_key: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RemoveParams {
    workstream_id: String,
    key: String,
    idempotency_key: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RestoreParams {
    archive_id: i64,
    idempotency_key: String,
}

/// Adds a refusal's stable `refusal` code and, for a content refusal, the `field` it names.
fn with_refusal(mut reply: Value, refusal: Option<KnowledgeRefusal>) -> Value {
    if let Some(refusal) = refusal {
        reply["refusal"] = json!(refusal.code());
        if let Some(field) = refusal.field() {
            reply["field"] = json!(field.as_str());
        }
    }
    reply
}

impl DaemonApi {
    /// `knowledge.list`: the workstream's documents as the index lists them, the instructions one
    /// first and then the most recently confirmed, with their sizes and staleness; the archived
    /// versions, newest first, one page of at most 50 (`archive_before_id` reads the page below the
    /// last one, and `archive_has_more` says whether there is one); and the limits an editor must
    /// respect. Never a body. Open to every session that negotiated `standing_approvals`.
    pub(super) fn knowledge_list(&self, params: Value) -> Result<Value, RpcError> {
        let request: ListParams = parse_params(params)?;
        let archived_workstream = self.knowledge_workstream_archived(&request.workstream_id)?;
        let index = self
            .store
            .workstream_document_index(&request.workstream_id)
            .map_err(map_store_error)?;
        let page = self
            .store
            .workstream_document_archive(&request.workstream_id, request.archive_before_id)
            .map_err(map_store_error)?;
        let now = crate::executor::unix_now_ms();
        let bytes: usize = index.iter().map(|entry| entry.bytes).sum();
        let documents: Vec<Value> = index
            .iter()
            .map(|entry| {
                json!({
                    "key": entry.key,
                    "kind": entry.kind.as_str(),
                    "title": entry.title,
                    "summary": entry.summary,
                    "written_by": entry.written_by.as_str(),
                    "created_at_ms": entry.created_at_ms,
                    "confirmed_at_ms": entry.confirmed_at_ms,
                    "stale": is_stale(entry.confirmed_at_ms, now),
                    "bytes": entry.bytes,
                })
            })
            .collect();
        let archived: Vec<Value> = page
            .archived
            .iter()
            .map(|entry| {
                json!({
                    "id": entry.id,
                    "key": entry.key,
                    "kind": entry.kind.as_str(),
                    "title": entry.title,
                    "summary": entry.summary,
                    "written_by": entry.written_by.as_str(),
                    "archived_at_ms": entry.archived_at_ms,
                    "reason": entry.reason.as_str(),
                    "archived_by": entry.archived_by.as_str(),
                    "restored": entry.restored,
                    "bytes": entry.bytes,
                })
            })
            .collect();
        Ok(json!({
            "workstream_id": request.workstream_id,
            "workstream_archived": archived_workstream,
            "documents": documents,
            "bytes": bytes,
            "budget": WORKSTREAM_BUDGET_BYTES,
            "count": index.len(),
            "max_documents": MAX_DOCUMENTS,
            "archived": archived,
            "archive_has_more": page.has_more,
            "limits": {
                "max_key_bytes": MAX_KEY_BYTES,
                "max_title_chars": MAX_TITLE_CHARS,
                "max_summary_bytes": MAX_SUMMARY_BYTES,
                "max_body_bytes": MAX_BODY_BYTES,
                "max_instructions_bytes": MAX_INSTRUCTIONS_BODY_BYTES,
                "stale_after_days": STALE_AFTER_DAYS,
            },
        }))
    }

    /// `knowledge.get`: one document with its body, who wrote it and whether it is stale. Open to
    /// every session that negotiated `standing_approvals`. An unknown key is `not_found`; a key
    /// that cannot be a key is invalid params.
    pub(super) fn knowledge_get(&self, params: Value) -> Result<Value, RpcError> {
        let request: GetParams = parse_params(params)?;
        check_key(&request.key).map_err(|_| RpcError::InvalidParams)?;
        self.knowledge_workstream_archived(&request.workstream_id)?;
        let document = self
            .store
            .workstream_document(&request.workstream_id, &request.key)
            .map_err(map_store_error)?
            .ok_or(RpcError::NotFound)?;
        let now = crate::executor::unix_now_ms();
        Ok(json!({
            "workstream_id": request.workstream_id,
            "key": document.key,
            "kind": document.kind.as_str(),
            "title": document.title,
            "summary": document.summary,
            "body": document.body,
            "written_by": document.written_by.as_str(),
            "created_at_ms": document.created_at_ms,
            "confirmed_at_ms": document.confirmed_at_ms,
            "stale": is_stale(document.confirmed_at_ms, now),
        }))
    }

    /// `knowledge.set`: writes one document under its key. User-only. The same key updates the
    /// document (the old version is archived), and the same key and content only confirms it. A
    /// write the rules refuse changes nothing and answers `refused` with its code and field, and a
    /// write that would grow the workstream past its budget answers `over_budget` with the size it
    /// would have had. `bytes` and `budget` are the workstream's total after the write.
    pub(super) fn knowledge_set(&self, params: Value) -> Result<Value, RpcError> {
        let request: SetParams = parse_params(params)?;
        let kind = DocumentKind::parse(&request.kind).ok_or(RpcError::InvalidParams)?;
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "knowledge.set",
            &request.idempotency_key,
            &request,
            || {
                let outcome = self
                    .store
                    .set_workstream_document(
                        &request.workstream_id,
                        DocumentInput {
                            key: request.key.clone(),
                            kind,
                            title: request.title.clone(),
                            summary: request.summary.clone(),
                            body: request.body.clone(),
                        },
                        DocumentWriter::User,
                        crate::executor::unix_now_ms(),
                    )
                    .map_err(map_store_error)?;
                let (name, refusal) = match outcome {
                    DocumentWriteOutcome::Created => ("created", None),
                    DocumentWriteOutcome::Updated => ("updated", None),
                    DocumentWriteOutcome::Confirmed => ("confirmed", None),
                    DocumentWriteOutcome::Refused(refusal) => ("refused", Some(refusal)),
                };
                let (bytes, budget) = match refusal {
                    Some(KnowledgeRefusal::OverBudget(over)) => (over.bytes, over.budget),
                    _ => (
                        self.knowledge_bytes(&request.workstream_id)?,
                        WORKSTREAM_BUDGET_BYTES,
                    ),
                };
                Ok(with_refusal(
                    json!({
                        "workstream_id": request.workstream_id,
                        "key": request.key,
                        "outcome": name,
                        "bytes": bytes,
                        "budget": budget,
                    }),
                    refusal,
                ))
            },
        )
    }

    /// `knowledge.confirm`: marks one document as confirmed now, without changing it. User-only.
    /// An unknown key is `not_found`.
    pub(super) fn knowledge_confirm(&self, params: Value) -> Result<Value, RpcError> {
        let request: ConfirmParams = parse_params(params)?;
        check_key(&request.key).map_err(|_| RpcError::InvalidParams)?;
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "knowledge.confirm",
            &request.idempotency_key,
            &request,
            || {
                let outcome = self
                    .store
                    .confirm_workstream_document(
                        &request.workstream_id,
                        &request.key,
                        crate::executor::unix_now_ms(),
                    )
                    .map_err(map_store_error)?;
                let (name, refusal) = match outcome {
                    ConfirmOutcome::Confirmed => ("confirmed", None),
                    ConfirmOutcome::Refused(refusal) => ("refused", Some(refusal)),
                    ConfirmOutcome::NotFound => return Err(RpcError::NotFound),
                };
                Ok(with_refusal(
                    json!({"workstream_id": request.workstream_id, "key": request.key, "outcome": name}),
                    refusal,
                ))
            },
        )
    }

    /// `knowledge.remove`: moves one document to the archive. User-only. An unknown key is
    /// `not_found`.
    pub(super) fn knowledge_remove(&self, params: Value) -> Result<Value, RpcError> {
        let request: RemoveParams = parse_params(params)?;
        check_key(&request.key).map_err(|_| RpcError::InvalidParams)?;
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "knowledge.remove",
            &request.idempotency_key,
            &request,
            || {
                let outcome = self
                    .store
                    .remove_workstream_document(
                        &request.workstream_id,
                        &request.key,
                        DocumentWriter::User,
                        crate::executor::unix_now_ms(),
                    )
                    .map_err(map_store_error)?;
                let (name, refusal) = match outcome {
                    RemoveOutcome::Removed => ("removed", None),
                    RemoveOutcome::Refused(refusal) => ("refused", Some(refusal)),
                    RemoveOutcome::NotFound => return Err(RpcError::NotFound),
                };
                Ok(with_refusal(
                    json!({"workstream_id": request.workstream_id, "key": request.key, "outcome": name}),
                    refusal,
                ))
            },
        )
    }

    /// `knowledge.restore`: puts an archived version back under its key, as confirmed now. User-only.
    /// `refused` when its key is in use again, the row was restored before, the workstream is
    /// archived, or the version no longer fits; `not_found` for an unknown archive id.
    pub(super) fn knowledge_restore(&self, params: Value) -> Result<Value, RpcError> {
        let request: RestoreParams = parse_params(params)?;
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "knowledge.restore",
            &request.idempotency_key,
            &request,
            || {
                let (outcome, _) = self
                    .store
                    .restore_workstream_document(request.archive_id, crate::executor::unix_now_ms())
                    .map_err(map_store_error)?;
                match outcome {
                    RestoreOutcome::Restored => Ok(json!({
                        "archive_id": request.archive_id,
                        "outcome": "restored",
                    })),
                    RestoreOutcome::Refused(refusal) => {
                        let mut reply =
                            json!({"archive_id": request.archive_id, "outcome": "refused"});
                        if let KnowledgeRefusal::OverBudget(over) = refusal {
                            reply["bytes"] = json!(over.bytes);
                            reply["budget"] = json!(over.budget);
                        }
                        Ok(with_refusal(reply, Some(refusal)))
                    }
                    RestoreOutcome::NotFound => Err(RpcError::NotFound),
                }
            },
        )
    }

    /// The workstream's instructions document with its body, and its index, read together. This is
    /// what a worker is briefed with, so it is not an RPC.
    #[allow(dead_code)]
    pub(crate) fn workstream_knowledge(
        &self,
        workstream_id: &str,
    ) -> Result<WorkstreamKnowledge, RpcError> {
        self.store
            .workstream_knowledge(workstream_id)
            .map_err(map_store_error)
    }

    /// Whether the workstream is archived. An unknown workstream is `not_found`.
    fn knowledge_workstream_archived(&self, workstream_id: &str) -> Result<bool, RpcError> {
        match self.store.get_workstream(workstream_id) {
            Ok(workstream) => Ok(matches!(workstream.state, WorkstreamState::Archived)),
            Err(WorkstreamStoreError::NotFound { .. }) => Err(RpcError::NotFound),
            Err(error) => Err(internal("knowledge", &format!("{error:?}"))),
        }
    }

    /// The bytes every document of the workstream takes from its budget.
    fn knowledge_bytes(&self, workstream_id: &str) -> Result<usize, RpcError> {
        let index = self
            .store
            .workstream_document_index(workstream_id)
            .map_err(map_store_error)?;
        Ok(index.iter().map(|entry| entry.bytes).sum())
    }
}
