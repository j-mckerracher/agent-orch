use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;

use orchestrator_core::load_gate::LoadLimits;
use orchestrator_core::retention::RetentionSettings;
use orchestrator_store::{McpPatch, SettingsPatch};

use super::load::tests::{at, close_gate, cpu};
use super::*;
use crate::executor::load_feed_enabled;

fn new_api() -> (tempfile::TempDir, DaemonApi) {
    let directory = tempfile::tempdir().unwrap();
    let api = DaemonApi::new(directory.path()).unwrap();
    (directory, api)
}

fn get(api: &DaemonApi) -> Value {
    api.dispatch("settings.get", Value::Null).unwrap()
}

fn set(api: &DaemonApi, key: &str, load: Value) -> Result<Value, RpcError> {
    api.dispatch(
        "settings.set",
        json!({"idempotency_key": key, "load": load}),
    )
}

#[test]
fn dispatch_defaults_reject_invalid_settings_without_partial_writes() {
    let (_directory, api) = new_api();
    let before = get(&api);
    for (index, defaults) in [
        json!({"default_agent": "unknown", "providers": {}}),
        json!({"default_agent": "Codex", "providers": {}}),
        json!({"default_agent": null, "providers": {"codex": {}}}),
        json!({"default_agent": null, "providers": {"codex": {"model": "--flag"}}}),
        json!({"default_agent": null, "providers": {}, "extra": true}),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(
            api.dispatch(
                "settings.set",
                json!({
                    "idempotency_key": format!("defaults-bad-{index}"),
                    "load": {"cpu_percent": 70},
                    "dispatch_defaults": defaults,
                })
            ),
            Err(RpcError::InvalidParams)
        );
        assert_eq!(get(&api), before);
    }
}

#[test]
fn role_choices_refuse_a_non_canonical_agent_and_a_sub_orchestrator_that_is_not_a_chat_agent() {
    let (_directory, api) = new_api();
    let before = get(&api);
    for (index, defaults) in [
        json!({"default_agent": null, "providers": {}, "scout": {"primary": {"agent": "Claude Code", "selection": {}}, "backup": null}}),
        json!({"default_agent": null, "providers": {}, "implementation_backup": {"agent": "claude", "selection": {}}}),
        json!({"default_agent": null, "providers": {}, "sub_orchestrator": {"primary": {"agent": "omp", "selection": {}}, "backup": null}}),
        json!({"default_agent": null, "providers": {}, "sub_orchestrator": {"primary": null, "backup": {"agent": "pi", "selection": {}}}}),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(
            api.dispatch(
                "settings.set",
                json!({
                    "idempotency_key": format!("roles-bad-{index}"),
                    "load": {"cpu_percent": 70},
                    "dispatch_defaults": defaults,
                })
            ),
            Err(RpcError::InvalidParams)
        );
        assert_eq!(get(&api), before);
    }
}

#[test]
fn a_sub_orchestrator_backup_on_the_global_provider_is_refused_while_it_has_no_primary() {
    let (_directory, api) = new_api();
    let before = get(&api);
    // With no Settings default, the Global orchestrator runs Codex first, so Codex cannot back it up.
    assert_eq!(
        api.dispatch(
            "settings.set",
            json!({
                "idempotency_key": "global-backup",
                "load": {"cpu_percent": 70},
                "dispatch_defaults": {
                    "default_agent": null,
                    "providers": {},
                    "sub_orchestrator": {"primary": null, "backup": {"agent": "codex", "selection": {}}},
                },
            })
        ),
        Err(RpcError::InvalidParamsDetail(
            "the sub-orchestrator backup uses the Global default's provider; choose a different provider, or set a sub-orchestrator primary"
                .to_owned()
        ))
    );
    assert_eq!(get(&api), before);
}

