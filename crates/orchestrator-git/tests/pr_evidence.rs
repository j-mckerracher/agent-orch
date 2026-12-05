//! Behavior of the PR evidence body builder: the organization template golden
//! check, the program-name allowlist and its refusals, budgets, and determinism.

use std::num::NonZeroU32;

use orchestrator_git::pr_evidence::{
    build_evidence_body, ChangeType, CommitSha, Evidence, EvidenceError, ImportStatus, JiraKey,
    NoChecksReason, RepoSlug, RunId, TestProvenance, VerificationOutcome, VerificationRecord,
    MAX_COMMAND_WORD_BYTES, MAX_PR_BODY_BYTES,
};
use orchestrator_git::verification::{CommandStatus, VerificationStatus};

/// Snapshot of `mc-innersource/.github` `PULL_REQUEST_TEMPLATE.md`, fetched 2026-11-28.
const TEMPLATE: &str = include_str!("fixtures/org_pr_template.md");
const BASE: &str = "0123456789abcdef0123456789abcdef01234567";
const CANDIDATE: &str = "89abcdef0123456789abcdef0123456789abcdef";
const RUN: &str = "run_0123456789abcdef0123456789abcdef";
const TASK: &str = "task-880";
const APPROVAL: &str = "pr-approval-0123456789abcdef";
const REQUESTER: &str =
    "hmac-sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const CORRELATION: &str = "0190d6e1-7c2a-7f00-8a00-000000000001";

fn evidence(outcomes: Vec<VerificationOutcome>) -> Evidence {
    Evidence {
        jira: JiraKey::parse("DPES-880").unwrap(),
        task_id: TASK.to_owned(),
        approval_id: APPROVAL.to_owned(),
        requester: REQUESTER.to_owned(),
        correlation_id: CORRELATION.to_owned(),
        run: RunId::parse(RUN).unwrap(),
        attempt: NonZeroU32::new(2).unwrap(),
        base: CommitSha::parse(BASE).unwrap(),
        candidate: CommitSha::parse(CANDIDATE).unwrap(),
        repo: RepoSlug::parse("mc-innersource", "motif-mcao").unwrap(),
        change_type: ChangeType::Feat,
        import_status: ImportStatus::Verified,
        tests: TestProvenance::SelfReportedByCloudRun,
        verification: Some(VerificationRecord {
            commit: CommitSha::parse(CANDIDATE).unwrap(),
            overall: VerificationStatus::Passed,
            outcomes,
            no_checks_reason: None,
        }),
        ci_run_ids: Vec::new(),
    }
}

/// One verification outcome. The status follows the exit code, as a clean run records it.
fn outcome(program: &str, exit_status: Option<i32>, duration_ms: u64) -> VerificationOutcome {
    VerificationOutcome {
        program: program.to_owned(),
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
    let body = build(evidence(vec![outcome("cargo", Some(0), 1200)])).unwrap();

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
    let body = build(evidence(vec![outcome("cargo", Some(0), 1)])).unwrap();

    for token in body.split_whitespace().filter(|t| t.contains("https://")) {
        assert!(
            !token.contains('?') && !token.contains('&'),
            "query in {token}"
        );
    }
    assert!(!body.to_ascii_lowercase().contains("signature"));
}

#[test]
fn a_signed_url_in_a_program_name_refuses_the_body() {
    let err = build(evidence(vec![outcome(
        "https://storage.example/o?X-Goog-Signature=abc",
        Some(0),
        1,
    )]))
    .unwrap_err();

    assert_eq!(
        err,
        EvidenceError::InvalidCommandWord {
            field: "verification[0].program".to_owned()
        }
    );
}

#[test]
fn a_schemeless_or_protocol_relative_signed_url_refuses_the_body() {
    for program in [
        "account.blob.core.windows.net/c/o?sv=2024&sig=abc",
        "//storage.example/o",
    ] {
        let err = build(evidence(vec![outcome(program, Some(0), 1)])).unwrap_err();
        assert_eq!(
            err,
            EvidenceError::InvalidCommandWord {
                field: "verification[0].program".to_owned()
            },
            "{program}"
        );
    }
}

#[test]
fn a_path_or_flag_is_not_a_program_name() {
    for program in [
        "./target/debug/pr_evidence",
        "/usr/bin/cargo",
        "--test-threads=1",
    ] {
        let err = build(evidence(vec![outcome(program, Some(0), 1)])).unwrap_err();
        assert!(
            matches!(err, EvidenceError::InvalidCommandWord { .. }),
            "{program}"
        );
    }
}

#[test]
fn review_shapes_never_reach_the_body_or_its_error() {
    // Each secret sits in an argument, a header, userinfo, a value or a flag value. A caller
    // that pastes the whole command line as the program is refused, and a caller that passes
    // only argv[0] renders the program name and nothing after it. Neither carries the secret.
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
        let pasted = argv.join(" ");
        let err = build(evidence(vec![outcome(&pasted, Some(0), 1)])).unwrap_err();
        assert!(
            matches!(err, EvidenceError::InvalidCommandWord { .. }),
            "{argv:?}: {err}"
        );
        assert!(
            !err.to_string().contains(secret),
            "{argv:?} leaked into its error"
        );

        let body = build(evidence(vec![outcome(argv[0], Some(0), 1)])).unwrap();
        assert!(!body.contains(secret), "{argv:?} rendered its secret");
    }
}

