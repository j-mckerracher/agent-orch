//! Autonomous actions (DPES-1108 phase 5, plan 5.5).
//!
//! A completed turn's block is stored as cards, exactly as before. Right after, the daemon's
//! autonomy pass looks at that turn's own new cards once, in block order, and runs each one the
//! authority model lets the orchestrator run on its own: it approves the card with the actor
//! `agent` and executes it through the same path a user approval takes. Everything else stays a
//! card for the user, except under "always decide and log": there a card that does not need the
//! user's word is refused back to its orchestrator with the reason, so it decides another way and
//! the user's review holds only what needs the user. The pass looks at a turn once: a card it
//! leaves is never picked up later, so turning the switch back on does not run old cards, and a
//! stop before the pass leaves the cards pending, which is the safe direction.
//!
//! The bounds (the guard for "never widens"):
//! - the user's `autonomous_actions` setting is on;
//! - the kind is [`ActionAuthority::Autonomous`] and [`autonomy_check`] passes, at most
//!   `MAX_AUTONOMOUS_PER_TURN` per turn;
//! - the turn completed and fetched no web content: a user message or a wake opened it, and
//!   reading an agent's report does not take that authority away (DPES-1108 phase 8);
//! - a task's project is registered and not removed, and a named task exists in such a project;
//!   work is routed only to such a project whose coordinator is active, and one routed request
//!   starts at most `MAX_AUTONOMOUS_TASKS_PER_REQUEST` tasks on its own;
//! - a workstream's work runs only in the repositories it declares: a task, retry or link that
//!   writes in another repository stays a card, even under "always decide and log";
//! - the approve-time re-checks a user approval makes (envelope, promotion) pass;
//! - a task the orchestrator starts cites its user turn or its wake as its origin, or, for a
//!   coordinator's task, the open routed request it serves; written before the task is admitted
//!   (`ProposeExec::run`), and the store refuses any other origin.
//!
//! Capacity caps, the load gate, the wake budget and attempt limits are not touched: a task the
//! orchestrator starts is queued like any other, and a wake turn runs only inside the budget.
//!
//! [`ActionAuthority::Autonomous`]: orchestrator_core::orchestrator_action::ActionAuthority

use orchestrator_core::orchestrator_action::{
    autonomy_check_with, Action, ActionAuthority, AutonomyRefusal, MAX_AUTONOMOUS_TASKS_PER_REQUEST,
};
use orchestrator_core::question::QuestionStance;
use orchestrator_store::{
    ActionProposal, ProposalState, TaskOverride, TurnState, TurnTrigger, WorkstreamStoreError,
};

use super::actions::{project_name, ALWAYS_DECIDE_REFUSED};
use super::conversation_runtime::level_may_act_unattended;
use super::projects_defaults::{envelope_for, project_id_for_code};
use super::*;

/// The approver an autonomous run records: the orchestrator agent itself. Its proposal names the
/// turn, so the audit trail ties every such approval to the turn that issued it.
pub(super) const AUTONOMOUS_ACTOR: &str = "agent";
/// Failure code of an autonomous approval the restart path finds the switch turned off for.
const AUTONOMY_OFF: &str = "autonomy_off";

/// The approver a wake turn's autonomous run records: the wake's own agent, which acts with the
/// user's authority (DPES-1108 phase 8). Its proposal names the wake turn, as `AUTONOMOUS_ACTOR`'s
/// does.
pub(super) const WAKE_AUTONOMOUS_ACTOR: &str = "wake";

/// Whether `actor` is an autonomous approver: the orchestrator agent or a wake's agent.
pub(super) fn is_autonomous_actor(actor: &str) -> bool {
    actor == AUTONOMOUS_ACTOR || actor == WAKE_AUTONOMOUS_ACTOR
}

const LOG: &str = "autonomy";

