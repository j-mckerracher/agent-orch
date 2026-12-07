use super::*;
use orchestrator_core::task::{Session, SessionState};
use orchestrator_store::{UsageReceipt, UsageSource};

// 2026-01-02T00:00:00Z
const UTC_MIDNIGHT: u64 = 1_767_312_000_000;
const HOUR: u64 = 3_600_000;
const LA: i64 = -8 * 3600;

fn new_api() -> (tempfile::TempDir, DaemonApi) {
    let directory = tempfile::tempdir().unwrap();
    let api = DaemonApi::new(directory.path()).unwrap();
    api.store
        .register_project(&Project {
            id: "project-1".into(),
            root_path: "/private/project-root".into(),
            settings: json!({}),
        })
        .unwrap();
    (directory, api)
}

fn task_with_sessions(api: &DaemonApi, sessions: &[(&str, &str)]) {
    use orchestrator_core::contract::{
        AutonomyPolicy, DeliveryPolicy, TaskContract, TaskKind, VerificationPolicy,
    };
    use orchestrator_core::task::{Attempt, AttemptState, TaskEvent};

    let contract = TaskContract {
        cloud_overflow: None,
        id: "task-1".into(),
        project_id: "project-1".into(),
        parent_id: None,
        objective: "Usage".into(),
        kind: TaskKind::Implement,
        agent: "codex".into(),
        dependencies: Vec::new(),
        verification: VerificationPolicy::None,
        delivery: DeliveryPolicy::ReportOnly,
        autonomy: AutonomyPolicy::WorkspaceWrites,
        max_retries: 0,
        max_repairs: 0,
        model_selection: None,
        permission: Default::default(),
        work_item: None,
        execution_target: Some(orchestrator_core::contract::ExecutionTarget::Local),
        title: None,
    };
    api.store
        .create(&contract, &crate::base_resolver::test_assignment(&contract))
        .unwrap();
    api.store.transition("task-1", TaskEvent::Admit).unwrap();
    api.store
        .add_attempt(
            "task-1",
            &Attempt {
                id: "attempt-1".into(),
                task_id: "task-1".into(),
                attempt_number: 1,
                state: AttemptState::Pending,
                failure_reason: None,
                summary: None,
                changed_files: None,
            },
        )
        .unwrap();
    for (id, adapter) in sessions {
        api.store
            .add_session(
                "task-1",
                &Session {
                    id: (*id).into(),
                    attempt_id: "attempt-1".into(),
                    adapter: (*adapter).into(),
                    state: SessionState::Spawning,
                },
            )
            .unwrap();
    }
}

fn receipt(session: &str, key: &str, end_ms: u64) -> UsageReceipt {
    UsageReceipt {
        task_id: "task-1".into(),
        session_id: session.into(),
        source: UsageSource::ProviderReported,
        receipt_key: key.into(),
        window_start_ms: end_ms - 1000,
        window_end_ms: end_ms,
        reported_at_ms: end_ms,
        input_tokens: Some(100),
        cache_read_tokens: None,
        cache_write_tokens: None,
        output_tokens: Some(20),
        reasoning_tokens: None,
        cost: None,
        model: None,
        api_calls: None,
        first_prompt_tokens: None,
        peak_prompt_tokens: None,
    }
}

fn now_ms() -> u64 {
    u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

/// A window around the real clock, so sessions just created are inside it.
fn around_now() -> Value {
    let now = now_ms();
    json!({
        "timezone": "UTC",
        "utc_offset_seconds": 0,
        "window_start_unix_ms": now - HOUR,
        "window_end_unix_ms": now + HOUR,
    })
}

fn provider<'a>(summary: &'a Value, name: &str) -> &'a Value {
    summary["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|candidate| candidate["provider"] == name)
        .unwrap_or_else(|| panic!("provider {name} missing"))
}