#[test]
fn settings_get_returns_limits_and_the_gate_with_no_path() {
    let (directory, api) = new_api();

    let body = get(&api);

    assert_eq!(
        body["load"],
        json!({"cpu_percent": 80, "memory_percent": 85, "disk_percent": 90})
    );
    assert_eq!(body["gate"]["state"], "open");
    assert_eq!(body["gate"]["hold"], Value::Null);
    assert_eq!(
        body["gate"]["meters"],
        json!([
            {"meter": "cpu", "state": "unknown", "reason": "warming_up"},
            {"meter": "memory", "state": "unknown", "reason": "warming_up"},
            {"meter": "disk", "state": "unknown", "reason": "warming_up"},
        ])
    );

    close_gate(&api.config.load);
    let closed = get(&api);
    assert_eq!(closed["gate"]["state"], "closed");
    assert_eq!(
        closed["gate"]["hold"],
        json!({"meter": "cpu", "mean_percent": 95, "limit_percent": 80, "reopen_percent": 70})
    );
    assert_eq!(
        closed["gate"]["meters"][0],
        json!({"meter": "cpu", "state": "mean", "mean_percent": 95})
    );
    assert_eq!(
        closed["gate"]["meters"][1],
        json!({"meter": "memory", "state": "unknown", "reason": "unavailable"})
    );

    api.config
        .load
        .set_limits(LoadLimits::new(100, 85, 90).unwrap());
    assert_eq!(
        get(&api)["gate"]["meters"][0],
        json!({"meter": "cpu", "state": "off"})
    );

    for text in [body.to_string(), closed.to_string()] {
        assert!(!text.contains(directory.path().to_str().unwrap()), "{text}");
        assert!(!text.contains('/') && !text.contains('\\'), "{text}");
    }
    assert_eq!(
        api.dispatch("settings.get", json!({"x": 1})),
        Err(RpcError::InvalidParams)
    );
}

#[test]
fn settings_get_never_changes_the_gate() {
    let (_directory, api) = new_api();
    let load = api.config.load.clone();
    let wakes = Arc::new(AtomicUsize::new(0));
    let seen = wakes.clone();
    load.on_open(move || {
        seen.fetch_add(1, Ordering::SeqCst);
    });
    let t0 = Instant::now();
    for n in 0..5 {
        load.record(cpu(95.0), at(t0, n));
    }
    let before = get(&api);
    for _ in 0..5 {
        assert_eq!(get(&api), before);
    }
    assert_eq!(wakes.load(Ordering::SeqCst), 0);
    // The sampler's next samples, not a poll, report the open to the executor.
    for n in 5..12 {
        load.record(cpu(0.0), at(t0, n));
    }
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
}

#[test]
fn settings_set_changes_the_limits_and_the_gate_reads_them_from_the_next_sample() {
    let (_directory, api) = new_api();
    let load = api.config.load.clone();
    let t0 = Instant::now();
    for n in 0..5 {
        load.record(cpu(85.0), at(t0, n));
    }
    assert_eq!(get(&api)["gate"]["state"], "closed");

    let body = set(&api, "k-1", json!({"cpu_percent": 100, "disk_percent": 70})).unwrap();

    assert_eq!(
        body["load"],
        json!({"cpu_percent": 100, "memory_percent": 85, "disk_percent": 70})
    );
    // No restart and no apply step: the gate is open on the same body.
    assert_eq!(body["gate"]["state"], "open");
    assert_eq!(body["gate"]["meters"][0]["state"], "off");
    load.record(cpu(85.0), at(t0, 5));
    assert_eq!(get(&api)["gate"]["state"], "open");
    // Persisted: the store holds what the gate uses.
    let stored = api.store.orchestrator_settings().unwrap().load;
    assert_eq!((stored.cpu, stored.memory, stored.disk), (100, 85, 70));
}

