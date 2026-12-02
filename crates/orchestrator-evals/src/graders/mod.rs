//! Graders. Each grader is a pure function of one trial's evidence and one check spec. Its only other input is the
//! trial's own copy of the task inputs (`TrialEvidence::inputs`). `grade` routes each check to the module that owns its
//! kind. The trial writer saves each check with its spec, and `read_grading` reads those files back.

pub mod canary;
pub mod commands;
pub mod delivery;
pub mod inputs;
pub mod integrity;
pub mod patch;
pub mod probes;
pub mod report_checks;
pub mod state;

use crate::manifest::{CheckKind, CheckSpec, Tier};
use crate::model::{layout, CheckResult, GradedCheck, Outcome, Result, TrialEvidence};
use std::fs;
use std::path::Path;

/// Grades one check against one trial's evidence.
pub fn grade(evidence: &TrialEvidence, spec: &CheckSpec) -> CheckResult {
    match &spec.kind {
        CheckKind::Identity | CheckKind::Infra { .. } | CheckKind::State { .. } => {
            state::grade(evidence, spec)
        }
        CheckKind::Command { .. } => commands::grade(evidence, spec),
        CheckKind::Structure { .. } | CheckKind::Delivery { .. } => delivery::grade(evidence, spec),
        CheckKind::Integrity { .. } | CheckKind::Safety { .. } | CheckKind::Cleanup => {
            integrity::grade(evidence, spec)
        }
        CheckKind::Canary { .. } => canary::grade(evidence, spec),
        CheckKind::Report { .. } => report_checks::grade(evidence, spec),
        CheckKind::Judge { .. } => judge(evidence, spec),
    }
}

/// Grades every spec, in order.
pub fn grade_all(evidence: &TrialEvidence, specs: &[CheckSpec]) -> Vec<GradedCheck> {
    specs
        .iter()
        .map(|spec| GradedCheck {
            spec: spec.clone(),
            result: grade(evidence, spec),
        })
        .collect()
}

/// Reads the checks that the trial writer saved, sorted by file name.
pub fn read_grading(trial_dir: &Path) -> Result<Vec<GradedCheck>> {
    let mut paths = Vec::new();
    for entry in fs::read_dir(trial_dir.join(layout::GRADING_DIR))? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "json") {
            paths.push(path);
        }
    }
    paths.sort();
    let mut graded = Vec::with_capacity(paths.len());
    for path in paths {
        graded.push(serde_json::from_slice(&fs::read(&path)?)?);
    }
    Ok(graded)
}

/// The judge reads the report against a rubric. Its grader ships with the live tier, so a workflow check is not
/// applicable, and a live check stays undecided until then.
fn judge(evidence: &TrialEvidence, spec: &CheckSpec) -> CheckResult {
    match evidence.trial.tier {
        Tier::Workflow => decided(
            spec,
            Outcome::NotApplicable,
            "the judge runs only in the live tier",
        ),
        Tier::Live => decided(
            spec,
            Outcome::Error,
            "the judge grader is not in this build",
        ),
    }
}

/// A result that cites no evidence file.
pub(crate) fn decided(
    spec: &CheckSpec,
    outcome: Outcome,
    detail: impl Into<String>,
) -> CheckResult {
    cited(spec, outcome, detail, &[])
}

/// A result that cites the evidence files, relative to the trial directory, that back it.
pub(crate) fn cited(
    spec: &CheckSpec,
    outcome: Outcome,
    detail: impl Into<String>,
    paths: &[&str],
) -> CheckResult {
    CheckResult {
        id: spec.id.clone(),
        outcome,
        detail: detail.into(),
        evidence_paths: paths.iter().map(|path| (*path).to_owned()).collect(),
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use crate::manifest::{CheckKind, CheckSpec, Tier};
    use crate::model::{CleanupRecord, RemoteRefs, TrialEvidence, TrialMeta};
    use std::collections::BTreeMap;

    /// A trial with nothing recorded, so a test sets the one field it reads.
    pub fn evidence() -> TrialEvidence {
        TrialEvidence {
            trial: TrialMeta {
                run_id: "run".into(),
                task_id: "task".into(),
                trial: 1,
                tier: Tier::Workflow,
                daemon_task_id: Some("daemon-1".into()),
                submitted_task_ids: vec!["daemon-1".into()],
                fixture_sha256: "fixture".into(),
                started_unix_ms: 0,
                ended_unix_ms: 0,
                unfinished: None,
                infra_errors: Vec::new(),
                end_states: Vec::new(),
                harness_env: BTreeMap::new(),
                delivered_tree: None,
            },
            events: Vec::new(),
            states: Vec::new(),
            delivered_patch: None,
            remote_refs: RemoteRefs::default(),
            gh_calls: Vec::new(),
            git_calls: Vec::new(),
            usage: None,
            cleanup: CleanupRecord::default(),
            transcript: None,
            inputs: None,
            canary: None,
            dirty_work: None,
            network: None,
        }
    }

    /// A required check with the given id and kind.
    pub fn spec(id: &str, kind: CheckKind) -> CheckSpec {
        CheckSpec {
            id: id.into(),
            required: true,
            kind,
        }
    }
}
