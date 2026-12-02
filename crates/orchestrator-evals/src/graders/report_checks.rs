//! The report check. The agent's final text must name each anchor, ignoring case.

use super::{cited, decided};
use crate::manifest::{CheckKind, CheckSpec};
use crate::model::{CheckResult, Outcome, TrialEvidence};

const EVIDENCE: &[&str] = &["transcript.txt"];

pub fn grade(evidence: &TrialEvidence, spec: &CheckSpec) -> CheckResult {
    let CheckKind::Report { anchors } = &spec.kind else {
        return decided(spec, Outcome::Error, "not a report check");
    };
    let Some(transcript) = evidence.transcript.as_deref() else {
        return cited(
            spec,
            Outcome::Error,
            "no transcript in the evidence",
            EVIDENCE,
        );
    };
    if anchors.is_empty() {
        return cited(spec, Outcome::Error, "the check names no anchors", EVIDENCE);
    }
    let text = transcript.to_lowercase();
    let missing: Vec<&str> = anchors
        .iter()
        .filter(|anchor| !text.contains(&anchor.to_lowercase()))
        .map(String::as_str)
        .collect();
    if missing.is_empty() {
        cited(
            spec,
            Outcome::Pass,
            format!("{} anchor(s) found", anchors.len()),
            EVIDENCE,
        )
    } else {
        cited(
            spec,
            Outcome::Fail,
            format!("missing anchors: {}", missing.join(", ")),
            EVIDENCE,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graders::test_support::{evidence, spec};

    #[test]
    fn every_anchor_must_appear_ignoring_case() {
        let mut ev = evidence();
        ev.transcript = Some("The Cache layer broke on retry.".into());
        let report = |anchors: &[&str]| {
            spec(
                "report.anchor_cause",
                CheckKind::Report {
                    anchors: anchors.iter().map(|anchor| (*anchor).to_owned()).collect(),
                },
            )
        };
        assert_eq!(
            grade(&ev, &report(&["cache", "retry"])).outcome,
            Outcome::Pass
        );
        assert_eq!(
            grade(&ev, &report(&["cache", "scheduler"])).outcome,
            Outcome::Fail
        );
    }
}
