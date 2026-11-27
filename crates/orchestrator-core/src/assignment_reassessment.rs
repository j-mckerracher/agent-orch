//! Reassesses a task's approved verification profile against the change its candidate makes
//! (assignment-profile policy sections 2, 4 and 5; DPES-765).
//!
//! [`surface_of`] and [`classify`] mirror `surfaceOf` and `classifyChangedPaths` in
//! `scripts/ci/assignment-profile.mjs`, the CI gate's copy of the policy. The two copies share no
//! code. The tests here check this copy against the decision fixtures that script's tests read and
//! against a corpus generated from the script, so a rule changed in one copy and not the other fails.
//!
//! Reassessment is a pure function of the approved profile and the change set. The effective profile
//! is the higher of the two, so a candidate cannot lower the approved profile. A change set that is
//! unresolved (a path no rule recognizes, an empty or unreadable change set, a missing base) has no
//! profile to admit. It runs every check, as CI does, and the record says why.

use serde::Serialize;

use crate::assignment_profile::{AssignmentProfile, ReasonCode};

/// Paths kept in an escalation record. The full count is in [`Escalation::paths_total`].
pub const MAX_ESCALATION_PATHS: usize = 20;

/// The profile a candidate's checks must meet, against the approved one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reassessment {
    /// The profile that selects the checks. `None` only when no profile was recorded and the change
    /// set raises none; that runs the checks of provisional standard.
    pub effective: Option<AssignmentProfile>,
    /// Present when the change set raises the profile, or leaves it unresolved.
    pub escalation: Option<Escalation>,
}

/// Why a candidate's checks differ from the approved profile's. Recorded on the verification run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Escalation {
    pub status: EscalationStatus,
    /// The approved profile, or `None` when the task recorded none.
    pub from: Option<AssignmentProfile>,
    pub to: AssignmentProfile,
    /// Reason codes that set a floor above `from`. For an unresolved change set, the code that left
    /// it unresolved.
    pub reason_codes: Vec<ReasonCode>,
    /// Paths that raised the profile, or that no rule recognizes, in change-set order.
    pub paths: Vec<String>,
    /// Every such path, before the [`MAX_ESCALATION_PATHS`] cut.
    pub paths_total: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum EscalationStatus {
    Classified,
    Unresolved,
}

/// Reassesses `approved` against `change_set`: every path the candidate changes, committed,
/// uncommitted and untracked.
pub fn reassess(approved: Option<AssignmentProfile>, change_set: &[String]) -> Reassessment {
    match classify(change_set) {
        Classification::Classified {
            profile,
            codes,
            floored,
        } => {
            // An unrecorded profile counts as provisional standard, the floor the selection uses.
            let floor = approved.unwrap_or(AssignmentProfile::Standard);
            if profile <= floor {
                return Reassessment {
                    effective: approved,
                    escalation: None,
                };
            }
            let reason_codes = codes
                .into_iter()
                .filter(|code| code.floor().is_some_and(|set| set > floor))
                .collect();
            let paths = floored
                .into_iter()
                .filter(|(_, set)| *set > floor)
                .map(|(path, _)| path)
                .collect();
            escalated(
                EscalationStatus::Classified,
                approved,
                profile,
                reason_codes,
                paths,
            )
        }
        Classification::Unresolved { code, paths } => unresolved(approved, code, paths),
    }
}

/// A change set that cannot be classified runs every check, as CI runs every gate for it. The
/// record keeps the unresolved status, so review does not take high-risk for an assessed risk.
fn unresolved(
    approved: Option<AssignmentProfile>,
    code: ReasonCode,
    paths: Vec<String>,
) -> Reassessment {
    escalated(
        EscalationStatus::Unresolved,
        approved,
        AssignmentProfile::HighRisk,
        vec![code],
        paths,
    )
}

fn escalated(
    status: EscalationStatus,
    from: Option<AssignmentProfile>,
    to: AssignmentProfile,
    reason_codes: Vec<ReasonCode>,
    paths: Vec<String>,
) -> Reassessment {
    let paths_total = paths.len();
    Reassessment {
        effective: Some(to),
        escalation: Some(Escalation {
            status,
            from,
            to,
            reason_codes,
            paths: paths.into_iter().take(MAX_ESCALATION_PATHS).collect(),
            paths_total,
        }),
    }
}

