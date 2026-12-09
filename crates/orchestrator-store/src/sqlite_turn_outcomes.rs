//! The action outcome ledger of a turn (DPES-1359): what the daemon decided about each action of the
//! turn's block, in block order, from the daemon's own records.
//!
//! The completion transaction writes the ledger with the block. An action that became a proposal is
//! stored as a link to it, and its outcome is read from that proposal's current state each time, so a
//! later approval or execution shows. An action the daemon refused at once, and a whole block it could
//! not keep, carry their disposition and reason in the ledger itself.

use orchestrator_core::orchestrator_action::{ActionBlock, BlockError};
use serde::{Deserialize, Serialize};

use crate::sqlite_actions::{ActionProposal, ProposalState, DEPENDENCY_NOT_EXECUTED};
use crate::sqlite_conversations::{
    corrupt, ConversationError, ConversationTarget, ConversationTurn,
};
use crate::{SqliteStore, StoreError};

/// The reason a block the store kept nothing from is recorded with, when no action was refused.
pub(crate) const NO_ACTIONS_STORED: &str = "action_block_rejected: no actions were stored";
/// The reason a block the store kept nothing from is recorded with, when no reason was given.
pub(crate) const REJECTED_UNSPECIFIED: &str = "action_block_rejected: unspecified";
/// The reason a block is recorded with when it would leave too many pending proposals.
pub(crate) const PROPOSAL_LIMIT_EXCEEDED: &str = "action_block_rejected: proposal_limit_exceeded";
/// The reason a stripped block is recorded with: the session did not negotiate actions.
pub(crate) const ACTIONS_NOT_NEGOTIATED: &str = "actions_not_negotiated";

/// What the daemon decided about one action of a block, or about the whole block.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionDisposition {
    /// The action ran.
    Executed,
    /// The action is a card the person has not decided yet.
    PendingApproval,
    /// The person approved the action, and it has not run yet.
    Approved,
    /// The action will not run. Its reason says why.
    Refused,
    /// The action was approved, then ended in an error. Its reason says why.
    Failed,
    /// The block, or this action in it, could not be read. Its reason says why.
    ParseFailed,
}

impl ActionDisposition {
    /// The wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Executed => "executed",
            Self::PendingApproval => "pending_approval",
            Self::Approved => "approved",
            Self::Refused => "refused",
            Self::Failed => "failed",
            Self::ParseFailed => "parse_failed",
        }
    }
}

/// One entry of a turn's ledger, as the daemon reports it now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnActionOutcome {
    /// Where the action stood in the block as written. `None` for a line about the whole block,
    /// or for an action a turn proposed in-turn (DPES-1360), which stands in no block.
    pub position: Option<usize>,
    /// The action's kind. `None` for a line about the whole block.
    pub kind: Option<String>,
    pub disposition: ActionDisposition,
    /// The exact reason: a refusal code, a parse error, or how the proposal ended. `None` when there
    /// is none, as for an executed or a pending action.
    pub reason: Option<String>,
    /// The proposal the action became, when it became one.
    pub proposal_id: Option<String>,
    /// What an executed action created.
    pub result_ref: Option<String>,
}

/// One entry as `conversation_turns.action_outcomes` stores it. A link names its proposal. A refusal
/// names its disposition and reason, and its kind when the refused item was an action.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct StoredOutcome {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    position: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) proposal_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    disposition: Option<ActionDisposition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

impl StoredOutcome {
    /// The action at `position` (none if proposed in-turn) that became `proposal_id`.
    pub(crate) fn linked(position: Option<usize>, proposal_id: &str) -> Self {
        Self {
            position,
            kind: None,
            proposal_id: Some(proposal_id.to_owned()),
            disposition: None,
            reason: None,
        }
    }

    /// An entry with no proposal: `disposition` and `reason`, for the action at `position` of `kind`, or
    /// for the whole block when both are `None`.
    fn unlinked(
        position: Option<usize>,
        kind: Option<&str>,
        disposition: ActionDisposition,
        reason: &str,
    ) -> Self {
        Self {
            position,
            kind: kind.map(str::to_owned),
            proposal_id: None,
            disposition: Some(disposition),
            reason: Some(reason.to_owned()),
        }
    }
}