#[test]
fn settings_set_refuses_values_out_of_range_unknown_fields_and_an_empty_load() {
    let (_directory, api) = new_api();
    let refused = [
        json!({}),
        json!({"cpu_percent": 49}),
        json!({"memory_percent": 101}),
        json!({"disk_percent": 0}),
        json!({"cpu_percent": 85.5}),
        json!({"cpu_percent": "80"}),
        json!({"cpu_percent": -1}),
        json!({"cpu_percent": 256}),
        json!({"cpu_percent": 60, "gpu_percent": 60}),
    ];
    for (index, load) in refused.into_iter().enumerate() {
        assert_eq!(
            set(&api, &format!("k-{index}"), load.clone()),
            Err(RpcError::InvalidParams),
            "{load}"
        );
    }
    assert_eq!(
        api.dispatch(
            "settings.set",
            json!({"idempotency_key": "k-x", "load": {"cpu_percent": 60}, "extra": 1})
        ),
        Err(RpcError::InvalidParams)
    );
    assert_eq!(
        api.dispatch("settings.set", json!({"load": {"cpu_percent": 60}})),
        Err(RpcError::InvalidParams)
    );
    assert_eq!(
        set(&api, "", json!({"cpu_percent": 60})),
        Err(RpcError::InvalidParams)
    );
    // Nothing changed, in the store or the gate.
    assert_eq!(
        api.store.orchestrator_settings().unwrap().load,
        LoadLimits::default()
    );
    assert_eq!(get(&api)["load"]["cpu_percent"], 80);
    // The bounds themselves are allowed.
    assert!(set(&api, "k-low", json!({"cpu_percent": 50})).is_ok());
    assert!(set(&api, "k-high", json!({"cpu_percent": 100})).is_ok());
}

#[test]
fn a_failed_store_write_changes_no_limit() {
    let (_directory, api) = new_api();
    let load = api.config.load.clone();
    close_gate(&load);
    let params: super::settings::LoadParams =
        serde_json::from_value(json!({"cpu_percent": 100})).unwrap();

    let failed = api.adopt(
        Err(StoreError::Io(std::io::Error::other("disk is full"))),
        &params,
    );

    assert_eq!(failed, Err(RpcError::Internal));
    assert_eq!(load.read(Instant::now()).limits, LoadLimits::default());
    assert_eq!(get(&api)["gate"]["state"], "closed");
}

#[test]
fn settings_set_replays_the_same_key_without_a_second_write() {
    let (_directory, api) = new_api();
    let first = set(&api, "k-same", json!({"cpu_percent": 60})).unwrap();
    assert_eq!(first["load"]["cpu_percent"], 60);

    set(&api, "k-other", json!({"cpu_percent": 70})).unwrap();
    let replay = set(&api, "k-same", json!({"cpu_percent": 60})).unwrap();

    // The stored reply, and the later change is not undone.
    assert_eq!(replay, first);
    assert_eq!(api.store.orchestrator_settings().unwrap().load.cpu, 70);
    assert_eq!(get(&api)["load"]["cpu_percent"], 70);
    // The same key with other values is not a replay.
    assert!(set(&api, "k-same", json!({"cpu_percent": 65})).is_err());
    assert_eq!(api.store.orchestrator_settings().unwrap().load.cpu, 70);
}

#[test]
fn settings_set_writes_one_diagnostics_line_with_field_names_and_numbers_only() {
    let (_directory, mut api) = new_api();
    api.config.diagnostics = orchestrator_diagnostics::Diagnostics::memory();

    set(
        &api,
        "k-log",
        json!({"memory_percent": 75, "disk_percent": 100}),
    )
    .unwrap();

    let lines = api.config.diagnostics.lines();
    let changed: Vec<Value> = lines
        .iter()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|line| line["event"] == "settings_changed")
        .collect();
    assert_eq!(changed.len(), 1, "{lines:?}");
    assert_eq!(changed[0]["memory_percent"], "75");
    assert_eq!(changed[0]["disk_percent"], "100");
    let text = changed[0].to_string();
    assert!(
        !text.contains("cpu_percent") && !text.contains("k-log"),
        "{text}"
    );
}

#[test]
fn the_limits_survive_a_daemon_restart() {
    let directory = tempfile::tempdir().unwrap();
    {
        let api = DaemonApi::new(directory.path()).unwrap();
        set(
            &api,
            "k-1",
            json!({"cpu_percent": 55, "memory_percent": 100}),
        )
        .unwrap();
    }

    let api = DaemonApi::new(directory.path()).unwrap();

    assert_eq!(
        get(&api)["load"],
        json!({"cpu_percent": 55, "memory_percent": 100, "disk_percent": 90})
    );
    assert_eq!(api.config.load.read(Instant::now()).limits.cpu, 55);
}

