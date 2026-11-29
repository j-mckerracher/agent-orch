//! Fleet managed-checkout fast-forward and non-GitHub forge observation parsers (firstmate cutover step 9).
//!
//! 1. `fast_forward_managed_checkout`: refreshes an enrolled managed clone after a verified merge.
//!    Never touches a personal checkout (`managed_checkout == false`). Refuses dirty, detached,
//!    wrong-branch, or diverged clones without running reset, stash, forced fetch, or checkout.
//! 2. Forge parsers for GitLab (`glab mr view`), Forgejo (`tea`), and Gerrit revision JSON:
//!    pin normalized `{provider, host, repository, number}` and refuse malformed/mismatched heads.

use std::path::Path;
use std::process::Command;

/// Outcome of attempting to fast-forward a project's managed clone after a verified merge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ManagedRefreshOutcome {
    /// Project is not opted in (`managed_checkout = false`); personal checkout untouched.
    SkippedNotManaged,
    /// Clean managed clone on `default_branch` fast-forwarded to `head_sha`.
    FastForwarded { head_sha: String },
    /// Clone left unchanged because of a safety blocker (dirty, wrong branch, diverged, unreadable).
    Blocked { reason: &'static str },
}

fn run_git(repo: &Path, args: &[&str]) -> Result<String, &'static str> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .map_err(|_| "git_exec_failed")?;
    if !output.status.success() {
        return Err("git_command_failed");
    }
    String::from_utf8(output.stdout)
        .map(|s| s.trim().to_owned())
        .map_err(|_| "git_output_non_utf8")
}