/// What a card refused back under "always decide and log" tells its orchestrator, by the reason the
/// pass would have left it to the user. The orchestrator reads it in its next turn's app state.
const TURN_CAP_DETAIL: &str = "Always decide and log: this reply already ran the most actions one reply may run on its own, so this one is refused instead of sent to Review. Propose it again in a later reply if it is still needed.";
const REQUEST_FULL_DETAIL: &str = "Always decide and log: this routed request already started the most tasks one request may start on its own, so this task is refused instead of sent to Review. Do not propose more for it: follow up on the tasks it started, or answer it with coordinator.report.";
const OUT_OF_BOUNDS_DETAIL: &str = "Always decide and log: the daemon will not run this on its own, because its project is not registered or is removed or archived, or the task, question or workstream it names is gone or not yours to act on. It is refused instead of sent to Review. Decide another way, or report what blocks it.";
const REVISE_DETAIL: &str = "Always decide and log: task.revise is refused instead of sent to Review. Decide yourself: if the task's worker is running or waiting, send the new instruction with task.message; if the task has not started and a replacement may start, cancel it and propose the revised task; otherwise leave the task as it is and report what it misses.";
const HOLD_DETAIL: &str = "Always decide and log: decision.hold hides the user's cards, so it is refused. Decide the item yourself.";
const USER_WORD_DETAIL: &str = "Always decide and log: this action needs the user's word and cannot run on its own, so it is refused instead of sent to Review. Decide another way, or report what needs the user in chat.";
const PULL_REQUEST_DETAIL: &str = "Always decide and log: this pull-request task cannot start unattended under current settings, so it is refused instead of sent to Review. Choose a local delivery mode or report what blocks it in chat.";
const ELEVATED_PERMISSION_DETAIL: &str = "Always decide and log: this task's permission level cannot start unattended under current settings, so it is refused instead of sent to Review. Choose an allowed permission level or report what blocks it in chat.";
const WORK_ITEM_DETAIL: &str = "Always decide and log: a task with a work item cannot start unattended, so it is refused instead of sent to Review. Report what blocks it in chat instead of dropping the work item.";
const WEB_CONTENT_DETAIL: &str = "Always decide and log: this reply read web content or an attached file and cannot run actions on its own, so this card is refused instead of sent to Review. Report the blocker in chat; do not retry the action unattended.";
const AUTONOMOUS_OFF_DETAIL: &str = "Always decide and log: autonomous actions are turned off, so this card cannot run on its own and is refused instead of sent to Review. Report what you want done in chat.";
const WORK_PAUSED_DETAIL: &str = "Always decide and log: work is paused, so this card cannot run on its own and is refused instead of sent to Review. Wait for work to resume, or report what is ready in chat.";
const PENDING_SWEEP_DETAIL: &str = "Always decide and log: pending proposals cannot wait in Review while always decide and log is active, so this card is refused back to its orchestrator. Decide another way or report what blocks it in chat.";
const UNDECLARED_REPOSITORY_DETAIL: &str = "Always decide and log: this workstream does not declare that repository, so this card cannot run on its own and is refused instead of sent to Review. Report the missing repository in chat so the user can declare it.";

/// A card the pass will refuse back under "always decide and log" once no standing grant took it:
/// the card, its denial key and the words that say why.
type Leftover = (ActionProposal, &'static str, Option<String>);

/// Why a card the pass did not run is refused back to its orchestrator under "always decide and
/// log" instead of waiting in Review. Total over `AutonomyRefusal`, so no unrun card leaks into
/// the Review queue.
fn decide_it_yourself(action: &Action, refusal: AutonomyRefusal) -> &'static str {
    match refusal {
        AutonomyRefusal::TurnCap => TURN_CAP_DETAIL,
        AutonomyRefusal::UserWord => match action {
            Action::TaskRevise(_) => REVISE_DETAIL,
            Action::DecisionHold(_) => HOLD_DETAIL,
            _ => USER_WORD_DETAIL,
        },
        AutonomyRefusal::PullRequest => PULL_REQUEST_DETAIL,
        AutonomyRefusal::ElevatedPermission => ELEVATED_PERMISSION_DETAIL,
        AutonomyRefusal::WorkItem => WORK_ITEM_DETAIL,
        AutonomyRefusal::NoUserOrigin | AutonomyRefusal::WebContentRead => WEB_CONTENT_DETAIL,
        AutonomyRefusal::UndeclaredRepository => UNDECLARED_REPOSITORY_DETAIL,
    }
}

