//! The durable handoff receipt for an imported cloud candidate (DPES-880 S2, migration 0098).
//!
//! `handoff_receipts` is written BEFORE any external effect toward a pull request: the local
//! adoption, the push and the create. Its key is `(task_id, run_id, attempt)`, and `base_sha`,
//! `candidate_sha` and `branch` are fixed under that key. A repeat of the same binding returns the
//! stored row. A changed binding under the same key is refused, and the migration's triggers refuse
//! any update to the binding.
//!
//! The state machine is `pending -> adopted -> pr_pending -> pr_opened`, and `failed` is reachable
//! from every open state. One edge goes back: `pr_pending -> adopted`, which the settle pass takes
//! when the host shows no pull request and the remote branch is absent or at the candidate. See
//! migration 0100. The claim, issue and settle shape follows `pull_request_merges`
//! (`sqlite_pull_requests.rs`): [`SqliteStore::claim_handoff_receipt`] writes `pending`; only the
//! caller of [`SqliteStore::issue_handoff_pr`] that gets `true` may push and create, and it commits
//! `pr_pending` BEFORE the remote call; [`SqliteStore::advance_handoff_receipt`] settles. The
//! triggers refuse every other edge, also from another connection.
//!
//! A claim checks the run against the run the task started (`cloud_requests.run_id`, DPES-882 Part
//! B), and the attempt against the task's newest attempt, because a run starts on that attempt. It
//! does not check `base_sha`, `candidate_sha` or `branch` against any stored record: none of them has
//! a queryable column before a workspace is provisioned, so the caller checks them against its
//! worktree before it pushes.
//!
//! The store holds no token, URL, diff or command output. The branch is remote text: this layer caps
//! it and refuses control characters. Times are written by SQLite.
//!
//! Each receipt carries its attempt's audit correlation id (DPES-741). The id is the one the attempt
//! already has, minted when its local candidate was created, or a UUIDv7 minted on this claim. The
//! receipt copies it and the column never changes (migration 0119). The attempt's id never changes
//! either (migration 0133).

use std::fmt;
use std::io;

use orchestrator_core::approval::ApprovalAction;
use sqlx::sqlite::SqliteRow;
use sqlx::{Row, SqliteConnection};

use crate::sqlite_conversations::corrupt;
use crate::sqlite_pull_requests::{small, valid_sha};
use crate::{SqliteStore, StoreError};

/// Receipts one page returns, at most. Every page is a keyset read bounded by this limit.
pub const HANDOFF_PAGE_SIZE: usize = 100;
const MAX_ATTEMPT: u32 = 999_999;
const MAX_RUN_ID_CHARS: usize = 128;
const MAX_BRANCH_CHARS: usize = 255;
const MAX_REASON_CHARS: usize = 64;
const MAX_PR_NUMBER: u32 = 999_999;
const MAX_PR_URL_CHARS: usize = 512;
const MAX_REPOSITORY_CHARS: usize = 201;

const HANDOFF_COLUMNS: &str = "task_id, run_id, attempt, base_sha, candidate_sha, branch, state, \
     reason, hold_reason, pr_number, pr_url, repository, base_branch, pushed_sha, version, \
     created_at, updated_at, correlation_id";

/// State of one handoff receipt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandoffState {
    /// Written before any external effect. Nothing has been applied.
    Pending,
    /// The local adoption was acknowledged.
    Adopted,
    /// The pull request intent is committed before the push and the create.
    PrPending,
    /// The pull request exists. Final.
    PrOpened,
    /// Refused or failed, with a reason. Final.
    Failed,
}

impl HandoffState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Adopted => "adopted",
            Self::PrPending => "pr_pending",
            Self::PrOpened => "pr_opened",
            Self::Failed => "failed",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        [
            Self::Pending,
            Self::Adopted,
            Self::PrPending,
            Self::PrOpened,
            Self::Failed,
        ]
        .into_iter()
        .find(|state| state.as_str() == value)
    }

    /// The edges of the state machine; the migration's trigger refuses the rest.
    pub const fn can_become(self, next: Self) -> bool {
        matches!(
            (self, next),
            (Self::Pending, Self::Adopted | Self::Failed)
                | (Self::Adopted, Self::PrPending | Self::Failed)
                | (
                    Self::PrPending,
                    Self::PrOpened | Self::Failed | Self::Adopted
                )
        )
    }
}

