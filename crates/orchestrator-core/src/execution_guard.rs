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

/// The typed code of a cloud launch whose outcome awaits the cloud's settlement: an upload whose outcome is unknown,
/// or a create that answered while its start did not. The run may exist under the stored request id. Clients key on
/// this code, never on its text (DPES-881).
pub const AWAITING_SETTLEMENT: &str = "awaiting_settlement";

/// Why the cloud path refused a task, held it, or failed it. Only the capacity refusals are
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
    /// `limit` cloud runs, or uploads, are already in flight.
    ConcurrencyFull { limit: usize },
    /// This task's upload is already in flight: a dispatch worker or another submit holds its claim.
    UploadInFlight,
    /// The exported source is `bytes`, over the `limit` the cloud accepts.
    SourceTooLarge { bytes: u64, limit: u64 },
    /// The request names a value the cloud protocol does not accept, or a task that cannot take a run now.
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
    /// A dependency bundle the daemon could not build or upload. `detail` is the reason, and it names no secret.
    /// Permanent.
    BundleRefused { detail: String },
    /// The upload's outcome is unknown, or a create answered while its start did not: the run may exist under the
    /// stored request id, and only the cloud's settlement can say which. Permanent until then (DPES-881, DPES-882
    /// Part B). While the outcome is unknown an expired id is not rotated, so the task waits here too.
    AwaitingSettlement,
    /// The owner has no GitHub grant, so the run cannot name its commit. An overflow placement waits for a connection.
    GithubNotConnected,
    /// The owner's GitHub grant has expired. An overflow placement waits for a reconnection.
    GithubAuthorizationExpired,
    /// The controller's GitHub source is switched off, so no run can name a commit. An overflow placement returns to
    /// the local queue.
    GithubSourceOff,
    /// GitHub or the controller could not answer the source check. Retryable.
    GithubUnreachable,
    /// A GitHub reference run for a review-only task would request pull request publication.
    ReviewOnlyGitHubReference,
    /// The connected GitHub source does not advertise the qualified PR repair backend.
    RepairBackendUnavailable,
    /// The operator disabled Cloud First or autonomous actions while this repair was queued.
    RepairPaused,
    /// The owner's gcloud sign-in is missing or expired, so the controller cannot be reached as the owner. Retryable
    /// once the owner signs in.
    SignInRequired,
}

impl CloudRefusal {
    /// Whether the same request may succeed later without any change to the task.
    pub const fn retryable(&self) -> bool {
        matches!(
            self,
            Self::QueueFull { .. }
                | Self::ConcurrencyFull { .. }
                | Self::UploadInFlight
                | Self::GithubUnreachable
                | Self::RepairBackendUnavailable
                | Self::RepairPaused
                | Self::SignInRequired
        )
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
    } else {
        match run_slot(running, limit) {
            Ok(()) => DispatchGate::Proceed,
            Err(refusal) => DispatchGate::Wait(refusal),
        }
    }
}

/// The run slot: one more cloud run starts only while fewer than `limit` are in flight. Transient.
pub fn run_slot(running: usize, limit: usize) -> Result<(), CloudRefusal> {
    if running < limit {
        Ok(())
    } else {
        Err(CloudRefusal::ConcurrencyFull { limit })
    }
}

/// The upload gate: a task uploads one at a time, and at most `limit` uploads are in flight. Both
/// refusals are transient.
pub fn upload_slot(
    task_in_flight: bool,
    in_flight: usize,
    limit: usize,
) -> Result<(), CloudRefusal> {
    if task_in_flight {
        Err(CloudRefusal::UploadInFlight)
    } else if in_flight < limit {
        Ok(())
    } else {
        Err(CloudRefusal::ConcurrencyFull { limit })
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
        assert!(CloudRefusal::UploadInFlight.retryable());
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
        assert!(!CloudRefusal::BundleRefused {
            detail: String::new()
        }
        .retryable());
    }

    #[test]
    fn a_missing_sign_in_is_retryable_once_the_owner_signs_in() {
        assert!(CloudRefusal::SignInRequired.retryable());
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

    #[test]
    fn a_run_slot_is_free_only_below_the_limit() {
        assert_eq!(run_slot(0, 1), Ok(()));
        assert_eq!(
            run_slot(1, 1),
            Err(CloudRefusal::ConcurrencyFull { limit: 1 })
        );
        assert_eq!(
            run_slot(0, 0),
            Err(CloudRefusal::ConcurrencyFull { limit: 0 })
        );
    }

    #[test]
    fn an_upload_is_refused_while_its_task_holds_a_claim_or_the_bound_is_full() {
        assert_eq!(upload_slot(false, 1, 2), Ok(()));
        assert_eq!(upload_slot(true, 1, 2), Err(CloudRefusal::UploadInFlight));
        assert_eq!(
            upload_slot(false, 2, 2),
            Err(CloudRefusal::ConcurrencyFull { limit: 2 })
        );
        // A task's own claim is refused before the bound is counted.
        assert_eq!(upload_slot(true, 2, 2), Err(CloudRefusal::UploadInFlight));
    }
}
