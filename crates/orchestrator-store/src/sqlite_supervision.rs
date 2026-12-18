//! Reads the wake scheduler needs from the task tables (DPES-1105 phase 3b).
//!
//! These are read-only. They answer which attempts are really running, how much work each
//! scope holds (the `W` of the check interval), and the few facts a wake notice may name.
//! A task held Queued, by the scheduler or by a closed load gate, has no Running attempt and
//! no session, so it appears in none of these: it is never counted as stalled and adds no
//! work unit.

use std::collections::BTreeMap;

use orchestrator_core::contract::{TaskContract, TaskKind};
use orchestrator_core::records::Project;
use orchestrator_core::supervision::HOUR_MS;
use orchestrator_core::task::{AttemptState, SessionState, TaskState};
use sqlx::Row;

use crate::sqlite_conversations::ConversationTarget;
use crate::sqlite_coordinators::OPEN_TASK_STATES;
use crate::{SqliteStore, StoreError};

/// Longest objective a notice may carry, in bytes.
const OBJECTIVE_BYTES: usize = 80;
const GLOBAL_SCOPE: &str = "conversation:global";
const WORKSTREAM_PREFIX: &str = "conversation:workstream:";

/// A session in Spawning or Running whose attempt is Running.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunningAttempt {
    pub task_id: String,
    pub attempt_id: String,
    pub session_id: String,
    /// Conversation id: the task's workstream, else global.
    pub scope: String,
    /// Time of the session's `session.created` event, in Unix ms.
    pub started_ms: u64,
}

/// The work one scope holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScopeLoad {
    pub scope: String,
    /// Tasks in Running. Global counts every such task.
    pub running_tasks: u32,
    /// A workstream that is a sub-orchestrator: it has a running task, a pending action
    /// proposal or a pending wake record. Always false for Global.
    pub sub_active: bool,
    /// `W` for the interval policy: `running_tasks`, and for Global one more unit for each
    /// active sub-orchestrator.
    pub work_units: u32,
}

/// What a wake notice may say about a task. The text fields are agent output or a failure
/// reason; the daemon redacts them before any prompt sees them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskWakeFacts {
    pub scope: String,
    /// The latest transition that can justify an active blocker or failure wake.
    pub attention_transition: Option<i64>,
    /// The objective on one line, cut to 80 bytes.
    pub objective: String,
    /// The latest attempt's failure reason, cut to 160 bytes. `None` when there is none.
    pub failure_reason: Option<String>,
    /// Files the latest attempt changed. `None` until recorded.
    pub changed_files: Option<u32>,
    /// The latest attempt's summary, cut to 4 KiB. `None` until recorded.
    pub summary: Option<String>,
    /// Whether the task leaves a report rather than a change. This is the executor's test for
    /// storing a report: an Investigate task, or a task of a project that runs in place.
    pub report_only: bool,
    /// The note of the newest `needs-decision` or `blocked` line that the latest attempt's newest
    /// session wrote, cut to [`WAIT_NOTE_BYTES`]. Worker text, already redacted when stored. `None`
    /// when that session wrote none, as after a user interruption that ended a resumed wait.
    pub wait_note: Option<String>,
    /// The user's words the task was started from, on one line, cut to 160 bytes. `None` for a
    /// task the user did not start, such as one a coordinator started for a routed request.
    pub request_text: Option<String>,
    /// Who holds the task's newest open worker question: an orchestrator while a question stance
    /// routes it, the user otherwise. `None` when the task has no open question.
    pub question_routing: Option<orchestrator_core::question::QuestionRouting>,
    /// The parent of the workstream a task is linked to, when that workstream is a sub-workstream.
    pub parent_workstream: Option<String>,
}

/// A sub-workstream whose open request has gone quiet, as `stalled_child_requests` finds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StalledChild {
    pub request_id: String,
    pub child_id: String,
    pub parent_id: String,
}

/// Longest failure reason a wake fact carries, in bytes.
const FAILURE_REASON_BYTES: usize = 160;
/// Longest summary a wake fact carries, in bytes.
const SUMMARY_BYTES: usize = 4096;
/// Longest worker wait note a wake fact carries, in bytes. Matches the stored question cap
/// (`MAX_QUESTION_BYTES`) so the wake turn's evidence block receives the full question or blocker.
const WAIT_NOTE_BYTES: usize = orchestrator_core::question::MAX_QUESTION_BYTES;
/// Longest request a wake fact carries, in bytes.
const REQUEST_BYTES: usize = 160;

/// What kind of open item the global heartbeat lists (DPES-1108 Section D).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenItemKind {
    /// A task that is queued, waiting, failed or failed verification.
    Task,
    /// An action proposal that waits for approval.
    PendingProposal,
    /// An action proposal that failed within the last day.
    FailedProposal,
    /// A question nobody has answered, unless it is deferred.
    OpenQuestion,
    /// A routed request no coordinator has answered.
    RoutedRequest,
    /// An open pull request with failing checks, a conflict, or unhandled review feedback.
    PullRequest,
}

/// One item the global conversation has open across the fleet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GlobalOpenItem {
    pub kind: OpenItemKind,
    /// The id an orchestrator acts on: a task, proposal, question or request id. A pull request
    /// names its task.
    pub id: String,
    /// The item's state: a task's state, or `pending`, `failed`, `open` or `unanswered` for the
    /// other kinds.
    pub state: String,
    /// One line of what the item is, cut to 160 bytes.
    pub summary: String,
    /// Why the item is open, cut to 200 bytes.
    pub reason: String,
    /// When the item became open, in Unix ms.
    pub since_ms: u64,
}

/// Longest summary an open item carries, in bytes.
const OPEN_SUMMARY_BYTES: usize = 160;
/// Longest reason an open item carries, in bytes.
const OPEN_REASON_BYTES: usize = 200;
/// A failed proposal stays open for the heartbeat this long after it failed.
const FAILED_PROPOSAL_WINDOW_MS: u64 = 24 * HOUR_MS;

