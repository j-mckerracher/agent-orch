//! Mid-turn control commands sent to a running conversation or worker turn.

pub(crate) enum TurnCommand {
    Interrupt,
    Steer,
    /// Applies the agent events the turn has read so far, then answers on the channel (DPES-1360).
    Sync(std::sync::mpsc::SyncSender<()>),
}

/// Asks a turn to apply the agent events it has read so far (DPES-1360). The receiver is answered
/// once they are applied, and never if the turn ends first. `None` when the request cannot be sent.
pub(crate) fn request_sync(
    commands: &tokio::sync::mpsc::Sender<TurnCommand>,
) -> Option<std::sync::mpsc::Receiver<()>> {
    let (reply, answer) = std::sync::mpsc::sync_channel(1);
    commands.try_send(TurnCommand::Sync(reply)).ok()?;
    Some(answer)
}
