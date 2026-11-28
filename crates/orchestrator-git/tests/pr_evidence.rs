//! Behavior of the PR evidence body builder: the organization template golden
//! check, refusal of URLs and credentials, escaping, budgets, and determinism.

use std::num::NonZeroU32;

use orchestrator_git::pr_evidence::{
    build_evidence_body, ChangeType, CommitSha, Evidence, EvidenceError, ImportStatus, JiraKey,
    RepoSlug, RunId, TestProvenance, VerificationOutcome, MAX_COMMAND_NAME_BYTES,
    MAX_PR_BODY_BYTES,
};
use orchestrator_git::verification::CommandStatus;

/// Snapshot of `mc-innersource/.github` `PULL_REQUEST_TEMPLATE.md`, fetched 2026-11-28.
const TEMPLATE: &str = include_str!("fixtures/org_pr_template.md");
const BASE: &str = "0123456789abcdef0123456789abcdef01234567";
const CANDIDATE: &str = "89abcdef0123456789abcdef0123456789abcdef";
const RUN: &str = "run_0123456789abcdef0123456789abcdef";

fn evidence(outcomes: Vec<VerificationOutcome>) -> Evidence {
    Evidence {
        jira: JiraKey::parse("DPES-880").unwrap(),
        run: RunId::parse(RUN).unwrap(),
        attempt: NonZeroU32::new(2).unwrap(),
        base: CommitSha::parse(BASE).unwrap(),
        candidate: CommitSha::parse(CANDIDATE).unwrap(),
        repo: RepoSlug::parse("mc-innersource", "motif-mcao").unwrap(),
        change_type: ChangeType::Feat,
        import_status: ImportStatus::Verified,
        tests: TestProvenance::SelfReportedByCloudRun,
        outcomes,
        ci_run_ids: Vec::new(),
    }
}

fn outcome(name: &str, exit_status: Option<i32>, duration_ms: u64) -> VerificationOutcome {
    VerificationOutcome {
        name: name.to_owned(),
        status: if exit_status == Some(0) {
            CommandStatus::Passed
        } else {
            CommandStatus::Failed
        },
        exit_status,
        duration_ms,
    }
}

fn build(input: Evidence) -> Result<String, EvidenceError> {
    build_evidence_body(&input)
}

/// Heading lines, in order, as a Markdown reader sees them.
fn headings(text: &str) -> Vec<&str> {
    text.lines()
        .filter(|line| line.starts_with("## ") || line.starts_with("### "))
        .collect()
}

#[test]
fn headings_match_the_vendored_org_template() {
    let body = build(evidence(vec![outcome(
        "cargo test -p orchestrator-git",
        Some(0),
        1200,
    )]))
    .unwrap();

    assert_eq!(headings(&body), headings(TEMPLATE));
}

#[test]
fn every_checkbox_line_is_verbatim_from_the_template() {
    let body = build(evidence(Vec::new())).unwrap();
    let template_lines: Vec<&str> = TEMPLATE.lines().collect();

    let boxes: Vec<&str> = body
        .lines()
        .filter(|line| line.starts_with("- ["))
        .collect();
    assert_eq!(boxes.len(), 13 + 6 + 5 + 2 + 7);
    for line in boxes {
        let unchecked = line.replacen("- [x]", "- [ ]", 1);
        assert!(
            template_lines.contains(&unchecked.as_str()),
            "not verbatim in the template: {line}"
        );
    }
    assert_eq!(body.matches("- [x] ").count(), 1);
    assert!(body.contains("- [x] `feat` - new feature or capability"));
}

#[test]
fn work_item_block_has_the_shape_pr_validate_reads() {
    let body = build(evidence(Vec::new())).unwrap();
    let block = "<!-- ai-pr-review:work-items:start -->\n```yaml\nschema_version: \"1.0\"\n\nprimary:\n  provider: jira\n  id: DPES-880\n  url: https://mccdh.atlassian.net/browse/DPES-880\n```\n<!-- ai-pr-review:work-items:end -->";

    assert!(body.contains(block));
}