/// The ledger of a block whose kept actions became proposals: each action in block order, linked to
/// its proposal, and each refused action with its refusal. `proposals` lists the proposal of each kept
/// action, in kept order, which is the order of [`ActionBlock::actions`].
pub(crate) fn stored_ledger(block: &ActionBlock, proposals: &[String]) -> Vec<StoredOutcome> {
    let linked = block
        .positions()
        .iter()
        .zip(proposals)
        .map(|(&position, id)| StoredOutcome::linked(Some(position), id));
    let mut ledger: Vec<StoredOutcome> = linked.chain(refusals(block)).collect();
    ledger.sort_by_key(|entry| entry.position);
    ledger
}

/// The actions of `block` the block refused, in block order, each with its code. A policy refusal
/// (out of scope, at the depth cap) is `refused`; an unreadable action is `parse_failed`.
pub(crate) fn refusals(block: &ActionBlock) -> impl Iterator<Item = StoredOutcome> + '_ {
    block.rejections().iter().map(|rejection| {
        let disposition = match rejection.error {
            BlockError::OutOfScope | BlockError::DepthCapReached => ActionDisposition::Refused,
            _ => ActionDisposition::ParseFailed,
        };
        StoredOutcome::unlinked(
            Some(rejection.index),
            Some(rejection.kind.as_str()),
            disposition,
            &rejection.code(),
        )
    })
}

/// The ledger of a block the proposal limit turned away: each action it read, refused with the
/// limit's reason, and each refusal it carries, in block order.
pub(crate) fn limit_refusals(block: &ActionBlock) -> Vec<StoredOutcome> {
    let mut ledger: Vec<StoredOutcome> = block
        .positions()
        .iter()
        .zip(block.actions())
        .map(|(&position, action)| {
            StoredOutcome::unlinked(
                Some(position),
                Some(action.kind().as_str()),
                ActionDisposition::Refused,
                PROPOSAL_LIMIT_EXCEEDED,
            )
        })
        .chain(refusals(block))
        .collect();
    ledger.sort_by_key(|entry| entry.position);
    ledger
}

/// A line about a whole block the store kept nothing from.
pub(crate) fn block_outcome(disposition: ActionDisposition, reason: &str) -> StoredOutcome {
    StoredOutcome::unlinked(None, None, disposition, reason)
}

/// The most entries a turn's in-turn proposals may write to its ledger (DPES-1360). Each entry is
/// small, so the ledger stays well inside its column with the entries its block adds.
pub(crate) const MAX_IN_TURN_LEDGER_ENTRIES: usize = 16;

/// The entries of an action a turn proposed in-turn (DPES-1360). It stands in no block, so it has
/// no position, and its kind names it.
pub(crate) fn unpositioned(entries: impl Iterator<Item = StoredOutcome>) -> Vec<StoredOutcome> {
    entries
        .map(|entry| StoredOutcome {
            position: None,
            ..entry
        })
        .collect()
}

/// The entries a turn's ledger stores so far, in order: those its in-turn proposals wrote, which
/// the entries of its block follow when it completes. Empty when it has none.
pub(crate) fn stored_entries(turn: &ConversationTurn) -> Result<Vec<StoredOutcome>, StoreError> {
    let Some(stored) = turn.action_outcomes.as_deref() else {
        return Ok(Vec::new());
    };
    serde_json::from_str(stored).map_err(|error| {
        corrupt(format!(
            "turn {} has a malformed action ledger: {error}",
            turn.id
        ))
    })
}

/// The ledger as its column stores it.
pub(crate) fn encode_ledger(ledger: &[StoredOutcome]) -> Result<String, StoreError> {
    serde_json::to_string(ledger)
        .map_err(|error| corrupt(format!("an action ledger cannot be encoded: {error}")))
}

impl SqliteStore {
    /// The ledger of `turn`, in block order. Empty when the turn had no action block, which is also
    /// the case for a turn from before the ledger.
    pub fn turn_action_outcomes(
        &self,
        turn: &ConversationTurn,
    ) -> Result<Vec<TurnActionOutcome>, StoreError> {
        let entries = stored_entries(turn)?;
        entries
            .into_iter()
            .map(|entry| self.read_outcome(&turn.id, entry))
            .collect()
    }