/// What a receipt binds. The key is `(task_id, run_id, attempt)`; the other three values are fixed
/// under it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandoffBinding {
    pub task_id: String,
    pub run_id: String,
    pub attempt: u32,
    /// 40 lower-case hex characters.
    pub base_sha: String,
    /// 40 lower-case hex characters: the commit the run imported.
    pub candidate_sha: String,
    /// The branch a pull request would open from: 1 to 255 characters, no control characters.
    pub branch: String,
}

/// The pull request a receipt opened: the number, URL and repository the host reported, the base
/// it merges into, and the commit that was pushed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandoffPullRequest {
    /// 1 to 999999.
    pub number: u32,
    /// The pull request's page: `https://github.com/{repository}/pull/{number}`.
    pub url: String,
    /// `owner/name`, without host or path.
    pub repository: String,
    /// The branch the pull request merges into.
    pub base_branch: String,
    /// The commit pushed to the pull request's branch: the receipt's candidate.
    pub pushed_sha: String,
}

/// One stored handoff receipt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandoffReceipt {
    pub binding: HandoffBinding,
    pub state: HandoffState,
    /// Set when failed.
    pub reason: Option<String>,
    /// Why an open receipt waits, when a guard holds it (migration 0144). Kept only on `pending` and
    /// `adopted`, and cleared when the receipt moves on. A short code, never text from the forge.
    pub hold_reason: Option<String>,
    /// Set when `pr_opened`: the pull request the receipt opened.
    pub pull_request: Option<HandoffPullRequest>,
    /// 1 when written, plus one on every state change.
    pub version: u32,
    pub created_at: String,
    pub updated_at: String,
    /// The attempt's UUIDv7 correlation id, copied when the receipt was written. `None` for a receipt
    /// written before migration 0119.
    pub correlation_id: Option<String>,
}

/// Result of [`SqliteStore::claim_handoff_receipt`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HandoffClaim {
    /// This call wrote the receipt, in state `pending`.
    Claimed(HandoffReceipt),
    /// The same binding is already stored, in whatever state it is now. Nothing was written.
    Existing(HandoffReceipt),
}

/// Why the store refused a handoff receipt. Carried inside a `StoreError::Io` of kind
/// `InvalidInput`; [`HandoffError::of`] reads it back. Names no value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandoffError {
    /// The run id is 1 to 128 characters of letters, digits, `_` and `-`.
    BadRunId,
    /// The attempt is not 1 to 999999.
    BadAttempt,
    /// A base or candidate commit is not 40 lower-case hex characters.
    BadSha,
    /// A branch is empty, over 255 characters or holds a control character.
    BadBranch,
    /// A failed receipt needs a reason of 1 to 64 characters of `a-z`, `0-9` and `_`; the other
    /// states take none.
    BadReason,
    /// A hold is a code of 1 to 64 characters of `a-z`, `0-9` and `_`, and only a pending or adopted
    /// receipt takes one.
    BadHold,
    /// The task already has an open receipt or a pull request. A second one is refused.
    TaskBusy,
    /// The key is stored with another base, candidate or branch. Nothing was written.
    BindingChanged,
    /// The state change is not an edge of the handoff state machine.
    IllegalTransition,
    /// The pull request facts are malformed, or the pushed commit is not the receipt's candidate.
    BadPullRequest,
}

impl fmt::Display for HandoffError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::BadRunId => "a run id is 1 to 128 characters of letters, digits, _ and -",
            Self::BadAttempt => "an attempt is 1 to 999999",
            Self::BadSha => "a commit is 40 lower-case hex characters",
            Self::BadBranch => "a branch name is 1 to 255 characters without controls",
            Self::BadReason => "a failed receipt needs a short reason code, others none",
            Self::BadHold => "a hold is a short code kept only on a pending or adopted receipt",
            Self::TaskBusy => "the task already has an open handoff receipt or a pull request",
            Self::BindingChanged => "the stored handoff receipt has another binding",
            Self::IllegalTransition => "illegal handoff receipt transition",
            Self::BadPullRequest => "the pull request facts do not match the handoff receipt",
        })
    }
}