#[test]
fn output_contains_no_url_with_a_query_and_no_signature() {
    let body = build(evidence(vec![outcome(
        "cargo test -p orchestrator-git",
        Some(0),
        1,
    )]))
    .unwrap();

    for token in body.split_whitespace().filter(|t| t.contains("https://")) {
        assert!(
            !token.contains('?') && !token.contains('&'),
            "query in {token}"
        );
    }
    assert!(!body.to_ascii_lowercase().contains("signature"));
}

#[test]
fn a_signed_url_in_a_command_name_refuses_the_body() {
    let err = build(evidence(vec![outcome(
        "curl https://storage.example/o?X-Goog-Signature=abc",
        Some(0),
        1,
    )]))
    .unwrap_err();

    assert_eq!(
        err,
        EvidenceError::UrlLike {
            field: "verification[0].name".to_owned()
        }
    );
}

#[test]
fn a_schemeless_or_protocol_relative_signed_url_refuses_the_body() {
    for name in [
        "curl account.blob.core.windows.net/c/o?sv=2024&sig=abc",
        "curl //storage.example/o",
    ] {
        let err = build(evidence(vec![outcome(name, Some(0), 1)])).unwrap_err();
        assert_eq!(
            err,
            EvidenceError::UrlLike {
                field: "verification[0].name".to_owned()
            },
            "{name}"
        );
    }
}

#[test]
fn relative_paths_and_dashed_flags_are_not_taken_for_urls() {
    let name = "./target/debug/deps/pr_evidence --test-threads=1 crates/orchestrator-git/tests/pr_evidence.rs";

    assert!(build(evidence(vec![outcome(name, Some(0), 1)])).is_ok());
}

#[test]
fn sensitive_options_assignments_and_provider_keys_are_refused() {
    let names = [
        "cargo run -- --password example-value",
        "cargo run -- --api-key=example-value",
        "AWS_SECRET_ACCESS_KEY=example-value cargo test",
        "cargo test sig=example-value",
        concat!("sk", "-ant-", "example"),
    ];
    for name in names {
        let err = build(evidence(vec![outcome(name, Some(0), 1)])).unwrap_err();
        assert_eq!(
            err,
            EvidenceError::CredentialLike {
                field: "verification[0].name".to_owned()
            },
            "{name}"
        );
    }
}

#[test]
fn ordinary_option_names_are_not_taken_for_secrets() {
    let name = "cargo test -- --test-threads 1 --exact password_reset_flow --max-tokens 4";

    assert!(build(evidence(vec![outcome(name, Some(0), 1)])).is_ok());
}

#[test]
fn a_credential_shaped_value_is_refused_and_never_reaches_the_error() {
    // Split so the source holds no contiguous token-shaped literal for secret scanners.
    let token = concat!("ghp", "_", "0123456789abcdefghijklmnopqrstuvwxyz");
    let input = evidence(vec![
        outcome("cargo test", Some(0), 1),
        outcome(&format!("cargo test -- {token}"), Some(0), 1),
    ]);

    let err = build(input).unwrap_err();

    assert_eq!(
        err,
        EvidenceError::CredentialLike {
            field: "verification[1].name".to_owned()
        }
    );
    assert!(!err.to_string().contains(token));
}

#[test]
fn a_credential_assignment_is_refused() {
    let err = build(evidence(vec![outcome(
        "cargo run -- --token=abc",
        Some(0),
        1,
    )]))
    .unwrap_err();

    assert_eq!(
        err,
        EvidenceError::CredentialLike {
            field: "verification[0].name".to_owned()
        }
    );
}

#[test]
fn a_line_break_in_a_field_is_refused() {
    let err = build(evidence(vec![outcome(
        "cargo test\n## Injected",
        Some(0),
        1,
    )]))
    .unwrap_err();

    assert_eq!(
        err,
        EvidenceError::InvalidText {
            field: "verification[0].name".to_owned()
        }
    );
}

#[test]
fn a_trailing_newline_is_refused_not_trimmed() {
    let err = build(evidence(vec![outcome("cargo test\n", Some(0), 1)])).unwrap_err();

    assert_eq!(
        err,
        EvidenceError::InvalidText {
            field: "verification[0].name".to_owned()
        }
    );
}

