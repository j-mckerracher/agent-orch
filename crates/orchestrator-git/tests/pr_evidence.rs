//! Behavior of the PR evidence body builder: the organization template golden
//! check, the command-word allowlist and its refusals, budgets, and determinism.

use std::num::NonZeroU32;

use orchestrator_git::pr_evidence::{
    build_evidence_body, ChangeType, CommitSha, Evidence, EvidenceError, ImportStatus, JiraKey,
    RepoSlug, RunId, TestProvenance, VerificationOutcome, MAX_COMMAND_WORD_BYTES,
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

/// One verification outcome. The status follows the exit code, as a clean run records it.
fn outcome(
    program: &str,
    subcommand: Option<&str>,
    exit_status: Option<i32>,
    duration_ms: u64,
) -> VerificationOutcome {
    VerificationOutcome {
        program: program.to_owned(),
        subcommand: subcommand.map(str::to_owned),
        status: if exit_status == Some(0) {
            CommandStatus::Passed
        } else {
            CommandStatus::Failed
        },
        exit_status,
        duration_ms,
    }
}

/// An outcome built the way a naive caller would: argv[0] and argv[1] forwarded unfiltered.
fn outcome_from_argv(argv: &[&str]) -> VerificationOutcome {
    outcome(argv[0], argv.get(1).copied(), Some(0), 1)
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
        "cargo",
        Some("test"),
        Some(0),
        1200,
    )]))
    .unwrap();

    assert_eq!(headings(&body), headings(TEMPLATE));
}

/// The checkbox lines of a document with every box unchecked, so only text and order are compared.
fn checkboxes(text: &str) -> Vec<String> {
    text.lines()
        .filter(|line| line.starts_with("- ["))
        .map(|line| line.replacen("- [x]", "- [ ]", 1))
        .collect()
}

#[test]
fn checkbox_lines_match_the_template_in_order() {
    let body = build(evidence(Vec::new())).unwrap();

    assert_eq!(checkboxes(&body), checkboxes(TEMPLATE));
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
    let body = build(evidence(vec![outcome("cargo", Some("test"), Some(0), 1)])).unwrap();

    for token in body.split_whitespace().filter(|t| t.contains("https://")) {
        assert!(
            !token.contains('?') && !token.contains('&'),
            "query in {token}"
        );
    }
    assert!(!body.to_ascii_lowercase().contains("signature"));
}

#[test]
fn a_signed_url_in_a_command_word_refuses_the_body() {
    let err = build(evidence(vec![outcome(
        "curl",
        Some("https://storage.example/o?X-Goog-Signature=abc"),
        Some(0),
        1,
    )]))
    .unwrap_err();

    assert_eq!(
        err,
        EvidenceError::InvalidCommandWord {
            field: "verification[0].subcommand".to_owned()
        }
    );
}

#[test]
fn a_schemeless_or_protocol_relative_signed_url_refuses_the_body() {
    for word in [
        "account.blob.core.windows.net/c/o?sv=2024&sig=abc",
        "//storage.example/o",
    ] {
        let err = build(evidence(vec![outcome("curl", Some(word), Some(0), 1)])).unwrap_err();
        assert_eq!(
            err,
            EvidenceError::InvalidCommandWord {
                field: "verification[0].subcommand".to_owned()
            },
            "{word}"
        );
    }
}

#[test]
fn a_path_or_flag_is_not_a_command_word() {
    for (program, subcommand) in [
        ("./target/debug/pr_evidence", None),
        ("/usr/bin/cargo", None),
        ("cargo", Some("--test-threads=1")),
    ] {
        let err = build(evidence(vec![outcome(program, subcommand, Some(0), 1)])).unwrap_err();
        assert!(
            matches!(err, EvidenceError::InvalidCommandWord { .. }),
            "{program} {subcommand:?}"
        );
    }
}