/// What a completed turn may run on its own (see `DaemonApi::turn_authority`).
#[derive(Clone, Copy)]
pub(super) struct TurnAuthority {
    /// The approver its autonomous approvals record: the wake's agent or the orchestrator.
    pub(super) actor: &'static str,
    /// Whether it may cite its user words. False once it fetched web content.
    pub(super) from_user: bool,
}

/// The repository a card's workstream does not declare, as the card shows it: the workstream, and
/// the project by its code and folder name, never its path.
pub(super) struct UndeclaredRepository {
    pub(super) workstream_id: String,
    pub(super) workstream_title: String,
    pub(super) workstream_revision: i64,
    pub(super) project_code: String,
    pub(super) project_name: String,
}

impl DaemonApi {
    /// Runs the autonomous actions of every turn queued since the last pass. Called by the matcher
    /// thread before its grant pass.
    pub(super) fn autonomy_tick(&self, now_ms: u64) {
        for turn in self.conversations.take_completed_turns() {
            self.run_autonomous(&turn.turn_id, &turn.proposals, now_ms);
        }
    }

    /// Runs, for one completed turn, each of `proposals` the bounds allow, in block order, and
    /// returns how many it approved. A card it does not run stays pending for the user, except
    /// under "always decide and log", where every unrun card that no standing grant takes is
    /// refused back to its orchestrator with the reason so nothing waits in Review.
    pub(super) fn run_autonomous(&self, turn_id: &str, proposals: &[String], now_ms: u64) -> usize {
        let (policy, always_decide, may_execute, work_paused) =
            match self.store.orchestrator_settings() {
                Ok(settings) => (
                    settings.unattended_task_policy(),
                    settings.question_stance == QuestionStance::AlwaysDecide,
                    settings.autonomous_actions && !settings.work_paused,
                    settings.work_paused,
                ),
                Err(_) => {
                    self.config
                        .diagnostics
                        .warn(LOG, "autonomy_settings_unread", &[]);
                    return 0;
                }
            };
        if !may_execute {
            if always_decide {
                let actor = match self.turn_authority(turn_id) {
                    Ok(Some(authority)) => authority.actor,
                    _ => AUTONOMOUS_ACTOR,
                };
                let detail = if work_paused {
                    WORK_PAUSED_DETAIL
                } else {
                    AUTONOMOUS_OFF_DETAIL
                };
                let leftovers: Vec<Leftover> = proposals
                    .iter()
                    .filter_map(|id| self.store.action_proposal(id).ok().flatten())
                    .filter(|proposal| {
                        proposal.turn_id == turn_id
                            && proposal.state == ProposalState::Pending
                            && proposal.denial.is_none()
                    })
                    .map(|proposal| (proposal, ALWAYS_DECIDE_REFUSED, Some(detail.to_owned())))
                    .collect();
                self.refuse_back(leftovers, actor, now_ms, false);
            }
            return 0;
        }
        let authority = match self.turn_authority(turn_id) {
            Ok(Some(authority)) => authority,
            Ok(None) => return 0,
            Err(()) => {
                self.config
                    .diagnostics
                    .warn(LOG, "autonomy_turn_unread", &[]);
                return 0;
            }
        };
        // A turn that fetched web content acts on nothing on its own (DPES-1105 part 3b). Under
        // "always decide and log", its pending cards are refused back without running standing grants.
        if !authority.from_user {
            if always_decide {
                let leftovers: Vec<Leftover> = proposals
                    .iter()
                    .filter_map(|id| self.store.action_proposal(id).ok().flatten())
                    .filter(|proposal| {
                        proposal.turn_id == turn_id
                            && proposal.state == ProposalState::Pending
                            && proposal.denial.is_none()
                    })
                    .map(|proposal| {
                        (
                            proposal,
                            ALWAYS_DECIDE_REFUSED,
                            Some(WEB_CONTENT_DETAIL.to_owned()),
                        )
                    })
                    .collect();
                self.refuse_back(leftovers, authority.actor, now_ms, false);
            }
            return 0;
        }
        let mut ran = 0;
        let mut leftovers: Vec<Leftover> = Vec::new();
        for id in proposals {
            let proposal = match self.store.action_proposal(id) {
                Ok(Some(proposal)) => proposal,
                Ok(None) => continue,
                Err(_) => {
                    self.config
                        .diagnostics
                        .warn(LOG, "autonomy_proposal_unread", &[]);
                    continue;
                }
            };
            // A card an earlier turn made, that this block only matched, is not this turn's.
            if proposal.turn_id != turn_id
                || proposal.state != ProposalState::Pending
                || proposal.denial.is_some()
            {
                continue;
            }
            let Ok(action) = serde_json::from_str::<Action>(&proposal.params_json) else {
                continue;
            };
            // A repository the workstream does not declare is checked before the turn cap so the
            // refusal names the undeclared repository instead of telling the orchestrator to retry.
            match self.undeclared_repository_bound(&proposal, &action) {
                Ok(None) => {}
                Ok(Some(_)) => {
                    if always_decide {
                        leftovers.push((
                            proposal,
                            ALWAYS_DECIDE_REFUSED,
                            Some(UNDECLARED_REPOSITORY_DETAIL.to_owned()),
                        ));
                    }
                    continue;
                }
                Err(()) => {
                    self.config
                        .diagnostics
                        .warn(LOG, "autonomy_bounds_unread", &[]);
                    continue;
                }
            }
            if let Err(refusal) = autonomy_check_with(&action, authority.from_user, ran, policy) {
                let detail = match refusal {
                    // A full request outlasts the reply, so it is the cause named.
                    AutonomyRefusal::TurnCap if matches!(self.request_full(&action), Ok(true)) => {
                        REQUEST_FULL_DETAIL
                    }
                    _ => decide_it_yourself(&action, refusal),
                };
                if always_decide {
                    leftovers.push((proposal, ALWAYS_DECIDE_REFUSED, Some(detail.to_owned())));
                }
                continue;
            }
            let outside = match (self.request_full(&action), self.inside_bounds(&action)) {
                (Ok(true), _) => Some(REQUEST_FULL_DETAIL),
                (Ok(false), Ok(false)) => Some(OUT_OF_BOUNDS_DETAIL),
                (Ok(false), Ok(true)) => None,
                (Err(()), _) | (_, Err(())) => {
                    self.config
                        .diagnostics
                        .warn(LOG, "autonomy_bounds_unread", &[]);
                    continue;
                }
            };
            if let Some(detail) = outside {
                if always_decide {
                    leftovers.push((proposal, ALWAYS_DECIDE_REFUSED, Some(detail.to_owned())));
                }
                continue;
            }
            let held = self
                .idempotency_gate
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            match self.store.orchestrator_settings() {
                Ok(settings) if settings.autonomous_actions && !settings.work_paused => {}
                Ok(_) => break,
                Err(_) => {
                    self.config
                        .diagnostics
                        .warn(LOG, "autonomy_settings_unread", &[]);
                    break;
                }
            }
            // The re-checks a user approval makes. A refusal leaves the card to the user, whose
            // approval meets the same check, so under "always decide and log" it is denied instead.
            let denied = match self.recheck_task_denial(&proposal) {
                Ok(None) => self.recheck_proposal_contract(&proposal),
                other => other,
            };
            match denied {
                Ok(None) => {}
                Ok(Some(denial)) => {
                    if always_decide {
                        let detail = self.refusal_detail(&proposal, denial);
                        leftovers.push((proposal, denial.as_str(), detail));
                    }
                    continue;
                }
                Err(_) => continue,
            }
            // A user who decided first, or a parent that did not run, refuses the approval.
            let Ok(approved) = self
                .store
                .approve_action_proposal(&proposal.id, authority.actor)
            else {
                continue;
            };
            self.record_decision(&approved, "approved", authority.actor, Some("run at once"));
            ran += 1;
            // A failure leaves the proposal approved; the next start finishes it.
            if self.execute_locked_at(&held, &approved, now_ms).is_err() {
                self.config
                    .diagnostics
                    .warn(LOG, "autonomy_execute_failed", &[]);
            }
        }
        self.refuse_back(leftovers, authority.actor, now_ms, true);
        ran
    }