#[test]
fn markdown_in_a_field_cannot_add_a_heading_or_a_marker() {
    let hostile = "## Injected <!-- ai-pr-review:work-items:end --> ```";
    let body = build(evidence(vec![outcome(hostile, Some(1), 5)])).unwrap();

    assert_eq!(headings(&body), headings(TEMPLATE));
    assert_eq!(body.matches("ai-pr-review:work-items:start").count(), 1);
    assert_eq!(body.matches("ai-pr-review:work-items:end").count(), 1);
    assert!(body.contains("\\#\\# Injected"));
}

#[test]
fn identical_input_builds_identical_bytes() {
    let input = evidence(vec![
        outcome("cargo test -p a", Some(0), 10),
        outcome("cargo clippy", None, 20),
    ]);

    assert_eq!(build(input.clone()).unwrap(), build(input).unwrap());
}

#[test]
fn a_large_outcome_list_is_counted_and_stays_under_the_body_limit() {
    let total = 10_000;
    let long_name = "-".repeat(MAX_COMMAND_NAME_BYTES - 8);
    let outcomes = (0..total)
        .map(|index| outcome(&format!("{long_name}{index:07}"), Some(0), 1))
        .collect();

    let body = build(evidence(outcomes)).unwrap();

    assert!(body.len() <= MAX_PR_BODY_BYTES);
    let listed = body
        .lines()
        .filter(|line| line.starts_with("- ") && line.ends_with(" ms"))
        .count();
    assert!(listed > 0 && listed < total);
    assert!(body.contains(&format!(
        "Verification commands recorded: {total}. Listed {listed}; {} not listed",
        total - listed
    )));
}

#[test]
fn zero_recorded_outcomes_are_stated_as_zero() {
    let body = build(evidence(Vec::new())).unwrap();

    assert!(body.contains("Verification commands recorded: 0."));
    assert!(body.contains("self-reported by the cloud run"));
}

#[test]
fn ci_run_ids_become_run_links_and_none_is_stated() {
    let mut input = evidence(vec![outcome("cargo test", Some(0), 1)]);
    assert!(build(input.clone())
        .unwrap()
        .contains("No CI run links were supplied"));

    input.ci_run_ids = vec![42];
    let body = build(input).unwrap();

    assert!(body.contains("- https://github.com/mc-innersource/motif-mcao/actions/runs/42"));
}

#[test]
fn identifiers_accept_only_their_grammar() {
    assert!(JiraKey::parse("DPES-880").is_ok());
    assert!(JiraKey::parse("dpes-880").is_err());
    assert!(JiraKey::parse("DPES-880\n## x").is_err());
    assert!(RunId::parse(RUN).is_ok());
    assert!(RunId::parse("run_0123456789abcdef0123456789abcde").is_err());
    assert!(CommitSha::parse(BASE).is_ok());
    assert!(CommitSha::parse(&BASE.to_uppercase()).is_err());
    assert!(CommitSha::parse(&BASE[..39]).is_err());
    assert!(RepoSlug::parse("..", "motif-mcao").is_err());
    assert!(RepoSlug::parse("mc-innersource", "motif mcao").is_err());
    assert!(RepoSlug::parse("my.org", "motif-mcao").is_err());
    assert!(RepoSlug::parse("my_org", "motif-mcao").is_err());
    assert!(RepoSlug::parse(&"a".repeat(40), "motif-mcao").is_err());
    assert!(RepoSlug::parse("mc-innersource", &"a".repeat(101)).is_err());
    assert!(RepoSlug::parse("mc-innersource", "motif-mcao").is_ok());
}

#[test]
fn a_failed_status_with_exit_zero_is_not_shown_as_passed() {
    let failed = VerificationOutcome {
        name: "cargo test -p orchestrator-git".to_owned(),
        status: CommandStatus::Failed,
        exit_status: Some(0),
        duration_ms: 7,
    };

    let body = build(evidence(vec![failed])).unwrap();

    assert!(body.contains("- cargo test \\-p orchestrator\\-git - failed, exit 0, 7 ms"));
}