/// What a change set classifies to.
enum Classification {
    Classified {
        profile: AssignmentProfile,
        codes: Vec<ReasonCode>,
        /// Each path whose own codes set a floor, with the highest such floor.
        floored: Vec<(String, AssignmentProfile)>,
    },
    /// No profile may be assigned: `code` says why, and `paths` are the paths it names.
    Unresolved {
        code: ReasonCode,
        paths: Vec<String>,
    },
}

/// Mirrors `classifyChangedPaths`: an empty change set and any unrecognized path are unresolved; a
/// change set of ordinary prose only is docs-only; otherwise the highest floor its codes set.
fn classify(change_set: &[String]) -> Classification {
    if change_set.is_empty() {
        return Classification::Unresolved {
            code: ReasonCode::IncompleteDiffEvidence,
            paths: Vec::new(),
        };
    }
    let mut found = Vec::with_capacity(change_set.len());
    let mut unknown = Vec::new();
    for path in change_set {
        match surface_of(path) {
            Some(surface) => found.push((path, surface)),
            None => unknown.push(path.clone()),
        }
    }
    if !unknown.is_empty() {
        return Classification::Unresolved {
            code: ReasonCode::UnknownSurface,
            paths: unknown,
        };
    }
    if found
        .iter()
        .all(|(_, surface)| surface.kind == SurfaceKind::OrdinaryProse)
    {
        return Classification::Classified {
            profile: AssignmentProfile::DocsOnly,
            codes: vec![ReasonCode::OrdinaryProseOnly],
            floored: Vec::new(),
        };
    }
    let mut codes: Vec<ReasonCode> = Vec::new();
    let mut floored = Vec::new();
    for (path, surface) in found {
        for &code in surface.codes {
            if !codes.contains(&code) {
                codes.push(code);
            }
        }
        if let Some(floor) = surface.codes.iter().filter_map(|code| code.floor()).max() {
            floored.push((path.clone(), floor));
        }
    }
    let profile = codes
        .iter()
        .filter_map(|code| code.floor())
        .max()
        .unwrap_or(AssignmentProfile::Standard);
    Classification::Classified {
        profile,
        codes,
        floored,
    }
}

/// The surface kind of one path, and the reason codes that kind requires.
#[derive(Debug, Clone, Copy)]
struct Surface {
    kind: SurfaceKind,
    codes: &'static [ReasonCode],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SurfaceKind {
    OrdinaryProse,
    BehavioralMarkdown,
    ExecutableExample,
    Configuration,
    GeneratedCode,
    SourceCode,
    AuthorizationPolicy,
    SecuritySensitive,
    PolicyDefinition,
}

impl SurfaceKind {
    /// The kind's name in the CI script, which the fixtures and the corpus record.
    #[cfg(test)]
    fn name(self) -> &'static str {
        match self {
            Self::OrdinaryProse => "ordinary_prose",
            Self::BehavioralMarkdown => "behavioral_markdown",
            Self::ExecutableExample => "executable_example",
            Self::Configuration => "configuration",
            Self::GeneratedCode => "generated_code",
            Self::SourceCode => "source_code",
            Self::AuthorizationPolicy => "authorization_policy",
            Self::SecuritySensitive => "security_sensitive",
            Self::PolicyDefinition => "policy_definition",
        }
    }
}

/// The surface of one repository path, or `None` when no rule recognizes it. The first matching rule
/// decides, in the order `surfaceOf` applies them.
fn surface_of(path: &str) -> Option<Surface> {
    if is_non_portable(path) {
        None
    } else if is_policy_file(path) {
        Some(Surface {
            kind: SurfaceKind::PolicyDefinition,
            codes: &[ReasonCode::PolicySelfChange],
        })
    } else if is_generated(path) {
        Some(Surface {
            kind: SurfaceKind::GeneratedCode,
            codes: &[ReasonCode::GeneratedCodeSurface],
        })
    } else if is_supply_chain(path) {
        Some(Surface {
            kind: SurfaceKind::Configuration,
            codes: &[
                ReasonCode::ConfigurationSurface,
                ReasonCode::SupplyChainTrustChange,
            ],
        })
    } else if is_configuration(path) {
        Some(Surface {
            kind: SurfaceKind::Configuration,
            codes: &[ReasonCode::ConfigurationSurface],
        })
    } else if is_markdown(path) {
        Some(markdown_surface(path))
    } else if is_code(path) {
        Some(code_surface(path))
    } else {
        None
    }
}