#[test]
fn token_warning_uses_deduplicated_receipts_and_the_requested_day() {
    let (directory, api) = new_api();
    task_with_sessions(&api, &[("s-codex", "codex"), ("s-silent", "codex")]);
    std::fs::write(
        directory.path().join("usage-token-warnings.json"),
        r#"{"schema_version":1,"rules":[
          {"provider":"codex","metric":"output_tokens","limit":20},
          {"provider":"codex","metric":"cache_read_tokens","limit":5},
          {"provider":"github-copilot","metric":"input_tokens","limit":10}
        ]}"#,
    )
    .unwrap();
    let now = now_ms();
    let mut row = receipt("s-codex", "turn:1", now);
    api.store.record_usage_receipt(&row).unwrap();
    let first = api.usage_summary(around_now()).unwrap();
    assert_eq!(first["token_warnings"]["state"], "ok");
    let rules = &first["token_warnings"]["rules"];
    assert_eq!(rules[0]["observed"], "20");
    assert!(
        rules[0]["exceeded"].is_null(),
        "equality does not exceed, and the silent session keeps the count a lower bound"
    );
    assert!(
        rules[1]["observed"].is_null(),
        "missing cache count stays unknown"
    );
    assert!(rules[1]["exceeded"].is_null());
    assert!(rules[2]["observed"].is_null(), "silent harness is not zero");
    assert!(rules[2]["exceeded"].is_null());
    api.store.record_usage_receipt(&row).unwrap();
    assert_eq!(
        api.usage_summary(around_now()).unwrap()["token_warnings"],
        first["token_warnings"]
    );

    row.output_tokens = Some(21);
    row.reported_at_ms += 1;
    api.store.record_usage_receipt(&row).unwrap();
    let above = api.usage_summary(around_now()).unwrap();
    assert_eq!(above["token_warnings"]["rules"][0]["observed"], "21");
    assert_eq!(above["token_warnings"]["rules"][0]["exceeded"], true);
    assert_eq!(provider(&above, "codex")["token_status"], "partial");
    assert_eq!(provider(&above, "codex")["reported"]["costs"], json!([]));

    row.output_tokens = Some(19);
    row.reported_at_ms += HOUR;
    api.store.record_usage_receipt(&row).unwrap();
    assert_eq!(
        api.usage_summary(around_now()).unwrap()["token_warnings"]["rules"][0]["observed"],
        "19"
    );
    assert!(
        api.usage_summary(around_now()).unwrap()["token_warnings"]["rules"][0]["exceeded"]
            .is_null(),
        "the silent session keeps usage partial, so a count below the limit is unknown"
    );
    let tomorrow = json!({
        "timezone": "UTC", "utc_offset_seconds": 0,
        "window_start_unix_ms": now + HOUR,
        "window_end_unix_ms": now + 25 * HOUR,
    });
    let next = api.usage_summary(tomorrow).unwrap();
    assert!(next["token_warnings"]["rules"][0]["observed"].is_null());
    assert!(next["token_warnings"]["rules"][0]["exceeded"].is_null());
}

#[test]
fn invalid_token_warning_configuration_does_not_hide_usage_or_prevent_receipts() {
    let (directory, api) = new_api();
    task_with_sessions(&api, &[("s-codex", "codex")]);
    std::fs::write(
        directory.path().join("usage-token-warnings.json"),
        "invalid",
    )
    .unwrap();
    api.store
        .record_usage_receipt(&receipt("s-codex", "turn:1", now_ms()))
        .unwrap();
    let summary = api.usage_summary(around_now()).unwrap();
    assert_eq!(summary["token_warnings"]["state"], "invalid_configuration");
    assert_eq!(provider(&summary, "codex")["reported"]["output_tokens"], 20);
    std::fs::remove_file(directory.path().join("usage-token-warnings.json")).unwrap();
    assert_eq!(
        api.usage_summary(around_now()).unwrap()["token_warnings"]["state"],
        "off"
    );
}

#[test]
fn non_file_token_warning_configuration_is_disclosed_and_usage_still_records() {
    let (directory, api) = new_api();
    task_with_sessions(&api, &[("s-codex", "codex")]);
    std::fs::create_dir(directory.path().join("usage-token-warnings.json")).unwrap();
    api.store
        .record_usage_receipt(&receipt("s-codex", "turn:1", now_ms()))
        .unwrap();
    let summary = api.usage_summary(around_now()).unwrap();
    assert_eq!(summary["token_warnings"]["state"], "invalid_configuration");
    assert_eq!(summary["token_warnings"]["rules"], json!([]));
    assert_eq!(provider(&summary, "codex")["reported"]["output_tokens"], 20);
}