    /// Under "always decide and log", refuses every pre-existing pending proposal back to its
    /// orchestrator without executing it so nothing stays in Review on startup or stance change.
    /// Callers either run before IPC starts or already hold `idempotency_gate` (`settings.set`).
    pub(super) fn refuse_pending_proposals_for_always_decide(&self) {
        let Ok(settings) = self.store.orchestrator_settings() else {
            return;
        };
        if settings.question_stance != QuestionStance::AlwaysDecide {
            return;
        }
        let Ok(pending) = self.store.pending_action_proposals(usize::MAX) else {
            self.config
                .diagnostics
                .warn(LOG, "always_decide_pending_sweep_unread", &[]);
            return;
        };
        let leftovers: Vec<Leftover> = pending
            .into_iter()
            .filter(|proposal| proposal.denial.is_none())
            .map(|proposal| {
                (
                    proposal,
                    ALWAYS_DECIDE_REFUSED,
                    Some(PENDING_SWEEP_DETAIL.to_owned()),
                )
            })
            .collect();
        self.deny_leftovers(leftovers, AUTONOMOUS_ACTOR);
    }

    /// Fails each leftover card back to its orchestrator with its denial and the words that say
    /// why, and logs the decision, so the card never waits in the user's review. When `try_grants`
    /// is true, standing grants try the cards first so a grant-covered card still runs. The stance
    /// is read again under the gate: a setting changed since the pass began, a user who decided
    /// first, or a history clear leaves a card as it is.
    fn refuse_back(&self, leftovers: Vec<Leftover>, actor: &str, now_ms: u64, try_grants: bool) {
        if leftovers.is_empty() {
            return;
        }
        if try_grants {
            self.grant_matcher_tick(now_ms);
        }
        let _held = self
            .idempotency_gate
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let still_decides = self
            .store
            .orchestrator_settings()
            .is_ok_and(|settings| settings.question_stance == QuestionStance::AlwaysDecide);
        if !still_decides {
            return;
        }
        self.deny_leftovers(leftovers, actor);
    }