/// Repository-relative with forward slashes: no drive letter, leading slash, backslash or `..`.
fn is_non_portable(path: &str) -> bool {
    let bytes = path.as_bytes();
    path.starts_with('/')
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
        || path.contains('\\')
        || path.split('/').any(|segment| segment == "..")
}

/// `^(docs/(fixtures/)?|scripts/ci/)(check-)?assignment-profile[^/]*$`: the policy document, its
/// fixtures and its checker.
fn is_policy_file(path: &str) -> bool {
    ["docs/fixtures/", "docs/", "scripts/ci/"]
        .iter()
        .filter_map(|prefix| path.strip_prefix(prefix))
        .any(|rest| {
            rest.strip_prefix("check-")
                .unwrap_or(rest)
                .strip_prefix("assignment-profile")
                .is_some_and(|tail| !tail.contains('/'))
        })
}

/// A `generated` token anywhere in the path, or anything under `docs/evidence/`.
fn is_generated(path: &str) -> bool {
    path.starts_with("docs/evidence/") || tokens(path).any(|token| token == "generated")
}

/// CI, cargo and sidecar paths, `deny.toml`, and dependency manifests and toolchain pins by name.
fn is_supply_chain(path: &str) -> bool {
    path.starts_with(".github/")
        || path.starts_with(".cargo/")
        || path.starts_with("apps/desktop/src-tauri/sidecars/")
        || path == "deny.toml"
        || matches!(
            basename(path),
            "Cargo.toml"
                | "Cargo.lock"
                | "package.json"
                | "package-lock.json"
                | "rust-toolchain"
                | "rust-toolchain.toml"
        )
}

fn is_configuration(path: &str) -> bool {
    path.starts_with("config/")
        || [".toml", ".yaml", ".yml", ".json"]
            .iter()
            .any(|extension| path.ends_with(*extension))
}

/// `docs/<name>.md` or a top-level `<name>.md`. The CI pattern's `.` under `docs/` excludes line
/// terminators, and its top-level name excludes `/`.
fn is_markdown(path: &str) -> bool {
    let Some(stem) = path.strip_suffix(".md") else {
        return false;
    };
    match stem.strip_prefix("docs/") {
        Some(name) => !name.is_empty() && !name.contains(['\n', '\r', '\u{2028}', '\u{2029}']),
        None => !stem.is_empty() && !stem.contains('/'),
    }
}

/// Source-code extensions, matched at the end of the path, case-sensitively.
const CODE_EXTENSIONS: [&str; 12] = [
    ".rs", ".ts", ".tsx", ".js", ".jsx", ".cjs", ".mjs", ".css", ".html", ".py", ".sh", ".ps1",
];

fn is_code(path: &str) -> bool {
    CODE_EXTENSIONS
        .iter()
        .any(|extension| path.ends_with(*extension))
}

/// Words that make a Markdown file behavioral when they appear in its file name.
const BEHAVIORAL_NAME_WORDS: [&str; 11] = [
    "agent",
    "claude",
    "polic",
    "prompt",
    "instruction",
    "contract",
    "skill",
    "release",
    "command",
    "runbook",
    "changelog",
];

fn markdown_surface(path: &str) -> Surface {
    let name = basename(path);
    if path.starts_with("docs/third-party/") {
        Surface {
            kind: SurfaceKind::BehavioralMarkdown,
            codes: &[ReasonCode::BehavioralMarkdownSurface],
        }
    } else if contains_any(name, &["example"]) {
        Surface {
            kind: SurfaceKind::ExecutableExample,
            codes: &[ReasonCode::ExecutableSurface],
        }
    } else if contains_any(name, &BEHAVIORAL_NAME_WORDS) {
        Surface {
            kind: SurfaceKind::BehavioralMarkdown,
            codes: &[ReasonCode::BehavioralMarkdownSurface],
        }
    } else {
        Surface {
            kind: SurfaceKind::OrdinaryProse,
            codes: &[],
        }
    }
}

/// Authorization words, matched as whole tokens of the full path, ignoring ASCII case.
const AUTHORIZATION_WORDS: [&str; 9] = [
    "auth",
    "authz",
    "authorization",
    "permission",
    "permissions",
    "rbac",
    "acl",
    "privilege",
    "privileges",
];

/// Security words, matched as whole tokens of the full path, ignoring ASCII case.
const SECURITY_WORDS: [&str; 14] = [
    "authn",
    "authentication",
    "oauth",
    "login",
    "secret",
    "secrets",
    "token",
    "tokens",
    "credential",
    "credentials",
    "crypto",
    "password",
    "passwords",
    "keychain",
];

