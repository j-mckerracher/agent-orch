//! Time-bound CLI permissions for guarded external/credentialed CLIs.
//!
//! Normal dev tools run freely at Auto; named external/credentialed CLIs require one-time
//! user approval with a time-bound (or forever) grant scoped to the machine or a project.
//! Pure domain types and rules — no I/O, no clock reads (`now_ms` is always passed in).

use serde::{Deserialize, Serialize};

/// External/credentialed CLIs guarded by default until the user grants time-bound permission.
pub const GUARDED_CLIS: &[&str] = &["gh", "az", "gcloud", "aws", "kubectl", "terraform"];

/// Role for explicit CLI access projection (firstmate cutover step 7).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CliRole {
    Global,
    WorkstreamCoordinator,
    Worker,
    Reviewer,
}

impl CliRole {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::WorkstreamCoordinator => "workstream_coordinator",
            Self::Worker => "worker",
            Self::Reviewer => "reviewer",
        }
    }

    /// Roles that never receive direct external/credentialed CLI grants unless explicitly
    /// elevated: reviewers are always read-only verification agents and never run guarded CLIs.
    pub const fn denies_all_guarded_clis(self) -> bool {
        matches!(self, Self::Reviewer)
    }
}

/// Maximum length in characters for a project code (`p-xxxxxxxx`).
pub const MAX_PROJECT_CODE_CHARS: usize = 128;

const HOUR_MS: u64 = 3_600_000;
const DAY_MS: u64 = 86_400_000;

/// Allowed grant lifetimes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CliDuration {
    #[serde(rename = "1h")]
    OneHour,
    #[serde(rename = "1d")]
    OneDay,
    #[serde(rename = "30d")]
    ThirtyDays,
    #[serde(rename = "6m")]
    SixMonths,
    #[serde(rename = "1y")]
    OneYear,
    #[serde(rename = "forever")]
    Forever,
}

impl CliDuration {
    pub const ALL: [Self; 6] = [
        Self::OneHour,
        Self::OneDay,
        Self::ThirtyDays,
        Self::SixMonths,
        Self::OneYear,
        Self::Forever,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OneHour => "1h",
            Self::OneDay => "1d",
            Self::ThirtyDays => "30d",
            Self::SixMonths => "6m",
            Self::OneYear => "1y",
            Self::Forever => "forever",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "1h" => Some(Self::OneHour),
            "1d" => Some(Self::OneDay),
            "30d" => Some(Self::ThirtyDays),
            "6m" => Some(Self::SixMonths),
            "1y" => Some(Self::OneYear),
            "forever" => Some(Self::Forever),
            _ => None,
        }
    }

    pub const fn duration_ms(self) -> Option<u64> {
        match self {
            Self::OneHour => Some(HOUR_MS),
            Self::OneDay => Some(DAY_MS),
            Self::ThirtyDays => Some(30 * DAY_MS),
            Self::SixMonths => Some(180 * DAY_MS),
            Self::OneYear => Some(365 * DAY_MS),
            Self::Forever => None,
        }
    }

    pub fn expires_at_ms(self, created_at_ms: u64) -> Option<u64> {
        self.duration_ms()
            .map(|duration| created_at_ms.saturating_add(duration))
    }
}

/// Where a CLI grant applies: the entire machine or one project (`p-xxxxxxxx`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CliGrantScope {
    Machine,
    Project { id: String },
}

impl CliGrantScope {
    pub const fn kind_str(&self) -> &'static str {
        match self {
            Self::Machine => "machine",
            Self::Project { .. } => "project",
        }
    }

    pub fn project_code(&self) -> Option<&str> {
        match self {
            Self::Machine => None,
            Self::Project { id } => Some(id.as_str()),
        }
    }

    pub fn from_parts(kind: &str, project_code: Option<&str>) -> Option<Self> {
        match (kind, project_code) {
            ("machine", None) => Some(Self::Machine),
            ("project", Some(id)) if !id.is_empty() => Some(Self::Project { id: id.to_owned() }),
            _ => None,
        }
    }
}