#[test]
fn a_receipt_without_the_metric_keeps_its_provider_unknown_below_the_limit() {
    let (directory, api) = new_api();
    task_with_sessions(&api, &[("s-codex", "codex"), ("s-pi", "pi")]);
    std::fs::write(
        directory.path().join("usage-token-warnings.json"),
        r#"{"schema_version":1,"rules":[
          {"provider":"codex","metric":"output_tokens","limit":100},
          {"provider":"pi","metric":"output_tokens","limit":100}
        ]}"#,
    )
    .unwrap();
    let now = now_ms();
    let mut without_output = receipt("s-codex", "turn:1", now);
    without_output.output_tokens = None;
    api.store.record_usage_receipt(&without_output).unwrap();
    api.store
        .record_usage_receipt(&receipt("s-codex", "turn:2", now))
        .unwrap();
    api.store
        .record_usage_receipt(&receipt("s-pi", "turn:1", now))
        .unwrap();
    api.store
        .record_usage_receipt(&receipt("s-pi", "turn:2", now))
        .unwrap();

    let summary = api.usage_summary(around_now()).unwrap();
    let rules = &summary["token_warnings"]["rules"];
    assert_eq!(rules[0]["observed"], "20");
    assert!(
        rules[0]["exceeded"].is_null(),
        "one codex receipt lacks output, so 20 is only a lower bound"
    );
    assert_eq!(rules[1]["observed"], "40");
    assert_eq!(
        rules[1]["exceeded"], false,
        "every pi receipt reports output"
    );
}

#[test]
fn silent_provider_is_unknown_and_never_zero() {
    let (_directory, api) = new_api();
    task_with_sessions(
        &api,
        &[
            ("s-codex", "codex"),
            ("s-claude", "claude-code"),
            ("s-pi", "pi"),
        ],
    );
    let now = now_ms();
    // Tokens without a cost (codex).
    api.store
        .record_usage_receipt(&receipt("s-codex", "turn.completed:1", now))
        .unwrap();
    // Tokens and a cost (claude).
    let mut priced = receipt("s-claude", "result", now);
    priced.cost = Some((8_638_800, "USD".into()));
    api.store.record_usage_receipt(&priced).unwrap();
    // pi reports nothing.

    let summary = api.usage_summary(around_now()).unwrap();
    assert_eq!(summary["window"]["timezone"], "UTC");

    let codex = provider(&summary, "codex");
    assert_eq!(codex["token_status"], "complete");
    assert_eq!(codex["cost_status"], "unknown");
    assert_eq!(codex["reported"]["input_tokens"], 100);
    assert_eq!(codex["reported"]["costs"], json!([]));

    let claude = provider(&summary, "claude-code");
    assert_eq!(claude["cost_status"], "complete");
    assert_eq!(
        claude["reported"]["costs"],
        json!([{"currency": "USD", "amount": "0.0086388"}])
    );

    let pi = provider(&summary, "pi");
    assert_eq!(pi["sessions"], 1);
    assert_eq!(pi["token_status"], "unknown");
    assert_eq!(pi["cost_status"], "unknown");
    assert!(pi["reported"]["input_tokens"].is_null());
    assert!(pi["reported"]["output_tokens"].is_null());

    let totals = &summary["totals"];
    assert_eq!(totals["sessions"], 3);
    assert_eq!(totals["token_status"], "partial");
    assert_eq!(totals["cost_status"], "partial");
    assert_eq!(totals["reported"]["input_tokens"], 200);
}