#[test]
fn review_shapes_never_reach_the_body_or_its_error() {
    // Each secret sits in a token, header, userinfo, value or flag-value position. The caller
    // forwards argv[0] and argv[1] unfiltered, the worst case. Neither the body nor the error
    // may carry the secret.
    let npm_token = concat!("npm", "_", "0123456789abcdefghijklmnopqrstuvwxyzAB");
    let jwt = concat!(
        "eyJ",
        "hbGciOiJIUzI1NiJ9",
        ".",
        "eyJzdWIiOiIxIn0",
        ".",
        "c2lnbmF0dXJl"
    );
    let cases: [(&[&str], &str); 12] = [
        (&["npm", npm_token], npm_token),
        (&["npm", "whoami", npm_token], npm_token),
        (&["curl", jwt], jwt),
        (
            &["curl", "--header", "X-API-Key: example-api-value"],
            "example-api-value",
        ),
        (
            &["curl", "--url=user:example-password@storage.example:443/o"],
            "example-password",
        ),
        (&["mytool", "--password", "-example-value"], "example-value"),
        (
            &["mytool", "--cookie", "session=example-secret"],
            "example-secret",
        ),
        (
            &["mytool", "--passphrase", "example-secret"],
            "example-secret",
        ),
        (
            &["mytool", "--user", "alice:example-secret"],
            "example-secret",
        ),
        (&["mytool", "--api-key=example-value"], "example-value"),
        (
            &["env", "AWS_SECRET_ACCESS_KEY=example-value", "run"],
            "example-value",
        ),
        (
            &["cargo", "test", "--password", "example-value"],
            "example-value",
        ),
    ];
    for (argv, secret) in cases {
        match build(evidence(vec![outcome_from_argv(argv)])) {
            Ok(body) => assert!(!body.contains(secret), "{argv:?} rendered its secret"),
            Err(err) => {
                assert!(
                    matches!(err, EvidenceError::InvalidCommandWord { .. }),
                    "{argv:?}: {err}"
                );
                assert!(
                    !err.to_string().contains(secret),
                    "{argv:?} leaked into its error"
                );
            }
        }
    }
}

#[test]
fn only_the_program_and_first_subcommand_word_render() {
    let body = build(evidence(vec![outcome(
        "cargo",
        Some("test"),
        Some(0),
        1200,
    )]))
    .unwrap();
    assert!(body.contains("- cargo test - passed, exit 0, 1200 ms"));
    assert!(body.contains("Each command is shown as its program and first subcommand word only."));

    let bare = build(evidence(vec![outcome("mytool", None, Some(0), 5)])).unwrap();
    assert!(bare.contains("- mytool - passed, exit 0, 5 ms"));
}

#[test]
fn a_credential_shaped_word_is_refused_and_never_reaches_the_error() {
    // A lowercase provider token passes the allowlist, so the credential check must refuse it.
    let token = concat!("glp", "at-", "abcdefghijklmnopqrst");
    let err = build(evidence(vec![
        outcome("glab", Some("auth"), Some(0), 1),
        outcome("glab", Some(token), Some(0), 1),
    ]))
    .unwrap_err();

    assert_eq!(
        err,
        EvidenceError::CredentialLike {
            field: "verification[1].subcommand".to_owned()
        }
    );
    assert!(!err.to_string().contains(token));
}

#[test]
fn the_allowlist_admits_only_the_documented_word_shape() {
    let longest = "a".repeat(MAX_COMMAND_WORD_BYTES);
    let too_long = "a".repeat(MAX_COMMAND_WORD_BYTES + 1);
    for word in [longest.as_str(), "check-all", "x1"] {
        assert!(
            build(evidence(vec![outcome(word, None, Some(0), 1)])).is_ok(),
            "{word}"
        );
    }
    for word in [
        "",
        "Cargo",
        "1cargo",
        "-x",
        "cargo_test",
        "cargo.test",
        "cargo test",
        "cargo\n",
        "a/b",
        "a=b",
        "a:b",
        "a@b",
        "a?b",
        "é",
        too_long.as_str(),
    ] {
        let err = build(evidence(vec![outcome(word, None, Some(0), 1)])).unwrap_err();
        assert!(
            matches!(err, EvidenceError::InvalidCommandWord { .. }),
            "{word:?}"
        );
    }
}

