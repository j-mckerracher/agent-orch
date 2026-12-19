//! Review evidence, approval requests, and change requests.
//!
//! Evidence is pinned to the approval's candidate commit, never to the live
//! work tree. A review that no longer matches the candidate, verification,
//! workspace base, or approved parameters reports `stale` with reasons. Results
//! omit repository, worktree, log, and artifact paths.

use orchestrator_core::approval::{ApprovalState, CandidateCommit};
use orchestrator_core::authorization::{Action, Destination};
use orchestrator_core::verification_selection::status_admits_delivery;
use orchestrator_store::ReviewError;

use super::*;

const MAX_SNAPSHOT_FILES: usize = 1000;
const MAX_VERIFICATION_DETAIL_BYTES: usize = 64 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RequestApprovalParams {
    task_id: String,
    #[serde(default)]
    workspace_id: Option<String>,
    verification_run_id: String,
    action: String,
    #[serde(default)]
    target_ref: Option<String>,
    idempotency_key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EvidenceParams {
    task_id: String,
    #[serde(default)]
    approval_id: Option<String>,
    #[serde(default)]
    path: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RequestChangesParams {
    approval_id: String,
    candidate_commit: String,
    feedback: String,
    idempotency_key: String,
}

impl DaemonApi {
    /// Request a delivery approval whose readable parameters are stored beside
    /// its digest. The candidate is the passed verification run's commit and
    /// must still be the worktree HEAD.
    pub(super) fn review_request_approval(&self, params: Value) -> Result<Value, RpcError> {
        let request: RequestApprovalParams = parse_params(params)?;
        let key = request.idempotency_key.clone();
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "review.request_approval",
            &key,
            &request,
            || self.perform_request_approval(&request),
        )
    }

    fn perform_request_approval(&self, request: &RequestApprovalParams) -> Result<Value, RpcError> {
        let task = self.store.get(&request.task_id).map_err(map_store_error)?;
        let (action, action_kind) = match (task.contract.delivery, request.action.as_str()) {
            (DeliveryPolicy::ReportOnly, "report_only") => {
                (DeliveryAction::ReportOnly, ActionKind::ReportPublish)
            }
            (DeliveryPolicy::LocalReview, "local_review") => {
                (DeliveryAction::LocalReview, ActionKind::LocalReviewMerge)
            }
            _ => return Err(RpcError::Forbidden),
        };
        let target_ref = match (action, request.target_ref.as_deref()) {
            (DeliveryAction::ReportOnly, None) => None,
            (DeliveryAction::LocalReview, Some(target_ref)) if !target_ref.is_empty() => {
                Some(target_ref)
            }
            _ => return Err(RpcError::InvalidParams),
        };
        let workspace =
            self.selected_workspace(&request.task_id, request.workspace_id.as_deref())?;
        let project = self
            .store
            .get_project(&task.contract.project_id)
            .map_err(map_store_error)?;
        let (primary, worktree) = task_repositories(&project, &workspace)?;
        let verification = self
            .store
            .verification_runs_for_task(&request.task_id)
            .map_err(map_store_error)?
            .into_iter()
            .find(|run| run.id == request.verification_run_id)
            .ok_or(RpcError::NotFound)?;
        if !self
            .store
            .delivery_verification_matches(&request.task_id, &verification.id, &verification.commit)
            .map_err(map_store_error)?
        {
            return Err(RpcError::Conflict);
        }
        let head = worktree.resolve_base_ref("HEAD").map_err(map_git_error)?;
        if head != verification.commit {
            return Err(RpcError::Conflict);
        }
        let destination = primary.path().to_string_lossy().into_owned();
        let digest = delivery_digest(action, &destination, &workspace.base_commit, target_ref)?;
        let approval_action = ApprovalAction::new(
            ApprovalActionKind::Delivery(action_kind),
            ParameterDigest::from_sha256(digest),
            &verification.commit,
            &request.task_id,
        )
        .map_err(map_approval_error)?;

        let existing = self
            .store
            .approval_records_for_task(&request.task_id)
            .map_err(map_approval_error)?
            .into_iter()
            .find(|approval| {
                approval.action == approval_action
                    && matches!(
                        approval.state,
                        ApprovalState::Requested | ApprovalState::Approved { .. }
                    )
            });
        let (approval, existing) = match existing {
            Some(approval) => (approval, true),
            None => {
                let id = idempotency::stable_id("review-approval", &request.idempotency_key);
                let parameters = json!({
                    "action": action.as_str(),
                    "destination": destination,
                    "base_sha": workspace.base_commit,
                    "workspace_id": workspace.id,
                    "target_ref": target_ref,
                });
                let approval = self
                    .store
                    .request_approval_with_parameters(
                        &id,
                        &approval_action,
                        &self.approval_actor,
                        &self.approval_allowlist,
                        &parameters,
                    )
                    .map_err(map_approval_error)?;
                (approval, false)
            }
        };
        Ok(json!({
            "approval": approval_json(&approval),
            "action": {
                "action": action.as_str(),
                "destination": {"project_id": project.id},
                "base_sha": workspace.base_commit,
                "target_ref": target_ref,
                "candidate_commit": verification.commit,
            },
            "digest": hex(&digest),
            "existing": existing,
        }))
    }

    /// Record reviewer feedback for one approval candidate.
    pub(super) fn review_request_changes(&self, params: Value) -> Result<Value, RpcError> {
        let request: RequestChangesParams = parse_params(params)?;
        CandidateCommit::try_from(request.candidate_commit.clone())
            .map_err(|_| RpcError::InvalidParams)?;
        let key = request.idempotency_key.clone();
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "review.request_changes",
            &key,
            &request,
            || {
                let id = idempotency::stable_id("change-request", &request.idempotency_key);
                let change = self
                    .store
                    .request_changes(
                        &id,
                        &request.approval_id,
                        &request.candidate_commit,
                        &request.feedback,
                        &self.approval_actor,
                        &self.approval_allowlist,
                    )
                    .map_err(map_review_error)?;
                Ok(json!({
                    "change_request": change_json(&change),
                    "review_state": "changes_requested",
                    "approval_state": "requested",
                }))
            },
        )
    }

    pub(super) fn review_evidence(&self, params: Value) -> Result<Value, RpcError> {
        let request: EvidenceParams = parse_params(params)?;
        let path = request
            .path
            .as_deref()
            .map(validate_snapshot_path)
            .transpose()?;
        let task = self.store.get(&request.task_id).map_err(map_store_error)?;
        let project = self
            .store
            .get_project(&task.contract.project_id)
            .map_err(map_store_error)?;
        let receipts = self
            .store
            .usage_receipts_for_task(&request.task_id)
            .map_err(map_store_error)?;
        let attempts = attempts_json(&task, &receipts);

        let mut approvals = self
            .store
            .approval_records_for_task(&request.task_id)
            .map_err(map_approval_error)?;
        let approval = match request.approval_id.as_deref() {
            Some(id) => Some(
                approvals
                    .into_iter()
                    .find(|approval| approval.id == id)
                    .ok_or(RpcError::NotFound)?,
            ),
            None => {
                approvals.retain(|approval| {
                    matches!(
                        approval.state,
                        ApprovalState::Requested | ApprovalState::Approved { .. }
                    )
                });
                match approvals.len() {
                    0 => None,
                    1 => approvals.pop(),
                    _ => return Err(RpcError::Conflict),
                }
            }
        };
        let stored = match &approval {
            Some(approval) => self
                .store
                .approval_parameters(&approval.id)
                .map_err(map_store_error)?,
            None => None,
        };
        let bound_workspace = stored
            .as_ref()
            .and_then(|parameters| parameters["workspace_id"].as_str());
        let latest_workspace = if bound_workspace.is_none() {
            self.store
                .latest_workspace_for_task(&request.task_id)
                .map_err(map_store_error)?
        } else {
            None
        };
        let bound_workspace = bound_workspace.or_else(|| {
            latest_workspace
                .as_ref()
                .map(|workspace| workspace.id.as_str())
        });
        // Evidence for a task whose slot went back to the pool carries no checkout.
        let workspace = match self.selected_workspace(&request.task_id, bound_workspace) {
            Ok(workspace) => Some(workspace),
            Err(RpcError::NotFound) => None,
            Err(error) => return Err(error),
        };
        let change_request = match &approval {
            Some(approval) => self
                .store
                .change_request_for_approval(&approval.id)
                .map_err(map_store_error)?,
            None => None,
        };

        let repositories = match &workspace {
            Some(workspace) => match task_repositories(&project, workspace) {
                Ok(pair) => Some(pair),
                Err(RpcError::Forbidden) => return Err(RpcError::Forbidden),
                Err(_) => None,
            },
            None => None,
        };
        let head = repositories
            .as_ref()
            .and_then(|(_, worktree)| worktree.resolve_base_ref("HEAD").ok());
        let (candidate, candidate_source) = match (&approval, &head) {
            (Some(approval), _) => (
                Some(approval.action.candidate_commit().as_str().to_owned()),
                "approval",
            ),
            (None, Some(head)) => (Some(head.clone()), "workspace_head"),
            (None, None) => (None, "none"),
        };

        let check_action = approval
            .as_ref()
            .zip(stored.as_ref())
            .and_then(|(approval, stored)| candidate_check_action(approval, stored));
        let check = check_action.as_ref().and_then(|action| {
            let Destination::LocalBranch { branch } = &action.destination else {
                return None;
            };
            Some((
                branch,
                action.parameters.get("run_id")?,
                action.parameters.get("base_sha")?,
                action.candidate_commit.as_str(),
            ))
        });
        let snapshot = if let Some((_, _, base, commit)) = check {
            // The import puts the objects in the registered repository before a check worktree exists.
            match Repository::new(Path::new(&project.root_path)) {
                Ok(repository) => Some(snapshot_json(&repository, base, commit, path.as_deref())?),
                Err(_) => None,
            }
        } else {
            match (&workspace, &repositories, &candidate) {
                (Some(workspace), Some((_, worktree)), Some(candidate)) => Some(snapshot_json(
                    worktree,
                    &workspace.base_commit,
                    candidate,
                    path.as_deref(),
                )?),
                _ => None,
            }
        };

        let runs = self
            .store
            .verification_results_for_task(&request.task_id)
            .map_err(map_store_error)?;
        let verification: Vec<Value> = runs
            .iter()
            .map(|(run, envelope)| verification_json(run, envelope, candidate.as_deref()))
            .collect();
        let candidate_runs: Vec<_> = runs
            .iter()
            .filter(|(run, _)| Some(&run.commit) == candidate.as_ref())
            .collect();
        // The run delivery would cite: a passed run that the admitted decision covers.
        let delivery_run = candidate_runs.iter().find(|(run, envelope)| {
            status_admits_delivery(
                &run.status,
                &task.contract.id,
                task.assignment.as_ref(),
                &envelope["details"],
            )
        });
        let test_evidence = delivery_run
            .or_else(|| candidate_runs.last())
            .map(|(run, envelope)| test_evidence_json(run, envelope, delivery_run.is_some()));
        let artifacts: Vec<Value> = self
            .store
            .artifacts_for_task(&request.task_id)
            .map_err(map_store_error)?
            .into_iter()
            .map(|artifact| {
                json!({"id": artifact.id, "kind": artifact.kind, "checksum": artifact.checksum})
            })
            .collect();

        let current_destination = repositories
            .as_ref()
            .map(|(primary, _)| primary.path().to_string_lossy().into_owned());
        let mut reasons: Vec<&'static str> = Vec::new();
        let relationship = match &approval {
            None => {
                reasons.push("no_approval");
                "unavailable"
            }
            Some(approval) => {
                if !matches!(
                    approval.state,
                    ApprovalState::Requested | ApprovalState::Approved { .. }
                ) {
                    reasons.push("approval_inactive");
                }
                match (&workspace, &head) {
                    (None, _) | (_, None) => reasons.push("workspace_unavailable"),
                    (Some(_), Some(head)) => {
                        if Some(head) != candidate.as_ref() {
                            reasons.push("candidate_not_head");
                        }
                    }
                }
                if let Some(snapshot) = &snapshot {
                    if snapshot["diff_state"] == "unavailable" {
                        reasons.push("candidate_unavailable");
                    }
                }
                if candidate_runs.is_empty() {
                    reasons.push("verification_commit_mismatch");
                } else if !candidate_runs
                    .iter()
                    .any(|(run, _)| matches!(run.status.as_str(), "passed" | "not_run"))
                {
                    reasons.push("verification_not_passed");
                } else if delivery_run.is_none() {
                    reasons.push("verification_tests_not_admitted");
                }
                digest_relationship(
                    approval,
                    stored.as_ref(),
                    current_destination.as_deref(),
                    workspace
                        .as_ref()
                        .map(|workspace| workspace.base_commit.as_str()),
                    &mut reasons,
                )
            }
        };
        let state = if approval.is_none() {
            "missing"
        } else if reasons.is_empty() {
            "current"
        } else {
            "stale"
        };
        let review_state = match (&approval, &change_request) {
            (None, _) => "not_requested",
            (Some(approval), Some(_)) if approval.state == ApprovalState::Requested => {
                "changes_requested"
            }
            (Some(approval), _) => match approval.state {
                ApprovalState::Requested => "awaiting_decision",
                ApprovalState::Approved { .. } => "approved",
                ApprovalState::Rejected => "rejected",
                ApprovalState::Superseded { .. } => "superseded",
            },
        };
        let decision_ready =
            state == "current" && review_state == "awaiting_decision" && change_request.is_none();
        let action = stored
            .as_ref()
            .zip(approval.as_ref())
            .map(|(stored, approval)| {
                json!({
                    "action": stored["action"],
                    "destination": {"project_id": project.id},
                    "base_sha": stored["base_sha"],
                    "target_ref": stored["target_ref"],
                    "candidate_commit": approval.action.candidate_commit().as_str(),
                })
            });

        Ok(json!({
            "task_id": request.task_id,
            "project_id": project.id,
            "state": state,
            "reasons": reasons,
            "review_state": review_state,
            "decision_ready": decision_ready,
            "approval": approval.as_ref().map(approval_json),
            "action": action,
            "digest_relationship": relationship,
            "candidate": {
                "commit": candidate,
                "source": candidate_source,
                "workspace_head": head,
            },
            "workspace": workspace.as_ref().map(|workspace| json!({
                "id": workspace.id,
                "branch": workspace.branch,
                "base_commit": workspace.base_commit,
            })),
            "verification": verification,
            "test_evidence": test_evidence,
            "artifacts": artifacts,
            "snapshot": snapshot,
            "candidate_check": check.map(|(branch, run_id, base, _)| json!({
                "objective": task.contract.objective,
                "branch": branch,
                "run_id": run_id,
                "base_commit": base,
                "verification": task.contract.verification,
            })),
            "change_request": change_request.as_ref().map(change_json),
            "attempts": attempts,
        }))
    }
}

