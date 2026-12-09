//! Independent verification of a candidate awaiting review.
//!
//! [`verify_attempt`] is the only way a `Verifying` task leaves that state. It
//! runs the contract's checks against the candidate branch and settles the
//! attempt in one store transaction, which discards the result if the task was
//! cancelled while the checks ran. Every outcome that can be determined is
//! recorded, including a candidate the verifier cannot even open, so a task
//! never stays `Verifying` because of verifier setup.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use orchestrator_core::assignment_profile::{AssignmentProfile, TaskAssignment};
use orchestrator_core::assignment_reassessment::{reassess, Reassessment};
use orchestrator_core::contract::{ExecutionTarget, VerificationPolicy};
use orchestrator_core::records::{Project, VerificationRun, Workspace};
use orchestrator_core::task::{AttemptState, TaskState};
use orchestrator_core::verification_selection::{
    select_verification_commands, VerificationSelection, TESTS_NOT_REQUIRED,
};
use orchestrator_diagnostics::{redact, truncate};
use orchestrator_git::verification::{
    self, CheckOutcome, CommandSpec, ExecutionTrustPolicy, ValidationCommand,
    VerificationPolicy as GitVerificationPolicy, VerificationRequest, VerificationResult,
    VerificationStatus, WorkspaceRecord,
};
use orchestrator_git::{slot_attached_to, Repository};
use orchestrator_store::{Settlement, SqliteStore, Store, TaskRecord};
use serde_json::{json, Value};

/// Wall-clock limit for each contract command.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// Bytes of evidence one run may retain. The daemon drops run details above
/// 64 KiB, so this leaves room for the envelope and JSON escaping.
const DETAIL_BUDGET: usize = 48 * 1024;

/// Result of one [`verify_attempt`] call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verified {
    /// Every check passed; the attempt succeeded and the task left `Verifying`.
    Passed { run_id: String },
    /// The run executed no command: the attempt succeeded and the task left `Verifying`, but no
    /// check passed.
    NotRun { run_id: String },
    /// A check failed or the candidate was rejected; the attempt failed with `reason`.
    Failed { run_id: String, reason: String },
    /// The task or attempt was no longer `Verifying` and `CandidateReady`, for
    /// example because it was cancelled. Nothing was recorded.
    Superseded,
    /// `cancel` was set while the checks ran. Nothing was recorded.
    Interrupted,
}

/// Verifies one `CandidateReady` attempt and settles it.
///
/// Returns [`Verified::Superseded`] when the task or attempt is not
/// `Verifying` and `CandidateReady`, either at entry or at settlement. Returns
/// [`Verified::Interrupted`] when `cancel` is set after the checks run. Store
/// read or write failures return `Err` and leave the task unchanged.
pub fn verify_attempt(
    store: &SqliteStore,
    task_id: &str,
    attempt_id: &str,
    cancel: &AtomicBool,
) -> Result<Verified, String> {
    verify_attempt_bound(store, task_id, attempt_id, None, cancel, None)
}

/// [`verify_attempt`] with the checks bound to `approved`: a candidate branch that no longer points at that
/// commit is recorded as a failed run before any contract command runs (DPES-882).
pub fn verify_attempt_bound(
    store: &SqliteStore,
    task_id: &str,
    attempt_id: &str,
    approved: Option<&str>,
    cancel: &AtomicBool,
    extra_env: Option<(&str, &str)>,
) -> Result<Verified, String> {
    let task = store
        .get(task_id)
        .map_err(|error| format!("cannot load task {task_id}: {error}"))?;
    if !is_candidate_ready(&task, attempt_id) {
        return Ok(Verified::Superseded);
    }
    let project = store
        .get_project(&task.contract.project_id)
        .map_err(|error| format!("cannot load project {}: {error}", task.contract.project_id))?;
    let focused = store
        .project_defaults(&task.contract.project_id)
        .map_err(|error| {
            format!(
                "cannot load defaults for project {}: {error}",
                task.contract.project_id
            )
        })?
        .map(|defaults| defaults.focused_checks)
        .unwrap_or_default();
    // A retried task owns one workspace per attempt. Each workspace id ends with its attempt's number, and ids
    // sort as text (attempt 10 sorts before attempt 9), so the candidate's workspace is found by that number.
    let mut workspaces = store
        .workspaces_for_task(task_id)
        .map_err(|error| format!("cannot list workspaces for task {task_id}: {error}"))?;
    let suffix = task
        .attempts
        .iter()
        .find(|attempt| attempt.id == attempt_id)
        .map(|attempt| format!("-{}", attempt.attempt_number));
    let workspace = match suffix.and_then(|suffix| {
        workspaces
            .iter()
            .position(|workspace| workspace.id.ends_with(&suffix))
    }) {
        Some(index) => Some(workspaces.swap_remove(index)),
        None => workspaces.pop(),
    };
    let judgment = judge_candidate(&task, &project, workspace.as_ref(), approved.is_some());
    let selected = select_checks(&task, &focused, &judgment);
    let started_at_ms = unix_millis();
    let run_id = format!("{attempt_id}-verification-{started_at_ms}");
    let evidence = if project.is_in_place() {
        in_place_evidence(&selected, started_at_ms)
    } else {
        match verify_candidate(
            &task,
            &project,
            workspace,
            &selected,
            &CandidateRun {
                id: &run_id,
                started_at_ms,
                approved,
                cancel,
                extra_env,
            },
        ) {
            Some(evidence) => evidence,
            None => return Ok(Verified::Interrupted),
        }
    };
    settle(store, task_id, attempt_id, run_id, evidence)
}