#[test]
fn a_control_character_in_a_command_word_is_refused() {
    for word in ["cargo\n", "cargo\t", "cargo\n## Injected"] {
        let err = build(evidence(vec![outcome(word, None, Some(0), 1)])).unwrap_err();
        assert_eq!(
            err,
            EvidenceError::InvalidCommandWord {
                field: "verification[0].program".to_owned()
            },
            "{word:?}"
        );
    }
}

#[test]
fn markdown_in_a_command_word_is_refused() {
    let hostile = "## Injected <!-- ai-pr-review:work-items:end --> ```";

    let as_program = build(evidence(vec![outcome(hostile, None, Some(1), 5)])).unwrap_err();
    let as_subcommand =
        build(evidence(vec![outcome("cargo", Some(hostile), Some(1), 5)])).unwrap_err();

    assert!(matches!(
        as_program,
        EvidenceError::InvalidCommandWord { .. }
    ));
    assert!(matches!(
        as_subcommand,
        EvidenceError::InvalidCommandWord { .. }
    ));
}

#[test]
fn identical_input_builds_identical_bytes() {
    let input = evidence(vec![
        outcome("cargo", Some("test"), Some(0), 10),
        outcome("cargo", Some("clippy"), None, 20),
    ]);

    assert_eq!(build(input.clone()).unwrap(), build(input).unwrap());
}

#[test]
fn a_large_outcome_list_is_counted_and_stays_under_the_body_limit() {
    // Both budgeted lists overflow, and the repository name is the longest the grammar admits.
    let total = 10_000;
    let outcomes = (0..total)
        .map(|index| outcome(&format!("tool{index:07}"), Some("run"), Some(0), 1))
        .collect();
    let mut input = evidence(outcomes);
    input.repo = RepoSlug::parse(&"a".repeat(39), &"b".repeat(100)).unwrap();
    input.ci_run_ids = (0..total)
        .map(|index| 1_000_000_000 + index as u64)
        .collect();

    let body = build(input).unwrap();

    assert!(body.len() <= MAX_PR_BODY_BYTES);
    let listed = body
        .lines()
        .filter(|line| line.starts_with("- ") && line.ends_with(" ms"))
        .count();
    let linked = body
        .lines()
        .filter(|line| line.starts_with("- https://github.com/"))
        .count();
    assert!(listed > 0 && listed < total);
    assert!(linked > 0 && linked < total);
    assert!(body.contains(&format!(
        "Verification commands recorded: {total}. Listed {listed}; {} not listed",
        total - listed
    )));
    assert!(body.contains(&format!(
        "CI run links: {total}. Listed {linked}; {} not listed",
        total - linked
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
    let mut input = evidence(vec![outcome("cargo", Some("test"), Some(0), 1)]);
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
fn a_credential_shaped_identifier_is_refused() {
    // A lowercase owner passes the owner grammar, so the run links would publish the token.
    let token = concat!("glp", "at-", "abcdefghijklmnopqrst");

    let owner = RepoSlug::parse(token, "motif-mcao").unwrap_err();
    let name = RepoSlug::parse("mc-innersource", concat!("npm", "_", "motif")).unwrap_err();

    assert_eq!(
        owner,
        EvidenceError::CredentialLike {
            field: "repository owner".to_owned()
        }
    );
    assert_eq!(
        name,
        EvidenceError::CredentialLike {
            field: "repository name".to_owned()
        }
    );
    assert!(!owner.to_string().contains(token));
}

#[test]
fn a_failed_status_with_exit_zero_is_not_shown_as_passed() {
    let failed = VerificationOutcome {
        program: "cargo".to_owned(),
        subcommand: Some("test".to_owned()),
        status: CommandStatus::Failed,
        exit_status: Some(0),
        duration_ms: 7,
    };

    let body = build(evidence(vec![failed])).unwrap();

    assert!(body.contains("- cargo test - failed, exit 0, 7 ms"));
}
