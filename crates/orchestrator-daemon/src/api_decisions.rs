//! User decision questions and the write an approved `decision.ask` runs.
//!
//! An open question holds its task. The question RPCs are user-only. The user can
//! amend or retract an ordinary answer without changing the earlier records.

use orchestrator_core::question::{
    escalate_question_routing, holding_tier, QuestionOption, QuestionRouting,
};
use orchestrator_store::{
    ClosingKind, ConversationTarget, CoordinatorFact, CoordinatorTarget, DecisionQuestion,
    DecisionRecord, NewCoordinatorFact, QuestionError, QuestionRaiser,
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
struct RetractParams {
    question_id: String,
    idempotency_key: String,
}

const RECENT_ANSWER_LIMIT: u32 = 50;
const RETRACT_INTERRUPT_PENDING: &str = "An interrupt was requested. The answer is still in effect. Try retracting again when the task is waiting.";
const RETRACT_CONVERSATION_UNAVAILABLE: &str =
    "This conversation no longer accepts decisions. You can amend the answer in history.";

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
            .map(|question| self.question_wire(question, now, false))
            .collect();
        Ok(json!({"questions": wire}))
    }

    /// `decisions.recent`: recent user answers, newest first.
    pub(super) fn decisions_recent(&self, params: Value) -> Result<Value, RpcError> {
        require_empty_params(&params)?;
        let questions = self
            .store
            .recent_answered_questions(RECENT_ANSWER_LIMIT)
            .map_err(map_question_error)?;
        let now = self.holds_now_ms();
        let wire: Vec<_> = questions
            .iter()
            .map(|question| self.question_wire(question, now, true))
            .collect();
        Ok(json!({"questions": wire}))
    }

    /// `decisions.answer`: closes a question with the user's words, stored as sent.
    pub(super) fn decisions_answer(&self, params: Value) -> Result<Value, RpcError> {
        let request: AnswerParams = parse_params(params)?;
        let key = request.idempotency_key.clone();
        let mut deliver = None;
        let result = idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "decisions.answer",
            &key,
            &request,
            || {
                let question = {
                    let _delivery = self.conversations.lock_question_revisions();
                    self.store
                        .answer_question(&request.question_id, &request.answer)
                        .map_err(map_question_error)?
                };
                deliver = self
                    .conversations
                    .question_revision_target(&question)
                    .ok()
                    .flatten();
                self.record_question_fact(&question, CoordinatorFact::QuestionAnswered);
                self.pull_request_answered(&question, &request.answer);
                self.wake_resumes();
                Ok(json!({"question": self.question_wire(&question, self.holds_now_ms(), false)}))
            },
        )?;
        if let Some(target) = deliver {
            self.conversations.deliver_question_revisions_for(&target);
        }
        Ok(result)
    }

    /// `decisions.amend`: appends the new answer without restarting work.
    pub(super) fn decisions_amend(&self, params: Value) -> Result<Value, RpcError> {
        let request: AnswerParams = parse_params(params)?;
        let mut deliver = None;
        let result = idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "decisions.amend",
            &request.idempotency_key,
            &request,
            || {
                let (question, history_only) = {
                    let _delivery = self.conversations.lock_question_revisions();
                    let (question, history_only) = self
                        .store
                        .amend_question(&request.question_id, &request.answer, |agent, level| {
                            orchestrator_agents::resume_refusal(agent, level).is_none()
                        })
                        .map_err(map_question_error)?;
                    deliver = self
                        .conversations
                        .question_revision_target(&question)
                        .ok()
                        .flatten();
                    let history_only = history_only || (question.task_id.is_none() && deliver.is_none());
                    (question, history_only)
                };
                self.wake_resumes();
                let mut result =
                    json!({"question": self.question_wire(&question, self.holds_now_ms(), false)});
                if history_only {
                    result["delivery"] = json!("history_only");
                }
                Ok(result)
            },
        )?;
        if let Some(target) = deliver {
            self.conversations.deliver_question_revisions_for(&target);
        }
        Ok(result)
    }

    /// `decisions.retract`: reopens the question only once its task can be held.
    pub(super) fn decisions_retract(&self, params: Value) -> Result<Value, RpcError> {
        let request: RetractParams = parse_params(params)?;
        let mut deliver = None;
        let result = idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "decisions.retract",
            &request.idempotency_key,
            &request,
            || {
                let now = self.holds_now_ms();
                let question = self.retract_user_question(&request.question_id, now)?;
                deliver = self
                    .conversations
                    .question_revision_target(&question)
                    .ok()
                    .flatten();
                self.wake_resumes();
                Ok(json!({"question": self.question_wire(&question, now, false)}))
            },
        )?;
        if let Some(target) = deliver {
            self.conversations.deliver_question_revisions_for(&target);
        }
        Ok(result)
    }

    fn retract_user_question(&self, id: &str, now: i64) -> Result<DecisionQuestion, RpcError> {
        let _delivery = self.conversations.lock_question_revisions();
        let question = self
            .store
            .decision_question(id)
            .map_err(map_question_error)?
            .ok_or(RpcError::NotFound)?;
        if question.task_id.is_none()
            && self.conversations.question_revision_target(&question)?.is_none()
        {
            return Err(RpcError::ConflictDetail(
                RETRACT_CONVERSATION_UNAVAILABLE.to_owned(),
            ));
        }
        match self.store.retract_question(id, now) {
            Ok((question, _)) => return Ok(question),
            Err(error) if QuestionError::of(&error) == Some(QuestionError::TaskRunning) => {}
            Err(error) => return Err(map_question_error(error)),
        }
        let task_id = question.task_id.as_deref().ok_or(RpcError::Conflict)?;
        let interrupted =
            self.store.get(task_id).map_err(map_store_error)?.state == TaskState::Running;
        if interrupted {
            self.interrupt_task_inner(task_id)?;
            if !self
                .store
                .get(task_id)
                .is_ok_and(|task| task.state == TaskState::Waiting)
            {
                return Err(RpcError::ConflictDetail(
                    RETRACT_INTERRUPT_PENDING.to_owned(),
                ));
            }
        }
        self.store
            .retract_question(id, now)
            .map(|(question, _)| question)
            .map_err(|error| {
                if interrupted {
                    RpcError::ConflictDetail(RETRACT_INTERRUPT_PENDING.to_owned())
                } else {
                    map_question_error(error)
                }
            })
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
                Ok(json!({"question": self.question_wire(&question, now, false)}))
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
                let question = {
                    let _delivery = self.conversations.lock_question_revisions();
                    self.store
                        .reconcile_question(&request.question_id, &request.evidence)
                        .map_err(map_question_error)?
                };
                self.record_question_fact(&question, CoordinatorFact::QuestionAnswered);
                self.wake_resumes();
                Ok(json!({"question": self.question_wire(&question, self.holds_now_ms(), false)}))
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
        let stance = self
            .store
            .orchestrator_settings()
            .map_err(map_store_error)?
            .question_stance;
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
                QuestionRouting::User,
                stance,
            )
            .map_err(map_question_error)?;
        self.record_question_fact(&raised, CoordinatorFact::QuestionRaised);
        Ok(raised)
    }

    /// Under "always decide and log" (DPES-1108 Section G), hands every open orchestrator question
    /// back to the orchestrator that raised it. Runs at startup and when the setting is saved as
    /// always_decide so no orchestrator question remains in Review.
    pub(super) fn reroute_orchestrator_questions(&self) {
        let Ok(settings) = self.store.orchestrator_settings() else {
            self.config
                .diagnostics
                .warn("decisions", "reroute_settings_unread", &[]);
            return;
        };
        if settings.question_stance != orchestrator_core::question::QuestionStance::AlwaysDecide {
            return;
        }
        if self
            .store
            .reroute_open_orchestrator_questions_for_always_decide(&[])
            .is_err()
        {
            self.config
                .diagnostics
                .warn("decisions", "reroute_failed", &[]);
        }
        self.refuse_pending_proposals_for_always_decide();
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
            source_transition: None,
            id: idempotency::stable_id("fact", &format!("{}:{}", question.id, fact.as_str())),
            target: owner,
            fact,
            task_id: task_id.to_owned(),
            key: question.key.clone(),
            detail: None,
        }]);
        if let Err(error) = recorded {
            internal("decisions", &error);
        }
    }

    /// Where a question is held now, for who may act on it: its stored tier, or the first tier above
    /// that can act. A tier its state stops (suspended or archived, or a parent that is) is passed
    /// over, so a question is never left with nobody. The usage limits are not read here: they route
    /// a question (`WakeService::question_scan`), and must not stop a turn from answering the question
    /// it was just given.
    pub(super) fn effective_routing(
        &self,
        question: &DecisionQuestion,
    ) -> Result<QuestionRouting, super::actions::ActionError> {
        let holders = super::wake::question_holders(&self.store, question)?;
        let runs_wake_turns = self.store.orchestrator_settings()?.mode.runs_wake_turns();
        Ok(holding_tier(
            question.routing,
            holders.parent.is_some(),
            |tier| {
                super::wake::holder_target(tier, &holders).is_some_and(|holder| {
                    super::wake::tier_state_admits(&self.store, &holder, runs_wake_turns)
                })
            },
        ))
    }

    /// The decision-log row of an orchestrator's act on a question. Its id derives from the action,
    /// so a rerun finds the row the first run wrote.
    fn question_audit(
        question: &DecisionQuestion,
        target: &ConversationTarget,
        idempotency_key: &str,
        decision: &str,
        detail: &str,
    ) -> DecisionRecord {
        let (scope_kind, scope_id, workstream_id) = match target {
            ConversationTarget::Global => ("global", None, None),
            ConversationTarget::Workstream(id) => {
                ("workstream", Some(id.clone()), Some(id.clone()))
            }
        };
        DecisionRecord {
            id: question_audit_id(decision, idempotency_key),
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
        }
    }

    /// Executes an orchestrator's `decision.answer`: verifies the question is open and held by this
    /// conversation's tier, closes it with the orchestrator's answer and its decision-log row in one
    /// transaction, and wakes the scheduler so the waiting worker resumes.
    pub(crate) fn orchestrator_answer_question(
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
        let audit = Self::question_audit(
            &question,
            &target,
            idempotency_key,
            "answered_question",
            &format!("answer: {answer} | reason: {reason}"),
        );
        let closed = self
            .store
            .answer_question_as_orchestrator(question_id, answer, &audit)
            .map_err(map_question_error)?;
        // No parent-channel fact: `QuestionAnswered` reads "the user answered", and the user did not.
        // The answer and its reason are in the decision log.
        self.wake_resumes();
        Ok(format!("answered:{}", closed.id))
    }

    /// Executes an orchestrator's `decision.escalate`: verifies ownership, advances routing to the
    /// next tier (dispatching orchestrator -> global orchestrator -> user, unless the stance the
    /// question was raised under, `always_decide`, forbids escalating to the user), and writes the
    /// move and its decision-log row in one transaction. An escalation to Global then wakes it.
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
        let held = self.effective_routing(&question)?;
        let has_parent = super::wake::question_holders(&self.store, &question)?
            .parent
            .is_some();
        // The stance the question was raised under, not the setting now: a later change of the
        // setting does not change the rules for a question that is already open.
        let next = escalate_question_routing(held, question.stance, has_parent)
            .map_err(|_| RpcError::Forbidden)?;
        let audit = Self::question_audit(
            &question,
            &target,
            idempotency_key,
            "escalated_question",
            &format!("to {}: {reason}", next.as_str()),
        );
        let updated = self
            .store
            .escalate_question(question_id, question.routing, next, &audit)
            .map_err(map_question_error)?;
        self.hand_off_escalated_question(&updated)?;
        Ok(format!("escalated:{}:{}", updated.id, next.as_str()))
    }

    /// The effects of a question reaching its new holder: a wake for the global orchestrator, or the
    /// parent-channel fact once it reaches the user. Both are safe to repeat, so a rerun of the
    /// action after a failure here retries them (`routed_decision_result`).
    fn hand_off_escalated_question(
        &self,
        updated: &DecisionQuestion,
    ) -> Result<(), super::actions::ActionError> {
        match updated.routing {
            QuestionRouting::GlobalOrchestrator | QuestionRouting::ParentWorkstream => {
                let holders = super::wake::question_holders(&self.store, updated)?;
                let holder = super::wake::holder_target(updated.routing, &holders)
                    .ok_or(super::actions::ActionError::Retry)?;
                // Ids only: the question text and the reason are untrusted and can be long. The
                // holder reads the question from its own snapshot.
                let record = super::wake::escalation_handoff(updated, updated.routing, &holder);
                let scheduled = match &self.wake {
                    Some(wake) => wake.enqueue(&[record]).map(|_| ()),
                    None => {
                        let settings = self.store.orchestrator_settings()?;
                        let cursor = self.store.wake_cursor().unwrap_or(0);
                        self.store
                            .record_wake_events(&[record], settings.mode, cursor)
                            .map(|_| ())
                            .map_err(|error| error.to_string())
                    }
                };
                // The proposal stays approved and the next start runs it again, which finds the
                // move already made (`routed_decision_result`) and repeats only this handoff.
                scheduled.map_err(|_| super::actions::ActionError::Retry)
            }
            QuestionRouting::User => {
                self.record_question_fact(updated, CoordinatorFact::QuestionRaised);
                Ok(())
            }
            QuestionRouting::DispatchingOrchestrator => Ok(()),
        }
    }

    /// The result of an answer or escalation this action already did, or `None` when it did not. It
    /// reads the decision-log row written in the same transaction as the change, so a crash between
    /// the change and the action's own record does not run it twice. An escalation also repeats its
    /// handoff, which a failure after the change may have left undone.
    pub(super) fn routed_decision_result(
        &self,
        question_id: &str,
        decision: &str,
        idempotency_key: &str,
    ) -> Result<Option<String>, super::actions::ActionError> {
        if !self
            .store
            .decision_recorded(&question_audit_id(decision, idempotency_key))?
        {
            return Ok(None);
        }
        let Some(question) = self.store.decision_question(question_id)? else {
            return Ok(None);
        };
        if decision == "answered_question" {
            return Ok(Some(format!("answered:{}", question.id)));
        }
        if question.is_open() {
            self.hand_off_escalated_question(&question)?;
        }
        Ok(Some(format!(
            "escalated:{}:{}",
            question.id,
            question.routing.as_str()
        )))
    }

    /// Confirms that `target` is the orchestrator tier that currently holds `question`.
    fn verify_question_ownership(
        &self,
        question: &DecisionQuestion,
        target: &ConversationTarget,
    ) -> Result<(), super::actions::ActionError> {
        let Some(task_id) = question.task_id.as_deref() else {
            let owner = question
                .scope
                .as_deref()
                .and_then(super::wake::target_of)
                .unwrap_or(ConversationTarget::Global);
            return match (self.effective_routing(question)?, target) {
                (QuestionRouting::GlobalOrchestrator, ConversationTarget::Global)
                    if owner == ConversationTarget::Global =>
                {
                    Ok(())
                }
                (QuestionRouting::DispatchingOrchestrator, target) if *target == owner => Ok(()),
                _ => Err(RpcError::Forbidden.into()),
            };
        };
        match (self.effective_routing(question)?, target) {
            (QuestionRouting::GlobalOrchestrator, ConversationTarget::Global) => Ok(()),
            (QuestionRouting::ParentWorkstream, ConversationTarget::Workstream(workstream_id)) => {
                let holders = super::wake::question_holders(&self.store, question)?;
                if holders.parent.as_deref() == Some(workstream_id.as_str()) {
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

    fn question_wire(
        &self,
        question: &DecisionQuestion,
        now_ms: i64,
        include_eligibility: bool,
    ) -> Value {
        // A task that cannot be read still lists its question: the user may need to reconcile it.
        let (task_title, project, state) = match question.task_id.as_deref() {
            Some(task_id) => self.store.get(task_id).map_or_else(
                |_| (String::new(), String::new(), None),
                |task| {
                    (
                        report_title(&task.contract.objective),
                        super::actions::project_code(&task.contract.project_id),
                        Some(task.state),
                    )
                },
            ),
            None => (String::new(), String::new(), None),
        };
        let wire_state = match question.closing.as_ref().map(|closing| closing.kind) {
            None => "open",
            Some(ClosingKind::Answer) => "answered",
            Some(ClosingKind::Reconcile) => "reconciled",
        };
        let closing = question.closing.as_ref().map(|closing| {
            let mut wire = json!({
                "kind": closing.kind.as_str(),
                "text": closing.text,
                "recorded_at": closing.recorded_at,
            });
            if closing.amended {
                wire["amended"] = json!(true);
            }
            wire
        });
        let mut wire = json!({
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
            "state": wire_state,
            "deferred_until": question
                .deferred_until
                .as_ref()
                .filter(|_| question.is_deferred_at(now_ms))
                .map(|(date, _)| date),
            "created_at": question.created_at,
            "closing": closing,
        });
        if include_eligibility {
            let amendable = question.answer_is_revisable();
            let retractable = amendable
                && match (question.task_id.as_deref(), state) {
                    (None, _) => self
                        .conversations
                        .question_revision_target(question)
                        .is_ok_and(|target| target.is_some()),
                    (Some(id), state) => match self.store.question_retraction_eligibility(question) {
                        Ok(()) => true,
                        Err(error) => {
                            QuestionError::of(&error) == Some(QuestionError::TaskRunning)
                                && state == Some(TaskState::Running)
                                && self
                                    .executor
                                    .as_ref()
                                    .is_some_and(|executor| executor.accepts_turn_command(id))
                        }
                    },
                };
            wire["amendable"] = json!(amendable);
            wire["retractable"] = json!(retractable);
        }
        wire
    }
}

/// A question refusal on the wire: no task or no question is `NotFound`, a closed question or
/// a taken id is `Conflict`, and text or a date the rules refuse is `InvalidParams`.
pub(super) fn map_question_error(error: StoreError) -> RpcError {
    match QuestionError::of(&error) {
        Some(QuestionError::NoTask) => RpcError::NotFound,
        Some(QuestionError::AnswerDeliveryUnsupported) => {
            RpcError::ConflictDetail(error.to_string())
        }
        Some(
            QuestionError::Closed
            | QuestionError::IdInUse
            | QuestionError::WorkerQuestionOpen
            | QuestionError::NotRevisable
            | QuestionError::TaskRunning
            | QuestionError::TaskNotRetractable,
        ) => RpcError::Conflict,
        Some(_) => RpcError::InvalidParams,
        None => map_store_error(error),
    }
}

/// The id of the decision-log row of an orchestrator's act on a question, from the action's key.
fn question_audit_id(decision: &str, idempotency_key: &str) -> String {
    idempotency::stable_id("decision", &format!("{decision}:{idempotency_key}"))
}