/// Computed grant status for a given `now_ms`. Never stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CliGrantStatus {
    Active,
    Expired,
    Revoked,
}

impl CliGrantStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Expired => "expired",
            Self::Revoked => "revoked",
        }
    }
}

/// A persisted CLI permission grant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliGrant {
    pub id: String,
    pub cli: String,
    pub scope: CliGrantScope,
    pub duration: CliDuration,
    pub created_at_ms: u64,
    pub expires_at_ms: Option<u64>,
    pub revoked_at_ms: Option<u64>,
}

impl CliGrant {
    /// Revoked takes precedence over expired. `now_ms == expires_at_ms` is expired.
    pub fn status(&self, now_ms: u64) -> CliGrantStatus {
        if self.revoked_at_ms.is_some() {
            return CliGrantStatus::Revoked;
        }
        if self
            .expires_at_ms
            .is_some_and(|expires_at| now_ms >= expires_at)
        {
            return CliGrantStatus::Expired;
        }
        CliGrantStatus::Active
    }

    /// True if this grant is active at `now_ms`, matches `cli`, and covers `project_code`.
    pub fn covers(&self, cli: &str, project_code: Option<&str>, now_ms: u64) -> bool {
        if self.status(now_ms) != CliGrantStatus::Active || self.cli != cli {
            return false;
        }
        match &self.scope {
            CliGrantScope::Machine => true,
            CliGrantScope::Project { id } => project_code.is_some_and(|code| code == id),
        }
    }
}

/// Why [`CliGrantTerms::validate_terms`] refused a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CliGrantRefusal {
    InvalidCli,
    InvalidScope,
}

impl CliGrantRefusal {
    pub const fn code(&self) -> &'static str {
        match self {
            Self::InvalidCli => "invalid_cli",
            Self::InvalidScope => "invalid_scope",
        }
    }
}

/// User-supplied terms for creating a CLI grant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliGrantTerms {
    pub cli: String,
    pub scope: CliGrantScope,
    pub duration: CliDuration,
}

impl CliGrantTerms {
    pub fn validate_terms(&self) -> Result<(), CliGrantRefusal> {
        if self.cli.is_empty()
            || self.cli.len() > 64
            || !self
                .cli
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(CliGrantRefusal::InvalidCli);
        }
        if let CliGrantScope::Project { id } = &self.scope {
            let len = id.chars().count();
            if len == 0 || len > MAX_PROJECT_CODE_CHARS || id.chars().any(char::is_control) {
                return Err(CliGrantRefusal::InvalidScope);
            }
        }
        Ok(())
    }

    pub fn expires_at_ms(&self, created_at_ms: u64) -> Option<u64> {
        self.duration.expires_at_ms(created_at_ms)
    }
}

/// CLIs one launch context must not run (guarded, not granted) and may run (granted).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliGuardProjection {
    pub denied_clis: Vec<String>,
    pub allowed_clis: Vec<String>,
}

/// Guarded CLI policy; defaults to [`GUARDED_CLIS`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CliGuardPolicy {
    guarded: Vec<String>,
}

impl Default for CliGuardPolicy {
    fn default() -> Self {
        Self {
            guarded: GUARDED_CLIS.iter().map(|&s| s.to_owned()).collect(),
        }
    }
}

impl CliGuardPolicy {
    pub fn new(guarded: Vec<String>) -> Self {
        Self { guarded }
    }

    pub fn guarded_clis(&self) -> &[String] {
        &self.guarded
    }

