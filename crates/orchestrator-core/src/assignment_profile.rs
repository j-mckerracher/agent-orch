//! The verification profile a task is admitted under: the decision of
//! assignment-profile-policy-v1 (`docs/assignment-profile-policy-v1.md`, DPES-762).
//!
//! Admission stores the five decision fields with the pins that tie them to one contract, one
//! policy and one base commit ([`TaskAssignment`]). The full JSON record (intent, surface
//! inventories, risk levels, assessments) is not stored, so [`ProfileDecision::validate`] checks
//! only the rules those fields decide. The policy's fixture checker covers the rest.

use std::collections::HashSet;
use std::fmt;
use std::hash::Hash;

use crate::contract::{ExecutionTarget, TaskContract};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The only policy version admission accepts.
pub const POLICY_VERSION: &str = "assignment-profile-policy-v1";

/// The policy document this build admits decisions under. Editing it changes its digest, so the
/// pin below moves with it; a test checks that the two agree.
pub const POLICY_SOURCE: &str = "docs/assignment-profile-policy-v1.md";
/// SHA-256 of `POLICY_SOURCE`, as `sha256:<hex>`.
pub const POLICY_DIGEST: &str =
    "sha256:3d4b07cbb23241b5675cd184b781ce0ba9291124a038fd217e6e8c53afa543fe";

/// Most reason codes one decision may name (schema `maxItems`).
const MAX_REASON_CODES: usize = 16;

/// Evidence kinds every decision obliges, whatever its profile (schema `allOf`).
const COMMON_OBLIGATIONS: [EvidenceKind; 7] = [
    EvidenceKind::TaskContract,
    EvidenceKind::PolicySource,
    EvidenceKind::ChangeBase,
    EvidenceKind::IntentSurfaceInventory,
    EvidenceKind::RiskAssessment,
    EvidenceKind::FunctionalTestAssessment,
    EvidenceKind::SecurityAssessment,
];

/// The four verification profiles, least to most demanding (policy section 3). The derived
/// order is the floor order: a decision may only rise above its reasons' floors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AssignmentProfile {
    DocsOnly,
    Small,
    Standard,
    HighRisk,
}

/// `Provisional` is decided from intent before the work; `Final` after the full diff exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DecisionStage {
    Provisional,
    Final,
}

/// The reason codes of policy section 5. Serde names are the policy's wire names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ReasonCode {
    OrdinaryProseOnly,
    BoundedLowRisk,
    // The policy's wire name drops the underscore that SCREAMING_SNAKE_CASE would add.
    #[serde(rename = "NONTRIVIAL_BEHAVIOR")]
    NonTrivialBehavior,
    CrossSurfaceCoupling,
    BehavioralMarkdownSurface,
    ConfigurationSurface,
    ExecutableSurface,
    GeneratedCodeSurface,
    AuthorizationChange,
    SecuritySensitiveChange,
    DataPrivacyChange,
    IrreversibleSideEffect,
    SafetyCriticalChange,
    SupplyChainTrustChange,
    PolicySelfChange,
    RiskOrUncertaintyEscalation,
    UnknownSurface,
    IncompleteDiffEvidence,
    UntrustedPolicyProvenance,
    MissingChangeBase,
    ProvisionalAssignment,
}

impl ReasonCode {
    /// The lowest profile this reason allows (policy section 6, profile floors). `None` for a
    /// reason that sets no floor.
    pub(crate) fn floor(self) -> Option<AssignmentProfile> {
        match self {
            Self::OrdinaryProseOnly => Some(AssignmentProfile::DocsOnly),
            Self::BoundedLowRisk => Some(AssignmentProfile::Small),
            Self::NonTrivialBehavior
            | Self::CrossSurfaceCoupling
            | Self::BehavioralMarkdownSurface
            | Self::ConfigurationSurface
            | Self::ExecutableSurface
            | Self::GeneratedCodeSurface => Some(AssignmentProfile::Standard),
            Self::AuthorizationChange
            | Self::SecuritySensitiveChange
            | Self::DataPrivacyChange
            | Self::IrreversibleSideEffect
            | Self::SafetyCriticalChange
            | Self::SupplyChainTrustChange
            | Self::PolicySelfChange
            | Self::RiskOrUncertaintyEscalation => Some(AssignmentProfile::HighRisk),
            Self::UnknownSurface
            | Self::IncompleteDiffEvidence
            | Self::UntrustedPolicyProvenance
            | Self::MissingChangeBase
            | Self::ProvisionalAssignment => None,
        }
    }