#[test]
fn only_the_program_name_renders() {
    let body = build(evidence(vec![outcome("cargo", Some(0), 1200)])).unwrap();

    assert!(body.contains("- cargo - passed, exit 0, 1200 ms"));
    assert!(body.contains("Each command is shown by its program name only."));
}

#[test]
fn a_credential_shaped_program_name_is_refused_and_never_reaches_the_error() {
    // Lowercase provider tokens and short provider forms pass the allowlist, so the shared
    // token-prefix rule must refuse them.
    let token = concat!("glp", "at-", "abcdefghijklmnopqrst");
    for program in [token, "sk-abc", "xoxa-1", "sk-proj-abcdefgh"] {
        let err = build(evidence(vec![
            outcome("glab", Some(0), 1),
            outcome(program, Some(0), 1),
        ]))
        .unwrap_err();

        assert_eq!(
            err,
            EvidenceError::CredentialLike {
                field: "verification[1].program".to_owned()
            },
            "{program}"
        );
        assert!(!err.to_string().contains(program));
    }
}

#[test]
fn the_allowlist_admits_only_the_documented_word_shape() {
    let longest = "a".repeat(MAX_COMMAND_WORD_BYTES);
    let too_long = "a".repeat(MAX_COMMAND_WORD_BYTES + 1);
    for program in [longest.as_str(), "check-all", "x1"] {
        assert!(
            build(evidence(vec![outcome(program, Some(0), 1)])).is_ok(),
            "{program}"
        );
    }
    for program in [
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
        let err = build(evidence(vec![outcome(program, Some(0), 1)])).unwrap_err();
        assert!(
            matches!(err, EvidenceError::InvalidCommandWord { .. }),
            "{program:?}"
        );
    }
}

#[test]
fn a_control_character_in_a_program_name_is_refused() {
    for program in ["cargo\n", "cargo\t", "cargo\n## Injected"] {
        let err = build(evidence(vec![outcome(program, Some(0), 1)])).unwrap_err();
        assert_eq!(
            err,
            EvidenceError::InvalidCommandWord {
                field: "verification[0].program".to_owned()
            },
            "{program:?}"
        );
    }
}

#[test]
fn markdown_in_a_program_name_is_refused() {
    let hostile = "## Injected <!-- ai-pr-review:work-items:end --> ```";

    let err = build(evidence(vec![outcome(hostile, Some(1), 5)])).unwrap_err();

    assert!(matches!(err, EvidenceError::InvalidCommandWord { .. }));
}

#[test]
fn identical_input_builds_identical_bytes() {
    let input = evidence(vec![
        outcome("cargo", Some(0), 10),
        outcome("cargo", None, 20),
    ]);

    assert_eq!(build(input.clone()).unwrap(), build(input).unwrap());
}

#[test]
fn a_large_outcome_list_is_counted_and_stays_under_the_body_limit() {
    // Both budgeted lists overflow, and the repository name is the longest the grammar admits.
    // One failure comes last, past the budget, and must still be named.
    let total = 10_000;
    let mut outcomes: Vec<VerificationOutcome> = (0..total)
        .map(|index| outcome(&format!("tool{index:07}"), Some(0), 1))
        .collect();
    outcomes.push(outcome("failing-check", Some(1), 1));
    let recorded = total + 1;
    let mut input = evidence(outcomes);
    input.repo = RepoSlug::parse(&"a".repeat(39), &"b".repeat(100)).unwrap();
    input.ci_run_ids = (0..total)
        .map(|index| 1_000_000_000 + index as u64)
        .collect();

    let body = build(input).unwrap();

    assert!(body.len() <= MAX_PR_BODY_BYTES);
    assert!(body.contains("Command results: 10000 passed, 1 failed."));
    assert!(body.contains("- failing-check - failed, exit 1, 1 ms"));
    let listed = body
        .lines()
        .filter(|line| line.starts_with("- ") && line.ends_with(" ms"))
        .count();
    let linked = body
        .lines()
        .filter(|line| line.starts_with("- https://github.com/"))
        .count();
    assert!(listed > 0 && listed < recorded);
    assert!(linked > 0 && linked < total);
    assert!(body.contains(&format!(
        "Verification commands recorded: {recorded}. Listed {listed}; {} not listed",
        recorded - listed
    )));
    assert!(body.contains(&format!(
        "CI run links: {total}. Listed {linked}; {} not listed",
        total - linked
    )));
}

