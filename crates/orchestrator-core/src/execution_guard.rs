//! Pure decisions for cloud execution (DPES-882). Each function takes the facts and limits the
//! daemon read and returns its decision. Nothing here reads a store, a clock, or the network, so
//! the guard order is testable on its own.

/// The values the cloud protocol accepts. The daemon passes the sets its cloud client owns, so
/// this module never restates them.
#[derive(Debug, Clone, Copy)]
pub struct CloudProtocol<'a> {
    pub harnesses: &'a [&'a str],
    pub models: &'a [&'a str],
    pub thinking: &'a [&'a str],
}

/// The guard verdict an admitted cloud task journals: authority and capacity both passed (DPES-882).
pub const GUARD_ADMITTED: &str = "admitted";

/// Why the cloud path refused a task, held it, or failed it. Only the two capacity refusals are
/// retryable: the same task may be submitted or dispatched again later without change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloudRefusal {
    /// The envelope does not grant cloud execution for this project and task kind.
    Unauthorized,
    /// The queue already holds `limit` cloud tasks.
    QueueFull { limit: usize },
    /// The batch adds more cloud tasks than the queue can hold at all (`limit`), so no drain
    /// makes room. Permanent: the request must add fewer.
    BatchTooLarge { limit: usize },
    /// `limit` cloud runs are already in flight.
    ConcurrencyFull { limit: usize },
    /// The exported source is `bytes`, over the `limit` the cloud accepts.
    SourceTooLarge { bytes: u64, limit: u64 },
    /// The contract names a value the cloud protocol does not accept.
    InvalidRequest { field: &'static str },
    /// A cloud run setting the daemon's environment does not supply; `setting` names it. Permanent:
    /// the daemon must be restarted with the variable set.
    MissingSetting { setting: &'static str },
    /// A cloud run setting the daemon's environment supplies but the protocol rejects; `setting` names
    /// it, never its value. Permanent.
    InvalidSetting { setting: &'static str },
    /// The project's `origin` remote is not a GitHub repository the cloud can clone. Permanent.
    OriginRepository { reason: &'static str },
    /// Every submit attempt was answered by no one, or by an expired request id: `attempts` tries. The
    /// request id is kept on the task, so the attempt can be found. Permanent for this task.
    SubmitAttemptsExhausted { attempts: u32 },
    /// The service refused the submit with a code the protocol does not retry. Permanent.
    SubmitRejected { detail: String },
}

impl CloudRefusal {
    /// Whether the same request may succeed later without any change to the task.
    pub const fn retryable(&self) -> bool {
        matches!(self, Self::QueueFull { .. } | Self::ConcurrencyFull { .. })
    }
}

/// Admission step 2: a cloud task runs the protocol's harness on an accepted model and thinking
/// level. A contract without a model or thinking level is refused.
pub fn admission_contract(
    agent: &str,
    model: Option<&str>,
    thinking: Option<&str>,
    protocol: &CloudProtocol<'_>,
) -> Result<(), CloudRefusal> {
    if !protocol.harnesses.contains(&agent) {
        return Err(CloudRefusal::InvalidRequest { field: "agent" });
    }
    if !model.is_some_and(|model| protocol.models.contains(&model)) {
        return Err(CloudRefusal::InvalidRequest { field: "model" });
    }
    if !thinking.is_some_and(|level| protocol.thinking.contains(&level)) {
        return Err(CloudRefusal::InvalidRequest { field: "thinking" });
    }
    Ok(())
}

/// Admission step 3: the envelope must grant cloud execution. Permanent.
pub fn admission_authority(granted: bool) -> Result<(), CloudRefusal> {
    if granted {
        Ok(())
    } else {
        Err(CloudRefusal::Unauthorized)
    }
}

/// Admission step 4: the queue must have room for `incoming` more tasks. A batch larger than the
/// bound can never fit, so it is permanent. Otherwise `queued` is the bounded count, which the store
/// stops at `limit + 1`, and a full queue is transient.
pub fn admission_capacity(
    queued: usize,
    incoming: usize,
    limit: usize,
) -> Result<(), CloudRefusal> {
    if incoming > limit {
        return Err(CloudRefusal::BatchTooLarge { limit });
    }
    if queued.saturating_add(incoming) <= limit {
        Ok(())
    } else {
        Err(CloudRefusal::QueueFull { limit })
    }
}

/// What dispatch does with a queued cloud task before it exports anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DispatchGate {
    /// The envelope no longer grants cloud: the task is cancelled and nothing is uploaded.
    Revoked,
    /// Every run slot is taken: the task stays queued. This is not a refusal.
    Wait(CloudRefusal),
    /// The task may export and upload.
    Proceed,
}

/// Dispatch steps 1 and 2: re-check the grant against the current envelope, then the run slots.
pub fn dispatch_gate(granted: bool, running: usize, limit: usize) -> DispatchGate {
    if !granted {
        DispatchGate::Revoked
    } else if running < limit {
        DispatchGate::Proceed
    } else {
        DispatchGate::Wait(CloudRefusal::ConcurrencyFull { limit })
    }
}

/// Dispatch step 4, after export and before upload: an oversize source fails the task permanently.
pub fn source_size(bytes: u64, limit: u64) -> Result<(), CloudRefusal> {
    if bytes <= limit {
        Ok(())
    } else {
        Err(CloudRefusal::SourceTooLarge { bytes, limit })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROTOCOL: CloudProtocol<'static> = CloudProtocol {
        harnesses: &["pi"],
        models: &["model-a"],
        thinking: &["low", "high"],
    };

    #[test]
    fn a_contract_runs_only_the_protocol_harness_model_and_thinking_level() {
        assert_eq!(
            admission_contract("pi", Some("model-a"), Some("high"), &PROTOCOL),
            Ok(())
        );
        assert_eq!(
            admission_contract("codex", Some("model-a"), Some("high"), &PROTOCOL),
            Err(CloudRefusal::InvalidRequest { field: "agent" })
        );
        assert_eq!(
            admission_contract("pi", Some("model-b"), Some("high"), &PROTOCOL),
            Err(CloudRefusal::InvalidRequest { field: "model" })
        );
        assert_eq!(
            admission_contract("pi", Some("model-a"), Some("max"), &PROTOCOL),
            Err(CloudRefusal::InvalidRequest { field: "thinking" })
        );
        assert_eq!(
            admission_contract("pi", None, Some("high"), &PROTOCOL),
            Err(CloudRefusal::InvalidRequest { field: "model" })
        );
    }

    #[test]
    fn a_queue_admits_a_batch_only_while_every_incoming_task_has_a_slot() {
        assert_eq!(admission_capacity(4, 1, 5), Ok(()));
        assert_eq!(
            admission_capacity(5, 1, 5),
            Err(CloudRefusal::QueueFull { limit: 5 })
        );
        assert_eq!(admission_capacity(2, 3, 5), Ok(()));
        assert_eq!(
            admission_capacity(3, 3, 5),
            Err(CloudRefusal::QueueFull { limit: 5 })
        );
        assert_eq!(admission_capacity(0, 5, 5), Ok(()));
        assert_eq!(
            admission_capacity(0, 6, 5),
            Err(CloudRefusal::BatchTooLarge { limit: 5 })
        );
    }

    #[test]
    fn only_the_capacity_refusals_are_retryable() {
        assert!(CloudRefusal::QueueFull { limit: 1 }.retryable());
        assert!(CloudRefusal::ConcurrencyFull { limit: 1 }.retryable());
        assert!(!CloudRefusal::BatchTooLarge { limit: 1 }.retryable());
        assert!(!CloudRefusal::Unauthorized.retryable());
        assert!(!CloudRefusal::SourceTooLarge { bytes: 2, limit: 1 }.retryable());
        assert!(!CloudRefusal::InvalidRequest { field: "model" }.retryable());
        assert!(!CloudRefusal::MissingSetting {
            setting: "AGENT_ORCH_CLOUD_TARGET"
        }
        .retryable());
        assert!(!CloudRefusal::InvalidSetting {
            setting: "AGENT_ORCH_CLOUD_TOOLCHAIN_PROFILE"
        }
        .retryable());
        assert!(!CloudRefusal::OriginRepository {
            reason: "credentials"
        }
        .retryable());
        assert!(!CloudRefusal::SubmitAttemptsExhausted { attempts: 3 }.retryable());
        assert!(!CloudRefusal::SubmitRejected {
            detail: String::new()
        }
        .retryable());
    }

    #[test]
    fn a_revoked_grant_cancels_before_any_run_slot_is_considered() {
        assert_eq!(dispatch_gate(false, 0, 1), DispatchGate::Revoked);
        assert_eq!(dispatch_gate(false, 1, 1), DispatchGate::Revoked);
    }

    #[test]
    fn a_full_pool_of_run_slots_holds_the_task_queued_instead_of_refusing_it() {
        assert_eq!(
            dispatch_gate(true, 1, 1),
            DispatchGate::Wait(CloudRefusal::ConcurrencyFull { limit: 1 })
        );
        assert_eq!(dispatch_gate(true, 0, 1), DispatchGate::Proceed);
    }

    #[test]
    fn a_source_at_the_limit_is_sent_and_one_byte_over_it_is_refused() {
        assert_eq!(source_size(512, 512), Ok(()));
        assert_eq!(
            source_size(513, 512),
            Err(CloudRefusal::SourceTooLarge {
                bytes: 513,
                limit: 512
            })
        );
    }
}