/// Sums provider-reported receipts per session. A figure no receipt reported
/// stays `None`; it is never zero.
#[derive(Default)]
struct SessionUsage {
    receipts: usize,
    input: Option<u64>,
    cache_read: Option<u64>,
    cache_write: Option<u64>,
    output: Option<u64>,
    reasoning: Option<u64>,
    costs: std::collections::BTreeMap<String, u128>,
    model: Option<String>,
}

fn add_known(total: &mut Option<u64>, value: Option<u64>) {
    if let Some(value) = value {
        *total = Some(total.unwrap_or(0).saturating_add(value));
    }
}

/// One row per session of the task: the contract's requested selection beside
/// what the usage receipts reported. `coverage` is `reported` when every token
/// figure and the cost were reported, `partial` when only some were (or the
/// cost spans several currencies), and `unknown` when no receipt exists.
fn attempts_json(
    task: &orchestrator_store::TaskRecord,
    receipts: &[orchestrator_store::UsageReceipt],
) -> Vec<Value> {
    let requested = task
        .contract
        .model_selection
        .as_ref()
        .map(|selection| json!({"model": selection.model, "effort": selection.effort}));
    task.sessions
        .iter()
        .map(|session| {
            let mut usage = SessionUsage::default();
            // Receipts arrive oldest first, so the last model wins.
            for receipt in receipts.iter().filter(|r| r.session_id == session.id) {
                usage.receipts += 1;
                add_known(&mut usage.input, receipt.input_tokens);
                add_known(&mut usage.cache_read, receipt.cache_read_tokens);
                add_known(&mut usage.cache_write, receipt.cache_write_tokens);
                add_known(&mut usage.output, receipt.output_tokens);
                add_known(&mut usage.reasoning, receipt.reasoning_tokens);
                if let Some((nanos, currency)) = &receipt.cost {
                    *usage.costs.entry(currency.clone()).or_insert(0) += u128::from(*nanos);
                }
                if receipt.model.is_some() {
                    usage.model = receipt.model.clone();
                }
            }
            let single_cost = match usage.costs.len() {
                1 => usage.costs.iter().next().and_then(|(currency, nanos)| {
                    u64::try_from(*nanos)
                        .ok()
                        .map(|nanos| json!({"amount_nanos": nanos, "currency": currency}))
                }),
                _ => None,
            };
            let figures = [
                usage.input,
                usage.cache_read,
                usage.cache_write,
                usage.output,
                usage.reasoning,
            ];
            let coverage = if usage.receipts == 0 {
                "unknown"
            } else if figures.iter().all(Option::is_some) && single_cost.is_some() {
                "reported"
            } else if figures.iter().any(Option::is_some)
                || !usage.costs.is_empty()
                || usage.model.is_some()
            {
                "partial"
            } else {
                "unknown"
            };
            json!({
                "session_id": session.id,
                "agent": session.adapter,
                "requested": requested,
                "reported_model": usage.model,
                "usage": {
                    "input_tokens": usage.input,
                    "cache_read_tokens": usage.cache_read,
                    "cache_write_tokens": usage.cache_write,
                    "output_tokens": usage.output,
                    "reasoning_tokens": usage.reasoning,
                },
                "cost": single_cost,
                "coverage": coverage,
            })
        })
        .collect()
}