    pub fn project(
        &self,
        grants: &[CliGrant],
        project_code: Option<&str>,
        now_ms: u64,
    ) -> CliGuardProjection {
        let mut denied_clis = Vec::new();
        for cli in &self.guarded {
            if !grants
                .iter()
                .any(|grant| grant.covers(cli, project_code, now_ms))
            {
                denied_clis.push(cli.clone());
            }
        }
        let mut allowed_clis: Vec<String> = Vec::new();
        for grant in grants {
            let granted = grant.covers(&grant.cli, project_code, now_ms);
            if granted && !allowed_clis.contains(&grant.cli) {
                allowed_clis.push(grant.cli.clone());
            }
        }
        CliGuardProjection {
            denied_clis,
            allowed_clis,
        }
    }

    /// Projects explicit CLI access for a specific role (firstmate cutover step 7).
    /// - `Reviewer` always denies all guarded CLIs regardless of machine/project grants.
    /// - `Global`, `WorkstreamCoordinator` and `Worker` only receive
    ///   guarded CLIs explicitly covered by an active, unrevoked grant in their scope.
    pub fn project_for_role(
        &self,
        role: CliRole,
        grants: &[CliGrant],
        project_code: Option<&str>,
        now_ms: u64,
    ) -> CliGuardProjection {
        if role.denies_all_guarded_clis() {
            return CliGuardProjection {
                denied_clis: self.guarded.clone(),
                allowed_clis: Vec::new(),
            };
        }
        let scoped_code = match role {
            CliRole::Global | CliRole::WorkstreamCoordinator => None,
            CliRole::Worker => project_code,
            CliRole::Reviewer => None,
        };
        self.project(grants, scoped_code, now_ms)
    }
}

/// Extracts the leading executable basename after stripping `KEY=value` assignments,
/// `env`/`sudo` wrappers (and their leading flags), and path prefixes.
fn extract_executable(command: &str) -> Option<&str> {
    let mut tokens = command.split_whitespace().peekable();
    while let Some(&raw) = tokens.peek() {
        let token = strip_quotes(raw);
        if is_env_assignment(token) {
            tokens.next();
            continue;
        }
        let base = basename(token);
        if base == "env" || base == "sudo" {
            tokens.next();
            while let Some(&flag_raw) = tokens.peek() {
                let flag = strip_quotes(flag_raw);
                if flag == "--" {
                    tokens.next();
                    break;
                }
                if flag.starts_with('-') {
                    tokens.next();
                    // Skip the argument of common value-taking flags like `env -u VAR` or `sudo -u user`.
                    if matches!(flag, "-u" | "-C" | "-S" | "-g" | "-h" | "-p") {
                        tokens.next();
                    }
                    continue;
                }
                if base == "env" && is_env_assignment(flag) {
                    tokens.next();
                    continue;
                }
                break;
            }
            continue;
        }
        let exe = strip_exe_suffix(base);
        return (!exe.is_empty()).then_some(exe);
    }
    None
}

fn strip_quotes(token: &str) -> &str {
    if token.len() >= 2
        && ((token.starts_with('"') && token.ends_with('"'))
            || (token.starts_with('\'') && token.ends_with('\'')))
    {
        &token[1..token.len() - 1]
    } else {
        token
    }
}

fn is_env_assignment(token: &str) -> bool {
    let Some((key, _)) = token.split_once('=') else {
        return false;
    };
    let mut bytes = key.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn basename(token: &str) -> &str {
    token.rsplit(['/', '\\']).next().unwrap_or(token)
}

fn strip_exe_suffix(name: &str) -> &str {
    name.strip_suffix(".exe")
        .or_else(|| name.strip_suffix(".EXE"))
        .unwrap_or(name)
}

/// Returns the guarded CLI name if `command` invokes one of [`GUARDED_CLIS`].
pub fn extract_guarded_cli(command: &str) -> Option<&'static str> {
    let exe = extract_executable(command)?;
    GUARDED_CLIS.iter().copied().find(|&cli| cli == exe)
}