#[test]
fn an_empty_day_reports_no_providers_and_unknown_totals() {
    let (_directory, api) = new_api();
    let summary = api
        .usage_summary(json!({
            "timezone": "America/Los_Angeles",
            "utc_offset_seconds": LA,
            "now_unix_ms": UTC_MIDNIGHT,
        }))
        .unwrap();
    assert_eq!(summary["providers"], json!([]));
    assert_eq!(summary["totals"]["token_status"], "unknown");
    assert!(summary["totals"]["reported"]["input_tokens"].is_null());
    assert_eq!(summary["window"]["utc_offset_seconds"], LA);
}

#[test]
fn local_midnight_boundary_decides_the_day() {
    let (_directory, api) = new_api();
    task_with_sessions(&api, &[("s-1", "codex")]);
    // The local day of 2026-01-01 in UTC-8 is [08:00Z Jan 1, 08:00Z Jan 2).
    let day_start = UTC_MIDNIGHT - 16 * HOUR;
    let day_end = UTC_MIDNIGHT + 8 * HOUR;
    for (key, end) in [
        ("before", day_start - 1),
        ("first", day_start),
        ("last", day_end - 1),
        ("after", day_end),
    ] {
        let mut value = receipt("s-1", key, end);
        value.input_tokens = Some(match key {
            "before" => 1000,
            "first" => 1,
            "last" => 10,
            _ => 100_000,
        });
        value.output_tokens = None;
        api.store.record_usage_receipt(&value).unwrap();
    }
    let summary = api
        .usage_summary(json!({
            "timezone": "America/Los_Angeles",
            "utc_offset_seconds": LA,
            "now_unix_ms": UTC_MIDNIGHT + 3 * HOUR,
        }))
        .unwrap();
    assert_eq!(summary["window"]["start_unix_ms"], day_start);
    assert_eq!(summary["window"]["end_unix_ms"], day_end);
    assert_eq!(summary["totals"]["reported"]["input_tokens"], 11);
    assert!(summary["totals"]["reported"]["output_tokens"].is_null());

    // A late receipt for that day reconciles into the same window.
    let mut late = receipt("s-1", "late", day_end - 5000);
    late.input_tokens = Some(5);
    late.output_tokens = None;
    late.reported_at_ms = day_end + 10 * HOUR;
    api.store.record_usage_receipt(&late).unwrap();
    let summary = api
        .usage_summary(json!({
            "timezone": "America/Los_Angeles",
            "utc_offset_seconds": LA,
            "now_unix_ms": UTC_MIDNIGHT + 3 * HOUR,
        }))
        .unwrap();
    assert_eq!(summary["totals"]["reported"]["input_tokens"], 16);
}

#[test]
fn native_estimate_is_additive_labelled_and_never_reported() {
    let (_directory, api) = new_api();
    task_with_sessions(
        &api,
        &[
            ("s-codex", "codex"),
            ("s-claude", "claude-code"),
            ("s-pi", "pi"),
        ],
    );
    let now = now_ms();
    let mut priced = receipt("s-codex", "turn.completed:1", now);
    priced.input_tokens = Some(1_000);
    priced.cache_read_tokens = Some(200);
    priced.cache_write_tokens = Some(0);
    priced.output_tokens = Some(100);
    priced.model = Some("gpt-6-luna".into());
    api.store.record_usage_receipt(&priced).unwrap();
    let mut unpriced = receipt("s-pi", "response:r1", now);
    unpriced.model = Some("mystery-model".into());
    api.store.record_usage_receipt(&unpriced).unwrap();

    let summary = api.usage_summary(around_now()).unwrap();
    let table = &summary["price_table"];
    assert_eq!(table["version"], "2026-11-11.1");
    assert_eq!(table["basis"], "list_price_standard_tier");
    assert_eq!(table["currency"], "USD");
    assert!(table["models"].as_u64().unwrap() > 0);

    let codex = provider(&summary, "codex");
    assert_eq!(codex["reported"]["costs"], json!([]));
    assert_eq!(
        codex["estimated"]["costs"],
        json!([{"currency": "USD", "amount": "0.000152"}])
    );
    assert_eq!(codex["sessions_with_estimated_cost"], 1);
    assert_eq!(codex["estimated_cost_status"], "complete");
    assert_eq!(codex["known_cost_status"], "complete");
    assert_eq!(codex["cost_status"], "unknown");

    let pi = provider(&summary, "pi");
    assert_eq!(pi["estimated"]["costs"], json!([]));
    assert_eq!(pi["estimated_cost_status"], "unknown");
    assert_eq!(pi["sessions_needing_estimate"], 1);

    let totals = &summary["totals"];
    assert_eq!(totals["sessions"], 3);
    assert_eq!(totals["sessions_needing_estimate"], 2);
    assert_eq!(totals["sessions_with_estimated_cost"], 1);
    assert_eq!(totals["estimated_cost_status"], "partial");
    assert_eq!(totals["known_cost_status"], "partial");
    assert_eq!(totals["cost_status"], "unknown");
}

