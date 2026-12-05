//! Stamps a candidate's commits with the task's trailers and records each commit MCAO wrote (DPES-741).
//!
//! The CLI and the daemon both stamp through here, so a candidate made by either is stamped the same way and its
//! commits resolve through the same record. Every record is written before the branch or review ref moves to the
//! stamped commit, so delivery never meets a stamped commit it has no record of.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use orchestrator_git::commit_trailers::{self, CandidateTrailers, Stamp, TrailerError, Writer};
use orchestrator_store::{SqliteStore, StampedCommit};
use thiserror::Error;

/// Why a stamp did not apply. A trailer refusal keeps the git module's reason, and no variant carries a trailer value.
#[derive(Debug, Error)]
pub enum StampError {
    #[error(transparent)]
    Trailer(#[from] TrailerError),
    #[error(
        "another ref already holds the candidate's commits, so MCAO refused to stamp them; delete that ref, then retry"
    )]
    HeldElsewhere,
    #[error("cannot {step}: {detail}")]
    Store { step: &'static str, detail: String },
}

/// Stamps the candidate at `worktree`'s HEAD, which is the task's own `branch`, and records each commit it writes
/// before the branch moves. Returns the branch's new tip.
pub fn stamp_worktree_candidate(
    store: &SqliteStore,
    worktree: &Path,
    base: &str,
    branch: &str,
    trailers: &CandidateTrailers<'_>,
) -> Result<String, StampError> {
    let recorded = recorded_commits(store, trailers.task_id)?;
    let known = known_commits(&recorded);
    let first = attempt_requester(&recorded, trailers.correlation_id);
    let trailers = CandidateTrailers {
        requester: first.as_deref().unwrap_or(trailers.requester),
        ..*trailers
    };
    let stamp = commit_trailers::prepare_stamp(worktree, base, branch, &trailers, &known)?;
    record(store, &trailers, &stamp, &recorded)?;
    commit_trailers::finish_stamp(worktree, &stamp)?;
    Ok(stamp.tip().to_owned())
}

/// Stamps the commits from `head` back to `base` for `branch`, a review branch that does not exist yet, and records
/// them. Returns the commit the caller must create `branch` at. No ref moves here.
pub fn stamp_review_chain(
    store: &SqliteStore,
    repo: &Path,
    base: &str,
    head: &str,
    branch: &str,
    trailers: &CandidateTrailers<'_>,
    writer: Writer,
) -> Result<String, StampError> {
    let recorded = recorded_commits(store, trailers.task_id)?;
    let known = known_commits(&recorded);
    let first = attempt_requester(&recorded, trailers.correlation_id);
    let trailers = CandidateTrailers {
        requester: first.as_deref().unwrap_or(trailers.requester),
        ..*trailers
    };
    let stamp =
        commit_trailers::prepare_commit_stamp(repo, base, head, branch, &trailers, &known, writer)?;
    commit_trailers::ensure_roots_unheld(repo, &stamp, None).map_err(|error| match error {
        TrailerError::ConcurrentRef => StampError::HeldElsewhere,
        other => StampError::Trailer(other),
    })?;
    record(store, &trailers, &stamp, &recorded)?;
    Ok(stamp.tip().to_owned())
}

/// Whether a ref other than `branch` holds a root of the commits a review stamp rewrites: those of `base..head` the task
/// has no record of. A recorded commit is kept as it is and names no competing chain. Read after the review ref exists,
/// so a holder created since the stamp refuses the import.
pub fn review_chain_held(
    store: &SqliteStore,
    task_id: &str,
    repo: &Path,
    base: &str,
    head: &str,
    branch: &str,
) -> Result<bool, StampError> {
    let recorded = known_commits(&recorded_commits(store, task_id)?);
    commit_trailers::rewritten_roots_held(repo, base, head, &recorded, branch)
        .map_err(StampError::Trailer)
}

fn recorded_commits(
    store: &SqliteStore,
    task_id: &str,
) -> Result<HashMap<String, StampedCommit>, StampError> {
    store
        .stamped_commits(task_id)
        .map_err(|error| StampError::Store {
            step: "read the stamped commits",
            detail: error.to_string(),
        })
}

fn known_commits(recorded: &HashMap<String, StampedCommit>) -> HashSet<String> {
    recorded.keys().cloned().collect()
}

/// The requester an attempt's commits already name, when an earlier stamp of the attempt recorded one. A retry keeps
/// that requester, so the export identity changing between two stamps cannot change whom the attempt's commits name.
/// Records of one attempt share a requester; the smallest is taken so the choice never depends on record order.
fn attempt_requester(
    recorded: &HashMap<String, StampedCommit>,
    correlation_id: &str,
) -> Option<String> {
    recorded
        .values()
        .filter(|record| record.correlation_id == correlation_id)
        .map(|record| record.requester.clone())
        .min()
}

/// Records each commit the stamp wrote. A commit that only a rewritten parent moved takes the record of the commit it
/// replaces, so its requester and audit id stay those the task's first stamp gave it.
fn record(
    store: &SqliteStore,
    trailers: &CandidateTrailers<'_>,
    stamp: &Stamp,
    recorded: &HashMap<String, StampedCommit>,
) -> Result<(), StampError> {
    let mut records = Vec::with_capacity(stamp.rewrites().len() + stamp.attested().len());
    for rewrite in stamp.rewrites() {
        let (requester, correlation_id) = if rewrite.fresh {
            (
                trailers.requester.to_owned(),
                trailers.correlation_id.to_owned(),
            )
        } else {
            let previous = recorded
                .get(&rewrite.previous)
                .ok_or_else(|| StampError::Store {
                    step: "record the stamped commits",
                    detail: "a rewritten commit has no record of the commit it replaces".to_owned(),
                })?;
            (previous.requester.clone(), previous.correlation_id.clone())
        };
        records.push(StampedCommit {
            commit: rewrite.commit.clone(),
            requester,
            correlation_id,
        });
    }
    for commit in stamp.attested() {
        records.push(StampedCommit {
            commit: commit.clone(),
            requester: trailers.requester.to_owned(),
            correlation_id: trailers.correlation_id.to_owned(),
        });
    }
    store
        .record_stamped_commits(trailers.task_id, &records)
        .map_err(|error| StampError::Store {
            step: "record the stamped commits",
            detail: error.to_string(),
        })
}