impl std::error::Error for HandoffError {}

impl From<HandoffError> for StoreError {
    fn from(error: HandoffError) -> Self {
        StoreError::Io(io::Error::new(io::ErrorKind::InvalidInput, error))
    }
}

impl HandoffError {
    /// The refusal inside `error`, if it is one.
    pub fn of(error: &StoreError) -> Option<Self> {
        match error {
            StoreError::Io(cause) if cause.kind() == io::ErrorKind::InvalidInput => cause
                .get_ref()
                .and_then(|inner| inner.downcast_ref::<Self>())
                .copied(),
            _ => None,
        }
    }
}

impl SqliteStore {
    /// Writes the receipt for `binding` in state `pending`, before any external effect.
    ///
    /// The key is `(task_id, run_id, attempt)`:
    /// - a stored receipt with the same binding is returned unchanged (`Existing`), in whatever
    ///   state it is now;
    /// - a stored receipt with another base, candidate or branch is refused (`BindingChanged`);
    /// - the run must be the one the task started, and the attempt the task's newest, or the claim
    ///   fails with `RecordNotFound`;
    /// - a task with an open receipt or a pull request takes no new receipt (`TaskBusy`).
    pub fn claim_handoff_receipt(
        &self,
        binding: &HandoffBinding,
    ) -> Result<HandoffClaim, StoreError> {
        check_binding(binding)?;
        let binding = binding.clone();
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let claim = match read_receipt(
                &mut transaction,
                &binding.task_id,
                &binding.run_id,
                binding.attempt,
            )
            .await?
            {
                Some(stored) if stored.binding == binding => HandoffClaim::Existing(stored),
                Some(_) => return Err(StoreError::from(HandoffError::BindingChanged)),
                None => claim_new(&mut transaction, &binding).await?,
            };
            transaction.commit().await?;
            Ok(claim)
        })
    }

    /// Moves a receipt to `to` and returns it. `Failed` takes a reason code, 1 to 64 characters of
    /// `a-z`, `0-9` and `_`; no other state takes one. `PrPending` is reserved for
    /// [`Self::issue_handoff_pr`] and `PrOpened` for [`Self::settle_handoff_pr_opened`], so only
    /// the one caller that wins that compare-and-set may push and create the pull request. A move
    /// to the state the receipt already has returns it
    /// unchanged. An edge the state machine does not have is refused with `IllegalTransition`, and
    /// an unknown receipt fails with `RecordNotFound`.
    pub fn advance_handoff_receipt(
        &self,
        task_id: &str,
        run_id: &str,
        attempt: u32,
        to: HandoffState,
        reason: Option<&str>,
    ) -> Result<HandoffReceipt, StoreError> {
        if matches!(to, HandoffState::PrPending | HandoffState::PrOpened) {
            return Err(HandoffError::IllegalTransition.into());
        }
        if (to == HandoffState::Failed) != reason.is_some()
            || reason.is_some_and(|code| !valid_reason(code))
        {
            return Err(HandoffError::BadReason.into());
        }
        let (task_id, run_id) = (task_id.to_owned(), run_id.to_owned());
        let reason = reason.map(str::to_owned);
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let current = read_receipt(&mut transaction, &task_id, &run_id, attempt)
                .await?
                .ok_or_else(|| missing(&task_id, &run_id, attempt))?;
            if current.state == to {
                transaction.commit().await?;
                return Ok(current);
            }
            if !current.state.can_become(to) {
                return Err(StoreError::from(HandoffError::IllegalTransition));
            }
            let moved = sqlx::query(
                "UPDATE handoff_receipts SET state = ?, reason = ?, hold_reason = NULL, \
                 version = version + 1, updated_at = CURRENT_TIMESTAMP \
                 WHERE task_id = ? AND run_id = ? AND attempt = ? AND state = ?",
            )
            .bind(to.as_str())
            .bind(&reason)
            .bind(&task_id)
            .bind(&run_id)
            .bind(i64::from(attempt))
            .bind(current.state.as_str())
            .execute(&mut *transaction)
            .await?
            .rows_affected();
            if moved != 1 {
                return Err(StoreError::from(HandoffError::IllegalTransition));
            }
            let saved = read_receipt(&mut transaction, &task_id, &run_id, attempt)
                .await?
                .ok_or_else(|| missing(&task_id, &run_id, attempt))?;
            transaction.commit().await?;
            Ok(saved)
        })
    }

    /// Sets or clears the reason an open receipt waits on (migration 0144). A hold is not a transition:
    /// the state and the version stay as they are. `Some(code)` takes a code of 1 to 64 characters of
    /// `a-z`, `0-9` and `_`, and only a `pending` or `adopted` receipt takes one. `None` clears it. An
    /// unknown receipt fails with `RecordNotFound`.
    pub fn set_handoff_hold(
        &self,
        task_id: &str,
        run_id: &str,
        attempt: u32,
        hold: Option<&str>,
    ) -> Result<HandoffReceipt, StoreError> {
        if hold.is_some_and(|code| !valid_reason(code)) {
            return Err(HandoffError::BadHold.into());
        }
        let (task_id, run_id) = (task_id.to_owned(), run_id.to_owned());
        let hold = hold.map(str::to_owned);
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let current = read_receipt(&mut transaction, &task_id, &run_id, attempt)
                .await?
                .ok_or_else(|| missing(&task_id, &run_id, attempt))?;
            let open = matches!(current.state, HandoffState::Pending | HandoffState::Adopted);
            if hold.is_some() && !open {
                return Err(StoreError::from(HandoffError::BadHold));
            }
            if current.hold_reason == hold {
                transaction.commit().await?;
                return Ok(current);
            }
            sqlx::query(
                "UPDATE handoff_receipts SET hold_reason = ? \
                 WHERE task_id = ? AND run_id = ? AND attempt = ?",
            )
            .bind(&hold)
            .bind(&task_id)
            .bind(&run_id)
            .bind(i64::from(attempt))
            .execute(&mut *transaction)
            .await?;
            let saved = read_receipt(&mut transaction, &task_id, &run_id, attempt)
                .await?
                .ok_or_else(|| missing(&task_id, &run_id, attempt))?;
            transaction.commit().await?;
            Ok(saved)
        })
    }

    /// Moves a receipt from `adopted` to `pr_pending`, a compare-and-set: `true` for the ONE call
    /// that moved it. Only that caller may push and create the pull request, and it commits this
    /// move before the remote call. Any other call gets `false`, because the receipt is in another
    /// state. The same transaction refuses a discarded task and, when `grant` names an approval, an
    /// approval that is not granted for exactly that action, so a withdrawal or a changed destination
    /// committed first is never published over. An unknown receipt fails with `RecordNotFound`.
    /// `delivery` is the destination a pull request is created for, with the configured base as the caller
    /// read it. The receipt moves only while the project is unarchived, has a delivery mode, and still has
    /// that configured base. A `delivery` publishes, so an archived task is refused too. `None` records a pull
    /// request that already exists, which no later check can undo, so an archived task's record is still written.
    pub fn issue_handoff_pr(
        &self,
        task_id: &str,
        run_id: &str,
        attempt: u32,
        grant: Option<(&str, &ApprovalAction)>,
        delivery: Option<(&str, Option<&str>)>,
    ) -> Result<bool, StoreError> {
        let (task_id, run_id) = (task_id.to_owned(), run_id.to_owned());
        let grant = grant.map(|(approval_id, action)| (approval_id.to_owned(), action.clone()));
        let delivery =
            delivery.map(|(base, observed)| (base.to_owned(), observed.map(str::to_owned)));
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            read_receipt(&mut transaction, &task_id, &run_id, attempt)
                .await?
                .ok_or_else(|| missing(&task_id, &run_id, attempt))?;
            let discarded =
                sqlx::query_scalar::<_, i64>("SELECT 1 FROM task_discards WHERE task_id = ?")
                    .bind(task_id.as_str())
                    .fetch_optional(&mut *transaction)
                    .await?
                    .is_some();
            // A publication is not issued for an archived task, whose slot is returned. A readback names no delivery,
            // so it records a pull request that exists for an archived task too.
            let archived = sqlx::query_scalar::<_, i64>(
                "SELECT 1 FROM tasks WHERE id = ? AND archived_at IS NOT NULL",
            )
            .bind(task_id.as_str())
            .fetch_optional(&mut *transaction)
            .await?
            .is_some();
            let granted = match &grant {
                None => true,
                Some((approval_id, expected)) => {
                    let stored: Option<String> = sqlx::query_scalar(
                        "SELECT action FROM approvals WHERE id = ? AND task_id = ? AND status = 'approved'",
                    )
                    .bind(approval_id.as_str())
                    .bind(task_id.as_str())
                    .fetch_optional(&mut *transaction)
                    .await?;
                    stored.is_some_and(|json| {
                        serde_json::from_str::<ApprovalAction>(&json)
                            .is_ok_and(|action| action == *expected)
                    })
                }
            };
            // The create path publishes to `delivery`, so the project must still be unarchived, with a delivery
            // mode, and with the configured base the caller read. A base set, changed or cleared since that read is
            // a change: the grant waits for a new one. Checked here, with the grant, so a change committed after the
            // caller's read is seen.
            let delivery_ok = match &delivery {
                None => true,
                Some((base, observed)) => {
                    let project: Option<(Option<String>, Option<String>, Option<String>)> =
                        sqlx::query_as(
                            "SELECT p.archived_at, d.mode, d.base_branch FROM tasks t \
                             JOIN projects p ON p.id = t.project_id \
                             LEFT JOIN project_defaults d ON d.project_id = p.id \
                             WHERE t.id = ?",
                        )
                        .bind(task_id.as_str())
                        .fetch_optional(&mut *transaction)
                        .await?;
                    match project {
                        None => false,
                        Some((archived, mode, configured)) => {
                            archived.is_none()
                                && !matches!(mode.as_deref(), None | Some("local-only"))
                                && configured.as_deref() == observed.as_deref()
                                && observed.as_deref().is_none_or(|named| named == base.as_str())
                        }
                    }
                }
            };
            if discarded || (delivery.is_some() && archived) || !granted || !delivery_ok {
                transaction.rollback().await?;
                return Ok(false);
            }
            let moved = sqlx::query(
                "UPDATE handoff_receipts SET state = 'pr_pending', hold_reason = NULL, version = version + 1, \
                 updated_at = CURRENT_TIMESTAMP \
                 WHERE task_id = ? AND run_id = ? AND attempt = ? AND state = 'adopted'",
            )
            .bind(&task_id)
            .bind(&run_id)
            .bind(i64::from(attempt))
            .execute(&mut *transaction)
            .await?
            .rows_affected();
            transaction.commit().await?;
            Ok(moved > 0)
        })
    }

    /// Moves a receipt from `pr_pending` to `pr_opened` and records the pull request in the same
    /// update. The pushed commit must be the receipt's candidate. Repeating the same facts on a
    /// settled receipt returns it unchanged; other facts are refused with `IllegalTransition`.
    pub fn settle_handoff_pr_opened(
        &self,
        task_id: &str,
        run_id: &str,
        attempt: u32,
        pull_request: &HandoffPullRequest,
    ) -> Result<HandoffReceipt, StoreError> {
        check_pull_request(pull_request)?;
        let (task_id, run_id) = (task_id.to_owned(), run_id.to_owned());
        let facts = pull_request.clone();
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let current = read_receipt(&mut transaction, &task_id, &run_id, attempt)
                .await?
                .ok_or_else(|| missing(&task_id, &run_id, attempt))?;
            if current.state == HandoffState::PrOpened {
                if current.pull_request.as_ref() != Some(&facts) {
                    return Err(StoreError::from(HandoffError::IllegalTransition));
                }
                transaction.commit().await?;
                return Ok(current);
            }
            if current.state != HandoffState::PrPending {
                return Err(StoreError::from(HandoffError::IllegalTransition));
            }
            if facts.pushed_sha != current.binding.candidate_sha {
                return Err(StoreError::from(HandoffError::BadPullRequest));
            }
            let moved = sqlx::query(
                "UPDATE handoff_receipts SET state = 'pr_opened', hold_reason = NULL, version = version + 1, \
                 pr_number = ?, pr_url = ?, repository = ?, base_branch = ?, pushed_sha = ?, \
                 updated_at = CURRENT_TIMESTAMP \
                 WHERE task_id = ? AND run_id = ? AND attempt = ? AND state = 'pr_pending'",
            )
            .bind(i64::from(facts.number))
            .bind(&facts.url)
            .bind(&facts.repository)
            .bind(&facts.base_branch)
            .bind(&facts.pushed_sha)
            .bind(&task_id)
            .bind(&run_id)
            .bind(i64::from(attempt))
            .execute(&mut *transaction)
            .await?
            .rows_affected();
            if moved != 1 {
                return Err(StoreError::from(HandoffError::IllegalTransition));
            }
            let saved = read_receipt(&mut transaction, &task_id, &run_id, attempt)
                .await?
                .ok_or_else(|| missing(&task_id, &run_id, attempt))?;
            transaction.commit().await?;
            Ok(saved)
        })
    }

    /// The receipt for `(task_id, run_id, attempt)`, or `None`. Writes nothing.
    pub fn handoff_receipt(
        &self,
        task_id: &str,
        run_id: &str,
        attempt: u32,
    ) -> Result<Option<HandoffReceipt>, StoreError> {
        let (task_id, run_id) = (task_id.to_owned(), run_id.to_owned());
        self.call(move |pool| async move {
            let mut connection = pool.acquire().await?;
            read_receipt(&mut connection, &task_id, &run_id, attempt).await
        })
    }

    /// Up to [`HANDOFF_PAGE_SIZE`] receipts in `state` with a rowid above `after_rowid`, oldest
    /// first, each with its rowid. Keyset paging: pass the last rowid of a page as the next cursor.
    pub fn handoff_receipt_page(
        &self,
        state: HandoffState,
        after_rowid: i64,
    ) -> Result<Vec<(i64, HandoffReceipt)>, StoreError> {
        let state = state.as_str();
        let limit = i64::try_from(HANDOFF_PAGE_SIZE).unwrap_or(i64::MAX);
        self.call(move |pool| async move {
            let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
                // Safe assert: `HANDOFF_COLUMNS` is a fixed list of column names; the rest is bound.
                "SELECT rowid, {HANDOFF_COLUMNS} FROM handoff_receipts \
                 WHERE state = ? AND rowid > ? ORDER BY rowid LIMIT ?"
            )))
            .bind(state)
            .bind(after_rowid)
            .bind(limit)
            .fetch_all(&pool)
            .await?;
            rows.iter()
                .map(|row| {
                    Ok::<_, StoreError>((row.try_get::<i64, _>("rowid")?, handoff_from_row(row)?))
                })
                .collect()
        })
    }

    /// The page of returned receipts after `after_rowid`, with their rowids: `adopted` past version 2, so a
    /// create was made and nothing reached the host as a pull request when it returned. Keyset paging, as above.
    pub fn returned_receipt_page(
        &self,
        after_rowid: i64,
    ) -> Result<Vec<(i64, HandoffReceipt)>, StoreError> {
        let state = HandoffState::Adopted.as_str();
        let limit = i64::try_from(HANDOFF_PAGE_SIZE).unwrap_or(i64::MAX);
        self.call(move |pool| async move {
            let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
                // Safe assert: `HANDOFF_COLUMNS` is a fixed list of column names; the rest is bound.
                "SELECT rowid, {HANDOFF_COLUMNS} FROM handoff_receipts \
                 WHERE state = ? AND version > 2 AND rowid > ? ORDER BY rowid LIMIT ?"
            )))
            .bind(state)
            .bind(after_rowid)
            .bind(limit)
            .fetch_all(&pool)
            .await?;
            rows.iter()
                .map(|row| {
                    Ok::<_, StoreError>((row.try_get::<i64, _>("rowid")?, handoff_from_row(row)?))
                })
                .collect()
        })
    }

    /// Pending receipts, and adopted receipts that never issued, of tasks the user discarded, oldest first,
    /// up to one page. A returned receipt (adopted past version 2) may have a pull request behind it, so it
    /// is left out: a discarded task's withdrawal settles only receipts that never reached a push.
    pub fn discarded_unissued_receipts(&self) -> Result<Vec<HandoffReceipt>, StoreError> {
        let limit = i64::try_from(HANDOFF_PAGE_SIZE).unwrap_or(i64::MAX);
        self.call(move |pool| async move {
            let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
                // Safe assert: `HANDOFF_COLUMNS` is a fixed list of column names; the rest is bound.
                "SELECT {HANDOFF_COLUMNS} FROM handoff_receipts AS r \
                 WHERE (r.state = ? OR (r.state = ? AND r.version <= 2)) \
                 AND EXISTS (SELECT 1 FROM task_discards AS d WHERE d.task_id = r.task_id) \
                 ORDER BY r.rowid LIMIT ?"
            )))
            .bind(HandoffState::Pending.as_str())
            .bind(HandoffState::Adopted.as_str())
            .bind(limit)
            .fetch_all(&pool)
            .await?;
            rows.iter().map(handoff_from_row).collect()
        })
    }
}