fn candidate_check_action(approval: &Approval, stored: &Value) -> Option<Action> {
    if approval.action.kind() != ApprovalActionKind::CandidateCheck {
        return None;
    }
    let action = Action::deserialize(stored).ok()?;
    let encoded = serde_json::to_vec(&action).ok()?;
    let digest = ParameterDigest::from_sha256(Sha256::digest(encoded).into());
    (action.kind == ActionKind::CandidateCheck
        && action.task_id == approval.action.task_id()
        && action.candidate_commit == approval.action.candidate_commit().as_str()
        && &digest == approval.action.parameter_digest())
    .then_some(action)
}

/// Compare the approval digest with its readable parameters and the current
/// destination and base. Adds a reason for each difference.
fn digest_relationship(
    approval: &Approval,
    stored: Option<&Value>,
    current_destination: Option<&str>,
    current_base: Option<&str>,
    reasons: &mut Vec<&'static str>,
) -> &'static str {
    let Some(stored) = stored else {
        return "unavailable";
    };
    let (Some(action), Some(destination), Some(base_sha)) = (
        stored["action"].as_str(),
        stored["destination"].as_str(),
        stored["base_sha"].as_str(),
    ) else {
        reasons.push("digest_mismatch");
        return "mismatch";
    };
    let (delivery_action, kind) = match action {
        "report_only" => (DeliveryAction::ReportOnly, ActionKind::ReportPublish),
        "local_review" => (DeliveryAction::LocalReview, ActionKind::LocalReviewMerge),
        _ => {
            reasons.push("digest_mismatch");
            return "mismatch";
        }
    };
    let recomputed = delivery_digest(
        delivery_action,
        destination,
        base_sha,
        stored["target_ref"].as_str(),
    )
    .map(ParameterDigest::from_sha256);
    let mut matches = true;
    if recomputed.as_ref() != Ok(approval.action.parameter_digest())
        || approval.action.kind() != ApprovalActionKind::Delivery(kind)
    {
        reasons.push("digest_mismatch");
        matches = false;
    }
    if current_destination.is_some_and(|current| current != destination) {
        reasons.push("destination_changed");
        matches = false;
    }
    if current_base.is_some_and(|current| current != base_sha) {
        reasons.push("workspace_base_changed");
        matches = false;
    }
    if matches {
        "matches"
    } else {
        "mismatch"
    }
}