#[test]
fn estimated_figures_stay_apart_from_reported_ones() {
    let (_directory, api) = new_api();
    task_with_sessions(&api, &[("s-1", "codex")]);
    let now = now_ms();
    api.store
        .record_usage_receipt(&receipt("s-1", "turn.completed:1", now))
        .unwrap();
    let mut estimate = receipt("s-1", "estimate", now);
    estimate.source = UsageSource::Estimated;
    estimate.input_tokens = Some(7);
    estimate.output_tokens = None;
    api.store.record_usage_receipt(&estimate).unwrap();

    let summary = api.usage_summary(around_now()).unwrap();
    let totals = &summary["totals"];
    assert_eq!(totals["reported"]["input_tokens"], 100);
    assert_eq!(totals["estimated"]["input_tokens"], 7);
    assert!(totals["estimated"]["output_tokens"].is_null());
}

#[test]
fn bad_parameters_are_rejected() {
    let (_directory, api) = new_api();
    let now = now_ms();
    let bad = [
        json!({}),
        json!({"timezone": "UTC"}),
        json!({"utc_offset_seconds": 0}),
        json!({"timezone": "", "utc_offset_seconds": 0}),
        json!({"timezone": "UTC", "utc_offset_seconds": 15 * 3600}),
        json!({"timezone": "UTC", "utc_offset_seconds": -13 * 3600}),
        json!({"timezone": "UTC", "utc_offset_seconds": 14 * 3600 + 1}),
        json!({"timezone": "UTC", "utc_offset_seconds": -12 * 3600 - 1}),
        json!({"timezone": "x".repeat(65), "utc_offset_seconds": 0}),
        json!({"timezone": "UTC", "utc_offset_seconds": 0, "extra": 1}),
        json!({"timezone": "UTC", "utc_offset_seconds": 0, "now_unix_ms": -1}),
        json!({"timezone": "UTC", "utc_offset_seconds": 0, "window_start_unix_ms": now}),
        json!({"timezone": "UTC", "utc_offset_seconds": 0,
               "window_start_unix_ms": now, "window_end_unix_ms": now}),
        json!({"timezone": "UTC", "utc_offset_seconds": 0,
               "window_start_unix_ms": now, "window_end_unix_ms": now + 27 * HOUR}),
    ];
    for params in bad {
        assert!(
            matches!(
                api.usage_summary(params.clone()),
                Err(RpcError::InvalidParams)
            ),
            "{params}"
        );
    }
}

#[test]
fn the_exact_utc_offset_limits_are_accepted() {
    let (_directory, api) = new_api();
    for offset in [14 * 3600, -12 * 3600] {
        let summary = api
            .usage_summary(json!({
                "timezone": "UTC", "utc_offset_seconds": offset,
                "now_unix_ms": UTC_MIDNIGHT,
            }))
            .unwrap();
        assert_eq!(summary["window"]["utc_offset_seconds"], offset);
    }
}

#[test]
fn usage_summary_is_dispatched_by_method_name() {
    let (_directory, api) = new_api();
    let value = api
        .dispatch(
            "usage.summary",
            json!({"timezone": "UTC", "utc_offset_seconds": 0, "now_unix_ms": UTC_MIDNIGHT}),
        )
        .unwrap();
    assert_eq!(value["window"]["start_unix_ms"], UTC_MIDNIGHT);
}