#[test]
fn missing_and_zero_check_evidence_are_stated_apart() {
    // No record at all: the body claims neither a check nor an overall result.
    let missing = Evidence {
        verification: None,
        ..evidence(Vec::new())
    };
    let body = build(missing).unwrap();
    assert!(body.contains("No verification record was supplied"));
    assert!(!body.contains("Overall verification result"));

    // A recorded run that ran no commands on purpose, with the reason it recorded.
    for (reason, label) in [
        (NoChecksReason::TestsNotRequired, "tests not required"),
        (
            NoChecksReason::NoVerificationGateConfigured,
            "no verification gate configured",
        ),
    ] {
        let zero = Evidence {
            verification: Some(VerificationRecord {
                commit: CommitSha::parse(CANDIDATE).unwrap(),
                overall: VerificationStatus::Passed,
                outcomes: Vec::new(),
                no_checks_reason: Some(reason),
            }),
            ..evidence(Vec::new())
        };
        let body = build(zero).unwrap();
        assert!(body.contains(&format!(
            "Verification commands recorded: 0. Reason: {label}."
        )));
        assert!(!body.contains("No verification record was supplied"));
    }

    // A recorded run with no commands and no reason is still a record, not a missing one.
    let body = build(evidence(Vec::new())).unwrap();
    assert!(body.contains("Verification commands recorded: 0. No reason was recorded."));
    assert!(body.contains("Overall verification result: passed."));
    assert!(body.contains("self-reported by the cloud run"));
}