fn snapshot_json(
    worktree: &Repository,
    base: &str,
    candidate: &str,
    path: Option<&str>,
) -> Result<Value, RpcError> {
    let unavailable = || {
        json!({
            "base_commit": base,
            "candidate_commit": candidate,
            "files": [],
            "files_truncated": false,
            "path": path,
            "diff": null,
            "diff_state": "unavailable",
            "diff_bytes": 0,
        })
    };
    let (mut files, diff) = match worktree.snapshot_between(base, candidate, path.map(Path::new)) {
        Ok(snapshot) => snapshot,
        Err(
            orchestrator_git::Error::InvalidDiffBase
            | orchestrator_git::Error::InvalidDiffCandidate
            | orchestrator_git::Error::InvalidBaseRef { .. },
        ) => return Ok(unavailable()),
        Err(error) => return Err(map_git_error(error)),
    };
    let files_truncated = files.len() > MAX_SNAPSHOT_FILES;
    files.truncate(MAX_SNAPSHOT_FILES);
    let diff_bytes = diff.len();
    let (diff, diff_state) = if diff_bytes > MAX_DIFF_BYTES {
        (Value::Null, "too_large")
    } else {
        (Value::String(diff), "complete")
    };
    Ok(json!({
        "base_commit": base,
        "candidate_commit": candidate,
        "files": files,
        "files_truncated": files_truncated,
        "path": path,
        "diff": diff,
        "diff_state": diff_state,
        "diff_bytes": diff_bytes,
    }))
}