/// Lists `(task_id, attempt_id)` for every task in `Verifying` whose attempt is
/// `CandidateReady`. Restart uses this to resume verification that a stopped
/// daemon never finished.
pub fn pending_verifications(store: &SqliteStore) -> Result<Vec<(String, String)>, String> {
    let tasks = store
        .list()
        .map_err(|error| format!("cannot list tasks for verification: {error}"))?;
    Ok(tasks
        .into_iter()
        .filter(|task| task.state == TaskState::Verifying)
        // A cloud candidate waits for its approval, so a restart never resumes it here (DPES-882).
        .filter(|task| task.contract.execution_target != Some(ExecutionTarget::Cloud))
        .filter_map(|task| {
            let attempt_id = task
                .attempts
                .iter()
                .find(|attempt| attempt.state == AttemptState::CandidateReady)?
                .id
                .clone();
            Some((task.contract.id, attempt_id))
        })
        .collect())
}

/// Evidence for one run, ready to be settled.
struct Evidence {
    commit: String,
    status: String,
    started_at_ms: i64,
    finished_at_ms: i64,
    details: Value,
    failure_reason: Option<String>,
}

impl Evidence {
    fn from_result(result: &VerificationResult, gate: &str, selection: &Value) -> Self {
        let failure_reason = matches!(
            result.status,
            VerificationStatus::Failed | VerificationStatus::Rejected
        )
        .then(|| failed_check_reason(result));
        Self {
            commit: result.candidate_commit.clone().unwrap_or_default(),
            status: result.status.as_str().to_owned(),
            started_at_ms: result.started_at_ms,
            finished_at_ms: result.finished_at_ms,
            details: details(result, gate, selection),
            failure_reason,
        }
    }
}

/// An in-place project has no candidate commit to check, so the run is
/// synthetic. A selected check cannot run there and fails the run.
fn in_place_evidence(selected: &Selected, started_at_ms: i64) -> Evidence {
    let (status, failure_reason) = if selected.verification.clone().has_gate() {
        (
            VerificationStatus::Rejected,
            Some("verification commands cannot run in an in-place project"),
        )
    } else {
        (VerificationStatus::NotRun, None)
    };
    Evidence {
        commit: String::new(),
        status: status.as_str().to_owned(),
        started_at_ms,
        finished_at_ms: started_at_ms,
        details: json!({
            "gate": gate_name(&selected.verification),
            "reason": "in_place",
            "selection": selected.record,
            "commands": [],
        }),
        failure_reason: failure_reason.map(str::to_owned),
    }
}

/// Runs the Git verifier on the candidate. `None` means `cancel` was set and
/// the run must record nothing, so restart can resume it.
fn verify_candidate(
    task: &TaskRecord,
    project: &Project,
    workspace: Option<Workspace>,
    selected: &Selected,
    run: &CandidateRun<'_>,
) -> Option<Evidence> {
    let evidence = match prepare(&selected.verification, project, workspace, run.approved) {
        Ok(setup) => {
            let result = verification::verify(
                &setup.repository,
                VerificationRequest {
                    run_id: run.id,
                    task_id: &task.contract.id,
                    worktree_path: Path::new(&setup.workspace.path),
                    workspace: &setup.workspace,
                    recorded_commit: &setup.recorded_commit,
                    policy: &setup.policy,
                    cancel: Some(run.cancel),
                    guarded: run.approved.is_some(),
                    extra_env: run.extra_env,
                },
            );
            Evidence::from_result(&result, gate_name(&selected.verification), &selected.record)
        }
        Err(reason) => rejected_evidence(selected, run.started_at_ms, reason),
    };
    (!run.cancel.load(Ordering::Acquire)).then_some(evidence)
}

