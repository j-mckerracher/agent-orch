//! What a force stop proved, independent of whether the task has settled.

use serde::{Deserialize, Serialize};

/// Why a force stop could not prove the run stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnconfirmedReason {
    IdentityUnverifiable,
    KillSurvivors,
    OwnerNotLive,
    LocalStopUnverified,
    CloudStopPending,
    CloudUnreachable,
}

impl UnconfirmedReason {
    pub const ALL: [Self; 6] = [
        Self::IdentityUnverifiable,
        Self::KillSurvivors,
        Self::OwnerNotLive,
        Self::LocalStopUnverified,
        Self::CloudStopPending,
        Self::CloudUnreachable,
    ];

    /// The wire names, in the order of [`Self::ALL`].
    pub const CODES: [&'static str; 6] = [
        "identity_unverifiable",
        "kill_survivors",
        "owner_not_live",
        "local_stop_unverified",
        "cloud_stop_pending",
        "cloud_unreachable",
    ];

    pub const fn code(self) -> &'static str {
        Self::CODES[self as usize]
    }
}

/// The evidence a force stop ends with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "proof", rename_all = "snake_case")]
pub enum ForceStopProof {
    /// The cloud service itself reported the run cancelled.
    CloudCancelled,
    /// Nothing proves the run stopped. The task stays as it is.
    Unconfirmed {
        reason: UnconfirmedReason,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
}

impl ForceStopProof {
    pub fn unconfirmed(reason: UnconfirmedReason, detail: impl Into<Option<String>>) -> Self {
        Self::Unconfirmed {
            reason,
            detail: detail.into(),
        }
    }

    pub const fn code(&self) -> &'static str {
        match self {
            Self::CloudCancelled => "cloud_cancelled",
            Self::Unconfirmed { .. } => "unconfirmed",
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn the_wire_shape_is_a_proof_tag_with_an_optional_reason_and_detail() {
        assert_eq!(
            serde_json::to_value(ForceStopProof::CloudCancelled).unwrap(),
            json!({"proof": "cloud_cancelled"})
        );
        assert_eq!(
            serde_json::to_value(ForceStopProof::unconfirmed(
                UnconfirmedReason::CloudStopPending,
                Some("cancel_requested".to_owned()),
            ))
            .unwrap(),
            json!({
                "proof": "unconfirmed",
                "reason": "cloud_stop_pending",
                "detail": "cancel_requested",
            })
        );
        assert_eq!(
            serde_json::to_value(ForceStopProof::unconfirmed(
                UnconfirmedReason::OwnerNotLive,
                None
            ))
            .unwrap(),
            json!({"proof": "unconfirmed", "reason": "owner_not_live"})
        );
    }

    #[test]
    fn reason_codes_match_their_wire_names() {
        for reason in UnconfirmedReason::ALL {
            assert_eq!(serde_json::to_value(reason).unwrap(), json!(reason.code()));
        }
    }
}