    fn deny_leftovers(&self, leftovers: Vec<Leftover>, actor: &str) {
        for (proposal, denial, detail) in leftovers {
            if let Ok(denied) =
                self.store
                    .deny_action_proposal(&proposal.id, denial, detail.as_deref(), actor)
            {
                self.log_action_failed(&denied, denial, detail.as_deref());
                self.record_decision(&denied, "denied", actor, Some(denial));
            }
        }
    }

    /// What a completed turn may run on its own: the approver its autonomous approvals record, and
    /// whether it may cite its user words (`from_user`). `None` for a turn that is gone, did not
    /// complete, or has no permission level recorded.
    pub(super) fn turn_authority(&self, turn_id: &str) -> Result<Option<TurnAuthority>, ()> {
        let Some(turn) = self.store.conversation_turn(turn_id).map_err(|_| ())? else {
            return Ok(None);
        };
        if !turn.permission_level.is_some_and(level_may_act_unattended) {
            return Ok(None);
        }
        let Some(from_user) = self.user_origin_of(turn_id, &turn)? else {
            return Ok(None);
        };
        let actor = match turn.trigger {
            TurnTrigger::User => AUTONOMOUS_ACTOR,
            TurnTrigger::Wake => WAKE_AUTONOMOUS_ACTOR,
        };
        Ok(Some(TurnAuthority { actor, from_user }))
    }