#[test]
fn settings_get_reports_the_feed_and_the_environment_switch_turns_it_off() {
    let (_directory, mut api) = new_api();
    // Unit tests never feed the gate from the real sampler.
    assert!(!api.config.load_feed);
    assert_eq!(get(&api)["feed"], "disabled_by_environment");
    api.config.load_feed = true;
    assert_eq!(get(&api)["feed"], "sampler");

    assert!(load_feed_enabled(None, false));
    assert!(load_feed_enabled(Some("on"), false));
    assert!(!load_feed_enabled(Some("off"), false));
    assert!(!load_feed_enabled(None, true));
}

#[test]
fn settings_are_advertised_as_a_capability() {
    let (_directory, api) = new_api();
    assert!(api.capabilities().contains(&Capability::Settings));
}

fn set_mcp(api: &DaemonApi, key: &str, mcp: Value) -> Result<Value, RpcError> {
    api.dispatch("settings.set", json!({"idempotency_key": key, "mcp": mcp}))
}

#[test]
fn mcp_setting_is_always_present_and_on_by_default() {
    let (_directory, api) = new_api();
    assert_eq!(get(&api)["mcp"], json!({"enabled": true}));
    assert!(api.store.orchestrator_settings().unwrap().mcp.enabled);
}

#[test]
fn mcp_setting_turns_on_and_off_and_leaves_the_other_groups_alone() {
    let (_directory, api) = new_api();
    let before = get(&api);

    let on = set_mcp(&api, "mcp-1", json!({"enabled": true})).unwrap();
    assert_eq!(on["mcp"], json!({"enabled": true}));
    assert!(api.store.orchestrator_settings().unwrap().mcp.enabled);
    for group in ["load", "supervision", "wake_limits", "chat_pr_delivery"] {
        assert_eq!(on[group], before[group], "{group} changed");
    }

    // A change to another group keeps the setting.
    set(&api, "mcp-2", json!({"cpu_percent": 60})).unwrap();
    assert_eq!(get(&api)["mcp"], json!({"enabled": true}));

    let off = set_mcp(&api, "mcp-3", json!({"enabled": false})).unwrap();
    assert_eq!(off["mcp"], json!({"enabled": false}));
}

#[test]
fn mcp_setting_refuses_an_empty_group_a_non_boolean_and_unknown_fields() {
    let (_directory, api) = new_api();
    for (key, mcp) in [
        ("mcp-e", json!({})),
        ("mcp-n", json!({"enabled": null})),
        ("mcp-s", json!({"enabled": "true"})),
        ("mcp-i", json!({"enabled": 1})),
        ("mcp-u", json!({"enabled": true, "tools": ["tasks.get"]})),
    ] {
        assert_eq!(
            set_mcp(&api, key, mcp.clone()),
            Err(RpcError::InvalidParams),
            "{mcp}"
        );
    }
    assert_eq!(get(&api)["mcp"], json!({"enabled": true}));
}

#[test]
fn a_disable_through_settings_set_persists_across_a_daemon_restart_and_later_patches() {
    let directory = tempfile::tempdir().unwrap();
    let api = DaemonApi::new(directory.path()).unwrap();
    set_mcp(&api, "mcp-off", json!({"enabled": false})).unwrap();
    drop(api);

    let api = DaemonApi::new(directory.path()).unwrap();
    assert_eq!(get(&api)["mcp"], json!({"enabled": false}));
    set(&api, "mcp-cpu", json!({"cpu_percent": 60})).unwrap();
    assert_eq!(get(&api)["mcp"], json!({"enabled": false}));
}

#[test]
fn mcp_setting_replays_the_same_key_without_a_second_write() {
    let (_directory, api) = new_api();
    let first = set_mcp(&api, "mcp-r", json!({"enabled": true})).unwrap();
    api.store
        .update_orchestrator_settings(&SettingsPatch {
            mcp: McpPatch {
                enabled: Some(false),
            },
            ..SettingsPatch::default()
        })
        .unwrap();
    let replay = set_mcp(&api, "mcp-r", json!({"enabled": true})).unwrap();
    assert_eq!(replay, first);
    assert!(!api.store.orchestrator_settings().unwrap().mcp.enabled);
}

