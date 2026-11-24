//! Mid-turn control commands sent to a running conversation or worker turn.

pub(crate) enum TurnCommand {
    Interrupt,
    #[allow(dead_code)]
    Steer(String),
}