fn verification_json(
    run: &orchestrator_core::records::VerificationRun,
    envelope: &Value,
    candidate: Option<&str>,
) -> Value {
    let details = &envelope["details"];
    let oversized = details.to_string().len() > MAX_VERIFICATION_DETAIL_BYTES;
    json!({
        "id": run.id,
        "status": run.status,
        "commit": run.commit,
        "started_at_ms": envelope["started_at_ms"],
        "finished_at_ms": envelope["finished_at_ms"],
        "matches_candidate": Some(run.commit.as_str()) == candidate,
        "details": if oversized { Value::Null } else { details.clone() },
        "details_truncated": oversized,
    })
}

/// The verification record a delivery would cite, with its PR-body section. It is the run a
/// delivery would use, or the latest candidate run when none is admitted.
fn test_evidence_json(
    run: &orchestrator_core::records::VerificationRun,
    envelope: &Value,
    admitted: bool,
) -> Value {
    let details = &envelope["details"];
    json!({
        "run_id": run.id,
        "status": run.status,
        "required": details["selection"]["commands"],
        "ran": details["commands"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|command| command["status"].clone())
            .collect::<Vec<Value>>(),
        "reason": details["selection"]["reason"],
        "decision": details["selection"]["decision"],
        "admitted": admitted,
        "markdown": verification_markdown(run, details, admitted),
    })
}