#[test]
fn orchestrator_rules_round_trip_clear_and_reject_invalid() {
    let (_directory, mut api) = new_api();
    api.config.diagnostics = orchestrator_diagnostics::Diagnostics::memory();

    assert_eq!(get(&api)["orchestrator_rules"], Value::Null);

    let set_body = api
        .dispatch(
            "settings.set",
            json!({
                "idempotency_key": "rules-1",
                "orchestrator_rules": "  Always summarize first.\r\nKeep diffs small.  ",
            }),
        )
        .unwrap();
    assert_eq!(
        set_body["orchestrator_rules"],
        "Always summarize first.\nKeep diffs small."
    );
    assert_eq!(
        get(&api)["orchestrator_rules"],
        "Always summarize first.\nKeep diffs small."
    );
    // Unrelated patch leaves rules untouched.
    set(&api, "rules-keep", json!({"cpu_percent": 60})).unwrap();
    assert_eq!(
        get(&api)["orchestrator_rules"],
        "Always summarize first.\nKeep diffs small."
    );

    // Reject oversized (>4096B) and control characters without mutating stored rules.
    let too_long = "a".repeat(orchestrator_core::rules::MAX_RULES_BYTES + 1);
    for (key, bad) in [
        ("rules-long", too_long),
        ("rules-ctrl", "bad\x00char".to_owned()),
    ] {
        assert_eq!(
            api.dispatch(
                "settings.set",
                json!({"idempotency_key": key, "orchestrator_rules": bad}),
            ),
            Err(RpcError::InvalidParams)
        );
    }
    assert_eq!(
        get(&api)["orchestrator_rules"],
        "Always summarize first.\nKeep diffs small."
    );

    // Whitespace-only clears.
    let cleared_ws = api
        .dispatch(
            "settings.set",
            json!({"idempotency_key": "rules-ws", "orchestrator_rules": "  \r\n\t  "}),
        )
        .unwrap();
    assert_eq!(cleared_ws["orchestrator_rules"], Value::Null);
    assert_eq!(get(&api)["orchestrator_rules"], Value::Null);

    // Set again, then clear with JSON null.
    let updated = api
        .dispatch(
            "settings.set",
            json!({"idempotency_key": "rules-2", "orchestrator_rules": "Second rule"}),
        )
        .unwrap();
    assert_eq!(updated["orchestrator_rules"], "Second rule");
    let cleared_null = api
        .dispatch(
            "settings.set",
            json!({"idempotency_key": "rules-null", "orchestrator_rules": null}),
        )
        .unwrap();
    assert_eq!(cleared_null["orchestrator_rules"], Value::Null);
    assert_eq!(get(&api)["orchestrator_rules"], Value::Null);

    // Logs never leak raw rule text.
    let logs = api.config.diagnostics.lines().join("\n");
    assert!(!logs.contains("Always summarize first"));
    assert!(!logs.contains("Second rule"));
}

