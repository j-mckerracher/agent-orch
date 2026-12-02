//! Which agents recently reported that their provider is out of usage (DPES-1106). A role whose
//! primary agent is marked runs on its backup until the cooldown passes or the agent reports a
//! limit again.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long an agent stays out of use after it reports a provider limit.
pub(crate) const COOLDOWN: Duration = Duration::from_secs(30 * 60);

/// The agents that reported a provider limit, and when each last did.
#[derive(Default)]
pub(crate) struct ProviderLimits {
    // shortcut: the marks live in memory, so a daemon restart forgets them until the agent reports
    // a limit again; persist them when a restart must keep a role on its backup.
    reported: Mutex<HashMap<String, Instant>>,
}

impl ProviderLimits {
    pub(crate) fn report(&self, agent: &str, now: Instant) {
        self.reported
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(agent.to_owned(), now);
    }

    /// Whether `agent` reported a limit less than [`COOLDOWN`] before `now`.
    pub(crate) fn is_limited(&self, agent: &str, now: Instant) -> bool {
        self.reported
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(agent)
            .is_some_and(|reported| now.saturating_duration_since(*reported) < COOLDOWN)
    }
}

/// Whether an agent's failure text names a provider limit: a spend cap, a usage, rate or quota
/// limit, or a billing refusal. Case does not matter, so one list serves every agent.
pub(crate) fn provider_limit(reason: &str) -> bool {
    const LIMITS: [&str; 9] = [
        "spend cap",
        "usage limit",
        "rate limit",
        "quota",
        "insufficient_quota",
        "http 429",
        "status 429",
        "error 429",
        "billing",
    ];
    let lower = reason.to_ascii_lowercase();
    LIMITS.iter().any(|limit| lower.contains(limit))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reported_agent_is_limited_until_the_cooldown_passes() {
        let limits = ProviderLimits::default();
        let reported = Instant::now();
        limits.report("codex", reported);
        assert!(limits.is_limited("codex", reported));
        assert!(limits.is_limited("codex", reported + COOLDOWN - Duration::from_secs(1)));
        assert!(!limits.is_limited("codex", reported + COOLDOWN));
        assert!(!limits.is_limited("claude-code", reported));
    }

    #[test]
    fn a_new_report_restarts_the_cooldown() {
        let limits = ProviderLimits::default();
        let first = Instant::now();
        let second = first + COOLDOWN;
        limits.report("codex", first);
        limits.report("codex", second);
        assert!(limits.is_limited("codex", second + COOLDOWN - Duration::from_secs(1)));
        assert!(!limits.is_limited("codex", second + COOLDOWN));
    }

    #[test]
    fn provider_limit_names_spend_usage_rate_and_quota_limits_in_any_case() {
        for reason in [
            "agent exited with code 1; turn failed: You hit spend cap.",
            "Claude Code result reported a failed turn (error): Usage Limit reached",
            "RATE LIMIT exceeded",
            "quota exhausted for this key",
            "insufficient_quota",
            "HTTP 429 Too Many Requests",
            "Billing hard limit reached",
        ] {
            assert!(provider_limit(reason), "{reason}");
        }
        for reason in [
            "protocol violation: unknown event type 'error'",
            "task-14290 failed",
            "agent exited with code 1",
            "",
        ] {
            assert!(!provider_limit(reason), "{reason}");
        }
    }
}
