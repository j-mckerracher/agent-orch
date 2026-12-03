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
                self.pull_request_answered(&question, &request.answer);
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

    /// Under "always decide and log" (DPES-1108 Section G), hands each open question that is not the
    /// user's word back to the orchestrator that raised it. Runs at startup and when the setting is
    /// saved as always_decide; a question that needs the user's word stays in the user's review.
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
        let Ok(review) = self.store.open_questions_for_routing(QuestionRouting::User) else {
            self.config
                .diagnostics
                .warn("decisions", "reroute_questions_unread", &[]);
            return;
        };
        let keep: Vec<String> = review
            .into_iter()
            .filter(|question| ask_needs_user_word(&question.question, &question.options))
            .map(|question| question.id)
            .collect();
        if self
            .store
            .reroute_open_orchestrator_questions_for_always_decide(&keep)
            .is_err()
        {
            self.config
                .diagnostics
                .warn("decisions", "reroute_failed", &[]);
        }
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
        match self.conversations.start(
            &target,
            &turn_id,
            &text,
            None,
            mode.clone(),
            true,
            Vec::new(),
            Vec::new(),
        ) {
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

    /// Where a question is held for the purpose of who may act on it. A question held for the
    /// dispatching orchestrator whose task no longer has one (unlinked from its workstream, or its
    /// coordinator removed) belongs to the global orchestrator, so it is never left with nobody.
    pub(super) fn effective_routing(
        &self,
        question: &DecisionQuestion,
    ) -> Result<QuestionRouting, super::actions::ActionError> {
        if question.routing != QuestionRouting::DispatchingOrchestrator {
            return Ok(question.routing);
        }
        let supervised = match question.task_id.as_deref() {
            Some(task_id) => self.store.task_supervisor(task_id)?.is_some(),
            None => false,
        };
        Ok(if supervised {
            QuestionRouting::DispatchingOrchestrator
        } else {
            QuestionRouting::GlobalOrchestrator
        })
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
            ConversationTarget::Project(id) => ("project", Some(id.clone()), None),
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
        // The stance the question was raised under, not the setting now: a later change of the
        // setting does not change the rules for a question that is already open.
        let next =
            escalate_question_routing(held, question.stance).map_err(|_| RpcError::Forbidden)?;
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
            QuestionRouting::GlobalOrchestrator => {
                let task_id = updated.task_id.clone().unwrap_or_default();
                // Ids only: the question text and the reason are untrusted and can be long. The
                // global orchestrator reads the question from its own snapshot.
                let notice = format!(
                    "Question {} of task {} was escalated to the global orchestrator.",
                    updated.id,
                    cut_chars(&task_id, 64),
                );
                let record = NewWakeRecord {
                    scope: "conversation:global".to_owned(),
                    kind: WakeKind::WorkerNeedsDecision,
                    subject: cut_chars(&task_id, 128),
                    dedupe_key: format!("escalated:{}:global", updated.id),
                    notice,
                    needs_model: true,
                    stalled_task_id: None,
                    task_id: Some(task_id),
                };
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
        // Only a worker's question is routed to an orchestrator, and a worker's question names its task.
        let Some(task_id) = question.task_id.as_deref() else {
            return Err(RpcError::Forbidden.into());
        };
        match (self.effective_routing(question)?, target) {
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

/// The id of the decision-log row of an orchestrator's act on a question, from the action's key.
fn question_audit_id(decision: &str, idempotency_key: &str) -> String {
    idempotency::stable_id("decision", &format!("{decision}:{idempotency_key}"))
}

/// `text` cut to at most `limit` characters.
fn cut_chars(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

/// Stems of the words that name a decision only the user makes: an action that needs the user's
/// word (discard, merge, remove), a sign-in or credential, or spend or publishing. A word that
/// starts with a stem matches. A cancel is the orchestrator's own call.
const USER_WORD_STEMS: &[&str] = &[
    "discard",
    "merge",
    "remov",
    "delet",
    "login",
    "signin",
    "credential",
    "authenticat",
    "password",
    "token",
    "secret",
    "apikey",
    "spend",
    "budget",
    "billing",
    "cost",
    "publish",
    "deploy",
    "releas",
];

/// Two-word phrases of the same kind, as their words in order.
const USER_WORD_PHRASES: &[(&str, &str)] = &[("sign", "in"), ("log", "in"), ("api", "key")];

/// Whether an orchestrator's question is one only the user answers under "always decide and log"
/// (DPES-1108 Section G): it names an action that needs the user's word, a sign-in or credential,
/// or spend or publishing. Whole words match, ignoring case, in the question and in each option's
/// label and description.
pub(crate) fn ask_needs_user_word(question: &str, options: &[QuestionOption]) -> bool {
    std::iter::once(question)
        .chain(options.iter().flat_map(|option| {
            std::iter::once(option.label.as_str()).chain(option.description.as_deref())
        }))
        .any(|text| {
            let words: Vec<String> = text
                .split(|c: char| !c.is_alphanumeric())
                .filter(|word| !word.is_empty())
                .map(str::to_lowercase)
                .collect();
            words
                .iter()
                .any(|word| USER_WORD_STEMS.iter().any(|stem| word.starts_with(*stem)))
                || words.windows(2).any(|pair| {
                    USER_WORD_PHRASES
                        .iter()
                        .any(|(first, second)| pair[0] == *first && pair[1] == *second)
                })
        })
}