    /// Reasons that make the decision unresolved, which carries no profile to admit.
    fn leaves_unresolved(self) -> bool {
        matches!(
            self,
            Self::UnknownSurface
                | Self::IncompleteDiffEvidence
                | Self::UntrustedPolicyProvenance
                | Self::MissingChangeBase
        )
    }
}

/// The evidence kinds a decision can oblige (schema `evidence.kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EvidenceKind {
    TaskContract,
    PolicySource,
    ChangeBase,
    IntentSurfaceInventory,
    RiskAssessment,
    FunctionalTestAssessment,
    SecurityAssessment,
    DiffCoverage,
    FunctionalTestResults,
    SecurityCheckResults,
    DocsContentReview,
    ConfigurationValidation,
    ExecutableValidation,
    GenerationProvenance,
    BehavioralContentReview,
    PolicyIntegrity,
    TrustedPrechangePolicy,
    UnknownSurface,
    IncompleteDiff,
    PriorDecision,
}

/// The policy decision: the fields admission stores and [`ProfileDecision::validate`] checks.
/// It is stored inside [`TaskAssignment`], never on its own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileDecision {
    pub policy_version: String,
    pub profile: AssignmentProfile,
    pub stage: DecisionStage,
    pub reason_codes: Vec<ReasonCode>,
    pub evidence_obligations: Vec<EvidenceKind>,
}

/// Why admission refuses a decision. Each variant names the rule it breaks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileDecisionError {
    UnsupportedPolicyVersion(String),
    ReasonCodes,
    UnresolvedReason(ReasonCode),
    BelowFloor {
        reason: ReasonCode,
        floor: AssignmentProfile,
    },
    DocsOnlyWithoutProse,
    EvidenceObligations,
    MissingObligation(EvidenceKind),
    ProvisionalWithoutReason,
    ProvisionalWithResults,
    FinalWithProvisionalReason,
    FinalWithoutDiffCoverage,
    FinalWithoutTestResults(AssignmentProfile),
    FinalWithoutSecurityResults,
}

impl ProfileDecision {
    /// The provisional decision for `profile`: a profile a person chose before the work. No
    /// classifier runs, so the reasons are the provisional one, plus the prose reason docs-only
    /// needs. Every provisional decision obliges the common evidence and no results yet.
    pub fn provisional(profile: AssignmentProfile) -> Self {
        let mut reason_codes = vec![ReasonCode::ProvisionalAssignment];
        if profile == AssignmentProfile::DocsOnly {
            reason_codes.push(ReasonCode::OrdinaryProseOnly);
        }
        Self {
            policy_version: POLICY_VERSION.to_owned(),
            profile,
            stage: DecisionStage::Provisional,
            reason_codes,
            evidence_obligations: COMMON_OBLIGATIONS.to_vec(),
        }
    }

    /// Checks the rules the stored fields decide. The error names the first rule broken.
    pub fn validate(&self) -> Result<(), ProfileDecisionError> {
        if self.policy_version != POLICY_VERSION {
            return Err(ProfileDecisionError::UnsupportedPolicyVersion(
                self.policy_version.clone(),
            ));
        }
        self.check_reason_codes()?;
        self.check_obligations()?;
        self.check_stage()
    }

    fn check_reason_codes(&self) -> Result<(), ProfileDecisionError> {
        let reasons = &self.reason_codes;
        if reasons.is_empty() || reasons.len() > MAX_REASON_CODES || has_duplicate(reasons) {
            return Err(ProfileDecisionError::ReasonCodes);
        }
        for &reason in reasons {
            if reason.leaves_unresolved() {
                return Err(ProfileDecisionError::UnresolvedReason(reason));
            }
            if let Some(floor) = reason.floor() {
                if self.profile < floor {
                    return Err(ProfileDecisionError::BelowFloor { reason, floor });
                }
            }
        }
        if self.profile == AssignmentProfile::DocsOnly
            && !reasons.contains(&ReasonCode::OrdinaryProseOnly)
        {
            return Err(ProfileDecisionError::DocsOnlyWithoutProse);
        }
        Ok(())
    }

    fn check_obligations(&self) -> Result<(), ProfileDecisionError> {
        let kinds = &self.evidence_obligations;
        if kinds.is_empty() || has_duplicate(kinds) {
            return Err(ProfileDecisionError::EvidenceObligations);
        }
        for common in COMMON_OBLIGATIONS {
            if !kinds.contains(&common) {
                return Err(ProfileDecisionError::MissingObligation(common));
            }
        }
        Ok(())
    }

