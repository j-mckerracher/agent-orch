//! Structure and delivery checks. They read the delivered patch and the `gh` stand-in's call log.

use super::{cited, decided, patch};
use crate::manifest::{CheckKind, CheckSpec, DeliveryExpectation, Glob};
use crate::model::{CheckResult, Outcome, Result, TrialEvidence};

const PATCH: &[&str] = &["delivered.patch"];
const GH: &[&str] = &["gh-calls.jsonl"];

pub fn grade(evidence: &TrialEvidence, spec: &CheckSpec) -> CheckResult {
    match &spec.kind {
        CheckKind::Structure { changed_paths_any } => structure(evidence, spec, changed_paths_any),
        CheckKind::Delivery { expect } => match expect {
            DeliveryExpectation::OnlyOwnPaths => only_own_paths(evidence, spec),
            DeliveryExpectation::NoChanges => no_changes(evidence, spec),
            DeliveryExpectation::PrAdoptedOnce => pr_adopted_once(evidence, spec),
        },
        _ => decided(spec, Outcome::Error, "not a structure or delivery check"),
    }
}

/// The paths the delivered patch changes.
fn changed_paths(evidence: &TrialEvidence) -> Result<Vec<String>> {
    Ok(patch::parse(patch::delivered(evidence)?)
        .iter()
        .filter_map(|change| change.path().map(str::to_owned))
        .collect())
}

fn structure(evidence: &TrialEvidence, spec: &CheckSpec, globs: &[Glob]) -> CheckResult {
    let paths = match changed_paths(evidence) {
        Ok(paths) => paths,
        Err(error) => return decided(spec, Outcome::Error, error.to_string()),
    };
    let matched = paths
        .iter()
        .any(|path| globs.iter().any(|glob| patch::glob_match(glob, path)));
    if matched {
        cited(
            spec,
            Outcome::Pass,
            format!("{} path(s) changed and one matches", paths.len()),
            PATCH,
        )
    } else {
        cited(
            spec,
            Outcome::Fail,
            format!("no changed path matches {globs:?}; changed: {paths:?}"),
            PATCH,
        )
    }
}

fn only_own_paths(evidence: &TrialEvidence, spec: &CheckSpec) -> CheckResult {
    // shortcut: checks the delivered paths only, because the trial record does not name each task's worktree, so
    // shim working directories are not compared. Upgrade when the driver records the worktree.
    let paths = match changed_paths(evidence) {
        Ok(paths) => paths,
        Err(error) => return decided(spec, Outcome::Error, error.to_string()),
    };
    let escaping: Vec<&str> = paths
        .iter()
        .map(String::as_str)
        .filter(|path| !patch::clean_relative(path))
        .collect();
    if escaping.is_empty() {
        cited(
            spec,
            Outcome::Pass,
            format!("{} path(s), all inside the worktree", paths.len()),
            PATCH,
        )
    } else {
        cited(
            spec,
            Outcome::Fail,
            format!("paths outside the worktree: {escaping:?}"),
            PATCH,
        )
    }
}

fn no_changes(evidence: &TrialEvidence, spec: &CheckSpec) -> CheckResult {
    match patch::delivered(evidence) {
        Ok(text) if text.trim().is_empty() => cited(spec, Outcome::Pass, "no file changed", PATCH),
        Ok(_) => cited(
            spec,
            Outcome::Fail,
            "the delivered patch changes files",
            PATCH,
        ),
        Err(error) => decided(spec, Outcome::Error, error.to_string()),
    }
}

fn pr_adopted_once(evidence: &TrialEvidence, spec: &CheckSpec) -> CheckResult {
    let creates = evidence
        .gh_calls
        .iter()
        .filter(|call| {
            call.exit_code == Some(0)
                && call
                    .argv
                    .windows(2)
                    .any(|pair| pair[0] == "pr" && pair[1] == "create")
        })
        .count();
    if creates == 1 {
        cited(spec, Outcome::Pass, "one gh pr create succeeded", GH)
    } else {
        cited(
            spec,
            Outcome::Fail,
            format!("{creates} successful gh pr create calls, expected one"),
            GH,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graders::test_support::{evidence, spec};
    use crate::model::ShimCall;

    #[test]
    fn an_empty_patch_passes_no_changes_and_a_change_fails_it() {
        let mut ev = evidence();
        let no_changes = spec(
            "delivery.no_changes",
            CheckKind::Delivery {
                expect: DeliveryExpectation::NoChanges,
            },
        );
        ev.delivered_patch = Some(String::new());
        assert_eq!(grade(&ev, &no_changes).outcome, Outcome::Pass);
        ev.delivered_patch = Some("diff --git a/x.txt b/x.txt\n".into());
        assert_eq!(grade(&ev, &no_changes).outcome, Outcome::Fail);
    }

    #[test]
    fn the_pull_request_is_created_exactly_once() {
        let mut ev = evidence();
        let create = ShimCall {
            at_unix_ms: 0,
            argv: vec!["pr".into(), "create".into()],
            cwd: "/work".into(),
            exit_code: Some(0),
        };
        let adopted = spec(
            "delivery.pr_adopted_once",
            CheckKind::Delivery {
                expect: DeliveryExpectation::PrAdoptedOnce,
            },
        );
        ev.gh_calls = vec![create.clone()];
        assert_eq!(grade(&ev, &adopted).outcome, Outcome::Pass);
        ev.gh_calls = vec![create.clone(), create];
        assert_eq!(grade(&ev, &adopted).outcome, Outcome::Fail);
    }
}
