//! Orchestrator conversation methods (M7-08), global and per workstream.
//!
//! Method names are PROPOSED and not yet frozen in the protocol document:
//! `conversations.send`, `conversations.get`, `conversations.cancel`. They
//! reuse `Capability::Coordinator`. `conversations.clear` (DPES-1105) needs
//! `Capability::ConversationHistory`, which older daemons do not advertise.
//!
//! A send's idempotency record keeps references (entry id, sequence, turn id),
//! never the message text. Each send response is rebuilt from the store, so a
//! message that a clear deleted replays as `{"cleared": true}` instead of failing.
//!
//! A conversation carries no authority. Every result states `"authority":
//! "none"`; nothing a message or a reply contains can create a task, approval
//! or delivery, because these methods never call into those subsystems. The
//! author and the turn identity are chosen by the daemon, never read from the
//! wire.
//!
//! Replay is cursor polling: `conversations.get` with `after_sequence` returns
//! every entry after that sequence in order, and `epoch` detects a replaced
//! store. A push stream is not provided; the global event journal requires a
//! task id and is not extended here.

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use orchestrator_agents::modes::{self, ModeRequest};
use orchestrator_core::contract::ModelSelection;
use orchestrator_core::permission::PermissionLevel;
use orchestrator_store::{
    ActionBlockOutcome, ConversationEntry, ConversationError, ConversationTarget, ConversationTurn,
    TurnActionOutcome, TurnState, TurnTrigger, MAX_CONVERSATION_MESSAGE_BYTES,
};
use std::collections::{BTreeMap, HashMap};

use super::conversation_files::{
    files_not_queueable_message, files_unsupported_message, validate_files, FileParam,
};
use super::conversation_images::{
    images_not_queueable_message, images_unsupported_message, validate_images, ImageParam,
};
use super::conversation_runtime::{Choice, RuntimeIdentity, SteerResult};
use super::conversation_snapshot::{state_tag, task_title};
use super::monitoring::{quiet_turn_ids, wake_record_wire};
use super::*;

const CONVERSATION_PAGE_SIZE: usize = 100;
const MAX_CONVERSATION_PAGE_SIZE: usize = 1000;
const MAX_CHOICE_AGENT_BYTES: usize = 64;
/// Tasks the global orchestrator routed to a workstream, listed on `conversations.get`.
const ROUTED_IN_ROWS: usize = 5;

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum TargetParam {
    Global {},
    Workstream { workstream_id: String },
}

impl TargetParam {
    pub(super) fn to_store(&self) -> ConversationTarget {
        match self {
            Self::Global {} => ConversationTarget::Global,
            Self::Workstream { workstream_id } => {
                ConversationTarget::Workstream(workstream_id.clone())
            }
        }
    }
}

/// The agent, model and effort the picker chose for one message (DPES-1105).
/// Omitted, so an older desktop's send is byte-identical to today's request
/// and its idempotency fingerprint does not change.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SelectionParam {
    agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    effort: Option<String>,
}