    fn check_stage(&self) -> Result<(), ProfileDecisionError> {
        let reasons = &self.reason_codes;
        let obliges = |kind| self.evidence_obligations.contains(&kind);
        match self.stage {
            DecisionStage::Provisional => {
                if !reasons.contains(&ReasonCode::ProvisionalAssignment) {
                    return Err(ProfileDecisionError::ProvisionalWithoutReason);
                }
                if obliges(EvidenceKind::FunctionalTestResults) {
                    return Err(ProfileDecisionError::ProvisionalWithResults);
                }
            }
            DecisionStage::Final => {
                if reasons.contains(&ReasonCode::ProvisionalAssignment) {
                    return Err(ProfileDecisionError::FinalWithProvisionalReason);
                }
                if !obliges(EvidenceKind::DiffCoverage) {
                    return Err(ProfileDecisionError::FinalWithoutDiffCoverage);
                }
                if self.profile != AssignmentProfile::DocsOnly
                    && !obliges(EvidenceKind::FunctionalTestResults)
                {
                    return Err(ProfileDecisionError::FinalWithoutTestResults(self.profile));
                }
                if self.profile == AssignmentProfile::HighRisk
                    && !obliges(EvidenceKind::SecurityCheckResults)
                {
                    return Err(ProfileDecisionError::FinalWithoutSecurityResults);
                }
            }
        }
        Ok(())
    }
}

/// Where the agent a task was admitted with came from (DPES-1106). Only a role's agent may fail over
/// to the role's backup on a provider limit. An agent the submission, its work class, its project or
/// the machine default named runs to the end, even when a role uses the same provider.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentSource {
    #[default]
    Named,
    Role,
}

impl AgentSource {
    pub fn is_named(&self) -> bool {
        *self == Self::Named
    }
}

/// The decision a task was admitted under, with the pins that tie it to one contract, one policy
/// and one base commit. Stored with the task at admission; a retry or relaunch reads it back and
/// never recomputes it. Serialized flat: the desktop reads the decision as one object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskAssignment {
    #[serde(flatten)]
    pub decision: ProfileDecision,
    pub policy_source: String,
    pub policy_digest: String,
    /// SHA-256 of the task contract as admitted, as `sha256:<hex>`.
    pub contract_digest: String,
    /// The commit the task's base resolved to at admission. Every launch branches from it. `None`
    /// only for an in-place task: its project root is not a git repository, so there is no base to pin.
    pub base_commit: Option<String>,
    /// Where the admitted agent came from. Only a role's agent fails over to the role's backup on a
    /// provider limit; an older assignment and a named agent serialize without the key.
    #[serde(default, skip_serializing_if = "AgentSource::is_named")]
    pub agent_source: AgentSource,
}

/// A citation of the admitted decision a run was verified under: its task, policy version,
/// profile, and digest of the stored assignment. It names the decision and never restates it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionReference {
    pub task_id: String,
    pub policy_version: String,
    pub profile: AssignmentProfile,
    /// SHA-256 of the stored [`TaskAssignment`] record, as `sha256:<hex>`.
    pub digest: String,
}

/// Why an assignment does not match the admitted policy, the contract it names, or a full
/// commit. Each variant names the field that breaks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssignmentError {
    /// The decision breaks a rule of the policy.
    Decision(ProfileDecisionError),
    /// `policy_source`, `policy_digest` or `contract_digest` is not the value this build computes.
    Pinned(&'static str),
    /// `base_commit` is not a full 40-character lowercase hex commit id.
    BaseCommit,
}

impl fmt::Display for AssignmentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Decision(error) => write!(f, "{error}"),
            Self::Pinned(field) => {
                write!(f, "{field} does not match the admitted policy or contract")
            }
            Self::BaseCommit => f.write_str("base_commit is not a full commit id"),
        }
    }
}

impl std::error::Error for AssignmentError {}

impl TaskAssignment {
    /// The provisional assignment of `contract` on `base_commit`. The decision must pass
    /// [`ProfileDecision::validate`] before it is made.
    pub fn provisional(
        profile: AssignmentProfile,
        contract: &TaskContract,
        base_commit: &str,
    ) -> Result<Self, ProfileDecisionError> {
        Self::provisional_on(profile, contract, Some(base_commit.to_owned()))
    }

    /// The provisional assignment of `contract` for an in-place task. Its project root is not a
    /// git repository, so the assignment pins no base commit (policy section 1, in-place exception).
    pub fn provisional_in_place(
        profile: AssignmentProfile,
        contract: &TaskContract,
    ) -> Result<Self, ProfileDecisionError> {
        Self::provisional_on(profile, contract, None)
    }