    /// The ledgers of the newest `replies` turns of `target` that ended, newest first: completed,
    /// failed or cancelled. Each is empty when its turn had no action block and no in-turn card. A
    /// card that ran in a turn that later failed or was cancelled still shows there (DPES-1360).
    pub fn recent_reply_action_outcomes(
        &self,
        target: &ConversationTarget,
        replies: usize,
    ) -> Result<Vec<Vec<TurnActionOutcome>>, StoreError> {
        self.recent_ended_turns(target, replies)?
            .iter()
            .map(|turn| self.turn_action_outcomes(turn))
            .collect()
    }

    /// The cards a turn proposed in-turn that are still pending, in ledger order (DPES-1360). The
    /// completion pass checks them, so a card its admission left pending is checked once the turn's
    /// trust state is final.
    pub fn in_turn_pending_cards(&self, turn_id: &str) -> Result<Vec<String>, ConversationError> {
        let Some(turn) = self.conversation_turn(turn_id)? else {
            return Ok(Vec::new());
        };
        let mut pending = Vec::new();
        for entry in stored_entries(&turn)? {
            let Some(proposal_id) = entry.proposal_id else {
                continue;
            };
            let is_pending = self
                .action_proposal(&proposal_id)?
                .is_some_and(|proposal| proposal.state == ProposalState::Pending);
            if is_pending {
                pending.push(proposal_id);
            }
        }
        Ok(pending)
    }

    /// One entry as it stands now. A link reads its proposal's state; a refusal is as it was stored.
    fn read_outcome(
        &self,
        turn_id: &str,
        entry: StoredOutcome,
    ) -> Result<TurnActionOutcome, StoreError> {
        let Some(proposal_id) = entry.proposal_id else {
            let disposition = entry.disposition.ok_or_else(|| {
                corrupt(format!(
                    "turn {turn_id} has a ledger entry with no disposition"
                ))
            })?;
            return Ok(TurnActionOutcome {
                position: entry.position,
                kind: entry.kind,
                disposition,
                reason: entry.reason,
                proposal_id: None,
                result_ref: None,
            });
        };
        let proposal = self.action_proposal(&proposal_id)?.ok_or_else(|| {
            corrupt(format!(
                "turn {turn_id} names proposal {proposal_id}, which does not exist"
            ))
        })?;
        let (disposition, reason) = proposal_disposition(&proposal);
        Ok(TurnActionOutcome {
            position: entry.position,
            kind: Some(proposal.kind.as_str().to_owned()),
            disposition,
            reason,
            proposal_id: Some(proposal_id),
            result_ref: proposal.result_ref,
        })
    }
}

/// The disposition a proposal's state gives its action, with the reason the state carries.
fn proposal_disposition(proposal: &ActionProposal) -> (ActionDisposition, Option<String>) {
    match proposal.state {
        ProposalState::Pending => (ActionDisposition::PendingApproval, None),
        ProposalState::Approved => (ActionDisposition::Approved, None),
        ProposalState::Executed => (ActionDisposition::Executed, None),
        // Refused at creation, or never run because a dependency did not: no attempt was made.
        ProposalState::Failed
            if proposal.denial.is_some()
                || proposal.error_code.as_deref() == Some(DEPENDENCY_NOT_EXECUTED) =>
        {
            (ActionDisposition::Refused, failure_reason(proposal))
        }
        ProposalState::Failed => (ActionDisposition::Failed, failure_reason(proposal)),
        ProposalState::Rejected | ProposalState::Superseded | ProposalState::Expired => (
            ActionDisposition::Refused,
            Some(proposal.state.as_str().to_owned()),
        ),
    }
}

/// A failed proposal's code, then its denial and detail after it: `code: denial; detail`.
fn failure_reason(proposal: &ActionProposal) -> Option<String> {
    let code = proposal.error_code.as_deref()?;
    let rest: Vec<&str> = [proposal.denial.as_deref(), proposal.error_detail.as_deref()]
        .into_iter()
        .flatten()
        .collect();
    Some(if rest.is_empty() {
        code.to_owned()
    } else {
        format!("{code}: {}", rest.join("; "))
    })
}