#[test]
fn settings_set_stores_the_retention_group_and_settings_get_returns_it() {
    let (_directory, api) = new_api();
    assert_eq!(
        get(&api)["retention"],
        serde_json::to_value(RetentionSettings::default()).unwrap()
    );
    let retention = json!({
        "transcript_days": 30,
        "activity_days": 7,
        "decision_log_days": 90,
        "session_handoffs_keep": 20,
        "brief_versions_keep": 1,
        "finished_task_days": 365,
        "idle_deps_days": 1,
        "idle_worktree_days": 90,
        "database_cap_mb": null,
        "max_live_sessions": 16,
        "session_idle_minutes": 5,
    });
    let saved = api
        .dispatch(
            "settings.set",
            json!({"idempotency_key": "retention-1", "retention": retention}),
        )
        .unwrap();
    assert_eq!(saved["retention"], retention);
    assert_eq!(get(&api)["retention"], retention);
    // A value outside its choices is refused, and the saved group does not change.
    let mut bad = retention.clone();
    bad["transcript_days"] = json!(5);
    assert_eq!(
        api.dispatch(
            "settings.set",
            json!({"idempotency_key": "retention-2", "retention": bad}),
        ),
        Err(RpcError::InvalidParams)
    );
    // A partial object (even with a valid field or missing nullable key) is refused so defaults
    // cannot silently overwrite unlimited/disabled values.
    assert_eq!(
        api.dispatch(
            "settings.set",
            json!({"idempotency_key": "retention-3", "retention": {"max_live_sessions": 8}}),
        ),
        Err(RpcError::InvalidParams)
    );
    let mut missing_nullable = retention.clone();
    missing_nullable
        .as_object_mut()
        .unwrap()
        .remove("database_cap_mb");
    assert_eq!(
        api.dispatch(
            "settings.set",
            json!({"idempotency_key": "retention-4", "retention": missing_nullable}),
        ),
        Err(RpcError::InvalidParams)
    );
    assert_eq!(get(&api)["retention"], retention);
}

#[test]
fn cloud_first_is_off_by_default_and_can_be_changed_without_touching_overflow() {
    let directory = tempfile::tempdir().unwrap();
    let api = DaemonApi::new(directory.path()).unwrap();
    assert_eq!(get(&api)["cloud_first"], false);
    let overflow = get(&api)["cloud_overflow"].clone();
    let enabled = api
        .dispatch(
            "settings.set",
            json!({"idempotency_key": "cloud-first-on", "cloud_first": true}),
        )
        .unwrap();
    assert_eq!(enabled["cloud_first"], true);
    assert_eq!(enabled["cloud_overflow"], overflow);
    drop(api);

    let restarted = DaemonApi::new(directory.path()).unwrap();
    assert_eq!(get(&restarted)["cloud_first"], true);
    let disabled = restarted
        .dispatch(
            "settings.set",
            json!({"idempotency_key": "cloud-first-off", "cloud_first": false}),
        )
        .unwrap();
    assert_eq!(disabled["cloud_first"], false);
    assert_eq!(disabled["cloud_overflow"], overflow);
}

#[test]
fn the_unattended_worker_and_auto_pr_settings_round_trip_apply_live_and_survive_a_restart() {
    let directory = tempfile::tempdir().unwrap();
    let api = DaemonApi::new(directory.path()).unwrap();
    let defaults = get(&api);
    assert_eq!(defaults["unattended_pr_tasks"], false);
    assert_eq!(defaults["unattended_full_permission"], false);
    assert_eq!(defaults["default_task_permission"], "auto");
    assert_eq!(
        defaults["worker_limits"],
        json!({"max_concurrent_workers": 10, "max_workers_per_project": 10})
    );
    assert_eq!(defaults["auto_create_pull_requests"], true);
    assert_eq!(defaults["work_paused"], false);

    api.dispatch(
        "settings.set",
        json!({
            "idempotency_key": "worker-1",
            "unattended_pr_tasks": true,
            "unattended_full_permission": true,
            "default_task_permission": "full",
            "worker_limits": {"max_concurrent_workers": 3, "max_workers_per_project": 2},
            "auto_create_pull_requests": false,
            "work_paused": true,
        }),
    )
    .unwrap();
    let saved = get(&api);
    assert_eq!(saved["unattended_pr_tasks"], true);
    assert_eq!(saved["unattended_full_permission"], true);
    assert_eq!(saved["default_task_permission"], "full");
    assert_eq!(
        saved["worker_limits"],
        json!({"max_concurrent_workers": 3, "max_workers_per_project": 2})
    );
    assert_eq!(saved["auto_create_pull_requests"], false);
    assert_eq!(saved["work_paused"], true);
    // The running scheduler takes the new pair at its next pass, with no restart.
    let limits = api.config.limits.get();
    assert_eq!(
        (
            limits.max_concurrent_workers(),
            limits.max_workers_per_project()
        ),
        (3, 2)
    );
    assert_eq!(
        api.unattended_policy().unwrap(),
        orchestrator_core::orchestrator_action::UnattendedTaskPolicy {
            allow_pull_request: true,
            allow_full_permission: true,
            default_permission: PermissionLevel::Full,
        }
    );

    // A restart reads the saved pair before anything can start a task.
    drop(api);
    let restarted = DaemonApi::new(directory.path()).unwrap();
    let limits = restarted.config.limits.get();
    assert_eq!(
        (
            limits.max_concurrent_workers(),
            limits.max_workers_per_project()
        ),
        (3, 2)
    );
    assert_eq!(get(&restarted)["default_task_permission"], "full");
    assert_eq!(get(&restarted)["work_paused"], true);

    // Refused before anything is written: Extended is never a default, and a limit is 1 to 64.
    for (n, fields) in [
        json!({"default_task_permission": "extended"}),
        json!({"worker_limits": {"max_concurrent_workers": 0, "max_workers_per_project": 2}}),
        json!({"worker_limits": {"max_concurrent_workers": 3, "max_workers_per_project": 65}}),
    ]
    .into_iter()
    .enumerate()
    {
        let mut params = fields;
        params["idempotency_key"] = json!(format!("refused-{n}"));
        assert_eq!(
            restarted.dispatch("settings.set", params),
            Err(RpcError::InvalidParams),
            "case {n}"
        );
    }
    assert_eq!(get(&restarted)["default_task_permission"], "full");
    assert_eq!(
        get(&restarted)["worker_limits"],
        json!({"max_concurrent_workers": 3, "max_workers_per_project": 2})
    );
}