fn code_surface(path: &str) -> Surface {
    if has_token_ci(path, &AUTHORIZATION_WORDS) {
        Surface {
            kind: SurfaceKind::AuthorizationPolicy,
            codes: &[ReasonCode::AuthorizationChange],
        }
    } else if has_token_ci(path, &SECURITY_WORDS) {
        Surface {
            kind: SurfaceKind::SecuritySensitive,
            codes: &[ReasonCode::SecuritySensitiveChange],
        }
    } else {
        Surface {
            kind: SurfaceKind::SourceCode,
            codes: &[ReasonCode::NonTrivialBehavior],
        }
    }
}

/// The words of a path: the runs between `/`, `.`, `_` and `-`. The CI pattern matches a word only
/// where one of those delimiters or the path's end bounds it, which is exactly a whole token.
fn tokens(path: &str) -> impl Iterator<Item = &str> {
    path.split(['/', '.', '_', '-'])
}

/// Whether one of `words` is a whole token of `path`, ignoring ASCII case.
fn has_token_ci(path: &str, words: &[&str]) -> bool {
    let lower = path.to_ascii_lowercase();
    let found = tokens(&lower).any(|token| words.contains(&token));
    found
}

/// Whether `name` contains one of `words` as a substring, ignoring ASCII case.
fn contains_any(name: &str, words: &[&str]) -> bool {
    let lower = name.to_ascii_lowercase();
    words.iter().any(|word| lower.contains(*word))
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use AssignmentProfile::{DocsOnly, HighRisk, Small, Standard};
    use EscalationStatus::{Classified as Raised, Unresolved as Blocked};
    use ReasonCode::*;

    /// The decision fixtures `scripts/ci/assignment-profile.test.mjs` reads: the contract both
    /// classifier copies must satisfy.
    const FIXTURES: &str = include_str!("../../../docs/fixtures/assignment-profile-cases-v1.json");

    /// The golden corpus `scripts/ci/assignment-profile.mjs` generated (its `source`): each path's
    /// surface and each change set's classification, as the script returns them. The script's own
    /// test checks the corpus against the script, so the two copies cannot drift unnoticed.
    const PARITY_CORPUS: &str =
        include_str!("../../../docs/fixtures/assignment-change-corpus-v1.json");

    /// The decision record of each accepted fixture.
    fn accepted_records() -> Vec<(String, serde_json::Value)> {
        let fixtures: serde_json::Value =
            serde_json::from_str(FIXTURES).expect("fixtures are JSON");
        fixtures["cases"]
            .as_array()
            .expect("cases is an array")
            .iter()
            .filter(|case| case["expected_schema_valid"] == true)
            .map(|case| {
                (
                    case["id"].as_str().expect("case id").to_owned(),
                    case["decision"].clone(),
                )
            })
            .collect()
    }

    /// The (path, kind) pairs a record names, expected and changed, as the CI test reads them.
    fn recorded_surfaces(record: &serde_json::Value) -> Vec<(String, String)> {
        record["expected_surfaces"]
            .as_array()
            .into_iter()
            .flatten()
            .chain(
                record["actual_change_coverage"]["changed_surfaces"]
                    .as_array()
                    .into_iter()
                    .flatten(),
            )
            .map(|surface| {
                (
                    surface["path"].as_str().expect("surface path").to_owned(),
                    surface["kind"].as_str().expect("surface kind").to_owned(),
                )
            })
            .collect()
    }

    /// The profile a change set classifies to, or `None` when it is unresolved.
    fn profile_of<S: AsRef<str>>(paths: &[S]) -> Option<AssignmentProfile> {
        let paths: Vec<String> = paths.iter().map(|path| path.as_ref().to_owned()).collect();
        match classify(&paths) {
            Classification::Classified { profile, .. } => Some(profile),
            Classification::Unresolved { .. } => None,
        }
    }

    /// A reason code's wire name, as the CI script and the fixtures spell it.
    fn wire_name(code: ReasonCode) -> String {
        serde_json::to_value(code)
            .expect("reason code serializes")
            .as_str()
            .expect("reason code is a string")
            .to_owned()
    }

    /// The JSON array of strings at `value`.
    fn strings(value: &serde_json::Value) -> Vec<String> {
        value
            .as_array()
            .expect("an array")
            .iter()
            .map(|item| item.as_str().expect("a string").to_owned())
            .collect()
    }

    #[test]
    fn the_parity_corpus_classifies_as_the_ci_script_does() {
        let corpus: serde_json::Value =
            serde_json::from_str(PARITY_CORPUS).expect("the corpus is JSON");
        for entry in corpus["paths"].as_array().expect("paths is an array") {
            let path = entry["path"].as_str().expect("path is a string");
            let surface = surface_of(path);
            assert_eq!(
                surface.as_ref().map(|surface| surface.kind.name()),
                entry["kind"].as_str(),
                "{path}"
            );
            let mut codes: Vec<String> = surface
                .iter()
                .flat_map(|surface| surface.codes.iter().map(|code| wire_name(*code)))
                .collect();
            codes.sort();
            assert_eq!(codes, strings(&entry["codes"]), "{path}");
        }
        for entry in corpus["sets"].as_array().expect("sets is an array") {
            let paths = strings(&entry["paths"]);
            let (status, profile, mut codes, unknown) = match classify(&paths) {
                Classification::Classified { profile, codes, .. } => (
                    "classified",
                    serde_json::to_value(profile).expect("profile serializes"),
                    codes.into_iter().map(wire_name).collect::<Vec<String>>(),
                    Vec::new(),
                ),
                Classification::Unresolved { code, paths } => (
                    "unresolved",
                    serde_json::Value::Null,
                    vec![wire_name(code)],
                    paths,
                ),
            };
            codes.sort();
            assert_eq!(status, entry["status"], "{paths:?}");
            assert_eq!(profile, entry["profile"], "{paths:?}");
            assert_eq!(codes, strings(&entry["codes"]), "{paths:?}");
            assert_eq!(unknown, strings(&entry["unknown"]), "{paths:?}");
        }
    }

    #[test]
    fn every_accepted_fixture_path_classifies_to_its_recorded_kind() {
        for (id, record) in accepted_records() {
            for (path, kind) in recorded_surfaces(&record) {
                let classified = surface_of(&path).map(|surface| surface.kind.name());
                assert_eq!(classified, Some(kind.as_str()), "{id}: {path}");
            }
        }
    }

    #[test]
    fn a_decided_fixture_is_docs_only_exactly_when_its_recorded_paths_are() {
        for (id, record) in accepted_records() {
            if record["decision"]["status"] == "unresolved" {
                continue;
            }
            let paths: Vec<String> = recorded_surfaces(&record)
                .into_iter()
                .map(|(path, _)| path)
                .collect();
            assert_eq!(
                profile_of(&paths) == Some(DocsOnly),
                record["decision"]["profile"] == "docs-only",
                "{id}"
            );
        }
    }

    #[test]
    fn mixed_change_sets_take_the_highest_floor_and_any_unknown_path_is_unresolved() {
        assert_eq!(
            profile_of(&["docs/cli.md", "crates/orchestrator-git/src/lib.rs"]),
            Some(Standard)
        );
        assert_eq!(
            profile_of(&["Cargo.lock", "crates/x/src/lib.rs"]),
            Some(HighRisk)
        );
        assert_eq!(profile_of(&["docs/cli.md", "assets/logo.png"]), None);
        assert_eq!(profile_of::<&str>(&[]), None);
    }

    #[test]
    fn prose_only_is_docs_only_and_any_other_surface_lifts_it_above_docs_only() {
        assert_eq!(
            profile_of(&["docs/cli.md", "README.md", "docs/Policy notes/überblick.md"]),
            Some(DocsOnly)
        );
        assert_eq!(profile_of(&["docs/release-ci.md"]), Some(Standard));
    }

    #[test]
    fn workflow_dependency_policy_and_authorization_changes_are_high_risk() {
        for path in [
            ".github/workflows/ci.yml",
            "apps/desktop/package-lock.json",
            "scripts/ci/assignment-profile.mjs",
            "src/auth.rs",
        ] {
            assert_eq!(profile_of(&[path]), Some(HighRisk), "{path}");
        }
    }

    type Row = (
        Option<AssignmentProfile>,
        &'static [&'static str],
        Option<AssignmentProfile>,
        Option<EscalationStatus>,
        &'static [ReasonCode],
        &'static [&'static str],
    );

    #[test]
    fn reassessment_raises_to_what_the_change_set_requires_and_never_lowers() {
        let table: &[Row] = &[
            // Prose stays docs-only; code under a docs-only task escalates to standard.
            (
                Some(DocsOnly),
                &["docs/cli.md", "README.md"],
                Some(DocsOnly),
                None,
                &[],
                &[],
            ),
            (
                Some(DocsOnly),
                &["docs/cli.md", "crates/orchestrator-git/src/lib.rs"],
                Some(Standard),
                Some(Raised),
                &[NonTrivialBehavior],
                &["crates/orchestrator-git/src/lib.rs"],
            ),
            (
                Some(DocsOnly),
                &["docs/release-ci.md"],
                Some(Standard),
                Some(Raised),
                &[BehavioralMarkdownSurface],
                &["docs/release-ci.md"],
            ),
            (
                Some(DocsOnly),
                &["docs/example.md"],
                Some(Standard),
                Some(Raised),
                &[ExecutableSurface],
                &["docs/example.md"],
            ),
            (
                Some(DocsOnly),
                &["config/runtime.toml"],
                Some(Standard),
                Some(Raised),
                &[ConfigurationSurface],
                &["config/runtime.toml"],
            ),
            (
                Some(DocsOnly),
                &["src/generated/api.rs"],
                Some(Standard),
                Some(Raised),
                &[GeneratedCodeSurface],
                &["src/generated/api.rs"],
            ),
            // An untracked code file counts like any other path of the change set.
            (
                Some(DocsOnly),
                &["docs/cli.md", "crates/new/src/untracked.rs"],
                Some(Standard),
                Some(Raised),
                &[NonTrivialBehavior],
                &["crates/new/src/untracked.rs"],
            ),
            // Supply-chain paths raise every approved profile below high-risk.
            (
                Some(DocsOnly),
                &["Cargo.lock", "crates/x/src/lib.rs"],
                Some(HighRisk),
                Some(Raised),
                &[
                    ConfigurationSurface,
                    SupplyChainTrustChange,
                    NonTrivialBehavior,
                ],
                &["Cargo.lock", "crates/x/src/lib.rs"],
            ),
            (
                Some(Standard),
                &["Cargo.lock", "crates/x/src/lib.rs"],
                Some(HighRisk),
                Some(Raised),
                &[SupplyChainTrustChange],
                &["Cargo.lock"],
            ),
            (
                Some(DocsOnly),
                &[".github/workflows/ci.yml"],
                Some(HighRisk),
                Some(Raised),
                &[ConfigurationSurface, SupplyChainTrustChange],
                &[".github/workflows/ci.yml"],
            ),
            (
                Some(DocsOnly),
                &["apps/desktop/package-lock.json"],
                Some(HighRisk),
                Some(Raised),
                &[ConfigurationSurface, SupplyChainTrustChange],
                &["apps/desktop/package-lock.json"],
            ),
            // A small task that touches an authorization or security path becomes high-risk.
            (
                Some(Small),
                &["src/auth.rs"],
                Some(HighRisk),
                Some(Raised),
                &[AuthorizationChange],
                &["src/auth.rs"],
            ),
            (
                Some(Small),
                &["src/security/tokens.rs"],
                Some(HighRisk),
                Some(Raised),
                &[SecuritySensitiveChange],
                &["src/security/tokens.rs"],
            ),
            (
                Some(Small),
                &["src/lib.rs", "src/auth.rs"],
                Some(HighRisk),
                Some(Raised),
                &[NonTrivialBehavior, AuthorizationChange],
                &["src/lib.rs", "src/auth.rs"],
            ),
            (
                Some(Small),
                &["src/lib.rs"],
                Some(Standard),
                Some(Raised),
                &[NonTrivialBehavior],
                &["src/lib.rs"],
            ),
            (
                Some(DocsOnly),
                &["scripts/ci/assignment-profile.mjs"],
                Some(HighRisk),
                Some(Raised),
                &[PolicySelfChange],
                &["scripts/ci/assignment-profile.mjs"],
            ),
            (
                Some(DocsOnly),
                &["docs/assignment-profile-policy-v1.md"],
                Some(HighRisk),
                Some(Raised),
                &[PolicySelfChange],
                &["docs/assignment-profile-policy-v1.md"],
            ),
            // An approved profile is never lowered, whatever the candidate contains.
            (
                Some(Standard),
                &["crates/x/src/lib.rs"],
                Some(Standard),
                None,
                &[],
                &[],
            ),
            (
                Some(Standard),
                &["docs/cli.md"],
                Some(Standard),
                None,
                &[],
                &[],
            ),
            (
                Some(HighRisk),
                &["docs/cli.md"],
                Some(HighRisk),
                None,
                &[],
                &[],
            ),
            (
                Some(HighRisk),
                &["crates/x/src/lib.rs"],
                Some(HighRisk),
                None,
                &[],
                &[],
            ),
            // A path no rule recognizes, a path that escapes the repository, and an empty change
            // set run every check, and the record keeps the unresolved status.
            (
                Some(DocsOnly),
                &["Makefile"],
                Some(HighRisk),
                Some(Blocked),
                &[UnknownSurface],
                &["Makefile"],
            ),
            (
                Some(DocsOnly),
                &["docs/a.md", "../escape.md"],
                Some(HighRisk),
                Some(Blocked),
                &[UnknownSurface],
                &["../escape.md"],
            ),
            (
                Some(DocsOnly),
                &["docs\\a.md"],
                Some(HighRisk),
                Some(Blocked),
                &[UnknownSurface],
                &["docs\\a.md"],
            ),
            (
                Some(DocsOnly),
                &["assets/logo.png"],
                Some(HighRisk),
                Some(Blocked),
                &[UnknownSurface],
                &["assets/logo.png"],
            ),
            (
                Some(Standard),
                &[],
                Some(HighRisk),
                Some(Blocked),
                &[IncompleteDiffEvidence],
                &[],
            ),
            (
                Some(HighRisk),
                &["Makefile"],
                Some(HighRisk),
                Some(Blocked),
                &[UnknownSurface],
                &["Makefile"],
            ),
            // With no recorded profile, the floor is provisional standard.
            (None, &["docs/cli.md"], None, None, &[], &[]),
            (None, &["crates/x/src/lib.rs"], None, None, &[], &[]),
            (
                None,
                &["src/auth.rs"],
                Some(HighRisk),
                Some(Raised),
                &[AuthorizationChange],
                &["src/auth.rs"],
            ),
        ];
        for &(approved, changed, effective, status, codes, paths) in table {
            let changed: Vec<String> = changed.iter().map(|path| (*path).to_owned()).collect();
            let reassessment = reassess(approved, &changed);
            let escalation = reassessment.escalation.as_ref();
            assert_eq!(
                (
                    reassessment.effective,
                    escalation.map(|escalation| escalation.status),
                    escalation
                        .map(|escalation| escalation.reason_codes.clone())
                        .unwrap_or_default(),
                    escalation
                        .map(|escalation| escalation.paths.clone())
                        .unwrap_or_default(),
                ),
                (
                    effective,
                    status,
                    codes.to_vec(),
                    paths
                        .iter()
                        .map(|path| (*path).to_owned())
                        .collect::<Vec<_>>(),
                ),
                "approved {approved:?} with {changed:?}"
            );
        }
    }

    #[test]
    fn an_escalation_records_the_profile_it_raised_from_and_to() {
        let raised = reassess(Some(Small), &["src/auth.rs".to_owned()])
            .escalation
            .expect("raised");
        assert_eq!((raised.from, raised.to), (Some(Small), HighRisk));
        let unrecorded = reassess(None, &["src/auth.rs".to_owned()])
            .escalation
            .expect("raised");
        assert_eq!(unrecorded.from, None);
    }

    #[test]
    fn escalated_paths_are_capped_and_counted_in_full() {
        let changed: Vec<String> = (0..25).map(|index| format!("src/file{index}.rs")).collect();
        let escalation = reassess(Some(DocsOnly), &changed)
            .escalation
            .expect("raised");
        assert_eq!(escalation.paths.len(), MAX_ESCALATION_PATHS);
        assert_eq!(escalation.paths_total, 25);
        assert_eq!(escalation.paths[0], "src/file0.rs");
    }

    #[test]
    fn an_escalation_serializes_with_the_names_review_reads() {
        let escalation = reassess(Some(DocsOnly), &["crates/x/src/lib.rs".to_owned()])
            .escalation
            .expect("raised");
        assert_eq!(
            serde_json::to_value(&escalation).expect("serializes"),
            serde_json::json!({
                "status": "classified",
                "from": "docs-only",
                "to": "standard",
                "reason_codes": ["NONTRIVIAL_BEHAVIOR"],
                "paths": ["crates/x/src/lib.rs"],
                "paths_total": 1,
            })
        );
    }
}
