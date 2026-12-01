//! User decisions (DPES-1108 phase 3): `decisions.list`, `decisions.answer`, `decisions.defer`
//! and `decisions.reconcile`, and the write an approved `decision.ask` runs.
//!
//! A question is held for the user and bound to a task; while it is open the task does not
//! start. All four methods are user-only (routed in the ipc crate), so no agent or orchestrator
//! turn can read or close a question through the socket. An answer is the user's exact words.
//! A deferral names a day (today to today plus 60 days, the hold rule) and only hides the
//! question until that day ends; it stays open and keeps its task held. A reconcile closes it
//! with evidence that it no longer matters. The store refuses every other close.
//!
//! A worker's own question is raised by the executor when the worker reports `needs-decision`
//! and its task waits (DPES-1108 phase 4). Closing a question of a waiting task queues the
//! user's words for the worker, in the same store transaction, and the answer or reconcile here
//! wakes the scheduler so the worker resumes with them.

use orchestrator_agents::modes::ModeRequest;
use orchestrator_core::permission::PermissionLevel;
use orchestrator_core::question::{escalate_question_routing, QuestionOption, QuestionRouting};
use orchestrator_store::{
    ClosingKind, ConversationError, ConversationTarget, CoordinatorFact, CoordinatorTarget,
    DecisionQuestion, DecisionRecord, NewCoordinatorFact, NewWakeRecord, QuestionError,
    QuestionRaiser, WakeKind, MAX_CONVERSATION_MESSAGE_BYTES,
};