#[test]
fn the_pull_request_resume_caps_default_to_three_and_ten_and_refuse_values_outside_one_to_fifty() {
    let (_directory, api) = new_api();
    assert_eq!(get(&api)["pr_resume_max_per_check"], 3);
    assert_eq!(get(&api)["pr_resume_max_per_pr"], 10);

    api.dispatch(
        "settings.set",
        json!({
            "idempotency_key": "caps-1",
            "pr_resume_max_per_check": 5,
            "pr_resume_max_per_pr": 20,
        }),
    )
    .unwrap();
    assert_eq!(get(&api)["pr_resume_max_per_check"], 5);
    assert_eq!(get(&api)["pr_resume_max_per_pr"], 20);

    for (n, fields) in [
        json!({"pr_resume_max_per_check": 0}),
        json!({"pr_resume_max_per_check": 51}),
        json!({"pr_resume_max_per_pr": 0}),
        json!({"pr_resume_max_per_pr": 51}),
    ]
    .into_iter()
    .enumerate()
    {
        let mut params = fields;
        params["idempotency_key"] = json!(format!("caps-refused-{n}"));
        assert_eq!(
            api.dispatch("settings.set", params),
            Err(RpcError::InvalidParams),
            "case {n}"
        );
    }
    assert_eq!(get(&api)["pr_resume_max_per_check"], 5);
    assert_eq!(get(&api)["pr_resume_max_per_pr"], 20);
}

#[test]
fn question_stance_defaults_to_always_ask_user_and_round_trips_all_levels() {
    let (_directory, api) = new_api();
    assert_eq!(get(&api)["question_stance"], "always_ask_user");
    for (index, stance) in [
        "always_decide",
        "escalate_uncertain",
        "decide_when_confident",
        "always_ask_user",
    ]
    .iter()
    .enumerate()
    {
        let saved = api
            .dispatch(
                "settings.set",
                json!({
                    "idempotency_key": format!("stance-{index}"),
                    "question_stance": stance,
                }),
            )
            .unwrap();
        assert_eq!(saved["question_stance"], *stance);
        assert_eq!(get(&api)["question_stance"], *stance);
    }
    assert_eq!(
        api.dispatch(
            "settings.set",
            json!({"idempotency_key": "stance-bad", "question_stance": "nope"}),
        ),
        Err(RpcError::InvalidParams)
    );
}