/// A stored epoch-millisecond value as `u64`; a value that cannot be read as one reads as 0.
fn millis(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

/// `text` cut to at most `max` bytes, on a character boundary.
fn cut_bytes(mut text: String, max: usize) -> String {
    if text.len() > max {
        let mut end = max;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
}

fn encode<T: serde::Serialize>(value: &T) -> Result<String, StoreError> {
    Ok(serde_json::to_string(value)?)
}

/// The conversation that supervises a task: its linked workstream when present, else Global.
fn task_scope(workstream_id: Option<String>) -> String {
    match workstream_id {
        Some(id) => ConversationTarget::Workstream(id).id(),
        // Includes the tasks of retired repository coordinators.
        None => GLOBAL_SCOPE.to_owned(),
    }
}

/// One line of at most 80 bytes: control characters become spaces, runs of spaces collapse,
/// and the cut falls on a character boundary.
pub(crate) fn one_line(text: &str) -> String {
    cut_bytes(flatten(text), OBJECTIVE_BYTES)
}

/// `text` with control characters as spaces and runs of spaces collapsed.
fn flatten(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

impl SqliteStore {
    /// Sessions in Spawning or Running whose attempt is Running, oldest session first. Only
    /// attempts that really started are returned: the executor creates the attempt inside
    /// `launch`, after the scheduler admitted the task, and the session after the worktree
    /// exists. `started_ms` comes from the `session.created` durable event.
    pub fn running_attempts(&self) -> Result<Vec<RunningAttempt>, StoreError> {
        let session_states = [
            encode(&SessionState::Spawning)?,
            encode(&SessionState::Running)?,
        ];
        let attempt_state = encode(&AttemptState::Running)?;
        self.call(move |pool| async move {
            let rows = sqlx::query(
                "SELECT s.task_id, s.attempt_id, s.id AS session_id, ws.workstream_id, \
                        (SELECT CAST(strftime('%s', e.created_at) AS INTEGER) * 1000 \
                           FROM durable_events e \
                          WHERE e.task_id = s.task_id AND e.session_id = s.id \
                            AND e.kind = 'session.created' \
                          ORDER BY e.sequence LIMIT 1) AS started_ms \
                 FROM sessions s \
                 JOIN attempts a ON a.task_id = s.task_id AND a.id = s.attempt_id \
                 JOIN tasks t ON t.id = s.task_id \
                 LEFT JOIN workstream_tasks ws ON ws.task_id = s.task_id \
                 WHERE s.state IN (?, ?) AND a.state = ? AND started_ms IS NOT NULL \
                 ORDER BY s.sequence",
            )
            .bind(&session_states[0])
            .bind(&session_states[1])
            .bind(&attempt_state)
            .fetch_all(&pool)
            .await?;
            rows.into_iter()
                .map(|row| {
                    let started: i64 = row.try_get("started_ms")?;
                    Ok::<_, StoreError>(RunningAttempt {
                        task_id: row.try_get("task_id")?,
                        attempt_id: row.try_get("attempt_id")?,
                        session_id: row.try_get("session_id")?,
                        scope: task_scope(row.try_get("workstream_id")?),
                        started_ms: u64::try_from(started).unwrap_or(0),
                    })
                })
                .collect()
        })
    }

    /// The work each scope holds, sorted by scope. A scope with no work is left out, so a
    /// scope absent from the answer arms no check. Only a Running task is work: a task in
    /// Verifying waits for the user's review and must not keep the check timer going.
    /// A workstream counts its own running tasks and one unit for each active direct child (a
    /// sub-workstream with running work or a waiting decision). Global counts the running tasks it
    /// supervises directly and one unit for each active top-level workstream: never a sub-workstream's
    /// tasks or units.
    pub fn supervision_load(&self) -> Result<Vec<ScopeLoad>, StoreError> {
        let running = encode(&TaskState::Running)?;
        self.call(move |pool| async move {
            // scope -> (running tasks, has other activity)
            let mut scopes: BTreeMap<String, (u32, bool)> = BTreeMap::new();
            let mut total = 0_u32;
            let rows: Vec<(Option<String>, Option<String>, i64)> = sqlx::query_as(
                "SELECT ws.workstream_id, w.parent_id, COUNT(*) FROM tasks t \
                 LEFT JOIN workstream_tasks ws ON ws.task_id = t.id \
                 LEFT JOIN workstreams w ON w.id = ws.workstream_id \
                 WHERE t.state = ? \
                 GROUP BY ws.workstream_id",
            )
            .bind(&running)
            .fetch_all(&pool)
            .await?;
            for (workstream_id, parent_id, count) in rows {
                let count = u32::try_from(count).unwrap_or(u32::MAX);
                if let Some(id) = workstream_id {
                    scopes
                        .entry(ConversationTarget::Workstream(id).id())
                        .or_default()
                        .0 = count;
                }
                // A sub-workstream's tasks are its own unit, counted by its parent and never by Global.
                if parent_id.is_none() {
                    total = total.saturating_add(count);
                }
            }
            let waiting: Vec<String> = sqlx::query_scalar(
                "SELECT scope FROM action_proposals WHERE state = 'pending' \
                 UNION SELECT scope FROM wake_records WHERE state = 'pending'",
            )
            .fetch_all(&pool)
            .await?;
            for scope in waiting {
                if scope.starts_with(WORKSTREAM_PREFIX) {
                    scopes.entry(scope).or_default().1 = true;
                }
            }
            // A child's worker can wait on an open question after its wake was handled or routed up.
            let asking: Vec<String> = sqlx::query_scalar(
                "SELECT 'conversation:workstream:' || w.id FROM decision_holds h \
                 JOIN workstream_tasks wt ON wt.task_id = h.subject_id \
                 JOIN workstreams w ON w.id = wt.workstream_id \
                 WHERE h.subject_kind = 'question' AND h.state = 'active' \
                   AND w.parent_id IS NOT NULL \
                 UNION SELECT h.subject_id FROM decision_holds h \
                 JOIN workstreams w ON h.subject_id = 'conversation:workstream:' || w.id \
                 WHERE h.subject_kind = 'question' AND h.state = 'active' \
                   AND w.parent_id IS NOT NULL",
            )
            .fetch_all(&pool)
            .await?;
            for scope in asking {
                scopes.entry(scope).or_default().1 = true;
            }
            let children: Vec<(String, String, String)> = sqlx::query_as(
                "SELECT id, parent_id, state FROM workstreams WHERE parent_id IS NOT NULL",
            )
            .fetch_all(&pool)
            .await?;
            // A non-archived child with running work or a waiting decision is one unit of its parent.
            let mut parent_of: BTreeMap<String, String> = BTreeMap::new();
            let mut active_children: BTreeMap<String, u32> = BTreeMap::new();
            for (child, parent, state) in children {
                let child_scope = ConversationTarget::Workstream(child).id();
                let (running_tasks, waiting) =
                    scopes.get(&child_scope).copied().unwrap_or((0, false));
                if state != "archived" && (running_tasks > 0 || waiting) {
                    let parent_scope = ConversationTarget::Workstream(parent.clone()).id();
                    *active_children.entry(parent_scope).or_default() += 1;
                }
                parent_of.insert(child_scope, parent);
            }
            let mut activity = scopes;
            for parent_scope in active_children.keys() {
                activity.entry(parent_scope.clone()).or_default();
            }
            let mut sub_orchestrators = 0_u32;
            let mut loads = Vec::new();
            for (scope, (running_tasks, waiting)) in activity {
                let children = active_children.get(&scope).copied().unwrap_or(0);
                let sub_active = running_tasks > 0 || waiting || children > 0;
                if !sub_active {
                    continue;
                }
                if !parent_of.contains_key(&scope) {
                    sub_orchestrators += 1;
                }
                loads.push(ScopeLoad {
                    scope,
                    running_tasks,
                    sub_active,
                    work_units: running_tasks.saturating_add(children),
                });
            }
            let global_units = total.saturating_add(sub_orchestrators);
            if global_units > 0 {
                loads.push(ScopeLoad {
                    scope: GLOBAL_SCOPE.to_owned(),
                    running_tasks: total,
                    sub_active: false,
                    work_units: global_units,
                });
            }
            loads.sort_by(|a, b| a.scope.cmp(&b.scope));
            Ok(loads)
        })
    }

    /// Sub-workstreams whose open routed request has gone quiet for `quiet_ms`: the request is older
    /// than the window, the child has no open task or pending proposal, and no wake turn of the child
    /// started inside the window. Each row is one request, so its parent is told once.
    pub fn stalled_child_requests(
        &self,
        now_ms: u64,
        quiet_ms: u64,
    ) -> Result<Vec<StalledChild>, StoreError> {
        let cutoff = i64::try_from(now_ms.saturating_sub(quiet_ms)).unwrap_or(0);
        let sql = format!(
            "SELECT r.id, c.id, c.parent_id FROM routed_requests r \
             JOIN workstreams c ON c.id = r.target_id \
             WHERE r.target_kind = 'workstream' AND c.parent_id IS NOT NULL \
               AND c.state <> 'archived' \
               AND CAST(strftime('%s', r.created_at) AS INTEGER) * 1000 <= ?1 \
               AND NOT EXISTS (SELECT 1 FROM coordinator_reports rp \
                               WHERE rp.request_id = r.id AND rp.verb = 'answer') \
               AND NOT EXISTS (SELECT 1 FROM workstream_tasks wt \
                               JOIN tasks t ON t.id = wt.task_id \
                               WHERE wt.workstream_id = c.id AND t.state IN {OPEN_TASK_STATES}) \
               AND NOT EXISTS (SELECT 1 FROM action_proposals ap \
                               WHERE ap.scope = 'conversation:workstream:' || c.id \
                                 AND ap.state = 'pending') \
               AND NOT EXISTS (SELECT 1 FROM wake_turn_ledger l \
                               WHERE l.scope = 'conversation:workstream:' || c.id \
                                 AND l.started_ms > ?1) \
             ORDER BY r.created_at, r.id"
        );
        self.call(move |pool| async move {
            let rows: Vec<(String, String, String)> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(cutoff)
                .fetch_all(&pool)
                .await?;
            Ok(rows
                .into_iter()
                .map(|(request_id, child_id, parent_id)| StalledChild {
                    request_id,
                    child_id,
                    parent_id,
                })
                .collect())
        })
    }

    /// Redacted detail captured with a failure or blocker transition. Older transitions have
    /// no snapshot: their original detail cannot be recovered safely from mutable attempts.
    pub fn coordinator_event_detail(
        &self,
        event: &crate::StreamEvent,
    ) -> Result<Option<String>, StoreError> {
        let sequence = event.sequence;
        let task_id = event.task_id.clone();
        self.call(move |pool| async move {
            Ok(sqlx::query_scalar(
                "SELECT d.detail FROM coordinator_event_details d \
                 JOIN durable_events e ON e.sequence = d.event_sequence \
                 WHERE d.event_sequence = ? AND e.task_id = ? AND e.kind = 'task.transition'",
            )
            .bind(sequence)
            .bind(task_id)
            .fetch_optional(&pool)
            .await?)
        })
    }

    /// The scope, one-line objective and latest-attempt facts of a task, for a wake notice. `None`
    /// for an unknown task. The daemon applies its own sanitizer on top, so no path reaches a
    /// prompt.
    pub fn task_wake_facts(&self, task_id: &str) -> Result<Option<TaskWakeFacts>, StoreError> {
        let task_id = task_id.to_owned();
        self.call(move |pool| async move {
            let row = sqlx::query(
                "SELECT ws.workstream_id, \
                        CASE WHEN t.archived_at IS NULL AND t.state IN \
                            ('\"Waiting\"', '\"Failed\"', '\"VerificationFailed\"') \
                            THEN (SELECT MAX(e.sequence) FROM durable_events e \
                                  WHERE e.task_id = t.id AND e.kind = 'task.transition') \
                        END AS attention_transition, \
                        COALESCE(json_extract(t.contract_json, '$.objective'), '') AS objective, \
                        t.contract_json, p.id AS project_id, p.root_path AS project_root, \
                        p.settings AS project_settings, \
                        latest.failure_reason, latest.changed_files, latest.summary, \
                        (SELECT e.note FROM task_status_events e \
                          WHERE e.task_id = t.id AND e.attempt_id = latest.id \
                            AND e.session_id = (SELECT s.id FROM sessions s \
                              WHERE s.task_id = t.id AND s.attempt_id = latest.id \
                              ORDER BY s.sequence DESC LIMIT 1) \
                            AND e.verb IN ('needs-decision', 'blocked') \
                          ORDER BY e.line_no DESC LIMIT 1) AS wait_note, \
                          (SELECT o.request_text FROM task_origins o WHERE o.task_id = t.id) AS request_text, \
                          (SELECT h.routing FROM decision_holds h WHERE h.subject_kind = 'question' \
                            AND h.state = 'active' AND h.subject_id = t.id \
                          ORDER BY h.rowid DESC LIMIT 1) AS question_routing, \
                          (SELECT w.parent_id FROM workstreams w WHERE w.id = ws.workstream_id) AS parent_workstream \
                 FROM tasks t LEFT JOIN workstream_tasks ws ON ws.task_id = t.id \
                 LEFT JOIN projects p ON p.id = t.project_id \
                 LEFT JOIN attempts latest ON latest.task_id = t.id \
                 AND latest.attempt_number = (SELECT MAX(a.attempt_number) FROM attempts a WHERE a.task_id = t.id) \
                 WHERE t.id = ?",
            )
            .bind(&task_id)
            .fetch_optional(&pool)
            .await?;
            row.map(|row| {
                let objective: String = row.try_get("objective")?;
                let changed_files = row
                    .try_get::<Option<i64>, _>("changed_files")?
                    .map(|count| {
                        u32::try_from(count).map_err(|_| StoreError::Corrupt {
                            task_id: task_id.clone(),
                            detail: "changed file count exceeds u32".to_owned(),
                        })
                    })
                    .transpose()?;
                let contract: TaskContract =
                    serde_json::from_str(&row.try_get::<String, _>("contract_json")?)?;
                // A task whose project row is missing is not in place.
                let in_place = match row.try_get::<Option<String>, _>("project_settings")? {
                    Some(settings) => Project {
                        id: row.try_get("project_id")?,
                        root_path: row.try_get("project_root")?,
                        settings: serde_json::from_str(&settings)?,
                    }
                    .is_in_place(),
                    None => false,
                };
                Ok::<_, StoreError>(TaskWakeFacts {
                    scope: task_scope(row.try_get("workstream_id")?),
                    attention_transition: row.try_get("attention_transition")?,
                    objective: one_line(&objective),
                    failure_reason: row
                        .try_get::<Option<String>, _>("failure_reason")?
                        .map(|reason| cut_bytes(reason, FAILURE_REASON_BYTES)),
                    changed_files,
                    summary: row
                        .try_get::<Option<String>, _>("summary")?
                        .map(|summary| cut_bytes(summary, SUMMARY_BYTES)),
                    report_only: contract.kind == TaskKind::Investigate || in_place,
                    wait_note: row
                        .try_get::<Option<String>, _>("wait_note")?
                        .map(|note| cut_bytes(note, WAIT_NOTE_BYTES)),
                    request_text: row
                        .try_get::<Option<String>, _>("request_text")?
                        .map(|text| cut_bytes(one_line(&text), REQUEST_BYTES))
                        .filter(|text| !text.is_empty()),
                    question_routing: row
                        .try_get::<Option<String>, _>("question_routing")?
                        .and_then(|routing| {
                            orchestrator_core::question::QuestionRouting::parse(&routing)
                        }),
                    parent_workstream: row.try_get::<Option<String>, _>("parent_workstream")?,
                })
            })
            .transpose()
        })
    }

    /// The work the global conversation has open across the fleet, oldest first, at most `limit`
    /// items (DPES-1108 Section D). A task is open while it is queued, waiting, failed or failed
    /// verification, unless it is archived or discarded. A proposal is open while pending and for
    /// a day after it failed. A question is open unless it is deferred at `now_ms`. A routed
    /// request is open until a coordinator answers it. A pull request is open while its checks
    /// fail, it conflicts, or its review feedback is unhandled.
    pub fn global_open_items(
        &self,
        now_ms: u64,
        limit: usize,
    ) -> Result<Vec<GlobalOpenItem>, StoreError> {
        let queued = encode(&TaskState::Queued)?;
        let waiting = encode(&TaskState::Waiting)?;
        let failed = encode(&TaskState::Failed)?;
        let verification_failed = encode(&TaskState::VerificationFailed)?;
        let now = i64::try_from(now_ms).unwrap_or(i64::MAX);
        let failed_since =
            i64::try_from(now_ms.saturating_sub(FAILED_PROPOSAL_WINDOW_MS)).unwrap_or(0);
        let row_limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.call(move |pool| async move {
            let mut items: Vec<GlobalOpenItem> = Vec::new();
            let tasks = sqlx::query(
                "SELECT t.id, t.state, \
                        COALESCE(json_extract(t.contract_json, '$.objective'), '') AS objective, \
                        latest.failure_reason, \
                        (SELECT e.note FROM task_status_events e \
                          WHERE e.task_id = t.id AND e.attempt_id = latest.id \
                            AND e.session_id = (SELECT s.id FROM sessions s \
                              WHERE s.task_id = t.id AND s.attempt_id = latest.id \
                              ORDER BY s.sequence DESC LIMIT 1) \
                            AND e.verb IN ('needs-decision', 'blocked') \
                          ORDER BY e.line_no DESC LIMIT 1) AS wait_note, \
                        COALESCE((SELECT CAST(strftime('%s', MAX(d.created_at)) AS INTEGER) * 1000 \
                                    FROM durable_events d WHERE d.task_id = t.id \
                                      AND d.kind IN ('task.created', 'task.transition')), ?) AS since_ms \
                 FROM tasks t \
                 LEFT JOIN attempts latest ON latest.task_id = t.id \
                   AND latest.attempt_number = \
                     (SELECT MAX(a.attempt_number) FROM attempts a WHERE a.task_id = t.id) \
                 WHERE t.state IN (?, ?, ?, ?) AND t.archived_at IS NULL \
                   AND NOT EXISTS (SELECT 1 FROM task_discards d WHERE d.task_id = t.id) \
                 ORDER BY since_ms LIMIT ?",
            )
            .bind(now)
            .bind(&queued)
            .bind(&waiting)
            .bind(&failed)
            .bind(&verification_failed)
            .bind(row_limit)
            .fetch_all(&pool)
            .await?;
            for row in tasks {
                let state: TaskState = serde_json::from_str(&row.try_get::<String, _>("state")?)?;
                let failure: Option<String> = row.try_get("failure_reason")?;
                let reason = match state {
                    TaskState::Queued => "queued".to_owned(),
                    TaskState::Waiting => row
                        .try_get::<Option<String>, _>("wait_note")?
                        .unwrap_or_else(|| "waiting".to_owned()),
                    TaskState::VerificationFailed => {
                        failure.unwrap_or_else(|| "verification failed".to_owned())
                    }
                    _ => failure.unwrap_or_else(|| "failed".to_owned()),
                };
                items.push(GlobalOpenItem {
                    kind: OpenItemKind::Task,
                    id: row.try_get("id")?,
                    state: format!("{state:?}"),
                    summary: one_line(&row.try_get::<String, _>("objective")?),
                    reason: cut_bytes(flatten(&reason), OPEN_REASON_BYTES),
                    since_ms: millis(row.try_get("since_ms")?),
                });
            }
            let pending = sqlx::query(
                "SELECT p.id, p.kind, p.subject, \
                        CAST(strftime('%s', p.created_at) AS INTEGER) * 1000 AS since_ms \
                 FROM action_proposals p WHERE p.state = 'pending' \
                 ORDER BY since_ms LIMIT ?",
            )
            .bind(row_limit)
            .fetch_all(&pool)
            .await?;
            for row in pending {
                items.push(GlobalOpenItem {
                    kind: OpenItemKind::PendingProposal,
                    id: row.try_get("id")?,
                    state: "pending".to_owned(),
                    summary: cut_bytes(
                        flatten(&row.try_get::<String, _>("subject")?),
                        OPEN_SUMMARY_BYTES,
                    ),
                    reason: format!("{} waits for approval", row.try_get::<String, _>("kind")?),
                    since_ms: millis(row.try_get("since_ms")?),
                });
            }
            let failed_proposals = sqlx::query(
                "SELECT p.id, p.subject, p.error_code, p.error_detail, \
                        CAST(strftime('%s', p.updated_at) AS INTEGER) * 1000 AS since_ms \
                 FROM action_proposals p WHERE p.state = 'failed' \
                   AND CAST(strftime('%s', p.updated_at) AS INTEGER) * 1000 >= ? \
                 ORDER BY since_ms LIMIT ?",
            )
            .bind(failed_since)
            .bind(row_limit)
            .fetch_all(&pool)
            .await?;
            for row in failed_proposals {
                let reason = match (
                    row.try_get::<Option<String>, _>("error_code")?,
                    row.try_get::<Option<String>, _>("error_detail")?,
                ) {
                    (Some(code), Some(detail)) => format!("{code}: {detail}"),
                    (Some(code), None) => code,
                    (None, Some(detail)) => detail,
                    (None, None) => "failed".to_owned(),
                };
                items.push(GlobalOpenItem {
                    kind: OpenItemKind::FailedProposal,
                    id: row.try_get("id")?,
                    state: "failed".to_owned(),
                    summary: cut_bytes(
                        flatten(&row.try_get::<String, _>("subject")?),
                        OPEN_SUMMARY_BYTES,
                    ),
                    reason: cut_bytes(flatten(&reason), OPEN_REASON_BYTES),
                    since_ms: millis(row.try_get("since_ms")?),
                });
            }
            let questions = sqlx::query(
                "SELECT h.id, h.question, h.routing, \
                        CAST(strftime('%s', h.created_at) AS INTEGER) * 1000 AS since_ms \
                 FROM decision_holds h \
                 WHERE h.subject_kind = 'question' AND h.state = 'active' \
                   AND (h.until_ms IS NULL OR h.until_ms <= ?) \
                 ORDER BY since_ms LIMIT ?",
            )
            .bind(now)
            .bind(row_limit)
            .fetch_all(&pool)
            .await?;
            for row in questions {
                items.push(GlobalOpenItem {
                    kind: OpenItemKind::OpenQuestion,
                    id: row.try_get("id")?,
                    state: "open".to_owned(),
                    summary: cut_bytes(
                        flatten(&row.try_get::<String, _>("question")?),
                        OPEN_SUMMARY_BYTES,
                    ),
                    reason: format!("routed to {}", row.try_get::<String, _>("routing")?),
                    since_ms: millis(row.try_get("since_ms")?),
                });
            }
            // Requests to archived workstreams and retired project coordinators are history.
            let requests = sqlx::query(
                "SELECT r.id, r.target_kind, r.target_id, r.work, \
                        CAST(strftime('%s', r.created_at) AS INTEGER) * 1000 AS since_ms \
                 FROM routed_requests r \
                 JOIN workstreams w ON w.id = r.target_id \
                 WHERE NOT EXISTS (SELECT 1 FROM coordinator_reports c \
                   WHERE c.request_id = r.id AND c.verb = 'answer') \
                   AND r.target_kind = 'workstream' AND w.state <> 'archived' \
                 ORDER BY since_ms LIMIT ?",
            )
            .bind(row_limit)
            .fetch_all(&pool)
            .await?;
            for row in requests {
                items.push(GlobalOpenItem {
                    kind: OpenItemKind::RoutedRequest,
                    id: row.try_get("id")?,
                    state: "unanswered".to_owned(),
                    summary: cut_bytes(
                        flatten(&row.try_get::<String, _>("work")?),
                        OPEN_SUMMARY_BYTES,
                    ),
                    reason: format!(
                        "not answered by {} {}",
                        row.try_get::<String, _>("target_kind")?,
                        row.try_get::<String, _>("target_id")?
                    ),
                    since_ms: millis(row.try_get("since_ms")?),
                });
            }
            let pulls = sqlx::query(
                "SELECT pr.task_id, pr.number, pr.title, pr.mergeable, pr.required_failed, \
                        pr.changed_ms, \
                        EXISTS (SELECT 1 FROM pull_request_feedback f WHERE f.task_id = pr.task_id \
                          AND f.new_keys <> '[]' AND f.new_keys <> '') AS unhandled \
                 FROM pull_requests pr JOIN tasks t ON t.id = pr.task_id \
                 WHERE pr.state = 'open' AND t.archived_at IS NULL \
                   AND NOT EXISTS (SELECT 1 FROM task_discards d WHERE d.task_id = pr.task_id) \
                   AND (pr.required_failed > 0 OR pr.mergeable = 'no' OR EXISTS (\
                     SELECT 1 FROM pull_request_feedback f WHERE f.task_id = pr.task_id \
                       AND f.new_keys <> '[]' AND f.new_keys <> '')) \
                 ORDER BY pr.changed_ms LIMIT ?",
            )
            .bind(row_limit)
            .fetch_all(&pool)
            .await?;
            for row in pulls {
                let mut reasons = Vec::new();
                if row.try_get::<i64, _>("required_failed")? > 0 {
                    reasons.push("failing checks");
                }
                if row.try_get::<String, _>("mergeable")? == "no" {
                    reasons.push("conflicts");
                }
                if row.try_get::<i64, _>("unhandled")? != 0 {
                    reasons.push("unhandled review feedback");
                }
                let title = row.try_get::<String, _>("title")?;
                items.push(GlobalOpenItem {
                    kind: OpenItemKind::PullRequest,
                    id: row.try_get("task_id")?,
                    state: "open".to_owned(),
                    summary: cut_bytes(
                        flatten(&format!("#{} {title}", row.try_get::<i64, _>("number")?)),
                        OPEN_SUMMARY_BYTES,
                    ),
                    reason: reasons.join(", "),
                    since_ms: millis(row.try_get("changed_ms")?),
                });
            }
            items.sort_by(|a, b| a.since_ms.cmp(&b.since_ms).then_with(|| a.id.cmp(&b.id)));
            items.truncate(limit);
            Ok(items)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use orchestrator_core::contract::{
        AutonomyPolicy, DeliveryPolicy, TaskContract, TaskKind, VerificationPolicy,
    };
    use orchestrator_core::records::Project;
    use orchestrator_core::task::{Attempt, Session, TaskEvent};
    use orchestrator_core::workstream::{Workstream, WorkstreamState};

    use super::*;
    use crate::{LoadPatch, SettingsPatch, Store, SupervisionPatch, WakeLimitsPatch};
    use orchestrator_core::supervision::{MonitoringMode, WakeLimits};

    fn open() -> (tempfile::TempDir, SqliteStore) {
        let directory = tempfile::tempdir().unwrap();
        let store = SqliteStore::new(&directory.path().join("store.sqlite")).unwrap();
        store
            .register_project(&Project {
                id: "p".into(),
                root_path: "/repo".into(),
                settings: serde_json::json!({}),
            })
            .unwrap();
        (directory, store)
    }

    fn make_task(store: &SqliteStore, id: &str, objective: &str) {
        let contract = TaskContract {
            cloud_overflow: None,
            id: id.into(),
            project_id: "p".into(),
            parent_id: None,
            objective: objective.into(),
            kind: TaskKind::Implement,
            agent: "codex".into(),
            dependencies: Vec::new(),
            verification: VerificationPolicy::Commands {
                commands: vec![vec!["true".into()]],
            },
            delivery: DeliveryPolicy::LocalReview,
            autonomy: AutonomyPolicy::WorkspaceWrites,
            max_retries: 1,
            max_repairs: 1,
            model_selection: None,
            work_item: None,
            permission: Default::default(),
            execution_target: Some(orchestrator_core::contract::ExecutionTarget::Local),
            title: None,
        };
        store
            .create(&contract, &crate::test_assignment(&contract))
            .unwrap();
        store.transition(id, TaskEvent::Admit).unwrap();
    }

    /// A task with a Running attempt and a Spawning session, the way the executor leaves it.
    fn run_task(store: &SqliteStore, id: &str) {
        make_task(store, id, "x");
        let attempt = format!("{id}-a1");
        // The store takes an attempt only while the task is Queued; the task starts running after.
        store
            .add_attempt(
                id,
                &Attempt {
                    id: attempt.clone(),
                    task_id: id.into(),
                    attempt_number: 1,
                    state: AttemptState::Pending,
                    failure_reason: None,
                    summary: None,
                    changed_files: None,
                },
            )
            .unwrap();
        store
            .update_attempt_state(id, &attempt, AttemptState::Running)
            .unwrap();
        store.transition(id, TaskEvent::ExecutionStarted).unwrap();
        store
            .add_session(
                id,
                &Session {
                    id: format!("{id}-s1"),
                    attempt_id: attempt,
                    adapter: "codex".into(),
                    state: SessionState::Spawning,
                },
            )
            .unwrap();
    }

    fn workstream(store: &SqliteStore, id: &str) {
        store
            .create_workstream(
                &Workstream {
                    id: id.into(),
                    title: id.into(),
                    summary: String::new(),
                    state: WorkstreamState::Active,
                    revision: 1,
                    repositories: Vec::new(),
                    parent_id: None,
                },
                "test",
            )
            .unwrap();
    }

    fn execute(store: &SqliteStore, sql: &'static str) -> Result<(), sqlx::Error> {
        store
            .call(move |pool| async move { Ok(sqlx::query(sql).execute(&pool).await.map(|_| ())) })
            .unwrap()
    }

    fn scalar(store: &SqliteStore, sql: &'static str) -> i64 {
        store
            .call(move |pool| async move { Ok(sqlx::query_scalar(sql).fetch_one(&pool).await?) })
            .unwrap()
    }

    fn is_invalid_input(error: &StoreError) -> bool {
        matches!(error, StoreError::Io(cause) if cause.kind() == std::io::ErrorKind::InvalidInput)
    }

    #[test]
    fn running_attempts_report_session_start_time() {
        let (_directory, store) = open();
        run_task(&store, "t1");
        // A queued task and a task whose attempt is only Pending have no running attempt.
        make_task(&store, "queued", "held by the load gate");
        make_task(&store, "pending", "y");
        store
            .add_attempt(
                "pending",
                &Attempt {
                    id: "pa".into(),
                    task_id: "pending".into(),
                    attempt_number: 1,
                    state: AttemptState::Pending,
                    failure_reason: None,
                    summary: None,
                    changed_files: None,
                },
            )
            .unwrap();
        store
            .transition("pending", TaskEvent::ExecutionStarted)
            .unwrap();
        execute(
            &store,
            "UPDATE durable_events SET created_at = '2026-01-02 03:04:05' \
             WHERE kind = 'session.created'",
        )
        .unwrap();
        let found = store.running_attempts().unwrap();
        assert_eq!(
            found,
            vec![RunningAttempt {
                task_id: "t1".into(),
                attempt_id: "t1-a1".into(),
                session_id: "t1-s1".into(),
                scope: "conversation:global".into(),
                // 2026-01-02 03:04:05 UTC
                started_ms: 1_767_323_045_000,
            }]
        );
    }

    #[test]
    fn a_task_held_queued_is_never_a_running_attempt_or_a_work_unit() {
        let (_directory, store) = open();
        for index in 0..30 {
            make_task(&store, &format!("held-{index}"), "waiting");
        }
        assert!(store.running_attempts().unwrap().is_empty());
        assert!(store.supervision_load().unwrap().is_empty());
    }

    #[test]
    fn supervision_load_counts_tasks_and_sub_orchestrators() {
        let (_directory, store) = open();
        workstream(&store, "w1");
        workstream(&store, "w2");
        workstream(&store, "idle");
        run_task(&store, "t1");
        run_task(&store, "t2");
        run_task(&store, "t3");
        store.link_task("w1", "t1", None).unwrap();
        store.link_task("w1", "t2", None).unwrap();
        // w2 has no running task but a pending wake record, so it is active.
        store
            .record_wake_events(
                &[crate::sqlite_wake::NewWakeRecord {
                    scope: "conversation:workstream:w2".into(),
                    kind: crate::sqlite_wake::WakeKind::TaskFailed,
                    subject: "t9".into(),
                    dedupe_key: "failed:t9:1".into(),
                    notice: "Task t9 failed.".into(),
                    needs_model: true,
                    stalled_task_id: None,
                    task_id: None,
                }],
                MonitoringMode::On,
                1,
            )
            .unwrap();
        let loads = store.supervision_load().unwrap();
        let by_scope: Vec<(&str, u32, bool, u32)> = loads
            .iter()
            .map(|load| {
                (
                    load.scope.as_str(),
                    load.running_tasks,
                    load.sub_active,
                    load.work_units,
                )
            })
            .collect();
        assert_eq!(
            by_scope,
            vec![
                // Global: three running tasks and two active sub-orchestrators.
                ("conversation:global", 3, false, 5),
                ("conversation:workstream:w1", 2, true, 2),
                ("conversation:workstream:w2", 0, true, 0),
            ]
        );
        let scopes: Vec<_> = store
            .running_attempts()
            .unwrap()
            .into_iter()
            .map(|attempt| (attempt.task_id, attempt.scope))
            .collect();
        assert!(scopes.contains(&("t1".to_owned(), "conversation:workstream:w1".to_owned())));
        assert!(scopes.contains(&("t3".to_owned(), "conversation:global".to_owned())));
    }

    #[test]
    fn task_facts_name_the_scope_and_a_short_one_line_objective() {
        let (_directory, store) = open();
        workstream(&store, "w1");
        make_task(&store, "t1", &format!("fix the  thing {}", "é".repeat(60)));
        store.link_task("w1", "t1", None).unwrap();
        let facts = store.task_wake_facts("t1").unwrap().unwrap();
        assert_eq!(facts.scope, "conversation:workstream:w1");
        assert!(facts.objective.starts_with("fix the thing é"));
        assert!(facts.objective.len() <= 80 && !facts.objective.contains('\n'));
        assert!(store.task_wake_facts("missing").unwrap().is_none());
    }

    #[test]
    fn a_wake_fact_carries_the_request_the_task_was_started_from() {
        let (_directory, store) = open();
        make_task(&store, "t1", "fix the thing");
        store
            .begin_conversation_turn_as(
                &crate::ConversationTarget::Global,
                "user-turn",
                "Add retry to the uploader.\nAnd a test.",
                "runtime",
                "1.0.0",
                crate::TurnTrigger::User,
                Vec::new(),
            )
            .unwrap();
        store
            .finish_conversation_turn("user-turn", &crate::TurnOutcome::Completed)
            .unwrap();
        store.record_task_origin("t1", "user-turn", "p-1").unwrap();
        let facts = store.task_wake_facts("t1").unwrap().unwrap();
        // One line, like the objective, so a notice line never breaks in two.
        assert_eq!(
            facts.request_text.as_deref(),
            Some("Add retry to the uploader. And a test.")
        );
        // A task the user did not start has no request to name.
        make_task(&store, "t2", "routed");
        assert_eq!(
            store.task_wake_facts("t2").unwrap().unwrap().request_text,
            None
        );
    }

    #[test]
    fn a_verifying_task_is_not_a_work_unit() {
        let (_directory, store) = open();
        workstream(&store, "w1");
        run_task(&store, "t1");
        store.link_task("w1", "t1", None).unwrap();
        run_task(&store, "t2");
        // t2 is ready for the user's review: it is Verifying, not running.
        store.transition("t2", TaskEvent::CandidateReady).unwrap();
        let loads = store.supervision_load().unwrap();
        let by_scope: Vec<(&str, u32, bool, u32)> = loads
            .iter()
            .map(|load| {
                (
                    load.scope.as_str(),
                    load.running_tasks,
                    load.sub_active,
                    load.work_units,
                )
            })
            .collect();
        assert_eq!(
            by_scope,
            vec![
                // Global: one running task and one active sub-orchestrator.
                ("conversation:global", 1, false, 2),
                ("conversation:workstream:w1", 1, true, 1),
            ]
        );
        // A store whose only task is Verifying has no work, so no check timer runs.
        let (_other_directory, only_verifying) = open();
        run_task(&only_verifying, "v");
        only_verifying
            .transition("v", TaskEvent::CandidateReady)
            .unwrap();
        assert!(only_verifying.supervision_load().unwrap().is_empty());
    }

    #[test]
    fn task_facts_carry_the_latest_attempt_within_the_byte_caps() {
        let (_directory, store) = open();
        run_task(&store, "t1");
        // 201 bytes. The 160-byte cut falls inside a two-byte character, so it steps back to 159.
        store
            .record_attempt_failure("t1", "t1-a1", &format!("a{}", "é".repeat(100)))
            .unwrap();
        store
            .record_attempt_summary("t1", "t1-a1", Some(&"é".repeat(3000)), Some(4))
            .unwrap();
        let facts = store.task_wake_facts("t1").unwrap().unwrap();
        assert_eq!(facts.failure_reason.map(|reason| reason.len()), Some(159));
        assert_eq!(facts.summary.map(|summary| summary.len()), Some(4096));
        assert_eq!(facts.changed_files, Some(4));
    }

    #[test]
    fn event_details_are_redacted_snapshots_not_mutable_attempt_reasons() {
        let (_directory, store) = open();
        run_task(&store, "t1");
        let reason = "failure token=private-value and more context";
        store.record_attempt_failure("t1", "t1-a1", reason).unwrap();
        store.transition("t1", TaskEvent::ExecutionFailed).unwrap();
        let event = store
            .stream_events_after(0, 100)
            .unwrap()
            .into_iter()
            .find(|event| event.kind == "task.transition" && event.payload["state"] == "Failed")
            .unwrap();
        assert!(!event.payload.to_string().contains(reason));
        let snapshot = store.coordinator_event_detail(&event).unwrap().unwrap();
        assert_eq!(snapshot, orchestrator_diagnostics::redact(reason));
        assert!(!snapshot.contains("private-value"));
        store
            .call(|pool| async move {
                sqlx::query(
                    "UPDATE attempts SET failure_reason = 'later failure' WHERE id = 't1-a1'",
                )
                .execute(&pool)
                .await?;
                Ok(())
            })
            .unwrap();
        assert_eq!(
            store.coordinator_event_detail(&event).unwrap(),
            Some(snapshot)
        );

        run_task(&store, "t2");
        store
            .update_attempt_state("t2", "t2-a1", AttemptState::Failed)
            .unwrap();
        store.transition("t2", TaskEvent::ExecutionFailed).unwrap();
        let missing = store
            .stream_events_after(0, 100)
            .unwrap()
            .into_iter()
            .find(|event| event.task_id == "t2" && event.payload["state"] == "Failed")
            .unwrap();
        store
            .call(|pool| async move {
                sqlx::query(
                    "UPDATE attempts SET failure_reason = 'later failure' WHERE id = 't2-a1'",
                )
                .execute(&pool)
                .await?;
                Ok(())
            })
            .unwrap();
        assert_eq!(store.coordinator_event_detail(&missing).unwrap(), None);
    }

    #[test]
    fn a_report_only_task_is_flagged_in_its_wake_facts() {
        let (_directory, store) = open();
        store
            .register_project(&Project {
                id: "home".into(),
                root_path: "/home/me".into(),
                settings: serde_json::json!({"in_place": true}),
            })
            .unwrap();
        let create = |id: &str, project: &str, kind: TaskKind, delivery: DeliveryPolicy| {
            let contract = TaskContract {
                cloud_overflow: None,
                id: id.into(),
                project_id: project.into(),
                parent_id: None,
                objective: id.into(),
                kind,
                agent: "codex".into(),
                dependencies: Vec::new(),
                verification: VerificationPolicy::Commands {
                    commands: vec![vec!["true".into()]],
                },
                delivery,
                autonomy: AutonomyPolicy::WorkspaceWrites,
                max_retries: 1,
                max_repairs: 1,
                model_selection: None,
                work_item: None,
                permission: Default::default(),
                execution_target: Some(orchestrator_core::contract::ExecutionTarget::Local),
                title: None,
            };
            store
                .create(&contract, &crate::test_assignment(&contract))
                .unwrap();
        };
        create(
            "change",
            "p",
            TaskKind::Implement,
            DeliveryPolicy::LocalReview,
        );
        create(
            "scout",
            "p",
            TaskKind::Investigate,
            DeliveryPolicy::ReportOnly,
        );
        create(
            "home-change",
            "home",
            TaskKind::Implement,
            DeliveryPolicy::LocalReview,
        );
        // Only the executor's test counts: a ReportOnly delivery alone leaves no report.
        create(
            "delivery-only",
            "p",
            TaskKind::Implement,
            DeliveryPolicy::ReportOnly,
        );
        let report_only = |id: &str| store.task_wake_facts(id).unwrap().unwrap().report_only;
        assert!(!report_only("change"));
        assert!(report_only("scout"));
        assert!(report_only("home-change"));
        assert!(!report_only("delivery-only"));
    }

    #[test]
    fn open_tasks_carry_the_latest_attempt_time_in_state_and_report_facts() {
        let (_directory, store) = open();
        run_task(&store, "t1");
        store
            .record_attempt_failure("t1", "t1-a1", "The agent exited with code 2.")
            .unwrap();
        store
            .record_attempt_summary("t1", "t1-a1", Some("Partial work."), Some(2))
            .unwrap();
        let first = |store: &SqliteStore| {
            store
                .task_overview(10)
                .unwrap()
                .open
                .into_iter()
                .next()
                .unwrap()
        };
        let task = first(&store);
        assert_eq!(
            task.failure_reason.as_deref(),
            Some("The agent exited with code 2.")
        );
        assert_eq!(
            (
                task.changed_files,
                task.minutes_in_state,
                task.report_relayed
            ),
            (Some(2), Some(0), None)
        );
        // A captured report is not yet relayed until a relay marks it.
        assert!(store
            .capture_task_report("t1", "t1-a1", "Findings.", false, "2026-01-01T00:00:00Z")
            .unwrap());
        assert_eq!(first(&store).report_relayed, Some(false));
        assert!(store
            .mark_task_report_relayed("t1", "2026-01-01T00:00:01Z")
            .unwrap());
        assert_eq!(first(&store).report_relayed, Some(true));
    }

    #[test]
    fn settings_default_to_the_phase_three_values() {
        let (_directory, store) = open();
        let settings = store.orchestrator_settings().unwrap();
        assert_eq!(settings.mode, MonitoringMode::On);
        assert_eq!(
            (
                settings.supervision.base_interval_secs,
                settings.supervision.min_interval_secs,
                settings.supervision.attempt_wall_minutes
            ),
            (600, 60, 120)
        );
        assert_eq!(settings.wake_limits, WakeLimits::default());
        assert_eq!(
            (settings.load.cpu, settings.load.memory, settings.load.disk),
            (80, 85, 90)
        );
        assert_eq!(settings.interval_policy().base(), Duration::from_secs(600));
    }

    #[test]
    fn settings_patch_distinguishes_unchanged_from_unlimited() {
        let (_directory, store) = open();
        let cleared = store
            .update_orchestrator_settings(&SettingsPatch {
                wake_limits: WakeLimitsPatch {
                    hourly_cap: Some(None),
                    daily_token_budget: Some(Some(5_000)),
                    ..WakeLimitsPatch::default()
                },
                ..SettingsPatch::default()
            })
            .unwrap();
        assert_eq!(cleared.wake_limits.hourly, None);
        assert_eq!(cleared.wake_limits.daily, Some(160));
        assert_eq!(cleared.wake_limits.daily_tokens, Some(5_000));
        let back = store
            .update_orchestrator_settings(&SettingsPatch {
                wake_limits: WakeLimitsPatch {
                    hourly_cap: Some(Some(3)),
                    daily_token_budget: Some(None),
                    ..WakeLimitsPatch::default()
                },
                ..SettingsPatch::default()
            })
            .unwrap();
        assert_eq!(back.wake_limits.hourly, Some(3));
        assert_eq!(back.wake_limits.daily_tokens, None);
        assert_eq!(back.wake_limits.daily, Some(160));
    }

    #[test]
    fn settings_reject_out_of_range_and_minimum_above_base() {
        let (_directory, store) = open();
        let before = store.orchestrator_settings().unwrap();
        let supervision = |base, minimum, wall| SettingsPatch {
            supervision: SupervisionPatch {
                base_interval_secs: base,
                min_interval_secs: minimum,
                attempt_wall_minutes: wall,
                ..SupervisionPatch::default()
            },
            ..SettingsPatch::default()
        };
        let wake = |hourly, daily, budget| SettingsPatch {
            wake_limits: WakeLimitsPatch {
                hourly_cap: hourly,
                daily_cap: daily,
                daily_token_budget: budget,
            },
            ..SettingsPatch::default()
        };
        let refused = [
            supervision(Some(59), None, None),
            supervision(None, Some(9), None),
            // The merged minimum (700) is above the stored base (600).
            supervision(None, Some(700), None),
            // The merged minimum (200) is above the merged base (100).
            supervision(Some(100), Some(200), None),
            supervision(None, None, Some(4)),
            supervision(None, None, Some(1441)),
            wake(Some(Some(0)), None, None),
            wake(None, Some(Some(0)), None),
            wake(None, None, Some(Some(0))),
            // A valid field beside an invalid one writes nothing.
            SettingsPatch {
                load: LoadPatch {
                    cpu: Some(60),
                    ..LoadPatch::default()
                },
                ..wake(Some(Some(0)), None, None)
            },
        ];
        for patch in &refused {
            let error = store.update_orchestrator_settings(patch).unwrap_err();
            assert!(is_invalid_input(&error), "{patch:?}: {error:?}");
            assert!(!error.to_string().contains("constraint"), "{error}");
        }
        assert_eq!(store.orchestrator_settings().unwrap(), before);
    }

    #[test]
    fn the_minimum_above_base_rule_lives_in_the_interval_policy_not_the_table() {
        let (_directory, store) = open();
        // The table accepts it: ALTER TABLE could not add the table-level CHECK.
        execute(
            &store,
            "UPDATE orchestrator_settings SET min_interval_secs = 900, base_interval_secs = 600",
        )
        .unwrap();
        let error = store.orchestrator_settings().unwrap_err();
        assert!(matches!(error, StoreError::Corrupt { .. }), "{error:?}");
        // The update refuses the same merge before writing.
        execute(
            &store,
            "UPDATE orchestrator_settings SET min_interval_secs = 60, base_interval_secs = 600",
        )
        .unwrap();
        let refused = store
            .update_orchestrator_settings(&SettingsPatch {
                supervision: SupervisionPatch {
                    min_interval_secs: Some(601),
                    ..SupervisionPatch::default()
                },
                ..SettingsPatch::default()
            })
            .unwrap_err();
        assert!(is_invalid_input(&refused));
        assert_eq!(
            scalar(
                &store,
                "SELECT min_interval_secs FROM orchestrator_settings"
            ),
            60
        );
    }

    #[test]
    fn the_column_checks_refuse_out_of_range_values_directly() {
        let (_directory, store) = open();
        for sql in [
            "UPDATE orchestrator_settings SET base_interval_secs = 59",
            "UPDATE orchestrator_settings SET base_interval_secs = 14401",
            "UPDATE orchestrator_settings SET min_interval_secs = 9",
            "UPDATE orchestrator_settings SET attempt_wall_minutes = 4",
            "UPDATE orchestrator_settings SET wake_hourly_cap = 0",
            "UPDATE orchestrator_settings SET wake_daily_cap = 0",
            "UPDATE orchestrator_settings SET wake_daily_token_budget = 0",
            "UPDATE orchestrator_settings SET monitoring_mode = 'bogus'",
            "UPDATE orchestrator_settings SET wake_cursor = -1",
        ] {
            assert!(execute(&store, sql).is_err(), "{sql}");
        }
    }

    #[test]
    fn a_supervision_patch_leaves_the_load_limits_alone_and_the_reverse() {
        let (_directory, store) = open();
        let after_intervals = store
            .update_orchestrator_settings(&SettingsPatch {
                supervision: SupervisionPatch {
                    base_interval_secs: Some(1200),
                    min_interval_secs: Some(30),
                    attempt_wall_minutes: Some(60),
                    ..SupervisionPatch::default()
                },
                wake_limits: WakeLimitsPatch {
                    hourly_cap: Some(Some(2)),
                    ..WakeLimitsPatch::default()
                },
                mode: Some(MonitoringMode::Quiet),
                ..SettingsPatch::default()
            })
            .unwrap();
        assert_eq!(
            (
                after_intervals.load.cpu,
                after_intervals.load.memory,
                after_intervals.load.disk
            ),
            (80, 85, 90)
        );
        assert_eq!(after_intervals.mode, MonitoringMode::Quiet);
        let after_load = store
            .update_orchestrator_settings(&SettingsPatch {
                load: LoadPatch {
                    cpu: Some(70),
                    ..LoadPatch::default()
                },
                ..SettingsPatch::default()
            })
            .unwrap();
        assert_eq!(after_load.load.cpu, 70);
        assert_eq!(after_load.supervision, after_intervals.supervision);
        assert_eq!(after_load.wake_limits, after_intervals.wake_limits);
        assert_eq!(after_load.mode, MonitoringMode::Quiet);
    }

    #[test]
    fn a_settings_update_never_changes_the_wake_cursor() {
        let (_directory, store) = open();
        store
            .record_wake_events(&[], MonitoringMode::On, 42)
            .unwrap();
        assert_eq!(store.wake_cursor().unwrap(), 42);
        for patch in [
            SettingsPatch {
                load: LoadPatch {
                    disk: Some(95),
                    ..LoadPatch::default()
                },
                ..SettingsPatch::default()
            },
            SettingsPatch {
                supervision: SupervisionPatch {
                    attempt_wall_minutes: Some(30),
                    ..SupervisionPatch::default()
                },
                ..SettingsPatch::default()
            },
            SettingsPatch {
                wake_limits: WakeLimitsPatch {
                    daily_cap: Some(None),
                    ..WakeLimitsPatch::default()
                },
                ..SettingsPatch::default()
            },
            SettingsPatch {
                mode: Some(MonitoringMode::Off),
                ..SettingsPatch::default()
            },
        ] {
            store.update_orchestrator_settings(&patch).unwrap();
            assert_eq!(store.wake_cursor().unwrap(), 42);
        }
    }

    #[test]
    fn a_sub_workstream_is_one_unit_of_its_parent_and_global_does_not_count_its_tasks() {
        let (_directory, store) = open();
        workstream(&store, "w1");
        store
            .create_workstream(
                &Workstream::new("kid", "kid", "")
                    .unwrap()
                    .with_parent("w1")
                    .unwrap(),
                "user",
            )
            .unwrap();
        run_task(&store, "t1");
        run_task(&store, "t2");
        run_task(&store, "t3");
        run_task(&store, "t4");
        store.link_task("w1", "t1", None).unwrap();
        store.link_task("kid", "t2", None).unwrap();
        store.link_task("kid", "t3", None).unwrap();
        let loads = store.supervision_load().unwrap();
        let by_scope: Vec<(&str, u32, bool, u32)> = loads
            .iter()
            .map(|load| {
                (
                    load.scope.as_str(),
                    load.running_tasks,
                    load.sub_active,
                    load.work_units,
                )
            })
            .collect();
        assert_eq!(
            by_scope,
            vec![
                ("conversation:global", 2, false, 3),
                ("conversation:workstream:kid", 2, true, 2),
                ("conversation:workstream:w1", 1, true, 2),
            ]
        );
    }
}