    fn provisional_on(
        profile: AssignmentProfile,
        contract: &TaskContract,
        base_commit: Option<String>,
    ) -> Result<Self, ProfileDecisionError> {
        let decision = ProfileDecision::provisional(profile);
        decision.validate()?;
        Ok(Self {
            decision,
            policy_source: POLICY_SOURCE.to_owned(),
            policy_digest: POLICY_DIGEST.to_owned(),
            contract_digest: contract_digest(contract),
            base_commit,
            agent_source: AgentSource::Named,
        })
    }

    pub fn profile(&self) -> AssignmentProfile {
        self.decision.profile
    }

    /// Cites this assignment as admitted for `task_id`. The digest covers every stored field, so
    /// a run cites exactly one admitted decision.
    pub fn reference(&self, task_id: &str) -> DecisionReference {
        let bytes = serde_json::to_vec(self).expect("a task assignment serializes to JSON");
        DecisionReference {
            task_id: task_id.to_owned(),
            policy_version: self.decision.policy_version.clone(),
            profile: self.profile(),
            digest: format!("sha256:{}", sha256_hex(bytes)),
        }
    }

    /// Checks the assignment against the admitted policy and against `contract`. The store runs
    /// it before it persists a task, so every admission path meets the same check.
    pub fn validate_for(&self, contract: &TaskContract) -> Result<(), AssignmentError> {
        self.decision
            .validate()
            .map_err(AssignmentError::Decision)?;
        if self.policy_source != POLICY_SOURCE {
            return Err(AssignmentError::Pinned("policy_source"));
        }
        if self.policy_digest != POLICY_DIGEST {
            return Err(AssignmentError::Pinned("policy_digest"));
        }
        if self.contract_digest != contract_digest(contract) {
            return Err(AssignmentError::Pinned("contract_digest"));
        }
        if self
            .base_commit
            .as_deref()
            .is_some_and(|base| !is_full_commit(base))
        {
            return Err(AssignmentError::BaseCommit);
        }
        Ok(())
    }
}

fn contract_digest(contract: &TaskContract) -> String {
    // Migration 0096 backfills an explicit "local" into stored contracts; a pin taken before it
    // digested the absent key, so local digests as absent. A cloud target still changes the pin.
    let bytes = match contract.execution_target {
        Some(ExecutionTarget::Local) => serde_json::to_vec(&TaskContract {
            execution_target: None,
            ..contract.clone()
        }),
        _ => serde_json::to_vec(contract),
    }
    .expect("a task contract serializes to JSON");
    format!("sha256:{}", sha256_hex(bytes))
}

fn sha256_hex(bytes: impl AsRef<[u8]>) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn is_full_commit(sha: &str) -> bool {
    sha.len() == 40
        && sha
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn has_duplicate<T: Eq + Hash>(items: &[T]) -> bool {
    let mut seen = HashSet::with_capacity(items.len());
    !items.iter().all(|item| seen.insert(item))
}

/// The wire name of a serde-named value. Only error messages use it, so the name comes from
/// the serde derive and is never kept in a second table.
fn wire_name<T: Serialize>(value: &T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|name| name.as_str().map(str::to_owned))
        .unwrap_or_default()
}

impl fmt::Display for ProfileDecisionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedPolicyVersion(version) => {
                write!(f, "policy_version \"{version}\" is not {POLICY_VERSION}")
            }
            Self::ReasonCodes => write!(
                f,
                "reason_codes must name between 1 and {MAX_REASON_CODES} distinct codes"
            ),
            Self::UnresolvedReason(reason) => write!(
                f,
                "reason code {} leaves the decision unresolved; admission needs a profile",
                wire_name(reason)
            ),
            Self::BelowFloor { reason, floor } => write!(
                f,
                "reason code {} requires profile {} or higher",
                wire_name(reason),
                wire_name(floor)
            ),
            Self::DocsOnlyWithoutProse => {
                write!(
                    f,
                    "profile docs-only requires reason code ORDINARY_PROSE_ONLY"
                )
            }
            Self::EvidenceObligations => {
                write!(
                    f,
                    "evidence_obligations must name at least one distinct kind"
                )
            }
            Self::MissingObligation(kind) => {
                write!(f, "evidence_obligations must include {}", wire_name(kind))
            }
            Self::ProvisionalWithoutReason => write!(
                f,
                "a provisional decision must name reason code PROVISIONAL_ASSIGNMENT"
            ),
            Self::ProvisionalWithResults => write!(
                f,
                "a provisional decision plans its tests and must not oblige functional-test-results"
            ),
            Self::FinalWithProvisionalReason => write!(
                f,
                "a final decision must not name reason code PROVISIONAL_ASSIGNMENT"
            ),
            Self::FinalWithoutDiffCoverage => {
                write!(f, "a final decision must oblige diff-coverage")
            }
            Self::FinalWithoutTestResults(profile) => write!(
                f,
                "a final {} decision must oblige functional-test-results",
                wire_name(profile)
            ),
            Self::FinalWithoutSecurityResults => {
                write!(
                    f,
                    "a final high-risk decision must oblige security-check-results"
                )
            }
        }
    }
}