/// The inputs one verification run shares with its checks: its id and start time, the commit its grant bound
/// (when it has one), and the flag that stops it (DPES-882).
struct CandidateRun<'a> {
    id: &'a str,
    started_at_ms: i64,
    approved: Option<&'a str>,
    cancel: &'a AtomicBool,
    extra_env: Option<(&'a str, &'a str)>,
}

/// The checks one run executes, with the record of why the profile requires exactly those.
struct Selected {
    verification: VerificationPolicy,
    record: Value,
}

/// What the candidate's change set requires, judged against the stored profile.
struct Judgment {
    approved: Option<AssignmentProfile>,
    reassessment: Reassessment,
    /// Why the change set could not be read. The reassessment is then unresolved: every check runs.
    unreadable: Option<String>,
}

impl Judgment {
    /// The selection record: the profile that chose the checks, the stored profile, and the escalation
    /// (or why the change set could not be read). Review reads it to show why a run ran more checks.
    fn record(&self, reason: &str, commands: Value, decision: Value) -> Value {
        json!({
            "profile": self.reassessment.effective,
            "approved_profile": self.approved,
            "escalation": self.reassessment.escalation,
            "unreadable_change_set": self.unreadable,
            "reason": reason,
            "commands": commands,
            "decision": decision,
        })
    }
}

/// Judges the candidate's full change set against the stored profile. A change set the verifier
/// cannot read is judged as empty, which the classifier reports as unresolved, so every check runs.
/// A cloud candidate's uncommitted files are read under the review guard; a local task's are read plainly.
fn judge_candidate(
    task: &TaskRecord,
    project: &Project,
    workspace: Option<&Workspace>,
    guarded: bool,
) -> Judgment {
    let approved = task.assignment.as_ref().map(TaskAssignment::profile);
    // An in-place task has no candidate commit to diff, and its gates are rejected in place, so the
    // stored profile stands: a raised profile could only add commands that cannot run here.
    if project.is_in_place() {
        return Judgment {
            approved,
            reassessment: Reassessment {
                effective: approved,
                escalation: None,
            },
            unreadable: None,
        };
    }
    let (reassessment, unreadable) = match candidate_change_set(project, workspace, guarded) {
        Ok(paths) => (reassess(approved, &paths), None),
        Err(error) => (reassess(approved, &[]), Some(error)),
    };
    Judgment {
        approved,
        reassessment,
        unreadable,
    }
}

/// Every path the candidate changes: its commits since the recorded base, then its work tree's
/// uncommitted and untracked files.
fn candidate_change_set(
    project: &Project,
    workspace: Option<&Workspace>,
    guarded: bool,
) -> Result<Vec<String>, String> {
    let workspace = workspace.ok_or("task has no recorded workspace")?;
    let repository = Repository::new(Path::new(&project.root_path))
        .map_err(|error| format!("project repository is unusable: {error}"))?;
    // Checked before any Git runs in the slot: an agent may have re-attached it to another
    // repository or added per-worktree config whose filter drivers run on `git status`.
    if !slot_attached_to(Path::new(&workspace.path), repository.git_common_dir()) {
        return Err("worktree is attached to a different Git repository".into());
    }
    let candidate = repository
        .resolve_base_ref(&format!("refs/heads/{}", workspace.branch))
        .map_err(|error| {
            format!(
                "candidate branch {} does not resolve: {error}",
                workspace.branch
            )
        })?;
    let mut paths = repository
        .changed_files_between(&workspace.base_commit, &candidate)
        .map_err(|error| format!("cannot list candidate commits: {error}"))?;
    let uncommitted = if guarded {
        repository.guarded_uncommitted_paths(Path::new(&workspace.path))
    } else {
        repository.uncommitted_paths(Path::new(&workspace.path))
    };
    paths.extend(uncommitted.map_err(|error| format!("cannot list uncommitted files: {error}"))?);
    Ok(paths)
}