    /// Whether a completed turn has user authority (`Some(true)`): a user message or a wake opened
    /// it, and it fetched no web content. Reading an agent's report does not take that away, for a
    /// user turn or a wake (DPES-1108 phase 8). `None` for a turn that did not complete.
    fn user_origin_of(
        &self,
        turn_id: &str,
        turn: &orchestrator_store::ConversationTurn,
    ) -> Result<Option<bool>, ()> {
        if turn.state != TurnState::Completed {
            return Ok(None);
        }
        let read_web = self.store.turn_read_web(turn_id).map_err(|_| ())?;
        Ok(Some(!read_web))
    }

    /// Whether `turn_id` is a completed wake turn that fetched no web content: the task a wake
    /// starts cites it as its origin (DPES-1108 phase 8).
    pub(super) fn wake_has_authority(&self, turn_id: &str) -> bool {
        let Ok(Some(turn)) = self.store.conversation_turn(turn_id) else {
            return false;
        };
        turn.trigger == TurnTrigger::Wake
            && turn.state == TurnState::Completed
            && matches!(self.store.turn_read_web(turn_id), Ok(false))
    }

    /// Whether `action` is a task for a routed request that already started its most tasks on its
    /// own; the store holds the same rule when the origin is written.
    fn request_full(&self, action: &Action) -> Result<bool, ()> {
        let Action::TaskPropose(propose) = action else {
            return Ok(false);
        };
        let Some(request) = &propose.request else {
            return Ok(false);
        };
        let started = self
            .store
            .routed_request_origin_count(request)
            .map_err(|_| ())?;
        Ok(started >= MAX_AUTONOMOUS_TASKS_PER_REQUEST)
    }

    /// The project bound: a task's project is registered and not removed, and a task the action
    /// names exists in such a project. Work is routed on its own only to a workstream that is not
    /// archived, or to one that a create earlier in the same pass made (the store refuses a route
    /// whose create did not run). The parser already lets only the global conversation route. The
    /// executions refuse most of these too; checking first keeps a refused action a card the user
    /// can read instead of a failed run.
    fn inside_bounds(&self, action: &Action) -> Result<bool, ()> {
        let project = match action {
            Action::TaskPropose(propose) => {
                match project_id_for_code(&self.store, &propose.project) {
                    Some(project) => project,
                    None => return Ok(false),
                }
            }
            Action::CoordinatorRoute(route) => {
                // A ref names the create that ran earlier in this pass, so it is in bounds here.
                let Some(workstream_id) = &route.workstream_id else {
                    return Ok(true);
                };
                let active = self.store.get_workstream(workstream_id).is_ok_and(|ws| {
                    ws.state != orchestrator_core::workstream::WorkstreamState::Archived
                });
                return Ok(active);
            }
            Action::WorkstreamLinkTask(link) => match self.task_project(&link.task_id)? {
                Some(project) => project,
                None => return Ok(false),
            },
            Action::DecisionAnswer(answer) => {
                let Ok(Some(question)) = self.store.decision_question(&answer.question_id) else {
                    return Ok(false);
                };
                let Some(task_id) = question.task_id.as_deref() else {
                    return Ok(true);
                };
                match self.task_project(task_id)? {
                    Some(project) => project,
                    None => return Ok(false),
                }
            }
            Action::DecisionEscalate(escalate) => {
                let Ok(Some(question)) = self.store.decision_question(&escalate.question_id) else {
                    return Ok(false);
                };
                let Some(task_id) = question.task_id.as_deref() else {
                    return Ok(false);
                };
                match self.task_project(task_id)? {
                    Some(project) => project,
                    None => return Ok(false),
                }
            }
            other => match other.target_task() {
                Some(task_id) => match self.task_project(task_id)? {
                    Some(project) => project,
                    None => return Ok(false),
                },
                None => return Ok(true),
            },
        };
        match self.store.project_is_archived(&project) {
            Ok(archived) => Ok(!archived),
            Err(StoreError::RecordNotFound { .. }) => Ok(false),
            Err(_) => Err(()),
        }
    }