#[test]
fn ci_run_ids_become_run_links_and_none_is_stated() {
    let mut input = evidence(vec![outcome("cargo", Some(0), 1)]);
    assert!(build(input.clone())
        .unwrap()
        .contains("No CI run links were supplied"));

    input.ci_run_ids = vec![42];
    let body = build(input.clone()).unwrap();
    assert!(body.contains("- https://github.com/mc-innersource/motif-mcao/actions/runs/42"));

    // Names that contain a token fragment, but do not start with one, still get their links.
    for name in ["CaseyJones", "surveyJS-demo", "my-npm_tools"] {
        input.repo = RepoSlug::parse("mc-innersource", name).unwrap();
        let body = build(input.clone()).unwrap();
        assert!(
            body.contains(&format!(
                "- https://github.com/mc-innersource/{name}/actions/runs/42"
            )),
            "{name}"
        );
    }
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
fn pr_body_names_task_and_approval_inside_summary() {
    let body = build(evidence(Vec::new())).unwrap();
    let summary = &body[body.find("## Summary").unwrap()..body.find("## Ticket").unwrap()];
    assert!(
        summary.contains(&format!("\n\nTask: `{TASK}`\n\n")),
        "{summary}"
    );
    assert!(
        summary.contains(&format!("\n\nApproval: `{APPROVAL}`\n\n")),
        "{summary}"
    );
}

#[test]
fn task_and_approval_ids_accept_only_their_grammar() {
    let mut longest = evidence(Vec::new());
    longest.task_id = "t".repeat(128);
    assert!(build(longest).is_ok());

    let long = "t".repeat(129);
    for task_id in ["", "task 880", "task-880\n## Ticket", long.as_str()] {
        let mut input = evidence(Vec::new());
        input.task_id = task_id.to_owned();
        assert_eq!(
            build(input),
            Err(EvidenceError::InvalidIdentifier { kind: "task id" }),
            "{task_id:?}"
        );
    }

    let mut input = evidence(Vec::new());
    input.approval_id = "approval`880`".to_owned();
    assert_eq!(
        build(input),
        Err(EvidenceError::InvalidIdentifier {
            kind: "approval id"
        })
    );
}

#[test]
fn a_credential_shaped_task_or_approval_id_refuses_the_body() {
    let token = concat!("gh", "p_", "0123456789abcdefghij0123456789abcdef");
    let mut task = evidence(Vec::new());
    task.task_id = token.to_owned();
    assert_eq!(
        build(task),
        Err(EvidenceError::CredentialLike {
            field: "task id".to_owned()
        })
    );
    let mut approval = evidence(Vec::new());
    approval.approval_id = token.to_owned();
    assert_eq!(
        build(approval),
        Err(EvidenceError::CredentialLike {
            field: "approval id".to_owned()
        })
    );
}

#[test]
fn a_credential_shaped_identifier_is_refused() {
    // A provider token at the start of the owner or the repository name is refused, and the
    // error holds none of it.
    let glpat = concat!("glp", "at-", "abcdefghijklmnopqrst");
    let slack = concat!("xox", "a-", "1234567890");
    let sk_name = format!("{}{}", concat!("sk", "-"), "a".repeat(48));

    let cases = [
        (
            RepoSlug::parse(glpat, "motif-mcao"),
            "repository owner",
            glpat,
        ),
        (
            RepoSlug::parse(slack, "motif-mcao"),
            "repository owner",
            slack,
        ),
        (
            RepoSlug::parse("mc-innersource", &sk_name),
            "repository name",
            sk_name.as_str(),
        ),
    ];
    for (result, field, secret) in cases {
        let err = result.unwrap_err();
        assert_eq!(
            err,
            EvidenceError::CredentialLike {
                field: field.to_owned()
            },
            "{secret}"
        );
        assert!(!err.to_string().contains(secret));
    }
}

#[test]
fn verification_records_are_bound_and_shown_as_recorded() {
    let failed = VerificationOutcome {
        program: "cargo".to_owned(),
        status: CommandStatus::Failed,
        exit_status: Some(0),
        duration_ms: 7,
    };

    let body = build(evidence(vec![failed])).unwrap();

    assert!(body.contains("- cargo - failed, exit 0, 7 ms"));

    // The verifier can reject the worktree even when every command passed.
    let rejected = Evidence {
        verification: Some(VerificationRecord {
            commit: CommitSha::parse(CANDIDATE).unwrap(),
            overall: VerificationStatus::Rejected,
            outcomes: vec![outcome("cargo", Some(0), 7)],
            no_checks_reason: None,
        }),
        ..evidence(Vec::new())
    };

    let body = build(rejected).unwrap();

    assert!(body.contains("Overall verification result: rejected."));

    // A record that names another commit is refused, never shown as this candidate's result.
    let other_commit = Evidence {
        verification: Some(VerificationRecord {
            commit: CommitSha::parse(BASE).unwrap(),
            overall: VerificationStatus::Passed,
            outcomes: vec![outcome("cargo", Some(0), 7)],
            no_checks_reason: None,
        }),
        ..evidence(Vec::new())
    };

    assert_eq!(
        build(other_commit).unwrap_err(),
        EvidenceError::RecordForOtherCommit
    );
}

#[test]
fn pr_body_names_the_requester_inside_summary() {
    let body = build(evidence(Vec::new())).unwrap();
    let summary = &body[body.find("## Summary").unwrap()..body.find("## Ticket").unwrap()];
    assert!(
        summary.contains(&format!("\n\nRequester: `{REQUESTER}`\n\n")),
        "{summary}"
    );
}

#[test]
fn requester_accepts_a_github_login_or_a_pseudonym_and_nothing_else() {
    let longest_login = "a".repeat(39);
    for requester in [
        "octocat",
        "a",
        "Octo-Cat",
        "j_doe_corp",
        longest_login.as_str(),
        REQUESTER,
    ] {
        let mut input = evidence(Vec::new());
        input.requester = requester.to_owned();
        assert!(build(input).is_ok(), "{requester:?}");
    }
    // An email address is the case the body must never show.
    let too_long_login = "a".repeat(40);
    let upper_hex = format!("hmac-sha256:{}", "A".repeat(64));
    let short_hex = format!("hmac-sha256:{}", "0".repeat(63));
    for requester in [
        "",
        "-octocat",
        "octocat-",
        "jane.doe@example.com",
        "jane doe",
        "octocat`\n## Ticket",
        too_long_login.as_str(),
        upper_hex.as_str(),
        short_hex.as_str(),
    ] {
        let mut input = evidence(Vec::new());
        input.requester = requester.to_owned();
        assert_eq!(
            build(input),
            Err(EvidenceError::InvalidIdentifier { kind: "requester" }),
            "{requester:?}"
        );
    }
}

#[test]
fn a_credential_shaped_requester_login_refuses_the_body() {
    // A token can fit the login form, which admits underscores and hyphens, so the prefix check still applies.
    // The tokens are built from parts so that no secret-shaped literal sits in the source.
    for token in [
        concat!("glp", "at-", "abcdefghijklmnopqrst"),
        concat!("gh", "p_", "0123456789abcdefghij0123456789abcde"),
    ] {
        let mut input = evidence(Vec::new());
        input.requester = token.to_owned();
        assert_eq!(
            build(input),
            Err(EvidenceError::CredentialLike {
                field: "requester".to_owned()
            })
        );
    }
}

#[test]
fn the_body_names_the_candidate_correlation_id() {
    let body = build(evidence(Vec::new())).unwrap();
    assert!(body.contains(&format!("Correlation-Id: `{CORRELATION}`")));
}