/// Refreshes an enrolled managed clone by fetching `origin` and fast-forwarding `default_branch`
/// strictly when clean, checked out on `default_branch`, and ancestor of `origin/<default_branch>`.
pub fn fast_forward_managed_checkout(
    repo: &Path,
    managed_checkout: bool,
    default_branch: &str,
) -> ManagedRefreshOutcome {
    if !managed_checkout {
        return ManagedRefreshOutcome::SkippedNotManaged;
    }
    if default_branch.is_empty() || default_branch.starts_with('-') || default_branch.contains("..")
    {
        return ManagedRefreshOutcome::Blocked {
            reason: "invalid_default_branch",
        };
    }
    // 1. Refuse dirty working tree (tracked or untracked).
    let Ok(status) = run_git(repo, &["status", "--porcelain"]) else {
        return ManagedRefreshOutcome::Blocked {
            reason: "unreadable_checkout",
        };
    };
    if !status.is_empty() {
        return ManagedRefreshOutcome::Blocked {
            reason: "dirty_checkout",
        };
    }
    // 2. Refuse detached HEAD or any branch other than `default_branch`.
    let Ok(branch) = run_git(repo, &["symbolic-ref", "--short", "HEAD"]) else {
        return ManagedRefreshOutcome::Blocked {
            reason: "detached_head",
        };
    };
    if branch != default_branch {
        return ManagedRefreshOutcome::Blocked {
            reason: "wrong_branch",
        };
    }
    // 3. Fetch remote-tracking refs (no force, no checkout switch).
    if run_git(repo, &["fetch", "--no-tags", "origin", default_branch]).is_err() {
        return ManagedRefreshOutcome::Blocked {
            reason: "fetch_failed",
        };
    }
    let remote_ref = format!("refs/remotes/origin/{default_branch}");
    // 4. Verify current HEAD is an ancestor of remote_ref (never reset or diverge).
    let ancestor = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["merge-base", "--is-ancestor", "HEAD", &remote_ref])
        .status();
    match ancestor {
        Ok(s) if s.success() => {}
        _ => {
            return ManagedRefreshOutcome::Blocked {
                reason: "diverged_checkout",
            };
        }
    }
    // 5. Fast-forward only.
    if run_git(repo, &["merge", "--ff-only", &remote_ref]).is_err() {
        return ManagedRefreshOutcome::Blocked {
            reason: "ff_only_failed",
        };
    }
    match run_git(repo, &["rev-parse", "HEAD"]) {
        Ok(head_sha) => ManagedRefreshOutcome::FastForwarded { head_sha },
        Err(_) => ManagedRefreshOutcome::Blocked {
            reason: "unreadable_head",
        },
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForgeKind {
    Github,
    Gitlab,
    Forgejo,
    Gerrit,
}

/// Normalized watch observation across GitLab, Forgejo, and Gerrit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForgeObservation {
    pub provider: ForgeKind,
    pub host: String,
    pub repository: String,
    pub number: u64,
    pub head_sha: String,
    pub state: ForgeChangeState,
    pub checks_green: bool,
    pub canonical_url: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForgeChangeState {
    Open,
    Merged,
    Closed,
    Unknown,
}

/// Builds argv for `glab mr view <iid> -R <canonical-project-url> -F json`.
pub fn gitlab_mr_view_argv(host: &str, repository: &str, iid: u64) -> Vec<String> {
    let canonical_repo = format!("https://{host}/{repository}");
    vec![
        "glab".to_owned(),
        "mr".to_owned(),
        "view".to_owned(),
        iid.to_string(),
        "-R".to_owned(),
        canonical_repo,
        "-F".to_owned(),
        "json".to_owned(),
    ]
}

/// Parses `glab mr view ... -F json` output. Requires matching `head_pipeline.sha == sha` for green.
pub fn parse_gitlab_mr_observation(
    host: &str,
    repository: &str,
    expected_iid: u64,
    raw_json: &str,
) -> Result<ForgeObservation, &'static str> {
    let v: serde_json::Value = serde_json::from_str(raw_json).map_err(|_| "malformed_json")?;
    let iid = v["iid"].as_u64().ok_or("missing_iid")?;
    if iid != expected_iid {
        return Err("iid_mismatch");
    }
    let head_sha = v["sha"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("missing_sha")?
        .to_owned();
    let state = match v["state"].as_str() {
        Some("opened") => ForgeChangeState::Open,
        Some("merged") => ForgeChangeState::Merged,
        Some("closed") => ForgeChangeState::Closed,
        _ => ForgeChangeState::Unknown,
    };
    let pipeline_sha = v["head_pipeline"]["sha"].as_str();
    let pipeline_status = v["head_pipeline"]["status"].as_str();
    let checks_green =
        pipeline_sha == Some(head_sha.as_str()) && pipeline_status == Some("success");
    Ok(ForgeObservation {
        provider: ForgeKind::Gitlab,
        host: host.to_owned(),
        repository: repository.to_owned(),
        number: iid,
        head_sha,
        state,
        checks_green,
        canonical_url: format!("https://{host}/{repository}/-/merge_requests/{iid}"),
    })
}

/// Parses Forgejo `tea login list --output json` and PR view JSON; requires exact host match.
pub fn parse_forgejo_observation(
    expected_host: &str,
    repository: &str,
    expected_index: u64,
    logins_json: &str,
    pr_json: &str,
) -> Result<ForgeObservation, &'static str> {
    let logins: serde_json::Value =
        serde_json::from_str(logins_json).map_err(|_| "malformed_logins_json")?;
    let has_exact_host = logins.as_array().is_some_and(|arr| {
        arr.iter().any(|entry| {
            entry["url"]
                .as_str()
                .map(|u| u.trim_start_matches("https://").trim_end_matches('/'))
                == Some(expected_host)
        })
    });
    if !has_exact_host {
        return Err("forgejo_host_not_logged_in");
    }
    let pr: serde_json::Value = serde_json::from_str(pr_json).map_err(|_| "malformed_pr_json")?;
    let index = pr["index"].as_u64().ok_or("missing_index")?;
    if index != expected_index {
        return Err("index_mismatch");
    }
    let head_sha = pr["head"]["sha"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("missing_head_sha")?
        .to_owned();
    let state = match (pr["merged"].as_bool(), pr["state"].as_str()) {
        (Some(true), _) => ForgeChangeState::Merged,
        (_, Some("open")) => ForgeChangeState::Open,
        (_, Some("closed")) => ForgeChangeState::Closed,
        _ => ForgeChangeState::Unknown,
    };
    let checks_green = pr["checks_status"].as_str() == Some("success");
    Ok(ForgeObservation {
        provider: ForgeKind::Forgejo,
        host: expected_host.to_owned(),
        repository: repository.to_owned(),
        number: index,
        head_sha,
        state,
        checks_green,
        canonical_url: format!("https://{expected_host}/{repository}/pulls/{index}"),
    })
}

/// Parses a Gerrit change/revision JSON response (strips optional `)]}'` XSSI prefix).
pub fn parse_gerrit_observation(
    host: &str,
    repository: &str,
    expected_number: u64,
    raw: &str,
) -> Result<ForgeObservation, &'static str> {
    let cleaned = raw.trim_start().strip_prefix(")]}'").unwrap_or(raw).trim();
    let v: serde_json::Value = serde_json::from_str(cleaned).map_err(|_| "malformed_json")?;
    let number = v["_number"].as_u64().ok_or("missing_number")?;
    if number != expected_number {
        return Err("number_mismatch");
    }
    let head_sha = v["current_revision"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("missing_current_revision")?
        .to_owned();
    let state = match v["status"].as_str() {
        Some("NEW") => ForgeChangeState::Open,
        Some("MERGED") => ForgeChangeState::Merged,
        Some("ABANDONED") => ForgeChangeState::Closed,
        _ => ForgeChangeState::Unknown,
    };
    let verified = v["labels"]["Verified"]["approved"].is_object();
    Ok(ForgeObservation {
        provider: ForgeKind::Gerrit,
        host: host.to_owned(),
        repository: repository.to_owned(),
        number,
        head_sha,
        state,
        checks_green: verified,
        canonical_url: format!("https://{host}/c/{repository}/+/{number}"),
    })
}

/// Checks whether a forge merge/submit is allowed for `provider` at `expected_head`.
/// Gerrit submit is ALWAYS refused; stale head is always refused.
pub fn validate_forge_merge_request(
    obs: &ForgeObservation,
    expected_head: &str,
) -> Result<(), &'static str> {
    if obs.provider == ForgeKind::Gerrit {
        return Err("gerrit_submit_refused");
    }
    if obs.state != ForgeChangeState::Open {
        return Err("change_not_open");
    }
    if obs.head_sha != expected_head {
        return Err("stale_head");
    }
    if !obs.checks_green {
        return Err("checks_not_green");
    }
    Ok(())
}