    fn task_project(&self, task_id: &str) -> Result<Option<String>, ()> {
        match self.store.get(task_id) {
            Ok(task) => Ok(Some(task.contract.project_id)),
            Err(StoreError::NotFound(_)) => Ok(None),
            Err(_) => Err(()),
        }
    }

    /// The repository a proposal would write that its workstream does not declare, or `None` when it
    /// writes none outside the declarations. A workstream conversation's task, retry or link is
    /// checked against the workstream it names. A global task is checked when it names a workstream
    /// by id, or by the ref of a create it depends on that has run. `Err` when the store cannot be
    /// read.
    pub(super) fn undeclared_repository_bound(
        &self,
        proposal: &ActionProposal,
        action: &Action,
    ) -> Result<Option<UndeclaredRepository>, ()> {
        let (workstream_id, project_id) = match (proposal.scope_workstream(), action) {
            (Some(workstream), Action::TaskPropose(propose)) => (
                workstream.to_owned(),
                project_id_for_code(&self.store, &propose.project),
            ),
            (Some(workstream), Action::TaskRetry(retry)) => {
                (workstream.to_owned(), self.task_project(&retry.task_id)?)
            }
            (Some(_), Action::WorkstreamLinkTask(link)) => (
                link.workstream_id.clone(),
                self.task_project(&link.task_id)?,
            ),
            (Some(_), _) => return Ok(None),
            (None, _) if proposal.scope_project().is_some() => return Ok(None),
            (None, Action::TaskPropose(propose)) => {
                let workstream = match (&propose.workstream_id, &proposal.depends_on) {
                    (Some(workstream), _) => workstream.clone(),
                    // A ref names the create it depends on, whose result is the workstream once run.
                    (None, Some(parent)) if propose.workstream_ref.is_some() => {
                        let parent = self.store.action_proposal(parent).map_err(|_| ())?;
                        match parent
                            .filter(|parent| parent.state == ProposalState::Executed)
                            .and_then(|parent| parent.result_ref)
                        {
                            Some(workstream) => workstream,
                            None => return Ok(None),
                        }
                    }
                    _ => return Ok(None),
                };
                (
                    workstream,
                    project_id_for_code(&self.store, &propose.project),
                )
            }
            (None, _) => return Ok(None),
        };
        let Some(project_id) = project_id else {
            return Ok(None);
        };
        let workstream = match self.store.get_workstream(&workstream_id) {
            Ok(workstream) => workstream,
            Err(WorkstreamStoreError::NotFound { .. }) => return Ok(None),
            Err(_) => return Err(()),
        };
        if workstream
            .repositories
            .iter()
            .any(|declared| declared == &project_id)
        {
            return Ok(None);
        }
        let code = project_code(&project_id);
        Ok(Some(UndeclaredRepository {
            workstream_id: workstream.id,
            workstream_title: workstream.title,
            workstream_revision: workstream.revision,
            project_name: project_name(&project_id).unwrap_or(&code).to_owned(),
            project_code: code,
        }))
    }