use super::holds::hold_end_ms;
use super::reports::report_title;
use super::*;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct AnswerParams {
    question_id: String,
    answer: String,
    idempotency_key: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct DeferParams {
    question_id: String,
    until: String,
    idempotency_key: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ReconcileParams {
    question_id: String,
    evidence: String,
    idempotency_key: String,
}

impl DaemonApi {
    /// `decisions.list`: every open question, oldest first, deferred ones included and marked.
    pub(super) fn decisions_list(&self, params: Value) -> Result<Value, RpcError> {
        require_empty_params(&params)?;
        let questions = self.store.open_questions().map_err(map_question_error)?;
        let now = self.holds_now_ms();
        let wire: Vec<Value> = questions
            .iter()
            .map(|question| self.question_wire(question, now))
            .collect();
        Ok(json!({"questions": wire}))
    }

    /// `decisions.answer`: closes a question with the user's words, stored as sent.
    pub(super) fn decisions_answer(&self, params: Value) -> Result<Value, RpcError> {
        let request: AnswerParams = parse_params(params)?;
        // Prepare the default conversation runtime outside the idempotency gate if answering a
        // conversation-scoped question so the follow-up turn does not fail on a cold cache.
        if self
            .store
            .decision_question(&request.question_id)
            .ok()
            .flatten()
            .is_some_and(|q| q.task_id.is_none() && q.scope.is_some())
        {
            let _ = self.conversations.prepare(None);
        }
        let key = request.idempotency_key.clone();
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "decisions.answer",
            &key,
            &request,
            || {
                let question = self
                    .store
                    .answer_question(&request.question_id, &request.answer)
                    .map_err(map_question_error)?;
                self.record_question_fact(&question, CoordinatorFact::QuestionAnswered);
                self.deliver_conversation_answer(&question, &request.answer);
                self.wake_resumes();
                Ok(json!({"question": self.question_wire(&question, self.holds_now_ms())}))
            },
        )
    }

    /// `decisions.defer`: hides an open question until the end of a day. It stays open.
    pub(super) fn decisions_defer(&self, params: Value) -> Result<Value, RpcError> {
        let request: DeferParams = parse_params(params)?;
        let key = request.idempotency_key.clone();
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "decisions.defer",
            &key,
            &request,
            || {
                let now = self.holds_now_ms();
                let until_ms = hold_end_ms(&request.until, now).ok_or(RpcError::InvalidParams)?;
                let question = self
                    .store
                    .defer_question(&request.question_id, &request.until, until_ms, now)
                    .map_err(map_question_error)?;
                Ok(json!({"question": self.question_wire(&question, now)}))
            },
        )
    }

    /// `decisions.reconcile`: closes a question as moot, with the evidence for that.
    pub(super) fn decisions_reconcile(&self, params: Value) -> Result<Value, RpcError> {
        let request: ReconcileParams = parse_params(params)?;
        let key = request.idempotency_key.clone();
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "decisions.reconcile",
            &key,
            &request,
            || {
                let question = self
                    .store
                    .reconcile_question(&request.question_id, &request.evidence)
                    .map_err(map_question_error)?;
                self.record_question_fact(&question, CoordinatorFact::QuestionAnswered);
                self.wake_resumes();
                Ok(json!({"question": self.question_wire(&question, self.holds_now_ms())}))
            },
        )
    }

    /// Asks the scheduler for a pass, so a waiting worker whose question just closed resumes
    /// with the reply the close queued (DPES-1108 phase 4).
    pub(super) fn wake_resumes(&self) {
        if let Some(executor) = &self.executor {
            executor.wake();
        }
    }

    /// The question write an approved `decision.ask` runs. The caller holds the idempotency
    /// gate; `question_id` derives from its key, so a rerun finds the question it raised.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn ask_inner(
        &self,
        question_id: &str,
        task_id: Option<&str>,
        scope: Option<&str>,
        turn_id: Option<&str>,
        question: &str,
        options: &[QuestionOption],
        recommended: Option<usize>,
        key: Option<&str>,
    ) -> Result<DecisionQuestion, RpcError> {
        let raised = self
            .store
            .raise_question_detailed(
                question_id,
                task_id,
                scope,
                turn_id,
                question,
                options,
                recommended,
                key,
                QuestionRaiser::Orchestrator,
            )
            .map_err(map_question_error)?;
        self.record_question_fact(&raised, CoordinatorFact::QuestionRaised);
        Ok(raised)
    }

    /// For a conversation-scoped question (`task_id` is `None`), posts the user's decision back
    /// into that conversation so the orchestrator immediately acts on it. Errors are logged and
    /// never fail `decisions.answer`, because the answer is already durably committed.
    fn deliver_conversation_answer(&self, question: &DecisionQuestion, answer: &str) {
        if question.task_id.is_some() {
            return;
        }
        let Some(scope) = question.scope.as_deref() else {
            return;
        };
        let Some(target) = super::wake::target_of(scope) else {
            return;
        };
        let mut text = format!("Decision for \"{}\": {}", question.question, answer);
        if text.len() > MAX_CONVERSATION_MESSAGE_BYTES {
            let mut end = MAX_CONVERSATION_MESSAGE_BYTES;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
        }
        let key = format!("question-answer:{}", question.id);
        let turn_id = idempotency::stable_id("conversation-turn", &key);
        let mode = ModeRequest::Legacy(PermissionLevel::Restricted);
        match self
            .conversations
            .start(&target, &turn_id, &text, None, mode.clone(), true)
        {
            Ok(_) => {}
            Err(ConversationError::TurnRunning { .. }) => {
                let queued_id = idempotency::stable_id("conversation-queued", &key);
                if let Err(error) = self
                    .conversations
                    .enqueue(&target, &queued_id, &key, &text, None, &mode, true)
                {
                    internal("decisions", &error);
                }
            }
            Err(error) => {
                internal("decisions", &error);
            }
        }
    }

    /// Writes the parent-channel fact for a question on a coordinator's task (DPES-1108 phase
    /// 7). The id derives from the question and the fact, so a replay writes it once. The
    /// question itself is already committed, so a failed write is logged, never returned: the
    /// user's answer stands, and the fact is only lost from the report list. A worker's question
    /// gets its raised fact from the task's wait event instead.
    fn record_question_fact(&self, question: &DecisionQuestion, fact: CoordinatorFact) {
        let Some(task_id) = question.task_id.as_deref() else {
            return;
        };
        let owner = match self.store.task_supervisor(task_id) {
            Ok(Some((target, _))) => target,
            Ok(None) => return,
            Err(error) => {
                internal("decisions", &error);
                return;
            }
        };
        let recorded = self.store.record_coordinator_facts(&[NewCoordinatorFact {
            id: idempotency::stable_id("fact", &format!("{}:{}", question.id, fact.as_str())),
            target: owner,
            fact,
            task_id: task_id.to_owned(),
            key: question.key.clone(),
        }]);
        if let Err(error) = recorded {
            internal("decisions", &error);
        }
    }

    /// Executes an orchestrator's `decision.answer`: verifies the question is open and routed to
    /// this conversation's tier, closes it with the orchestrator's answer, logs the decision in
    /// `decision_log`, and wakes the scheduler so the waiting worker resumes.
    pub(super) fn orchestrator_answer_question(
        &self,
        question_id: &str,
        answer: &str,
        reason: &str,
        scope: &str,
        idempotency_key: &str,
    ) -> Result<String, super::actions::ActionError> {
        let Some(question) = self.store.decision_question(question_id)? else {
            return Err(RpcError::NotFound.into());
        };
        if !question.is_open() {
            return Err(RpcError::Conflict.into());
        }
        let target = super::wake::target_of(scope).ok_or(RpcError::InvalidParams)?;
        self.verify_question_ownership(&question, &target)?;
        let closed = self
            .store
            .answer_question_as_orchestrator(question_id, answer)
            .map_err(map_question_error)?;
        self.log_question_decision(
            &closed,
            &target,
            idempotency_key,
            "answered_question",
            &format!("answer: {answer} | reason: {reason}"),
        );
        self.record_question_fact(&closed, CoordinatorFact::QuestionAnswered);
        self.wake_resumes();
        Ok(format!("answered:{}", closed.id))
    }

    /// Executes an orchestrator's `decision.escalate`: verifies ownership, advances routing to the
    /// next tier (dispatching orchestrator -> global orchestrator -> user, unless `always_decide`
    /// forbids escalating to the user), logs the escalation, and wakes the global orchestrator when
    /// escalated there.
    pub(super) fn orchestrator_escalate_question(
        &self,
        question_id: &str,
        reason: &str,
        scope: &str,
        idempotency_key: &str,
    ) -> Result<String, super::actions::ActionError> {
        let Some(question) = self.store.decision_question(question_id)? else {
            return Err(RpcError::NotFound.into());
        };
        if !question.is_open() {
            return Err(RpcError::Conflict.into());
        }
        let target = super::wake::target_of(scope).ok_or(RpcError::InvalidParams)?;
        self.verify_question_ownership(&question, &target)?;
        let settings = self.store.orchestrator_settings()?;
        let next = escalate_question_routing(question.routing, settings.question_stance)
            .map_err(|_| super::actions::ActionError::Code("action_denied"))?;
        let updated = self
            .store
            .escalate_question(question_id, next)
            .map_err(map_question_error)?;
        self.log_question_decision(
            &updated,
            &target,
            idempotency_key,
            "escalated_question",
            &format!("to {}: {reason}", next.as_str()),
        );
        match next {
            QuestionRouting::GlobalOrchestrator => {
                let cursor = self.store.wake_cursor().unwrap_or(0);
                let task_id = updated.task_id.clone().unwrap_or_default();
                let notice = format!(
                    "Task {} escalated question {} from its dispatching orchestrator: {} (reason: {})",
                    task_id,
                    updated.id,
                    super::wake_events::redact(&updated.question),
                    super::wake_events::redact(reason),
                );
                let _ = self.store.record_wake_events(
                    &[NewWakeRecord {
                        scope: "conversation:global".to_owned(),
                        kind: WakeKind::WorkerNeedsDecision,
                        subject: task_id.clone(),
                        dedupe_key: format!("escalated:{}:global", updated.id),
                        notice,
                        needs_model: true,
                        stalled_task_id: None,
                        task_id: Some(task_id.clone()),
                    }],
                    settings.mode,
                    cursor,
                );
            }
            QuestionRouting::User => {
                self.record_question_fact(&updated, CoordinatorFact::QuestionRaised);
            }
            QuestionRouting::DispatchingOrchestrator => {}
        }
        Ok(format!("escalated:{}:{}", updated.id, next.as_str()))
    }

    /// Confirms that `target` is the orchestrator tier that currently owns `question`.
    fn verify_question_ownership(
        &self,
        question: &DecisionQuestion,
        target: &ConversationTarget,
    ) -> Result<(), super::actions::ActionError> {
        // Only a worker's question is routed to an orchestrator, and a worker's question names its task.
        let Some(task_id) = question.task_id.as_deref() else {
            return Err(RpcError::Forbidden.into());
        };
        match (question.routing, target) {
            (QuestionRouting::GlobalOrchestrator, ConversationTarget::Global) => Ok(()),
            (QuestionRouting::DispatchingOrchestrator, ConversationTarget::Project(project_id)) => {
                let owner = self.store.task_supervisor(task_id)?;
                if matches!(&owner, Some((CoordinatorTarget::Project(p), _)) if p == project_id) {
                    Ok(())
                } else {
                    Err(RpcError::Forbidden.into())
                }
            }
            (
                QuestionRouting::DispatchingOrchestrator,
                ConversationTarget::Workstream(workstream_id),
            ) => {
                let owner = self.store.task_supervisor(task_id)?;
                if matches!(&owner, Some((CoordinatorTarget::Workstream(w), _)) if w == workstream_id)
                {
                    Ok(())
                } else {
                    Err(RpcError::Forbidden.into())
                }
            }
            _ => Err(RpcError::Forbidden.into()),
        }
    }

    fn log_question_decision(
        &self,
        question: &DecisionQuestion,
        target: &ConversationTarget,
        idempotency_key: &str,
        decision: &str,
        detail: &str,
    ) {
        let (scope_kind, scope_id, workstream_id) = match target {
            ConversationTarget::Global => ("global", None, None),
            ConversationTarget::Project(id) => ("project", Some(id.clone()), None),
            ConversationTarget::Workstream(id) => {
                ("workstream", Some(id.clone()), Some(id.clone()))
            }
        };
        let record = DecisionRecord {
            id: idempotency::stable_id("decision", &format!("{decision}:{idempotency_key}")),
            scope_kind: scope_kind.to_owned(),
            scope_id,
            task_id: question.task_id.clone(),
            workstream_id,
            actor: "orchestrator".to_owned(),
            decision: decision.to_owned(),
            reason: Some(format!(
                "question {}: {}",
                question.id,
                super::wake_events::redact(detail)
            )),
            created_at_ms: crate::executor::unix_now_ms(),
        };
        if self.store.record_decision(&record).is_err() {
            self.config
                .diagnostics
                .warn("decisions", "question_decision_not_recorded", &[]);
        }
    }

    fn question_wire(&self, question: &DecisionQuestion, now_ms: i64) -> Value {
        // A task that cannot be read still lists its question: the user may need to reconcile it.
        let (task_title, project) = match question.task_id.as_deref() {
            Some(task_id) => self.store.get(task_id).map_or_else(
                |_| (String::new(), String::new()),
                |task| {
                    (
                        report_title(&task.contract.objective),
                        super::actions::project_code(&task.contract.project_id),
                    )
                },
            ),
            None => {
                let project = question
                    .scope
                    .as_deref()
                    .and_then(super::wake::target_of)
                    .and_then(|target| match target {
                        ConversationTarget::Project(project_id) => {
                            Some(super::actions::project_code(&project_id))
                        }
                        _ => None,
                    })
                    .unwrap_or_default();
                (String::new(), project)
            }
        };
        let state = match question.closing.as_ref().map(|closing| closing.kind) {
            None => "open",
            Some(ClosingKind::Answer) => "answered",
            Some(ClosingKind::Reconcile) => "reconciled",
        };
        json!({
            "id": question.id,
            "task_id": question.task_id,
            "task_title": task_title,
            "project": project,
            "scope": question.scope,
            "turn_id": question.turn_id,
            "question": question.question,
            "options": question.options,
            "recommended": question.recommended,
            "key": question.key,
            "raised_by": question.raised_by.as_str(),
            "routing": question.routing.as_str(),
            "state": state,
            "deferred_until": question
                .deferred_until
                .as_ref()
                .filter(|_| question.is_deferred_at(now_ms))
                .map(|(date, _)| date),
            "created_at": question.created_at,
            "closing": question.closing.as_ref().map(|closing| json!({
                "kind": closing.kind.as_str(),
                "text": closing.text,
                "recorded_at": closing.recorded_at,
            })),
        })
    }
}

/// A question refusal on the wire: no task or no question is `NotFound`, a closed question or
/// a taken id is `Conflict`, and text or a date the rules refuse is `InvalidParams`.
pub(super) fn map_question_error(error: StoreError) -> RpcError {
    match QuestionError::of(&error) {
        Some(QuestionError::NoTask) => RpcError::NotFound,
        Some(
            QuestionError::Closed | QuestionError::IdInUse | QuestionError::WorkerQuestionOpen,
        ) => RpcError::Conflict,
        Some(_) => RpcError::InvalidParams,
        None => map_store_error(error),
    }
}
