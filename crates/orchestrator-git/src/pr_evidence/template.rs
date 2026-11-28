//! Template text that the evidence body writes. Each label and checklist item is
//! copied verbatim from the organization's pull request template. The golden test
//! in `tests/pr_evidence.rs` checks every generated checkbox line against the
//! vendored snapshot in `tests/fixtures/org_pr_template.md`.

/// One Type of Change checkbox. Each variant is one label from the template.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeType {
    Feat,
    Fix,
    Update,
    Docs,
    Style,
    Refactor,
    Perf,
    Test,
    Build,
    Ci,
    Chore,
    Upgrade,
    Revert,
}

impl ChangeType {
    /// Every checkbox, in template order.
    pub const ALL: [Self; 13] = [
        Self::Feat,
        Self::Fix,
        Self::Update,
        Self::Docs,
        Self::Style,
        Self::Refactor,
        Self::Perf,
        Self::Test,
        Self::Build,
        Self::Ci,
        Self::Chore,
        Self::Upgrade,
        Self::Revert,
    ];

    /// The checkbox label, verbatim from the template.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Feat => "`feat` - new feature or capability",
            Self::Fix => "`fix` - bug fix",
            Self::Update => "`update` - enhancement to existing behavior",
            Self::Docs => "`docs` - documentation only",
            Self::Style => "`style` - formatting, no logic change",
            Self::Refactor => "`refactor` - restructuring, no behavior change",
            Self::Perf => "`perf` - performance improvement",
            Self::Test => "`test` - test changes only",
            Self::Build => "`build` - build system, CI, tooling",
            Self::Ci => "`ci` - CI pipeline changes only",
            Self::Chore => "`chore` - housekeeping, no functional change",
            Self::Upgrade => "`upgrade` - dependency version bump",
            Self::Revert => "`revert` - reverts a prior commit",
        }
    }
}

/// The checklist groups in template order: each subheading with its items.
pub(super) const CHECKLIST: &[(&str, &[&str])] = &[
    (
        "### Required for all PRs:",
        &[
            "Self-review completed - diff read and verified against intent",
            "Changed files are consistent with the stated plan - unintended file changes flagged in Reviewer Focus",
            "PR title follows Conventional Commits format: `type(scope): Description` or `type!: Description` (enforced by PR Validate CI check); Jira work items require a Jira key in the title (e.g., `type(scope): PROJ-123 - Description`)",
            "Work-item block filled in (provider, id, url) - or exemption declared with reason and `pr-review/work-item-exempt` label applied",
            "No secrets, credentials, PHI, or PII included in code, comments, or logs",
            "Testing section completed: verification steps, CI gate, or explanation of why none apply",
        ],
    ),
    (
        "### If applicable:",
        &[
            "Security scan: no new findings introduced",
            "Documentation updated",
            "Breaking change migration path documented in Breaking Changes section",
            "Rollback or escalation path documented in Reviewer Focus (required for breaking changes and high-risk deploys)",
            "Dependent PRs merged or linked (list URLs in Reviewer Focus)",
        ],
    ),
    (
        "### AI Agent PRs:",
        &[
            "Workflow Runs section completed with every AI-agent run linked, or marked `N/A`",
            "Key Decisions section completed with AI decisions and tradeoffs, or marked `N/A`",
        ],
    ),
    (
        "### UI Checks (if applicable):",
        &[
            "Accessibility tested",
            "Cross-browser tested",
            "Mobile responsiveness tested",
            "Visual regression tested",
            "Skyway Design System usage: design tokens used when available",
            "Skyway Design System usage: web components used when available",
            "UI meets Mayo brand standards",
        ],
    ),
];
