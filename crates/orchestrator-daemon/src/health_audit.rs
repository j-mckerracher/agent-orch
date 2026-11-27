//! Edge-triggered health rows (DPES-739). A health fact is journaled when its state changes, and
//! again once per [`HEARTBEAT_MS`] while the state holds. It is never journaled per poll.

use orchestrator_store::HealthCause;

/// How long one health state may hold before it is journaled again.
pub(crate) const HEARTBEAT_MS: u64 = 60 * 60 * 1000;

/// The state a health fact was last journaled in, and when.
pub(crate) struct HealthBeat<S> {
    last: Option<(S, u64)>,
}

impl<S> Default for HealthBeat<S> {
    fn default() -> Self {
        Self { last: None }
    }
}

impl<S: Copy + PartialEq> HealthBeat<S> {
    /// Why `state` should be journaled at `now_ms`, or `None` when nothing is due.
    pub(crate) fn observe(&mut self, state: S, now_ms: u64) -> Option<HealthCause> {
        let cause = match self.last {
            Some((last, _)) if last != state => HealthCause::Changed,
            Some((_, at)) if now_ms.saturating_sub(at) < HEARTBEAT_MS => return None,
            Some(_) => HealthCause::Heartbeat,
            None => HealthCause::Changed,
        };
        self.last = Some((state, now_ms));
        Some(cause)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum State {
        Up,
        Down,
    }

    #[test]
    fn the_first_state_is_journaled_as_a_change() {
        let mut beat = HealthBeat::default();
        assert_eq!(beat.observe(State::Up, 0), Some(HealthCause::Changed));
    }

    #[test]
    fn an_unchanged_state_is_not_journaled_on_every_poll() {
        let mut beat = HealthBeat::default();
        beat.observe(State::Up, 0);
        for now in [1, 5_000, HEARTBEAT_MS - 1] {
            assert_eq!(beat.observe(State::Up, now), None, "at {now} ms");
        }
    }

    #[test]
    fn an_unchanged_state_is_journaled_again_once_per_heartbeat_interval() {
        let mut beat = HealthBeat::default();
        beat.observe(State::Up, 0);
        assert_eq!(
            beat.observe(State::Up, HEARTBEAT_MS),
            Some(HealthCause::Heartbeat)
        );
        assert_eq!(beat.observe(State::Up, HEARTBEAT_MS + 1), None);
        assert_eq!(
            beat.observe(State::Up, 2 * HEARTBEAT_MS),
            Some(HealthCause::Heartbeat)
        );
    }

    #[test]
    fn a_state_change_is_journaled_at_once_and_restarts_the_interval() {
        let mut beat = HealthBeat::default();
        beat.observe(State::Up, 0);
        assert_eq!(beat.observe(State::Down, 5), Some(HealthCause::Changed));
        assert_eq!(beat.observe(State::Down, 5 + HEARTBEAT_MS - 1), None);
        assert_eq!(
            beat.observe(State::Down, 5 + HEARTBEAT_MS),
            Some(HealthCause::Heartbeat)
        );
    }
}