/// The PR-body verification section, built from the stored record. It names what the verifier
/// required and what ran, and says plainly when nothing ran. It never shows a check that did not
/// run as passed.
pub(super) fn verification_markdown(
    run: &orchestrator_core::records::VerificationRun,
    details: &Value,
    admitted: bool,
) -> String {
    let required: Vec<String> = details["selection"]["commands"]
        .as_array()
        .into_iter()
        .flatten()
        .map(argv_text)
        .collect();
    // The verifier records one entry per required command, in order, so an index pairs each
    // command with its status.
    let ran: Vec<String> = details["commands"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .map(|(index, command)| {
            let argv = required
                .get(index)
                .map_or("unrecorded command", String::as_str);
            format!(
                "{argv} ({})",
                command["status"].as_str().unwrap_or("unknown")
            )
        })
        .collect();
    let decision = &details["selection"]["decision"];
    let decision = if decision.is_object() {
        format!(
            "`{}` under `{}`, digest `{}`",
            decision["profile"].as_str().unwrap_or("unknown"),
            decision["policy_version"].as_str().unwrap_or("unknown"),
            decision["digest"].as_str().unwrap_or("unknown"),
        )
    } else {
        "none".to_owned()
    };
    let required = if required.is_empty() {
        "none".to_owned()
    } else {
        required.join(", ")
    };
    let ran = if ran.is_empty() {
        "none".to_owned()
    } else {
        ran.join(", ")
    };
    let reason = details["selection"]["reason"]
        .as_str()
        .unwrap_or("not recorded");
    let delivery = if admitted { "admitted" } else { "refused" };
    [
        "## Verification".to_owned(),
        String::new(),
        format!("- Run: `{}` ({})", run.id, run.status),
        format!("- Required: {required}"),
        format!("- Ran: {ran}"),
        format!("- Reason: {reason}"),
        format!("- Decision: {decision}"),
        format!("- Delivery: {delivery}"),
        String::new(),
    ]
    .join("\n")
}

/// Renders one command's argv as a Markdown code span.
fn argv_text(argv: &Value) -> String {
    let words: Vec<&str> = argv
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    format!("`{}`", words.join(" "))
}

fn approval_json(approval: &Approval) -> Value {
    let state = match approval.state {
        ApprovalState::Requested => "requested",
        ApprovalState::Approved { .. } => "approved",
        ApprovalState::Rejected => "rejected",
        ApprovalState::Superseded { .. } => "superseded",
    };
    let kind = match approval.action.kind() {
        ApprovalActionKind::Delivery(ActionKind::ReportPublish) => "report_publish",
        ApprovalActionKind::Delivery(ActionKind::LocalReviewMerge) => "local_review_merge",
        ApprovalActionKind::Delivery(_) => "delivery",
        ApprovalActionKind::PolicyChange => "policy_change",
        ApprovalActionKind::CandidateCheck => "candidate_check",
    };
    json!({
        "id": approval.id,
        "state": state,
        "kind": kind,
        "task_id": approval.action.task_id(),
        "candidate_commit": approval.action.candidate_commit().as_str(),
    })
}

fn change_json(change: &orchestrator_store::ChangeRequest) -> Value {
    json!({
        "id": change.id,
        "task_id": change.task_id,
        "approval_id": change.approval_id,
        "candidate_commit": change.candidate_commit,
        "feedback": change.feedback,
        "requested_by": change.requested_by,
        "created_at": change.created_at,
    })
}

/// Accept only a relative, option-free path. Snapshot paths name committed
/// objects, so the worktree filesystem is never consulted.
fn validate_snapshot_path(path: &str) -> Result<String, RpcError> {
    let components = Path::new(path);
    if path.is_empty()
        || path.starts_with('-')
        || components.is_absolute()
        || components.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err(RpcError::InvalidParams);
    }
    Ok(path.to_owned())
}

pub(super) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(super) fn map_review_error(error: ReviewError) -> RpcError {
    match error {
        ReviewError::Approval(error) => map_approval_error(error),
        ReviewError::Store(error) => map_store_error(error),
        ReviewError::ChangesRequested { .. }
        | ReviewError::AlreadyRequested { .. }
        | ReviewError::CandidateMismatch => RpcError::Conflict,
        ReviewError::CandidateNotDeliverable => RpcError::ConflictDetail(
            "Verification checks did not pass. This candidate can be rejected, not approved."
                .to_owned(),
        ),
        ReviewError::InvalidFeedback => RpcError::InvalidParams,
    }
}