    /// The restart path's check of a proposal the orchestrator approved: the switch is still on,
    /// the turn still has authority, the action still passes [`autonomy_check_with`] and its
    /// workstream still declares the action's repository. The turn cap is not counted again here.
    /// `Some(code)` fails the proposal with that code.
    pub(super) fn autonomous_refusal(
        &self,
        proposal: &ActionProposal,
    ) -> Result<Option<&'static str>, RpcError> {
        let settings = self
            .store
            .orchestrator_settings()
            .map_err(map_store_error)?;
        if !settings.autonomous_actions {
            return Ok(Some(AUTONOMY_OFF));
        }
        // `work_paused` defers execution in `execute_locked_at` rather than failing the proposal.
        let Ok(action) = serde_json::from_str::<Action>(&proposal.params_json) else {
            return Ok(Some("invalid"));
        };
        let from_user = match self.turn_authority(&proposal.turn_id) {
            Ok(Some(authority)) => authority.from_user,
            Ok(None) => return Ok(Some("user_word_required")),
            Err(()) => return Err(RpcError::Internal),
        };
        let web_read = self
            .store
            .turn_read_web(&proposal.turn_id)
            .map_err(|_| RpcError::Internal)?;
        if web_read && action.authority() != ActionAuthority::UserWord {
            return Ok(Some(AutonomyRefusal::WebContentRead.code()));
        }
        if let Err(refusal) =
            autonomy_check_with(&action, from_user, 0, settings.unattended_task_policy())
        {
            return Ok(Some(refusal.code()));
        }
        match self.undeclared_repository_bound(proposal, &action) {
            Ok(Some(_)) => Ok(Some(AutonomyRefusal::UndeclaredRepository.code())),
            Ok(None) => Ok(None),
            Err(()) => Err(RpcError::Internal),
        }
    }

    /// The message of the user turn `turn_id`, verbatim, when a user message opened it and it
    /// fetched no web content, at any level: the user's words are what a card the user approves
    /// cites. A wake has no user words. `None` otherwise, or once a history clear deleted it.
    pub(super) fn user_words(&self, turn_id: &str) -> Result<Option<String>, ()> {
        let Some(turn) = self.store.conversation_turn(turn_id).map_err(|_| ())? else {
            return Ok(None);
        };
        if turn.trigger != TurnTrigger::User || self.user_origin_of(turn_id, &turn)? != Some(true) {
            return Ok(None);
        }
        Ok(self
            .store
            .conversation_entry(&format!("{turn_id}:user"))
            .map_err(|_| ())?
            .map(|entry| entry.body)
            .filter(|body| !body.is_empty()))
    }

    /// The one-task override a task proposed from the user turn `turn_id` carries: its delivery
    /// when that departs from the project's default, with the user's `words`. `None` when the
    /// task inherits its delivery, when it does not depart, or the default cannot be read.
    /// Nothing reads it for another task.
    pub(super) fn delivery_override(
        &self,
        contract: &TaskSubmission,
        words: &str,
        turn_id: &str,
    ) -> Option<TaskOverride> {
        let chosen = contract.delivery?;
        let default = self.project_default_delivery(&contract.project_id, contract.kind)?;
        (chosen != default).then(|| TaskOverride {
            task_id: String::new(),
            field: "delivery".to_owned(),
            project_default: delivery_name(default).to_owned(),
            chosen: delivery_name(chosen).to_owned(),
            user_words: words.to_owned(),
            turn_id: turn_id.to_owned(),
            created_at: String::new(),
        })
    }

    /// The delivery a chat task of `kind` gets in the project when nobody asks for another: the
    /// mode's delivery when chat may ask for it, else a local review, else a report. A scout
    /// always reports, and a project that runs in place can only report.
    fn project_default_delivery(&self, project_id: &str, kind: TaskKind) -> Option<DeliveryPolicy> {
        let envelope = envelope_for(&self.store, Some(project_id), kind).ok()?;
        let mode = self
            .store
            .project_defaults(project_id)
            .ok()?
            .map(|row| row.typed().mode.delivery());
        let preferred = match (kind, mode) {
            (TaskKind::Investigate, _) => DeliveryPolicy::ReportOnly,
            (TaskKind::Implement, Some(delivery)) => delivery,
            (TaskKind::Implement, None) => DeliveryPolicy::LocalReview,
        };
        Some(
            [
                preferred,
                DeliveryPolicy::LocalReview,
                DeliveryPolicy::ReportOnly,
            ]
            .into_iter()
            .find(|delivery| envelope.delivery_grants(*delivery))
            .unwrap_or(DeliveryPolicy::ReportOnly),
        )
    }
}

/// The wire name of a delivery, as a proposal spells it.
fn delivery_name(delivery: DeliveryPolicy) -> &'static str {
    match delivery {
        DeliveryPolicy::ReportOnly => "ReportOnly",
        DeliveryPolicy::LocalReview => "LocalReview",
        DeliveryPolicy::PullRequest => "PullRequest",
    }
}