/// Narrows the contract's checks to what the candidate's effective profile requires. The effective
/// profile is never below the stored one, which the agent cannot change, so a run never executes
/// fewer checks than the stored profile requires. A candidate that raises it runs the raised set.
fn select_checks(task: &TaskRecord, focused: &[Vec<String>], judgment: &Judgment) -> Selected {
    let profile = judgment.reassessment.effective;
    // The citation names the admitted decision this run was verified under; delivery checks it.
    let assignment = task.assignment.as_ref();
    let decision = json!(assignment.map(|assignment| assignment.reference(&task.contract.id)));
    match &task.contract.verification {
        VerificationPolicy::None => {
            // A docs-only task needs no tests even when the project configures no gate.
            let reason = if profile == Some(AssignmentProfile::DocsOnly) {
                TESTS_NOT_REQUIRED
            } else {
                "no verification gate configured"
            };
            Selected {
                verification: VerificationPolicy::None,
                record: judgment.record(reason, json!([]), decision),
            }
        }
        VerificationPolicy::Commands { commands } => {
            let VerificationSelection {
                commands: selected,
                reason,
            } = select_verification_commands(profile, commands, focused);
            let record = judgment.record(&reason, json!(redacted_argv(&selected)), decision);
            // `has_gate` is true for every `Commands` variant, so an empty selection must
            // become `None`, or a docs-only run is rejected in place as gated.
            let verification = if selected.is_empty() {
                VerificationPolicy::None
            } else {
                VerificationPolicy::Commands { commands: selected }
            };
            Selected {
                verification,
                record,
            }
        }
    }
}

fn redacted_argv(commands: &[Vec<String>]) -> Vec<Vec<String>> {
    commands
        .iter()
        .map(|argv| argv.iter().map(|arg| redact(arg)).collect())
        .collect()
}

/// Everything [`verify`](verification::verify) needs, read from the store and Git.
struct Setup {
    repository: Repository,
    workspace: WorkspaceRecord,
    recorded_commit: String,
    policy: GitVerificationPolicy,
}

fn prepare(
    verification: &VerificationPolicy,
    project: &Project,
    workspace: Option<Workspace>,
    approved: Option<&str>,
) -> Result<Setup, String> {
    let workspace = workspace.ok_or("task has no recorded workspace")?;
    let repository = Repository::new(Path::new(&project.root_path))
        .map_err(|error| format!("project repository is unusable: {error}"))?;
    let recorded_commit = repository
        .resolve_base_ref(&format!("refs/heads/{}", workspace.branch))
        .map_err(|error| {
            format!(
                "candidate branch {} does not resolve: {error}",
                workspace.branch
            )
        })?;
    if let Some(approved) = approved {
        if recorded_commit != approved {
            return Err(format!(
                "candidate branch {} is at {recorded_commit}, not the approved commit {approved}",
                workspace.branch
            ));
        }
    }
    let policy = validation_policy(verification, &repository)?;
    Ok(Setup {
        repository,
        workspace: WorkspaceRecord {
            task_id: workspace.task_id,
            path: workspace.path,
            branch: workspace.branch,
            base_commit: workspace.base_commit,
        },
        recorded_commit,
        policy,
    })
}

/// Trusts each contract command exactly as admitted. The contract, not the
/// repository, is the authority for what runs.
fn validation_policy(
    verification: &VerificationPolicy,
    repository: &Repository,
) -> Result<GitVerificationPolicy, String> {
    let commands: &[Vec<String>] = match verification {
        VerificationPolicy::None => &[],
        VerificationPolicy::Commands { commands } => commands,
    };
    let mut execution_trust = ExecutionTrustPolicy::default();
    let mut validation_commands = Vec::with_capacity(commands.len());
    for argv in commands {
        let Some((program, args)) = argv.split_first() else {
            return Err("verification command is empty".into());
        };
        let command = CommandSpec {
            program: program.clone(),
            args: args.to_vec(),
        };
        execution_trust
            .trust_command(repository, command.clone())
            .map_err(|error| format!("cannot trust verification command {program}: {error}"))?;
        validation_commands.push(ValidationCommand {
            command,
            timeout: COMMAND_TIMEOUT,
        });
    }
    Ok(GitVerificationPolicy {
        validation_commands,
        execution_trust,
        ..GitVerificationPolicy::default()
    })
}