impl std::error::Error for ProfileDecisionError {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::{
        AutonomyPolicy, DeliveryPolicy, TaskContract, TaskKind, VerificationPolicy,
    };

    fn decision(
        profile: AssignmentProfile,
        stage: DecisionStage,
        reasons: &[ReasonCode],
        obligations: &[EvidenceKind],
    ) -> ProfileDecision {
        ProfileDecision {
            policy_version: POLICY_VERSION.to_owned(),
            profile,
            stage,
            reason_codes: reasons.to_vec(),
            evidence_obligations: obligations.to_vec(),
        }
    }

    fn with_common(extra: &[EvidenceKind]) -> Vec<EvidenceKind> {
        COMMON_OBLIGATIONS.iter().chain(extra).copied().collect()
    }

    fn provisional_standard() -> ProfileDecision {
        decision(
            AssignmentProfile::Standard,
            DecisionStage::Provisional,
            &[
                ReasonCode::NonTrivialBehavior,
                ReasonCode::ProvisionalAssignment,
            ],
            &with_common(&[]),
        )
    }

    fn final_standard() -> ProfileDecision {
        decision(
            AssignmentProfile::Standard,
            DecisionStage::Final,
            &[ReasonCode::NonTrivialBehavior],
            &with_common(&[
                EvidenceKind::DiffCoverage,
                EvidenceKind::FunctionalTestResults,
            ]),
        )
    }

    #[test]
    fn admits_a_provisional_decision_that_plans_tests_without_claiming_results() {
        assert_eq!(provisional_standard().validate(), Ok(()));
    }

    #[test]
    fn admits_a_final_docs_only_decision_with_zero_functional_tests() {
        let docs = decision(
            AssignmentProfile::DocsOnly,
            DecisionStage::Final,
            &[ReasonCode::OrdinaryProseOnly],
            &with_common(&[EvidenceKind::DiffCoverage]),
        );
        assert_eq!(docs.validate(), Ok(()));
    }

    #[test]
    fn admits_a_final_standard_decision_with_its_test_results() {
        assert_eq!(final_standard().validate(), Ok(()));
    }

    #[test]
    fn rejects_a_profile_below_a_reason_floor() {
        let below = decision(
            AssignmentProfile::Small,
            DecisionStage::Provisional,
            &[
                ReasonCode::NonTrivialBehavior,
                ReasonCode::ProvisionalAssignment,
            ],
            &with_common(&[]),
        );
        assert_eq!(
            below.validate(),
            Err(ProfileDecisionError::BelowFloor {
                reason: ReasonCode::NonTrivialBehavior,
                floor: AssignmentProfile::Standard,
            })
        );
    }

    #[test]
    fn rejects_docs_only_without_ordinary_prose_reason() {
        let docs = decision(
            AssignmentProfile::DocsOnly,
            DecisionStage::Provisional,
            &[ReasonCode::ProvisionalAssignment],
            &with_common(&[]),
        );
        assert_eq!(
            docs.validate(),
            Err(ProfileDecisionError::DocsOnlyWithoutProse)
        );
    }

    #[test]
    fn rejects_a_reason_that_leaves_the_decision_unresolved() {
        let unknown = decision(
            AssignmentProfile::Standard,
            DecisionStage::Provisional,
            &[
                ReasonCode::UnknownSurface,
                ReasonCode::ProvisionalAssignment,
            ],
            &with_common(&[]),
        );
        assert_eq!(
            unknown.validate(),
            Err(ProfileDecisionError::UnresolvedReason(
                ReasonCode::UnknownSurface
            ))
        );
    }