#[test]
fn the_low_battery_threshold_is_off_by_default_round_trips_and_refuses_values_outside_five_to_ninety_five(
) {
    let directory = tempfile::tempdir().unwrap();
    let api = DaemonApi::new(directory.path()).unwrap();
    assert_eq!(get(&api)["low_battery_threshold_percent"], Value::Null);
    assert_eq!(get(&api)["low_battery"]["paused"], false);

    for (n, percent) in [4, 96].into_iter().enumerate() {
        let key = format!("battery-refused-{n}");
        assert_eq!(
            api.dispatch(
                "settings.set",
                json!({"idempotency_key": key, "low_battery_threshold_percent": percent}),
            ),
            Err(RpcError::InvalidParams)
        );
    }
    assert_eq!(get(&api)["low_battery_threshold_percent"], Value::Null);

    api.dispatch(
        "settings.set",
        json!({"idempotency_key": "battery-set", "low_battery_threshold_percent": 5}),
    )
    .unwrap();
    assert_eq!(get(&api)["low_battery_threshold_percent"], 5);
    api.dispatch(
        "settings.set",
        json!({"idempotency_key": "battery-off", "low_battery_threshold_percent": null}),
    )
    .unwrap();
    assert_eq!(get(&api)["low_battery_threshold_percent"], Value::Null);
}

#[test]
fn cloud_defaults_round_trip_validate_and_survive_dispatch_defaults_updates() {
    let directory = tempfile::tempdir().unwrap();
    let api = DaemonApi::new(directory.path()).unwrap();
    assert_eq!(
        get(&api)["cloud_defaults"],
        json!({
            "harness": "deepagents",
            "model": null,
            "effort": null,
            "default_model": "gemini-3.8-flash",
            "default_effort": "medium",
            "models": [
                "gemini-3.8-flash",
                "gemini-4-neon",
                "gemini-4-hydrogen",
                "gemini-4-carbon",
                "gemini-4-carbon-cyber-permissive",
                "gemini-4-argon",
                "gemini-3.7-flash",
                "gemini-3.6-flash",
                "gemini-3.5-flash-lite",
                "gemini-3.5-flash",
                "gemini-3.1-flash-lite",
            ],
            "efforts": ["low", "medium", "high"],
        })
    );

    for (n, body) in [
        json!({}),
        json!({"model": "gpt-6-luna"}),
        json!({"effort": "xhigh"}),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(
            api.dispatch(
                "settings.set",
                json!({"idempotency_key": format!("cloud-bad-{n}"), "cloud_defaults": body}),
            ),
            Err(RpcError::InvalidParams)
        );
    }

    api.dispatch(
        "settings.set",
        json!({"idempotency_key": "cloud-set-1", "cloud_defaults": {"model": "gemini-3.8-flash", "effort": "high"}}),
    )
    .unwrap();
    assert_eq!(get(&api)["cloud_defaults"]["model"], "gemini-3.8-flash");
    assert_eq!(get(&api)["cloud_defaults"]["effort"], "high");

    // Updating local dispatch_defaults without cloud_defaults preserves saved cloud defaults.
    api.dispatch(
        "settings.set",
        json!({"idempotency_key": "dispatch-preserve", "dispatch_defaults": {"default_agent": null, "providers": {}}}),
    )
    .unwrap();
    assert_eq!(get(&api)["cloud_defaults"]["model"], "gemini-3.8-flash");
    assert_eq!(get(&api)["cloud_defaults"]["effort"], "high");

    // Clearing one field leaves the other intact; clearing both resets to null.
    api.dispatch(
        "settings.set",
        json!({"idempotency_key": "cloud-clear-model", "cloud_defaults": {"model": null}}),
    )
    .unwrap();
    assert_eq!(get(&api)["cloud_defaults"]["model"], Value::Null);
    assert_eq!(get(&api)["cloud_defaults"]["effort"], "high");

    api.dispatch(
        "settings.set",
        json!({"idempotency_key": "cloud-clear-effort", "cloud_defaults": {"effort": null}}),
    )
    .unwrap();
    assert_eq!(get(&api)["cloud_defaults"]["effort"], Value::Null);
}