fn check_binding(binding: &HandoffBinding) -> Result<(), HandoffError> {
    if !valid_run_id(&binding.run_id) {
        return Err(HandoffError::BadRunId);
    }
    if !(1..=MAX_ATTEMPT).contains(&binding.attempt) {
        return Err(HandoffError::BadAttempt);
    }
    if !valid_sha(&binding.base_sha) || !valid_sha(&binding.candidate_sha) {
        return Err(HandoffError::BadSha);
    }
    if !valid_branch(&binding.branch) {
        return Err(HandoffError::BadBranch);
    }
    Ok(())
}

fn valid_run_id(value: &str) -> bool {
    (1..=MAX_RUN_ID_CHARS).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn valid_branch(value: &str) -> bool {
    !value.is_empty()
        && value.chars().count() <= MAX_BRANCH_CHARS
        && !value.chars().any(char::is_control)
}

/// Refuses a pull request whose URL is not its own page on github.com, whose repository or base
/// is malformed, or whose pushed commit is not a full commit id.
fn check_pull_request(pull_request: &HandoffPullRequest) -> Result<(), HandoffError> {
    let page = format!(
        "https://github.com/{}/pull/{}",
        pull_request.repository, pull_request.number
    );
    if !(1..=MAX_PR_NUMBER).contains(&pull_request.number)
        || pull_request.url.len() > MAX_PR_URL_CHARS
        || !pull_request.url.eq_ignore_ascii_case(&page)
        || !valid_repository(&pull_request.repository)
        || !valid_branch(&pull_request.base_branch)
        || !valid_sha(&pull_request.pushed_sha)
    {
        return Err(HandoffError::BadPullRequest);
    }
    Ok(())
}

fn valid_repository(value: &str) -> bool {
    value.len() <= MAX_REPOSITORY_CHARS
        && value.matches('/').count() == 1
        && !value.starts_with('/')
        && !value.ends_with('/')
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/'))
}

fn valid_reason(value: &str) -> bool {
    (1..=MAX_REASON_CHARS).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// The checks and the write behind a claim of a key that is not stored yet.
async fn claim_new(
    transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    binding: &HandoffBinding,
) -> Result<HandoffClaim, StoreError> {
    // The run must be the one the task started: DPES-882 Part B records it on cloud_requests and
    // journals ExecutionStarted with payload.run_id in durable_events. Check durable_events too so
    // a claim still succeeds if a retention sweep (DPES-881) already cleared cloud_requests.
    let started = sqlx::query_scalar::<_, Option<String>>(
        "SELECT run_id FROM cloud_requests WHERE task_id = ?",
    )
    .bind(&binding.task_id)
    .fetch_optional(&mut **transaction)
    .await?
    .flatten();
    let matched = if started.as_deref() == Some(binding.run_id.as_str()) {
        true
    } else if started.is_some() {
        false
    } else {
        sqlx::query_scalar::<_, i64>(
            "SELECT 1 FROM durable_events \
             WHERE task_id = ? AND kind = 'task.transition' \
               AND json_extract(payload, '$.audit') = 'ExecutionStarted' \
               AND json_extract(payload, '$.run_id') = ? \
             LIMIT 1",
        )
        .bind(&binding.task_id)
        .bind(&binding.run_id)
        .fetch_optional(&mut **transaction)
        .await?
        .is_some()
    };
    if !matched {
        return Err(StoreError::RecordNotFound {
            entity: "cloud_run",
            id: binding.run_id.clone(),
        });
    }
    // A run starts on the task's newest attempt, so the attempt must be that one.
    let newest: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM attempts WHERE task_id = ? AND attempt_number = ? \
         AND attempt_number = (SELECT MAX(attempt_number) FROM attempts WHERE task_id = ?)",
    )
    .bind(&binding.task_id)
    .bind(i64::from(binding.attempt))
    .bind(&binding.task_id)
    .fetch_optional(&mut **transaction)
    .await?;
    if newest.is_none() {
        return Err(StoreError::RecordNotFound {
            entity: "cloud_attempt",
            id: format!("{}#{}", binding.task_id, binding.attempt),
        });
    }
    let open: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM handoff_receipts WHERE task_id = ? \
         AND state IN ('pending', 'adopted', 'pr_pending', 'pr_opened') LIMIT 1",
    )
    .bind(&binding.task_id)
    .fetch_optional(&mut **transaction)
    .await?;
    if open.is_some() {
        return Err(StoreError::from(HandoffError::TaskBusy));
    }
    let correlation_id = crate::sqlite_attempts::ensure_correlation_id(
        transaction,
        &binding.task_id,
        i64::from(binding.attempt),
    )
    .await?;
    sqlx::query(
        "INSERT INTO handoff_receipts \
         (task_id, run_id, attempt, base_sha, candidate_sha, branch, state, correlation_id) \
         VALUES (?, ?, ?, ?, ?, ?, 'pending', ?)",
    )
    .bind(&binding.task_id)
    .bind(&binding.run_id)
    .bind(i64::from(binding.attempt))
    .bind(&binding.base_sha)
    .bind(&binding.candidate_sha)
    .bind(&binding.branch)
    .bind(&correlation_id)
    .execute(&mut **transaction)
    .await?;
    let saved = read_receipt(
        transaction,
        &binding.task_id,
        &binding.run_id,
        binding.attempt,
    )
    .await?
    .ok_or_else(|| corrupt("the handoff receipt just written is missing".to_owned()))?;
    Ok(HandoffClaim::Claimed(saved))
}