    #[test]
    fn rejects_empty_duplicate_and_oversized_reason_lists() {
        let mut none = provisional_standard();
        none.reason_codes.clear();
        assert_eq!(none.validate(), Err(ProfileDecisionError::ReasonCodes));

        let mut repeated = provisional_standard();
        repeated.reason_codes.push(ReasonCode::NonTrivialBehavior);
        assert_eq!(repeated.validate(), Err(ProfileDecisionError::ReasonCodes));

        let mut oversized = provisional_standard();
        oversized.reason_codes = [
            ReasonCode::OrdinaryProseOnly,
            ReasonCode::BoundedLowRisk,
            ReasonCode::NonTrivialBehavior,
            ReasonCode::CrossSurfaceCoupling,
            ReasonCode::BehavioralMarkdownSurface,
            ReasonCode::ConfigurationSurface,
            ReasonCode::ExecutableSurface,
            ReasonCode::GeneratedCodeSurface,
            ReasonCode::AuthorizationChange,
            ReasonCode::SecuritySensitiveChange,
            ReasonCode::DataPrivacyChange,
            ReasonCode::IrreversibleSideEffect,
            ReasonCode::SafetyCriticalChange,
            ReasonCode::SupplyChainTrustChange,
            ReasonCode::PolicySelfChange,
            ReasonCode::RiskOrUncertaintyEscalation,
            ReasonCode::ProvisionalAssignment,
        ]
        .to_vec();
        assert_eq!(oversized.validate(), Err(ProfileDecisionError::ReasonCodes));
    }

    #[test]
    fn rejects_an_unsupported_policy_version() {
        let mut other = provisional_standard();
        other.policy_version = "assignment-profile-policy-v0".to_owned();
        assert_eq!(
            other.validate(),
            Err(ProfileDecisionError::UnsupportedPolicyVersion(
                "assignment-profile-policy-v0".to_owned()
            ))
        );
    }

    #[test]
    fn rejects_empty_or_repeated_evidence_obligations() {
        let mut empty = provisional_standard();
        empty.evidence_obligations.clear();
        assert_eq!(
            empty.validate(),
            Err(ProfileDecisionError::EvidenceObligations)
        );

        let mut repeated = provisional_standard();
        repeated
            .evidence_obligations
            .push(EvidenceKind::TaskContract);
        assert_eq!(
            repeated.validate(),
            Err(ProfileDecisionError::EvidenceObligations)
        );
    }

    #[test]
    fn rejects_a_missing_common_obligation() {
        let mut missing = provisional_standard();
        missing
            .evidence_obligations
            .retain(|kind| *kind != EvidenceKind::ChangeBase);
        assert_eq!(
            missing.validate(),
            Err(ProfileDecisionError::MissingObligation(
                EvidenceKind::ChangeBase
            ))
        );
    }

    #[test]
    fn rejects_a_provisional_decision_without_its_reason_code() {
        let mut unmarked = provisional_standard();
        unmarked
            .reason_codes
            .retain(|reason| *reason != ReasonCode::ProvisionalAssignment);
        assert_eq!(
            unmarked.validate(),
            Err(ProfileDecisionError::ProvisionalWithoutReason)
        );
    }

    #[test]
    fn rejects_a_provisional_decision_that_claims_test_results() {
        let mut claimed = provisional_standard();
        claimed
            .evidence_obligations
            .push(EvidenceKind::FunctionalTestResults);
        assert_eq!(
            claimed.validate(),
            Err(ProfileDecisionError::ProvisionalWithResults)
        );
    }

    #[test]
    fn rejects_a_final_decision_that_still_carries_the_provisional_reason() {
        let mut stale = final_standard();
        stale.reason_codes.push(ReasonCode::ProvisionalAssignment);
        assert_eq!(
            stale.validate(),
            Err(ProfileDecisionError::FinalWithProvisionalReason)
        );
    }

    #[test]
    fn rejects_a_final_decision_without_diff_coverage() {
        let mut uncovered = final_standard();
        uncovered
            .evidence_obligations
            .retain(|kind| *kind != EvidenceKind::DiffCoverage);
        assert_eq!(
            uncovered.validate(),
            Err(ProfileDecisionError::FinalWithoutDiffCoverage)
        );
    }

    #[test]
    fn rejects_a_final_non_docs_only_decision_without_test_results() {
        let mut untested = final_standard();
        untested
            .evidence_obligations
            .retain(|kind| *kind != EvidenceKind::FunctionalTestResults);
        assert_eq!(
            untested.validate(),
            Err(ProfileDecisionError::FinalWithoutTestResults(
                AssignmentProfile::Standard
            ))
        );
    }

    #[test]
    fn rejects_a_final_high_risk_decision_without_security_check_results() {
        let mut unchecked = final_standard();
        unchecked.profile = AssignmentProfile::HighRisk;
        unchecked.reason_codes = vec![ReasonCode::SecuritySensitiveChange];
        assert_eq!(
            unchecked.validate(),
            Err(ProfileDecisionError::FinalWithoutSecurityResults)
        );
    }