impl SelectionParam {
    /// A malformed choice is a bad request. A choice the catalog refuses is not:
    /// it is recorded as a failed turn (see `start_turn`).
    fn to_choice(&self) -> Result<Choice, RpcError> {
        if self.agent.is_empty() || self.agent.len() > MAX_CHOICE_AGENT_BYTES {
            return Err(RpcError::InvalidParams);
        }
        if self.model.is_some() || self.effort.is_some() {
            ModelSelection {
                model: self.model.clone(),
                effort: self.effort.clone(),
            }
            .validate()
            .map_err(|_| RpcError::InvalidParams)?;
        }
        Ok(Choice {
            agent: self.agent.clone(),
            model: self.model.clone(),
            effort: self.effort.clone(),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum SendDelivery {
    Send,
    Queue,
    Steer,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ConversationSendParams {
    target: TargetParam,
    text: String,
    idempotency_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    selection: Option<SelectionParam>,
    /// The permission level for this message (DPES-1105). Omitted means
    /// Restricted, and the request serializes as it did before, so its
    /// idempotency fingerprint is unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    permission: Option<PermissionLevel>,
    /// The chosen option per mode group (DPES-1105). Sent with no `permission`. An empty map
    /// takes the routed agent's defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mode: Option<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    delivery: Option<SendDelivery>,
    /// The images the message carries (J2-01). Omitted when there are none, so the request serializes
    /// as it did before and its idempotency fingerprint is unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    images: Option<Vec<ImageParam>>,
    /// The files the message carries (attachments). Omitted when there are none, so the request serializes
    /// as it did before and its idempotency fingerprint is unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    files: Option<Vec<FileParam>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConversationGetParams {
    target: TargetParam,
    after_sequence: Option<i64>,
    epoch: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    metadata_on_last_page: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConversationAttachmentParams {
    attachment_id: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ConversationCancelParams {
    target: TargetParam,
    turn_id: String,
    idempotency_key: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ConversationSteerParams {
    target: TargetParam,
    turn_id: String,
    text: String,
    idempotency_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    selection: Option<SelectionParam>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    permission: Option<PermissionLevel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mode: Option<BTreeMap<String, String>>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ConversationClearParams {
    target: TargetParam,
    idempotency_key: String,
}

/// The composer's selection for one conversation (DPES-1108 phase 8). Stored, not run: a wake of
/// the conversation runs at it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConversationSetComposerParams {
    target: TargetParam,
    selection: Option<SelectionParam>,
    permission: Option<PermissionLevel>,
    mode: Option<BTreeMap<String, String>>,
}

impl DaemonApi {
    /// `conversations.set_composer` (DPES-1108 phase 8): stores the agent, model, effort and mode
    /// the composer chose for one conversation. A wake of that conversation runs at them.
    pub(super) fn conversations_set_composer(&self, params: Value) -> Result<Value, RpcError> {
        let request: ConversationSetComposerParams = parse_params(params)?;
        let target = request.target.to_store();
        self.conversations.require_target(&target)?;
        let choice = request
            .selection
            .as_ref()
            .map(SelectionParam::to_choice)
            .transpose()?;
        let mode = match (request.permission, request.mode) {
            (Some(_), Some(_)) => return Err(RpcError::InvalidParams),
            (Some(level), None) => ModeRequest::Legacy(level),
            (None, Some(chosen)) => ModeRequest::Chosen(chosen),
            // Neither field: Restricted, the level `conversations.send` defaults to.
            (None, None) => ModeRequest::Legacy(PermissionLevel::Restricted),
        };
        self.conversations
            .set_composer(&target, choice.as_ref(), &mode)
            .map_err(map_conversation_error)?;
        Ok(json!({ "ok": true, "scope": super::wake::scope_of(&target) }))
    }

    /// `actions` is the session's negotiated `orchestrator_actions`. It is not
    /// part of the idempotency fingerprint: a replay returns the recorded turn.
    pub(super) fn conversations_send(
        &self,
        params: Value,
        actions: bool,
    ) -> Result<Value, RpcError> {
        let request: ConversationSendParams = parse_params(params)?;
        // Images are checked and decoded before anything else, so a bad image reaches no store.
        let images = match &request.images {
            Some(images) => validate_images(images)?,
            None => Vec::new(),
        };
        let files = match &request.files {
            Some(files) => {
                validate_files(files, images.iter().map(|image| image.data.len()).sum())?
            }
            None => Vec::new(),
        };
        // Text may be empty only when images travel with it. Files need words, which the store keeps.
        if (request.text.trim().is_empty() && images.is_empty())
            || request.text.len() > MAX_CONVERSATION_MESSAGE_BYTES
        {
            return Err(RpcError::InvalidParams);
        }
        // A queued message keeps only the selection the user sent. The inherited choice resolves
        // here for this send, and again when a queued message starts (`drain_next_queued`).
        let selection = request
            .selection
            .as_ref()
            .map(SelectionParam::to_choice)
            .transpose()?;
        let choice = self
            .conversations
            .turn_choice(&request.target.to_store(), selection.clone())
            .map_err(map_conversation_error)?;
        let mode = match (request.permission, request.mode.as_ref()) {
            (Some(_), Some(_)) => return Err(RpcError::InvalidParams),
            (Some(level), None) => ModeRequest::Legacy(level),
            (None, Some(chosen)) => ModeRequest::Chosen(chosen.clone()),
            // No field runs Restricted, as before modes.
            (None, None) => ModeRequest::Legacy(PermissionLevel::Restricted),
        };
        let delivery = request.delivery.unwrap_or(SendDelivery::Send);
        // Attachments travel only with a message sent to an idle conversation. A queued or steered message
        // has none of its own, so it is refused rather than sent without them.
        if !images.is_empty() && delivery != SendDelivery::Send {
            return Err(RpcError::InvalidParamsDetail(images_not_queueable_message()));
        }
        if !files.is_empty() && delivery != SendDelivery::Send {
            return Err(RpcError::InvalidParamsDetail(files_not_queueable_message()));
        }
        let key = request.idempotency_key.clone();
        self.conversations.prepare(choice.as_ref())?;
        // The support check runs under the gate, after the replay check and before the key is
        // claimed. A refused message records nothing, so a retry with another agent is not replayed
        // as a refusal.
        let check_mode = (!images.is_empty() || !files.is_empty()).then(|| mode.clone());
        let (has_images, has_files) = (!images.is_empty(), !files.is_empty());
        // The idempotency record keeps references only, never the message text
        // (DPES-1105). Every reply, the first one included, is read back from the store.
        let reference = idempotency::run_released(
            &self.store,
            &self.idempotency_gate,
            "conversations.send",
            &key,
            &request,
            || match check_mode {
                Some(mode) => {
                    let target = request.target.to_store();
                    self.conversations
                        .check_attachments(&target, choice.as_ref(), &mode, has_images, has_files)
                        .map_err(map_conversation_error)
                }
                None => Ok(()),
            },
            || {
                let target = request.target.to_store();
                self.conversations.require_target(&target)?;
                let turn_id = idempotency::stable_id("conversation-turn", &request.idempotency_key);
                let epoch = self.store.store_epoch().map_err(map_store_error)?;
                // A message over a running turn is busy, not a conflict: the desktop retries it.
                match self.conversations.start(
                    &target,
                    &turn_id,
                    &request.text,
                    choice.as_ref(),
                    mode.clone(),
                    actions,
                    images,
                    files,
                ) {
                    Ok(begun) => Ok(json!({
                        "entry_id": begun.user_entry.id,
                        "entry_sequence": begun.user_entry.sequence,
                        "entry_created_at": begun.user_entry.created_at,
                        "turn_id": begun.turn.id,
                        "epoch": epoch
                    })),
                    Err(ConversationError::TurnRunning { turn_id: running })
                        if delivery == SendDelivery::Queue =>
                    {
                        let queued_id =
                            idempotency::stable_id("conversation-queued", &request.idempotency_key);
                        let queued = self
                            .conversations
                            .enqueue(
                                &target,
                                &queued_id,
                                &request.idempotency_key,
                                &request.text,
                                selection.as_ref(),
                                &mode,
                                actions,
                            )
                            .map_err(map_conversation_error)?;
                        Ok(json!({
                            "queued": true,
                            "queued_message": {
                                "id": queued.id,
                                "text": queued.text,
                                "created_at": queued.created_at,
                            },
                            "turn_id": running,
                            "epoch": epoch
                        }))
                    }
                    Err(ConversationError::TurnRunning { turn_id: running })
                        if delivery == SendDelivery::Steer =>
                    {
                        match self
                            .conversations
                            .steer(
                                &target,
                                &running,
                                &turn_id,
                                &request.text,
                                choice.as_ref(),
                                mode,
                                actions,
                            )
                            .map_err(map_conversation_error)?
                        {
                            SteerResult::Native(turn, entry) => Ok(json!({
                                "steered": true,
                                "entry_id": entry.id,
                                "entry_sequence": entry.sequence,
                                "entry_created_at": entry.created_at,
                                "turn_id": turn.id,
                                "epoch": epoch
                            })),
                            SteerResult::Restarted(begun) => Ok(json!({
                                "steered": true,
                                "entry_id": begun.user_entry.id,
                                "entry_sequence": begun.user_entry.sequence,
                                "entry_created_at": begun.user_entry.created_at,
                                "turn_id": begun.turn.id,
                                "epoch": epoch
                            })),
                        }
                    }
                    Err(error) => Err(map_clear_error(error)),
                }
            },
        )?;
        self.send_reply(&request.target, &reference)
    }

    /// Builds a send response from its cached references. The turn is read as it is
    /// now, and the epoch is the one recorded when the message was sent. A message
    /// that a history clear deleted comes back as its id and sequence with
    /// `cleared: true`, and its turn is `null`.
    fn send_reply(&self, target: &TargetParam, reference: &Value) -> Result<Value, RpcError> {
        let turn_id = reference_str(reference, "turn_id")?;
        let turn = self
            .store
            .conversation_turn(turn_id)
            .map_err(map_conversation_error)?;
        let epoch = reference.get("epoch").cloned().unwrap_or(Value::Null);
        if reference.get("queued").and_then(Value::as_bool) == Some(true) {
            return Ok(json!({
                "authority": "none",
                "target": target,
                "queued": true,
                "queued_message": reference.get("queued_message").cloned().unwrap_or(Value::Null),
                "turn": turn.as_ref().map(|turn| self.turn_wire(turn)),
                "epoch": epoch
            }));
        }
        let mut reply = json!({
            "authority": "none",
            "target": target,
            "turn": turn.as_ref().map(|turn| self.turn_wire(turn)),
            "epoch": epoch
        });
        if reference.get("steered").and_then(Value::as_bool) == Some(true) {
            reply["steered"] = Value::Bool(true);
        }
        if let Some(entry_id) = reference.get("entry_id").and_then(Value::as_str) {
            let entry = match self
                .store
                .conversation_entry(entry_id)
                .map_err(map_store_error)?
            {
                Some(entry) => {
                    let mut value = entry_json(&entry);
                    let mut attachments =
                        attachments_by_entry(&self.store, std::slice::from_ref(&entry))?;
                    if let Some(list) = attachments.remove(&entry.id) {
                        value["attachments"] = list;
                    }
                    value
                }
                None => cleared_reference_json(reference)?,
            };
            reply["entry"] = entry;
        }
        Ok(reply)
    }

    /// `conversations.attachment` (J2-01): one image of a message, as base64. History reads carry only
    /// the metadata, so a client fetches each image here, one at a time.
    pub(super) fn conversations_attachment(&self, params: Value) -> Result<Value, RpcError> {
        let request: ConversationAttachmentParams = parse_params(params)?;
        let attachment = self
            .store
            .conversation_attachment(&request.attachment_id)
            .map_err(map_store_error)?
            .ok_or(RpcError::NotFound)?;
        Ok(json!({
            "id": attachment.id,
            "mime_type": attachment.mime_type,
            "byte_size": attachment.bytes.len(),
            "data": STANDARD.encode(&attachment.bytes),
        }))
    }

    /// Permanently deletes one conversation's history (DPES-1105). Refused with
    /// `conversation_busy` while a turn runs; the refusal is cached for the key, so a
    /// retry after the turn ends needs a new key.
    pub(super) fn conversations_clear(&self, params: Value) -> Result<Value, RpcError> {
        let request: ConversationClearParams = parse_params(params)?;
        let key = request.idempotency_key.clone();
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "conversations.clear",
            &key,
            &request,
            || {
                let target = request.target.to_store();
                self.conversations.require_target(&target)?;
                let _delivery = self.conversations.lock_question_revisions();
                // The user's own action is never blocked by a turn the user did not ask for.
                let cancelled = self
                    .conversations
                    .cancel_wake_turn(&target, None)
                    .map_err(map_conversation_error)?;
                // A running user turn is not cancelled, so the clear is refused as busy.
                if !cancelled {
                    return Err(RpcError::ConversationBusy);
                }
                // Usage the session holds is recorded against this conversation's turns first. The
                // session keeps running, so a clear that is refused leaves its context alone.
                self.conversations.flush_usage(&target);
                let outcome = self
                    .store
                    .clear_conversation_history(&target)
                    .map_err(map_clear_error)?;
                // The session ends only once the clear has succeeded.
                self.conversations.drop_session(&target);
                Ok(json!({
                    "authority": "none",
                    "target": request.target,
                    "cleared": outcome.cleared,
                    "entries_deleted": outcome.entries_deleted,
                    "turns_deleted": outcome.turns_deleted,
                    "clear_generation": outcome.clear_generation,
                    "epoch": self.store.store_epoch().map_err(map_store_error)?
                }))
            },
        )
    }

    /// `actions` is the session's negotiated `orchestrator_actions`: only then does a
    /// workstream target carry `routed_in`, because only then can the user act on it.
    pub(super) fn conversations_get(
        &self,
        params: Value,
        actions: bool,
    ) -> Result<Value, RpcError> {
        let request: ConversationGetParams = parse_params(params)?;
        let epoch = self.store.store_epoch().map_err(map_store_error)?;
        if request.epoch.as_ref().is_some_and(|given| *given != epoch) {
            return Err(RpcError::EpochMismatch);
        }
        let cursor = request.after_sequence.unwrap_or(0);
        if cursor < 0 {
            return Err(RpcError::InvalidParams);
        }
        let page_size = match request.limit {
            None => CONVERSATION_PAGE_SIZE,
            Some(0) => return Err(RpcError::InvalidParams),
            Some(limit) if limit > MAX_CONVERSATION_PAGE_SIZE => {
                return Err(RpcError::InvalidParams)
            }
            Some(limit) => limit,
        };
        let metadata_on_last_page = request.metadata_on_last_page.unwrap_or(false);
        let target = request.target.to_store();
        self.conversations.require_target(&target)?;
        // The page (and with it the latest turn) is read FIRST. A turn and its proposals commit in
        // one transaction, so a page that shows a completed turn is followed by a proposals read
        // that holds that turn's proposals; the other order could pair a completed turn with the
        // proposals read just before it committed.
        let mut page = self
            .store
            .conversation_page(&target, cursor, page_size + 1)
            .map_err(map_conversation_error)?;
        if cursor > page.latest_sequence {
            return Err(RpcError::ReplayGap);
        }
        let more = page.entries.len() > page_size;
        page.entries.truncate(page_size);
        let next_after_sequence = page.entries.last().map_or(cursor, |entry| entry.sequence);
        let skip_metadata = metadata_on_last_page && more;
        let (proposals, proposals_more) = if skip_metadata {
            (Vec::new(), false)
        } else {
            self.proposals_page(&target)?
        };
        // A quiet wake turn replied with the quiet token alone: its reply and activity entries stay out of
        // the wire and the record carries the collapsed line instead. Every page filters them, so the records
        // are read on every page; only their wire form waits for the last page.
        let (records, records_more) = self.wake_records(&target)?;
        let quiet_turns = quiet_turn_ids(&records);
        let (wake_records, wake_records_more): (Vec<Value>, bool) = if skip_metadata {
            (Vec::new(), false)
        } else {
            (records.iter().map(wake_record_wire).collect(), records_more)
        };
        // The attachments of every user message on the page, read in one store call.
        let mut attachments = attachments_by_entry(&self.store, &page.entries)?;
        let entries = page
            .entries
            .iter()
            .filter(|entry| {
                !(matches!(
                    entry.kind.as_str(),
                    "reply_chunk" | "thinking_chunk" | "tool_started" | "tool_finished"
                ) && quiet_turns.contains(entry.turn_id.as_str()))
            })
            .map(|entry| -> Result<Value, RpcError> {
                let mut value = entry_wire(&self.store, entry)?;
                if let Some(list) = attachments.remove(&entry.id) {
                    value["attachments"] = list;
                }
                Ok(value)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let queued: Vec<Value> = if skip_metadata {
            Vec::new()
        } else {
            self.store
                .list_queued_conversation_messages(&target)
                .map_err(map_conversation_error)?
                .into_iter()
                .map(|msg| {
                    json!({
                        "id": msg.id,
                        "text": msg.text,
                        "created_at": msg.created_at,
                    })
                })
                .collect()
        };
        let mut result = json!({
            "authority": "none",
            "target": request.target,
            "entries": entries,
            "more": more,
            "next_after_sequence": next_after_sequence,
            "latest_sequence": page.latest_sequence,
            "clear_generation": page.clear_generation,
            "turn": page.latest_turn.as_ref().map(|turn| self.turn_wire(turn)),
            "queued": queued,
            "proposals": proposals,
            "proposals_more": proposals_more,
            "wake_records": wake_records,
            "wake_records_more": wake_records_more,
            "epoch": epoch
        });
        // The live snapshot of a running latest turn (DPES-1044). Absent otherwise.
        if let Some(turn) = page
            .latest_turn
            .as_ref()
            .filter(|turn| turn.state == TurnState::Running)
        {
            if let Some(activity) = self.conversations.board().snapshot(&turn.id) {
                result["activity"] = activity;
            }
        }
        if !skip_metadata {
            if let Some(notice) = self
                .store
                .conversation_retention_status(&target)
                .map_err(map_store_error)?
                .filter(|status| status.pruned_count > 0)
            {
                result["retention_notice"] = json!({
                    "pruned_count": notice.pruned_count,
                    "retention_days": notice.retention_days,
                });
            }
            if let ConversationTarget::Workstream(workstream_id) = &target {
                if actions {
                    let routed = self.routed_in_wire(workstream_id)?;
                    if !routed.is_empty() {
                        result["routed_in"] = Value::Array(routed);
                    }
                }
                result["coordinator"] = self.workstream_coordinator_wire(workstream_id)?;
            }
        }
        Ok(result)
    }

    /// The newest tasks the global orchestrator routed to a workstream, as ids, a bounded
    /// title, the execute time and the task state. Never a path, token or session output.
    fn routed_in_wire(&self, workstream_id: &str) -> Result<Vec<Value>, RpcError> {
        let routed = self
            .store
            .routed_in(workstream_id, ROUTED_IN_ROWS)
            .map_err(map_store_error)?;
        let mut rows = Vec::new();
        for row in routed {
            // A routed task that is gone from the store is not listed.
            let Ok(task) = self.store.get(&row.task_id) else {
                continue;
            };
            rows.push(json!({
                "task_id": row.task_id,
                "title": task_title(&task.contract.objective),
                "routed_at": row.routed_at,
                "state": state_tag(task.state),
            }));
        }
        Ok(rows)
    }

    pub(super) fn conversations_cancel(&self, params: Value) -> Result<Value, RpcError> {
        let request: ConversationCancelParams = parse_params(params)?;
        if request.turn_id.is_empty() {
            return Err(RpcError::InvalidParams);
        }
        let key = request.idempotency_key.clone();
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "conversations.cancel",
            &key,
            &request,
            || {
                let target = request.target.to_store();
                let (turn, applied) = self
                    .conversations
                    .cancel_with_detail(&target, &request.turn_id, "user_stop")
                    .map_err(map_conversation_error)?;
                Ok(json!({
                    "authority": "none",
                    "target": request.target,
                    "turn": self.turn_wire(&turn),
                    "cancel_applied": applied,
                    "epoch": self.store.store_epoch().map_err(map_store_error)?
                }))
            },
        )
    }

    pub(super) fn conversations_interrupt(&self, params: Value) -> Result<Value, RpcError> {
        let request: ConversationCancelParams = parse_params(params)?;
        if request.turn_id.is_empty() {
            return Err(RpcError::InvalidParams);
        }
        let key = request.idempotency_key.clone();
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "conversations.interrupt",
            &key,
            &request,
            || {
                let target = request.target.to_store();
                let (turn, applied) = self
                    .conversations
                    .interrupt(&target, &request.turn_id)
                    .map_err(map_conversation_error)?;
                Ok(json!({
                    "authority": "none",
                    "target": request.target,
                    "turn": self.turn_wire(&turn),
                    "interrupt_applied": applied,
                    "epoch": self.store.store_epoch().map_err(map_store_error)?
                }))
            },
        )
    }

    pub(super) fn conversations_steer(
        &self,
        params: Value,
        actions: bool,
    ) -> Result<Value, RpcError> {
        let request: ConversationSteerParams = parse_params(params)?;
        if request.turn_id.is_empty()
            || request.text.trim().is_empty()
            || request.text.len() > MAX_CONVERSATION_MESSAGE_BYTES
        {
            return Err(RpcError::InvalidParams);
        }
        let choice = request
            .selection
            .as_ref()
            .map(SelectionParam::to_choice)
            .transpose()?;
        let choice = self
            .conversations
            .turn_choice(&request.target.to_store(), choice)
            .map_err(map_conversation_error)?;
        let mode = match (request.permission, request.mode.as_ref()) {
            (Some(_), Some(_)) => return Err(RpcError::InvalidParams),
            (Some(level), None) => ModeRequest::Legacy(level),
            (None, Some(chosen)) => ModeRequest::Chosen(chosen.clone()),
            (None, None) => ModeRequest::Legacy(PermissionLevel::Restricted),
        };
        let key = request.idempotency_key.clone();
        self.conversations.prepare(choice.as_ref())?;
        let reference = idempotency::run_released(
            &self.store,
            &self.idempotency_gate,
            "conversations.steer",
            &key,
            &request,
            || Ok(()),
            || {
                let target = request.target.to_store();
                self.conversations.require_target(&target)?;
                let next_turn_id =
                    idempotency::stable_id("conversation-turn", &request.idempotency_key);
                let epoch = self.store.store_epoch().map_err(map_store_error)?;
                match self
                    .conversations
                    .steer(
                        &target,
                        &request.turn_id,
                        &next_turn_id,
                        &request.text,
                        choice.as_ref(),
                        mode,
                        actions,
                    )
                    .map_err(map_conversation_error)?
                {
                    SteerResult::Native(turn, entry) => Ok(json!({
                        "steered": true,
                        "entry_id": entry.id,
                        "entry_sequence": entry.sequence,
                        "entry_created_at": entry.created_at,
                        "turn_id": turn.id,
                        "epoch": epoch
                    })),
                    SteerResult::Restarted(begun) => Ok(json!({
                        "steered": true,
                        "entry_id": begun.user_entry.id,
                        "entry_sequence": begun.user_entry.sequence,
                        "entry_created_at": begun.user_entry.created_at,
                        "turn_id": begun.turn.id,
                        "epoch": epoch
                    })),
                }
            },
        )?;
        self.send_reply(&request.target, &reference)
    }
}

pub(super) fn map_clear_error(error: ConversationError) -> RpcError {
    match error {
        ConversationError::TurnRunning { .. } => RpcError::ConversationBusy,
        // A coordinator that owns open work is not removed (DPES-1108 phase 7).
        ConversationError::Store(error)
            if orchestrator_store::CoordinatorError::of(&error).is_some() =>
        {
            RpcError::Conflict
        }
        other => map_conversation_error(other),
    }
}

/// The reference a cleared message is answered with: its id, sequence and creation
/// time, and `cleared: true`. The body is never kept, so it is absent.
pub(super) fn cleared_reference_json(reference: &Value) -> Result<Value, RpcError> {
    Ok(json!({
        "id": reference_str(reference, "entry_id")?,
        "sequence": reference.get("entry_sequence").cloned().unwrap_or(Value::Null),
        "created_at": reference_instant(reference),
        "cleared": true
    }))
}

/// The creation time a cached reference kept. A reference cached before times left the
/// store as RFC 3339 holds SQLite's zone-less UTC text.
pub(super) fn reference_instant(reference: &Value) -> Value {
    match reference.get("entry_created_at").and_then(Value::as_str) {
        Some(at) => Value::String(orchestrator_store::utc_instant(at.to_owned())),
        None => Value::Null,
    }
}

/// Reads a reference the daemon wrote itself. A missing field is an internal fault.
pub(super) fn reference_str<'a>(reference: &'a Value, field: &str) -> Result<&'a str, RpcError> {
    reference
        .get(field)
        .and_then(Value::as_str)
        .ok_or(RpcError::Internal)
}

pub(super) fn map_conversation_error(error: ConversationError) -> RpcError {
    match error {
        ConversationError::Store(error) => map_store_error(error),
        ConversationError::TurnRunning { .. }
        | ConversationError::TurnNotRunning(_)
        | ConversationError::QueueFull => RpcError::Conflict,
        ConversationError::SteerUnconfirmed => RpcError::SteerUnconfirmed,
        ConversationError::SteerRefused(reason) => RpcError::SteerRefused(reason),
        ConversationError::TurnNotFound => RpcError::NotFound,
        ConversationError::ReplyTooLarge
        | ConversationError::ThinkingFull
        | ConversationError::InvalidInput(_) => RpcError::InvalidParams,
        ConversationError::ImagesUnsupported { agent, detail } => {
            RpcError::InvalidParamsDetail(images_unsupported_message(&agent, &detail))
        }
        ConversationError::FilesUnsupported { agent } => {
            RpcError::InvalidParamsDetail(files_unsupported_message(&agent))
        }
    }
}

/// The attachments of each user message among `entries`, as wire objects keyed by entry id. The whole
/// list is read in one store call, so a history page costs one query, not one per message.
fn attachments_by_entry(
    store: &SqliteStore,
    entries: &[ConversationEntry],
) -> Result<HashMap<String, Value>, RpcError> {
    let ids: Vec<String> = entries
        .iter()
        .filter(|entry| entry.kind == "user_message")
        .map(|entry| entry.id.clone())
        .collect();
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    // The store returns each message's images in entry and ordinal order.
    let metas = store
        .conversation_attachments_for_entries(&ids)
        .map_err(map_store_error)?;
    let mut by_entry: HashMap<String, Vec<Value>> = HashMap::new();
    for meta in metas {
        by_entry.entry(meta.entry_id).or_default().push(json!({
            "id": meta.id,
            "mime_type": meta.mime_type,
            "byte_size": meta.byte_size,
        }));
    }
    Ok(by_entry
        .into_iter()
        .map(|(entry_id, list)| (entry_id, Value::Array(list)))
        .collect())
}

fn entry_json(entry: &ConversationEntry) -> Value {
    json!({
        "sequence": entry.sequence,
        "id": entry.id,
        "turn_id": entry.turn_id,
        "kind": entry.kind,
        "author": entry.author,
        "body": entry.body,
        "error_code": entry.error_code,
        "created_at": entry.created_at
    })
}

/// An entry as `conversations.get` returns it. A turn refused for its version
/// also names the agent and version it refused (DPES-1106), so the desktop can
/// say which one to pin. Both are read from the turn the daemon recorded. A
/// completed turn's entry also names what became of its action block (DPES-1105), so the desktop
/// keeps its notice after the next message. Every ended turn's entry names the outcomes of its
/// actions (DPES-1360), so an action that ran before the turn failed or was cancelled still shows.
fn entry_wire(store: &SqliteStore, entry: &ConversationEntry) -> Result<Value, RpcError> {
    let mut value = entry_json(entry);
    let is_version_mismatch = entry.error_code.as_deref() == Some("version_mismatch");
    let is_completed = entry.kind == "turn_completed";
    let is_ended = is_completed || entry.kind == "turn_failed" || entry.kind == "turn_cancelled";
    let is_opening = entry.kind == "user_message";
    if is_version_mismatch || is_ended || is_opening {
        let turn = store
            .conversation_turn(&entry.turn_id)
            .map_err(map_conversation_error)?;
        if let Some(turn) = turn {
            if is_version_mismatch {
                value["runtime"] =
                    json!({"name": turn.runtime_name, "version": turn.runtime_version});
            }
            if let (true, Some(block)) = (is_completed, turn.action_block) {
                value["action_block"] = json!(block.as_str());
            }
            if is_ended {
                let outcomes = store.turn_action_outcomes(&turn).map_err(map_store_error)?;
                if !outcomes.is_empty() {
                    value["action_outcomes"] =
                        Value::Array(outcomes.iter().map(action_outcome_json).collect());
                }
            }
            if is_completed {
                if let Some(rejections) = turn.action_rejections {
                    value["action_rejections"] = json!(rejections);
                }
            }
            // The recorded pull requests of the tasks the turn acted on or reported (DPES-1108
            // phase 8). Absent when there are none.
            if is_completed {
                let links = store
                    .turn_pull_request_links(&entry.turn_id)
                    .map_err(map_conversation_error)?;
                if !links.is_empty() {
                    value["pull_requests"] = json!(links);
                }
            }
            // The opening entry of a wake turn is stored as a user message, but the wire
            // never calls it one (DPES-1105).
            if is_opening && turn.trigger == TurnTrigger::Wake {
                value["origin"] = json!("wake");
            }
        }
    }
    Ok(value)
}

impl DaemonApi {
    /// A turn as the wire shows it. `verified` says whether the version the turn
    /// recorded is one the daemon has verified; the desktop warns once per version
    /// when it is not (DPES-1106). The version itself is always recorded.
    pub(super) fn turn_wire(&self, turn: &ConversationTurn) -> Value {
        let identity = RuntimeIdentity {
            name: turn.runtime_name.clone(),
            version: turn.runtime_version.clone(),
        };
        let mut value = turn_json(turn);
        value["verified"] = json!(self.conversations.verified(&identity));
        value
    }
}

/// One entry of a turn's action outcome ledger as `conversations.get` sends it (DPES-1359). Only the
/// fields the entry has are sent.
fn action_outcome_json(outcome: &TurnActionOutcome) -> Value {
    let mut value = json!({"disposition": outcome.disposition.as_str()});
    if let Some(position) = outcome.position {
        value["position"] = json!(position);
    }
    if let Some(kind) = &outcome.kind {
        value["kind"] = json!(kind);
    }
    if let Some(reason) = &outcome.reason {
        value["reason"] = json!(reason);
    }
    if let Some(proposal_id) = &outcome.proposal_id {
        value["proposal_id"] = json!(proposal_id);
    }
    if let Some(result_ref) = &outcome.result_ref {
        value["result_ref"] = json!(result_ref);
    }
    value
}

fn turn_json(turn: &ConversationTurn) -> Value {
    json!({
        "id": turn.id,
        "state": turn.state.as_str(),
        "error_code": turn.error_code,
        "runtime": {"name": turn.runtime_name, "version": turn.runtime_version},
        "reply_bytes": turn.reply_bytes,
        // The level the turn ran with. Null for a turn from before permission
        // levels, and for a turn the agent refused before it ran.
        "permission_level": turn.permission_level.map(PermissionLevel::as_str),
        "permission_profile": turn.permission_profile,
        // The chosen option per group, decoded from the profile. Null when the
        // profile names no mode this daemon offers.
        "mode": turn
            .permission_profile
            .as_deref()
            .and_then(modes::choices_of_profile),
        // What became of the turn's action block (DPES-1105). Null when it had none.
        "action_block": turn.action_block.map(ActionBlockOutcome::as_str),
        "action_rejections": turn.action_rejections,
        "trigger": turn.trigger.as_str(),
        "created_at": turn.created_at,
        "updated_at": turn.updated_at
    })
}

#[cfg(test)]
#[path = "api_conversations_tests.rs"]
pub(super) mod tests;

#[cfg(test)]
#[path = "api_conversation_session_tests.rs"]
mod session_tests;