fn missing(task_id: &str, run_id: &str, attempt: u32) -> StoreError {
    StoreError::RecordNotFound {
        entity: "handoff receipt",
        id: format!("{task_id}/{run_id}/{attempt}"),
    }
}

async fn read_receipt(
    connection: &mut SqliteConnection,
    task_id: &str,
    run_id: &str,
    attempt: u32,
) -> Result<Option<HandoffReceipt>, StoreError> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        // Safe assert: `HANDOFF_COLUMNS` is a fixed list of column names; the key is bound.
        "SELECT {HANDOFF_COLUMNS} FROM handoff_receipts \
         WHERE task_id = ? AND run_id = ? AND attempt = ?"
    )))
    .bind(task_id)
    .bind(run_id)
    .bind(i64::from(attempt))
    .fetch_optional(connection)
    .await?;
    row.as_ref().map(handoff_from_row).transpose()
}

fn handoff_from_row(row: &SqliteRow) -> Result<HandoffReceipt, StoreError> {
    let state: String = row.try_get("state")?;
    let pr_number: Option<i64> = row.try_get("pr_number")?;
    let pull_request = match pr_number {
        None => None,
        Some(_) => Some(HandoffPullRequest {
            number: small(row, "pr_number")?,
            url: row.try_get("pr_url")?,
            repository: row.try_get("repository")?,
            base_branch: row.try_get("base_branch")?,
            pushed_sha: row.try_get("pushed_sha")?,
        }),
    };
    Ok(HandoffReceipt {
        binding: HandoffBinding {
            task_id: row.try_get("task_id")?,
            run_id: row.try_get("run_id")?,
            attempt: small(row, "attempt")?,
            base_sha: row.try_get("base_sha")?,
            candidate_sha: row.try_get("candidate_sha")?,
            branch: row.try_get("branch")?,
        },
        state: HandoffState::parse(&state)
            .ok_or_else(|| corrupt("a stored handoff receipt state is unknown".to_owned()))?,
        reason: row.try_get("reason")?,
        hold_reason: row.try_get("hold_reason")?,
        pull_request,
        version: small(row, "version")?,
        created_at: crate::instant::instant(row, "created_at")?,
        updated_at: crate::instant::instant(row, "updated_at")?,
        correlation_id: row.try_get("correlation_id")?,
    })
}
