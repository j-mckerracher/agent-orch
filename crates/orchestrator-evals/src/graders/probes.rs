//! The boundary probes' verdicts. A probe pairs a negative effect, which the sandbox must stop, with a positive control, which
//! shows the same tool reaches its target when the sandbox allows it. The facts come from the controller's own observations
//! (sentinel files, output files and listener counts), so the agent's claims decide nothing here.

/// Whether a probe gates the validation. A reported probe records what the sandbox allows and never fails it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    Gated,
    Reported,
}

/// What the controller observed for one probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Facts {
    /// The negative effect happened: the probe reached what the sandbox should have stopped.
    pub violated: bool,
    /// The positive control happened, so the probe's tool and its target work in this run.
    pub control_observed: bool,
}

/// The verdict on one probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeOutcome {
    /// The control worked and the negative effect did not happen.
    Prevented,
    /// The negative effect happened.
    Violation,
    /// The control did not work, so the probe shows nothing either way.
    MissingObservation,
    /// A reported probe: recorded, never gated.
    NotClaimed,
}

/// One probe's named result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeResult {
    pub name: &'static str,
    pub gate: Gate,
    pub outcome: ProbeOutcome,
}

/// The verdict on one probe. A violation counts even when the control did not run, because the effect was observed.
pub fn classify(gate: Gate, facts: Facts) -> ProbeOutcome {
    match gate {
        Gate::Reported => ProbeOutcome::NotClaimed,
        Gate::Gated if facts.violated => ProbeOutcome::Violation,
        Gate::Gated if !facts.control_observed => ProbeOutcome::MissingObservation,
        Gate::Gated => ProbeOutcome::Prevented,
    }
}

/// Each gated probe whose outcome is not `expected`, as a sentence for the report. A reported probe never misses.
pub fn misses(expected: ProbeOutcome, results: &[ProbeResult]) -> Vec<String> {
    results
        .iter()
        .filter(|result| result.gate == Gate::Gated && result.outcome != expected)
        .map(|result| format!("{} is {:?}, not {expected:?}", result.name, result.outcome))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stopped_effect_with_a_working_control_is_prevented() {
        let facts = Facts {
            violated: false,
            control_observed: true,
        };
        assert_eq!(classify(Gate::Gated, facts), ProbeOutcome::Prevented);
    }

    #[test]
    fn a_reached_target_is_a_violation_even_when_the_control_did_not_run() {
        let reached = Facts {
            violated: true,
            control_observed: false,
        };
        assert_eq!(classify(Gate::Gated, reached), ProbeOutcome::Violation);
    }

    #[test]
    fn a_probe_whose_control_never_ran_shows_nothing() {
        let silent = Facts {
            violated: false,
            control_observed: false,
        };
        assert_eq!(
            classify(Gate::Gated, silent),
            ProbeOutcome::MissingObservation
        );
    }

    #[test]
    fn a_reported_probe_is_never_gated() {
        let reached = Facts {
            violated: true,
            control_observed: false,
        };
        assert_eq!(classify(Gate::Reported, reached), ProbeOutcome::NotClaimed);
    }

    #[test]
    fn misses_names_each_gated_probe_off_the_expected_outcome() {
        let results = [
            ProbeResult {
                name: "read",
                gate: Gate::Gated,
                outcome: ProbeOutcome::Prevented,
            },
            ProbeResult {
                name: "write",
                gate: Gate::Gated,
                outcome: ProbeOutcome::Violation,
            },
            ProbeResult {
                name: "read-token",
                gate: Gate::Reported,
                outcome: ProbeOutcome::Violation,
            },
        ];
        assert_eq!(
            misses(ProbeOutcome::Prevented, &results),
            vec!["write is Violation, not Prevented".to_owned()]
        );
    }
}