/// Returns the blocked CLI name if `command` invokes any executable listed in `denied_clis`.
pub fn detect_blocked_cli(command: &str, denied_clis: &[String]) -> Option<String> {
    let exe = extract_executable(command)?;
    denied_clis
        .iter()
        .find(|denied| denied.as_str() == exe)
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grant(
        cli: &str,
        scope: CliGrantScope,
        duration: CliDuration,
        created_at_ms: u64,
        revoked_at_ms: Option<u64>,
    ) -> CliGrant {
        CliGrant {
            id: "g-1".into(),
            cli: cli.into(),
            scope,
            duration,
            created_at_ms,
            expires_at_ms: duration.expires_at_ms(created_at_ms),
            revoked_at_ms,
        }
    }

    #[test]
    fn cli_role_as_str_names_the_worker_and_the_workstream_coordinator() {
        assert_eq!(CliRole::Worker.as_str(), "worker");
        assert_eq!(
            CliRole::WorkstreamCoordinator.as_str(),
            "workstream_coordinator"
        );
    }

    #[test]
    fn duration_math_and_serde_round_trip() {
        assert_eq!(CliDuration::OneHour.duration_ms(), Some(3_600_000));
        assert_eq!(CliDuration::OneDay.duration_ms(), Some(86_400_000));
        assert_eq!(CliDuration::ThirtyDays.duration_ms(), Some(30 * 86_400_000));
        assert_eq!(CliDuration::SixMonths.duration_ms(), Some(180 * 86_400_000));
        assert_eq!(CliDuration::OneYear.duration_ms(), Some(365 * 86_400_000));
        assert_eq!(CliDuration::Forever.duration_ms(), None);

        assert_eq!(CliDuration::OneHour.expires_at_ms(1_000), Some(3_601_000));
        assert_eq!(CliDuration::Forever.expires_at_ms(1_000), None);

        for duration in CliDuration::ALL {
            assert_eq!(CliDuration::parse(duration.as_str()), Some(duration));
            let json = serde_json::to_string(&duration).unwrap();
            assert_eq!(json, format!("\"{}\"", duration.as_str()));
            let parsed: CliDuration = serde_json::from_str(&json).unwrap();
            assert_eq!(parsed, duration);
        }
        assert_eq!(CliDuration::parse("2h"), None);
    }

    #[test]
    fn status_boundaries_and_revoked_precedence() {
        let timed = grant(
            "gh",
            CliGrantScope::Machine,
            CliDuration::OneHour,
            1_000,
            None,
        );
        let exp = 1_000 + 3_600_000;
        assert_eq!(timed.status(exp - 1), CliGrantStatus::Active);
        assert_eq!(timed.status(exp), CliGrantStatus::Expired);
        assert_eq!(timed.status(exp + 1), CliGrantStatus::Expired);

        let revoked_and_expired = grant(
            "gh",
            CliGrantScope::Machine,
            CliDuration::OneHour,
            1_000,
            Some(2_000),
        );
        assert_eq!(
            revoked_and_expired.status(exp + 10_000),
            CliGrantStatus::Revoked
        );

        let forever = grant(
            "gh",
            CliGrantScope::Machine,
            CliDuration::Forever,
            1_000,
            None,
        );
        assert_eq!(forever.status(u64::MAX), CliGrantStatus::Active);
    }

    #[test]
    fn covers_machine_vs_project_scope() {
        let machine = grant("gh", CliGrantScope::Machine, CliDuration::OneDay, 100, None);
        assert!(machine.covers("gh", None, 200));
        assert!(machine.covers("gh", Some("p-11111111"), 200));
        assert!(!machine.covers("az", Some("p-11111111"), 200));

        let project = grant(
            "kubectl",
            CliGrantScope::Project {
                id: "p-11111111".into(),
            },
            CliDuration::OneDay,
            100,
            None,
        );
        assert!(project.covers("kubectl", Some("p-11111111"), 200));
        assert!(!project.covers("kubectl", Some("p-22222222"), 200));
        assert!(!project.covers("kubectl", None, 200));
    }

    #[test]
    fn policy_projection_partitions_allowed_and_denied() {
        let policy = CliGuardPolicy::default();
        let grants = vec![
            grant(
                "gh",
                CliGrantScope::Machine,
                CliDuration::OneHour,
                1_000,
                None,
            ),
            grant(
                "aws",
                CliGrantScope::Project {
                    id: "p-aaaaaaaa".into(),
                },
                CliDuration::Forever,
                1_000,
                None,
            ),
            grant(
                "az",
                CliGrantScope::Machine,
                CliDuration::OneHour,
                1_000,
                Some(1_500),
            ),
            grant(
                "docker",
                CliGrantScope::Machine,
                CliDuration::OneHour,
                1_000,
                None,
            ),
        ];

        let proj = policy.project(&grants, Some("p-aaaaaaaa"), 2_000);
        assert_eq!(proj.allowed_clis, vec!["gh", "aws", "docker"]);
        assert_eq!(
            proj.denied_clis,
            vec!["az", "gcloud", "kubectl", "terraform"]
        );

        let other = policy.project(&grants, Some("p-bbbbbbbb"), 2_000);
        assert_eq!(other.allowed_clis, vec!["gh", "docker"]);
        assert_eq!(
            other.denied_clis,
            vec!["az", "gcloud", "aws", "kubectl", "terraform"]
        );
    }

    #[test]
    fn validate_terms_accepts_valid_and_refuses_invalid() {
        let ok = CliGrantTerms {
            cli: "gh".into(),
            scope: CliGrantScope::Project {
                id: "p-12345678".into(),
            },
            duration: CliDuration::ThirtyDays,
        };
        assert_eq!(ok.validate_terms(), Ok(()));

        let invalid_cli = CliGrantTerms {
            cli: "gh pr".into(),
            scope: CliGrantScope::Machine,
            duration: CliDuration::OneHour,
        };
        assert_eq!(
            invalid_cli.validate_terms(),
            Err(CliGrantRefusal::InvalidCli)
        );
        assert_eq!(CliGrantRefusal::InvalidCli.code(), "invalid_cli");

        let any_cli = CliGrantTerms {
            cli: "cargo".into(),
            scope: CliGrantScope::Machine,
            duration: CliDuration::OneHour,
        };
        assert_eq!(any_cli.validate_terms(), Ok(()));

        let invalid_scope = CliGrantTerms {
            cli: "gh".into(),
            scope: CliGrantScope::Project { id: String::new() },
            duration: CliDuration::OneHour,
        };
        assert_eq!(
            invalid_scope.validate_terms(),
            Err(CliGrantRefusal::InvalidScope)
        );
        assert_eq!(CliGrantRefusal::InvalidScope.code(), "invalid_scope");
    }

    #[test]
    fn extract_guarded_cli_and_detect_blocked_cli() {
        assert_eq!(extract_guarded_cli("gh pr view"), Some("gh"));
        assert_eq!(extract_guarded_cli("GH_TOKEN=x gh api"), Some("gh"));
        assert_eq!(
            extract_guarded_cli("/opt/homebrew/bin/gh auth status"),
            Some("gh")
        );
        assert_eq!(
            extract_guarded_cli("env FOO=1 sudo -n /usr/local/bin/kubectl get pods"),
            Some("kubectl")
        );
        assert_eq!(extract_guarded_cli("cargo test"), None);
        assert_eq!(extract_guarded_cli("gh-helper status"), None);
        assert_eq!(extract_guarded_cli("   "), None);

        let denied = vec!["gh".to_owned(), "terraform".to_owned()];
        assert_eq!(
            detect_blocked_cli("GH_TOKEN=x /usr/bin/gh pr create", &denied),
            Some("gh".to_owned())
        );
        assert_eq!(detect_blocked_cli("aws s3 ls", &denied), None);
    }
}