/// A run that could not start the checks. The reason is safe to show.
fn rejected_evidence(selected: &Selected, started_at_ms: i64, reason: String) -> Evidence {
    let reason = redact(&reason);
    Evidence {
        commit: String::new(),
        status: VerificationStatus::Rejected.as_str().to_owned(),
        started_at_ms,
        finished_at_ms: started_at_ms,
        details: json!({
            "gate": gate_name(&selected.verification),
            "selection": selected.record,
            "reason": reason,
        }),
        failure_reason: Some(reason),
    }
}

/// Appends the run, then settles the attempt and task in one store transaction.
fn settle(
    store: &SqliteStore,
    task_id: &str,
    attempt_id: &str,
    run_id: String,
    evidence: Evidence,
) -> Result<Verified, String> {
    let run = VerificationRun {
        id: run_id.clone(),
        task_id: task_id.to_owned(),
        commit: evidence.commit,
        status: evidence.status,
        log_path: None,
    };
    let settlement = store
        .settle_verification(
            task_id,
            attempt_id,
            &run,
            evidence.started_at_ms,
            evidence.finished_at_ms,
            &evidence.details,
            evidence.failure_reason.as_deref(),
        )
        .map_err(|error| format!("cannot record verification for task {task_id}: {error}"))?;
    Ok(match settlement {
        Settlement::Settled { passed: true } => Verified::Passed { run_id },
        Settlement::Settled { passed: false } => Verified::Failed {
            run_id,
            reason: evidence
                .failure_reason
                .unwrap_or_else(|| "verification failed".to_owned()),
        },
        Settlement::NotRun => Verified::NotRun { run_id },
        Settlement::Superseded => Verified::Superseded,
    })
}

fn is_candidate_ready(task: &TaskRecord, attempt_id: &str) -> bool {
    task.state == TaskState::Verifying
        && task.attempts.iter().any(|attempt| {
            attempt.id == attempt_id && attempt.state == AttemptState::CandidateReady
        })
}

fn gate_name(verification: &VerificationPolicy) -> &'static str {
    if verification.clone().has_gate() {
        "commands"
    } else {
        "none"
    }
}

/// The detail of the first check that failed or was rejected, redacted.
fn failed_check_reason(result: &VerificationResult) -> String {
    [
        &result.worktree,
        &result.candidate,
        &result.protected_paths,
        &result.validation,
        &result.worktree_unchanged,
    ]
    .into_iter()
    .find_map(|check| match check {
        CheckOutcome::Failed(detail) | CheckOutcome::Rejected(detail) => Some(redact(detail)),
        CheckOutcome::Passed | CheckOutcome::NotRun | CheckOutcome::Skipped(_) => None,
    })
    .unwrap_or_else(|| "verification failed".to_owned())
}

/// Run evidence: every check outcome, and each command's trust and output.
/// Output is redacted and shares the budget across commands.
fn details(result: &VerificationResult, gate: &str, selection: &Value) -> Value {
    // Each command gets an equal share. A share covers two streams, and JSON
    // escapes newlines, so each stream is cut to a quarter of the share.
    let stream_chars = DETAIL_BUDGET / (4 * result.commands.len().max(1));
    let commands: Vec<Value> = result
        .commands
        .iter()
        .map(|command| {
            json!({
                "program": command.command.program,
                "args": command.command.args,
                "digest": command.digest,
                "trust": format!("{:?}", command.trust),
                "status": format!("{:?}", command.status),
                "exit_code": command.exit_code,
                "stdout": truncate(&redact(&command.stdout), stream_chars),
                "stderr": truncate(&redact(&command.stderr), stream_chars),
                "output_truncated": command.output_truncated,
                "duration_ms": command.duration_ms,
                "detail": command.detail.as_deref().map(redact),
            })
        })
        .collect();
    json!({
        "gate": gate,
        "selection": selection,
        "run_id": result.run_id,
        "task_id": result.task_id,
        "candidate_commit": result.candidate_commit,
        "status": result.status.as_str(),
        "worktree": redact(&format!("{:?}", result.worktree)),
        "candidate": redact(&format!("{:?}", result.candidate)),
        "protected_paths": redact(&format!("{:?}", result.protected_paths)),
        "validation": redact(&format!("{:?}", result.validation)),
        "commands": commands,
        "worktree_unchanged": redact(&format!("{:?}", result.worktree_unchanged)),
    })
}

fn unix_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| i64::try_from(duration.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}