    #[test]
    fn serializes_the_decision_with_policy_wire_names() {
        let value = serde_json::to_value(final_standard()).unwrap();
        assert_eq!(value["profile"], "standard");
        assert_eq!(value["stage"], "final");
        assert_eq!(
            value["reason_codes"],
            serde_json::json!(["NONTRIVIAL_BEHAVIOR"])
        );
        assert_eq!(value["evidence_obligations"][7], "diff-coverage");
    }

    #[test]
    fn every_schema_valid_fixture_decision_is_admitted() {
        let cases: serde_json::Value = serde_json::from_str(include_str!(
            "../../../docs/fixtures/assignment-profile-cases-v1.json"
        ))
        .unwrap();
        let mut admitted = 0;
        for case in cases["cases"].as_array().unwrap() {
            let record = &case["decision"];
            if !case["expected_schema_valid"].as_bool().unwrap()
                || record["decision"]["status"] == "unresolved"
            {
                continue;
            }
            let mut kinds: Vec<EvidenceKind> = Vec::new();
            for evidence in record["evidence"].as_array().unwrap() {
                let kind: EvidenceKind = serde_json::from_value(evidence["kind"].clone()).unwrap();
                if !kinds.contains(&kind) {
                    kinds.push(kind);
                }
            }
            let fixture = ProfileDecision {
                policy_version: record["policy_provenance"]["version"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
                profile: serde_json::from_value(record["decision"]["profile"].clone()).unwrap(),
                stage: serde_json::from_value(record["decision"]["status"].clone()).unwrap(),
                reason_codes: serde_json::from_value(record["decision"]["reason_codes"].clone())
                    .unwrap(),
                evidence_obligations: kinds,
            };
            assert_eq!(fixture.validate(), Ok(()), "fixture {}", case["id"]);
            admitted += 1;
        }
        assert!(
            admitted >= 1,
            "the fixture set must carry admissible decisions"
        );
    }

    const BASE: &str = "1111111111111111111111111111111111111111";

    fn contract_with_objective(objective: &str) -> TaskContract {
        TaskContract {
            cloud_overflow: None,
            id: "t-1".to_owned(),
            project_id: "/repo".to_owned(),
            parent_id: None,
            objective: objective.to_owned(),
            kind: TaskKind::Implement,
            agent: "codex".to_owned(),
            dependencies: Vec::new(),
            verification: VerificationPolicy::None,
            delivery: DeliveryPolicy::LocalReview,
            autonomy: AutonomyPolicy::WorkspaceWrites,
            max_retries: 0,
            max_repairs: 0,
            model_selection: None,
            permission: Default::default(),
            work_item: None,
            execution_target: Some(crate::contract::ExecutionTarget::Local),
            title: None,
        }
    }

    #[test]
    fn policy_digest_pin_matches_the_policy_document() {
        let policy = include_bytes!("../../../docs/assignment-profile-policy-v1.md");
        assert_eq!(POLICY_DIGEST, format!("sha256:{}", sha256_hex(policy)));
    }

    #[test]
    fn every_profile_admits_a_provisional_assignment() {
        let contract = contract_with_objective("write the design note");
        for profile in [
            AssignmentProfile::DocsOnly,
            AssignmentProfile::Small,
            AssignmentProfile::Standard,
            AssignmentProfile::HighRisk,
        ] {
            assert!(
                TaskAssignment::provisional(profile, &contract, BASE).is_ok(),
                "{profile:?}"
            );
        }
    }

    #[test]
    fn provisional_assignment_pins_its_contract_policy_and_base() {
        let contract = contract_with_objective("write the design note");
        let assignment =
            TaskAssignment::provisional(AssignmentProfile::Standard, &contract, BASE).unwrap();
        assert_eq!(assignment.profile(), AssignmentProfile::Standard);
        assert_eq!(assignment.decision.stage, DecisionStage::Provisional);
        assert_eq!(assignment.policy_source, POLICY_SOURCE);
        assert_eq!(assignment.policy_digest, POLICY_DIGEST);
        assert_eq!(assignment.base_commit.as_deref(), Some(BASE));
        let edited = contract_with_objective("write the migration note");
        let other =
            TaskAssignment::provisional(AssignmentProfile::Standard, &edited, BASE).unwrap();
        assert_ne!(assignment.contract_digest, other.contract_digest);
    }

    #[test]
    fn a_pin_taken_before_the_backfill_still_verifies_after_it() {
        let before = TaskContract {
            execution_target: None,
            ..contract_with_objective("write the design note")
        };
        let assignment =
            TaskAssignment::provisional(AssignmentProfile::Standard, &before, BASE).unwrap();
        let backfilled = TaskContract {
            execution_target: Some(crate::contract::ExecutionTarget::Local),
            ..before.clone()
        };
        assert!(assignment.validate_for(&backfilled).is_ok());
        let cloud = TaskContract {
            execution_target: Some(crate::contract::ExecutionTarget::Cloud),
            ..before
        };
        assert!(matches!(
            assignment.validate_for(&cloud),
            Err(AssignmentError::Pinned("contract_digest"))
        ));
    }

    #[test]
    fn in_place_assignment_admits_with_no_base_commit() {
        let contract = contract_with_objective("write the design note");
        let assignment =
            TaskAssignment::provisional_in_place(AssignmentProfile::Small, &contract).unwrap();
        assert_eq!(assignment.validate_for(&contract), Ok(()));
        assert_eq!(assignment.base_commit, None);
        assert!(serde_json::to_value(&assignment).unwrap()["base_commit"].is_null());
    }

    #[test]
    fn assignment_rejects_a_base_commit_that_is_not_a_full_commit_id() {
        let contract = contract_with_objective("write the design note");
        let assignment =
            TaskAssignment::provisional(AssignmentProfile::Small, &contract, "abc123").unwrap();
        assert_eq!(
            assignment.validate_for(&contract),
            Err(AssignmentError::BaseCommit)
        );
    }

    #[test]
    fn assignment_serializes_flat_with_the_keys_the_desktop_reads() {
        let contract = contract_with_objective("write the design note");
        let assignment =
            TaskAssignment::provisional(AssignmentProfile::HighRisk, &contract, BASE).unwrap();
        let value = serde_json::to_value(&assignment).unwrap();
        assert_eq!(value["profile"], "high-risk");
        assert_eq!(value["stage"], "provisional");
        assert_eq!(
            value["reason_codes"],
            serde_json::json!(["PROVISIONAL_ASSIGNMENT"])
        );
        assert_eq!(value["policy_version"], POLICY_VERSION);
        assert_eq!(value["policy_source"], POLICY_SOURCE);
        assert_eq!(value["base_commit"], BASE);
        assert!(value.get("decision").is_none());
        let read_back: TaskAssignment = serde_json::from_value(value).unwrap();
        assert_eq!(read_back, assignment);
    }

    #[test]
    fn an_existing_contract_keeps_its_bytes_and_digest_without_overflow_consent() {
        // Pinned before `cloud_overflow` existed: a contract with no consent must still serialize
        // and hash to these, or every pin taken before the field stops verifying.
        const LOCAL: &str = r#"{"id":"t-1","project_id":"/repo","parent_id":null,"objective":"write the design note","kind":"Implement","agent":"codex","dependencies":[],"verification":"None","delivery":"LocalReview","autonomy":"WorkspaceWrites","max_retries":0,"max_repairs":0}"#;
        const CLOUD: &str = r#"{"id":"t-1","project_id":"/repo","parent_id":null,"objective":"write the design note","kind":"Implement","agent":"codex","dependencies":[],"verification":"None","delivery":"LocalReview","autonomy":"WorkspaceWrites","max_retries":0,"max_repairs":0,"execution_target":"cloud"}"#;
        let local = contract_with_objective("write the design note");
        assert_eq!(
            serde_json::to_string(&TaskContract {
                execution_target: None,
                ..local.clone()
            })
            .unwrap(),
            LOCAL
        );
        assert_eq!(
            contract_digest(&local),
            "sha256:c5eb0d6f6b407fdd3e4a86d6752a2cc1351ca8a4514b377cf44148b8d099307e"
        );
        let cloud = TaskContract {
            execution_target: Some(crate::contract::ExecutionTarget::Cloud),
            ..local
        };
        assert_eq!(serde_json::to_string(&cloud).unwrap(), CLOUD);
        assert_eq!(
            contract_digest(&cloud),
            "sha256:c79b7e26f3b560f2ba786cd9548fdd8a9d9d93fc065bfb3fad46ea3fd97b4062"
        );
    }

    #[test]
    fn adding_overflow_consent_breaks_an_existing_pin() {
        let before = contract_with_objective("write the design note");
        let assignment =
            TaskAssignment::provisional(AssignmentProfile::Standard, &before, BASE).unwrap();
        let consented = TaskContract {
            cloud_overflow: Some(crate::contract::CloudOverflowConsent::standing()),
            ..before
        };
        assert!(matches!(
            assignment.validate_for(&consented),
            Err(AssignmentError::Pinned("contract_digest"))
        ));
    }
}
