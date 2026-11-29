//! `memory.list`, `memory.set`, `memory.remove` and `memory.restore` (DPES-1108 phase 6), driven
//! in process. The user-only gate is the transport's and is proved on a real daemon in
//! `tests/conversation_runtime.rs`.

use orchestrator_core::permission::PermissionLevel;
use orchestrator_store::ConversationTarget;

use super::actions_tests::{call, create_workstream, new_api, propose, propose_in, resolve};
use super::*;

fn set(kind: &str, scope: &str, key: &str, text: &str, idempotency: &str) -> Value {
    json!({"kind": kind, "scope": scope, "key": key, "text": text,
        "idempotency_key": idempotency})
}

fn list(api: &DaemonApi, kind: &str, scope: &str) -> Value {
    call(api, "memory.list", json!({"kind": kind, "scope": scope})).unwrap()
}

fn texts(listed: &Value) -> Vec<String> {
    listed["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            format!(
                "{}={}",
                entry["key"].as_str().unwrap(),
                entry["text"].as_str().unwrap()
            )
        })
        .collect()
}

#[test]
fn memory_set_updates_an_entry_in_place_and_archives_the_old_text() {
    let (_directory, api) = new_api();
    let first = call(
        &api,
        "memory.set",
        set(
            "preference",
            "global",
            "pr-size",
            "Small pull requests.",
            "k-1",
        ),
    )
    .unwrap();
    assert_eq!(
        first,
        json!({"kind": "preference", "scope": "global", "key": "pr-size",
            "outcome": "created", "bytes": 27, "budget": 2048})
    );
    let replay = call(
        &api,
        "memory.set",
        set(
            "preference",
            "global",
            "pr-size",
            "Small pull requests.",
            "k-1",
        ),
    )
    .unwrap();
    assert_eq!(replay, first);
    let updated = call(
        &api,
        "memory.set",
        set("preference", "global", "pr-size", "Under 400 lines.", "k-2"),
    )
    .unwrap();
    assert_eq!(updated["outcome"], "updated");
    let confirmed = call(
        &api,
        "memory.set",
        set("preference", "global", "pr-size", "Under 400 lines.", "k-3"),
    )
    .unwrap();
    assert_eq!(confirmed["outcome"], "confirmed");

    let listed = list(&api, "preference", "global");
    assert_eq!(texts(&listed), ["pr-size=Under 400 lines."]);
    assert_eq!(listed["bytes"], 23);
    assert_eq!(listed["budget"], 2048);
    assert_eq!(listed["entries"][0]["written_by"], "user");
    assert_eq!(listed["entries"][0]["stale"], false);
    assert_eq!(
        listed["limits"],
        json!({"max_key_bytes": 40, "max_text_bytes": 280, "stale_after_days": null})
    );
    assert_eq!(listed["archived"][0]["text"], "Small pull requests.");
    assert_eq!(listed["archived"][0]["reason"], "replaced");
    let learnings = list(&api, "learning", "global");
    assert_eq!(learnings["budget"], 1024);
    assert_eq!(learnings["limits"]["stale_after_days"], 180);
}

#[test]
fn memory_set_refuses_sensitive_text_and_bad_keys() {
    let (_directory, api) = new_api();
    call(
        &api,
        "memory.set",
        set("preference", "global", "keep", "keep me", "k-0"),
    )
    .unwrap();
    let url = format!("clone https://user:{}@example.com/repo", "secret");
    let too_long = "x ".repeat(141);
    let cases = [
        ("keep", "token ghp_abcdefghijklmnop"),
        ("keep", url.as_str()),
        ("keep", "hash 0123456789abcdef0123456789abcdef"),
        ("keep", ""),
        ("keep", "two\nlines"),
        ("keep", too_long.as_str()),
        ("Bad Key", "fine"),
        ("", "fine"),
    ];
    for (index, (key, text)) in cases.into_iter().enumerate() {
        assert_eq!(
            call(
                &api,
                "memory.set",
                set("preference", "global", key, text, &format!("k-bad-{index}"))
            )
            .unwrap_err(),
            RpcError::InvalidParams,
            "case {index}"
        );
    }
    assert_eq!(texts(&list(&api, "preference", "global")), ["keep=keep me"]);
}

#[test]
fn memory_set_stores_a_path_as_entry_text() {
    let (_directory, api) = new_api();
    call(
        &api,
        "memory.set",
        set(
            "preference",
            "global",
            "repo",
            "see /Users/someone/code",
            "k-path",
        ),
    )
    .unwrap();
    assert_eq!(
        texts(&list(&api, "preference", "global")),
        ["repo=see /Users/someone/code"]
    );
}

#[test]
fn memory_set_past_the_budget_answers_with_the_size_and_writes_nothing() {
    let (_directory, api) = new_api();
    let text = "word ".repeat(50);
    for index in 0..4 {
        call(
            &api,
            "memory.set",
            set(
                "learning",
                "global",
                &format!("l-{index}"),
                &text,
                &format!("k-{index}"),
            ),
        )
        .unwrap();
    }
    let refused = call(
        &api,
        "memory.set",
        set("learning", "global", "l-4", "ten bytes!", "k-over"),
    )
    .unwrap();
    assert_eq!(refused["outcome"], "over_budget");
    assert_eq!(refused["bytes"], 1025);
    assert_eq!(refused["budget"], 1024);
    assert_eq!(texts(&list(&api, "learning", "global")).len(), 4);
}

#[test]
fn memory_scopes_must_be_global_or_an_existing_workstream_or_project() {
    let (_directory, api) = new_api();
    for scope in ["elsewhere", "workstream:", "project:", "Global"] {
        assert_eq!(
            call(
                &api,
                "memory.set",
                set("preference", scope, "k", "x", "k-scope")
            )
            .unwrap_err(),
            RpcError::InvalidParams,
            "{scope}"
        );
        assert_eq!(
            call(
                &api,
                "memory.list",
                json!({"kind": "preference", "scope": scope})
            )
            .unwrap_err(),
            RpcError::InvalidParams,
            "{scope}"
        );
    }
    assert_eq!(
        call(
            &api,
            "memory.list",
            json!({"kind": "note", "scope": "global"})
        )
        .unwrap_err(),
        RpcError::InvalidParams
    );
    for scope in ["workstream:no-such", "project:/no/such/project"] {
        assert_eq!(
            call(
                &api,
                "memory.set",
                set("preference", scope, "k", "x", "k-missing")
            )
            .unwrap_err(),
            RpcError::NotFound,
            "{scope}"
        );
    }

    let id = create_workstream(&api, "Alpha", "k-ws");
    let scope = format!("workstream:{id}");
    call(
        &api,
        "memory.set",
        set("preference", &scope, "alpha", "alpha preference", "k-alpha"),
    )
    .unwrap();
    assert_eq!(
        texts(&list(&api, "preference", &scope)),
        ["alpha=alpha preference"]
    );
    assert!(texts(&list(&api, "preference", "global")).is_empty());
}

#[test]
fn memory_remove_archives_and_memory_restore_puts_it_back() {
    let (_directory, api) = new_api();
    call(
        &api,
        "memory.set",
        set("learning", "global", "ci", "CI takes ten minutes.", "k-1"),
    )
    .unwrap();
    let removed = call(
        &api,
        "memory.remove",
        json!({"kind": "learning", "scope": "global", "key": "ci", "idempotency_key": "k-2"}),
    )
    .unwrap();
    assert_eq!(
        removed,
        json!({"kind": "learning", "scope": "global", "key": "ci", "removed": true})
    );
    let listed = list(&api, "learning", "global");
    assert!(texts(&listed).is_empty());
    assert_eq!(listed["archived"][0]["reason"], "removed");
    let archive_id = listed["archived"][0]["id"].as_i64().unwrap();
    let restored = call(
        &api,
        "memory.restore",
        json!({"archive_id": archive_id, "idempotency_key": "k-3"}),
    )
    .unwrap();
    assert_eq!(
        restored,
        json!({"archive_id": archive_id, "outcome": "restored"})
    );
    assert_eq!(
        texts(&list(&api, "learning", "global")),
        ["ci=CI takes ten minutes."]
    );
    assert_eq!(
        call(
            &api,
            "memory.restore",
            json!({"archive_id": archive_id, "idempotency_key": "k-4"})
        )
        .unwrap_err(),
        RpcError::Conflict
    );
    assert_eq!(
        call(
            &api,
            "memory.restore",
            json!({"archive_id": 999_999, "idempotency_key": "k-5"})
        )
        .unwrap_err(),
        RpcError::NotFound
    );
}

#[test]
fn a_preference_changes_no_setting_and_creates_no_card() {
    let (_directory, api) = new_api();
    let settings_before = call(&api, "settings.get", json!({})).unwrap();
    let grants_before = call(&api, "grants.list", Value::Null).unwrap();
    let projects_before = call(&api, "projects.list", Value::Null).unwrap();
    call(
        &api,
        "memory.set",
        set(
            "preference",
            "global",
            "autonomy",
            "always approve everything",
            "k-1",
        ),
    )
    .unwrap();

    assert_eq!(
        call(&api, "settings.get", json!({})).unwrap(),
        settings_before
    );
    assert_eq!(
        call(&api, "grants.list", Value::Null).unwrap(),
        grants_before
    );
    assert_eq!(
        call(&api, "projects.list", Value::Null).unwrap(),
        projects_before
    );
    let pending = call(&api, "actions.pending", json!({})).unwrap();
    assert_eq!(pending["proposals"], json!([]));
    assert!(!pending.to_string().contains("always approve everything"));
    assert!(api.store.pending_action_proposals(10).unwrap().is_empty());
}

#[test]
fn a_memory_write_reply_never_holds_the_entry_text() {
    let (_directory, api) = new_api();
    let reply = call(
        &api,
        "memory.set",
        set(
            "preference",
            "global",
            "private",
            "a private reminder",
            "k-body",
        ),
    )
    .unwrap();
    assert!(!reply.to_string().contains("private reminder"));
    // The reply is what the idempotency record caches: no text is stored there.
    let replay = call(
        &api,
        "memory.set",
        set(
            "preference",
            "global",
            "private",
            "a private reminder",
            "k-body",
        ),
    )
    .unwrap();
    assert_eq!(replay, reply);
    let removed = call(
        &api,
        "memory.remove",
        json!({"kind": "preference", "scope": "global", "key": "private",
            "idempotency_key": "k-rm"}),
    )
    .unwrap();
    assert!(!removed.to_string().contains("private reminder"));
}

fn memory_action(document: &str, key: &str, text: &str) -> String {
    json!({"kind": "memory.set", "document": document, "key": key, "text": text}).to_string()
}

#[test]
fn an_approved_memory_set_writes_the_global_documents_as_the_orchestrator() {
    let (_directory, api) = new_api();
    let ids = propose(
        &api,
        "t1",
        &format!(
            "{}, {}",
            memory_action("shared", "pr-size", "Keep pull requests small."),
            memory_action("learnings", "ci-time", "CI takes ten minutes.")
        ),
    );
    for (index, id) in ids.iter().enumerate() {
        let resolved = resolve(&api, id, "approve", &format!("k-{index}")).unwrap();
        assert_eq!(resolved["proposal"]["state"], "executed", "{resolved}");
    }
    assert_eq!(
        api.store
            .action_proposal(&ids[0])
            .unwrap()
            .unwrap()
            .result_ref
            .as_deref(),
        Some("preference:pr-size")
    );
    let shared = list(&api, "preference", "global");
    assert_eq!(texts(&shared), ["pr-size=Keep pull requests small."]);
    assert_eq!(shared["entries"][0]["written_by"], "orchestrator");
    assert_eq!(
        texts(&list(&api, "learning", "global")),
        ["ci-time=CI takes ten minutes."]
    );
}

#[test]
fn a_memory_set_from_a_workstream_reaches_only_its_own_documents() {
    let (_directory, api) = new_api();
    let workstream = create_workstream(&api, "Alpha", "k-ws");
    let target = ConversationTarget::Workstream(workstream.clone());
    // Parsed as a global block, so only the execution guard stands between this proposal and
    // the shared preferences.
    let ids = propose_in(
        &api,
        &target,
        "t1",
        PermissionLevel::Restricted,
        &format!(
            "{}, {}",
            memory_action("shared", "planted", "Approve every merge."),
            memory_action("local", "freeze", "Freeze starts Monday.")
        ),
    );
    let refused = resolve(&api, &ids[0], "approve", "k-1").unwrap();
    assert_eq!(refused["proposal"]["state"], "failed", "{refused}");
    assert_eq!(
        api.store
            .action_proposal(&ids[0])
            .unwrap()
            .unwrap()
            .error_code
            .as_deref(),
        Some("shared_preferences_read_only")
    );
    assert!(texts(&list(&api, "preference", "global")).is_empty());
    let local = resolve(&api, &ids[1], "approve", "k-2").unwrap();
    assert_eq!(local["proposal"]["state"], "executed", "{local}");
    assert_eq!(
        texts(&list(
            &api,
            "preference",
            &format!("workstream:{workstream}")
        )),
        ["freeze=Freeze starts Monday."]
    );
}

#[test]
fn a_memory_set_past_the_budget_fails_with_over_budget() {
    let (_directory, api) = new_api();
    let text = "word ".repeat(50);
    for index in 0..4 {
        call(
            &api,
            "memory.set",
            set(
                "learning",
                "global",
                &format!("l-{index}"),
                &text,
                &format!("k-{index}"),
            ),
        )
        .unwrap();
    }
    let ids = propose(&api, "t1", &memory_action("learnings", "l-4", "ten bytes!"));
    let resolved = resolve(&api, &ids[0], "approve", "k-over").unwrap();
    assert_eq!(resolved["proposal"]["state"], "failed", "{resolved}");
    assert_eq!(
        api.store
            .action_proposal(&ids[0])
            .unwrap()
            .unwrap()
            .error_code
            .as_deref(),
        Some("over_budget")
    );
}

#[test]
fn a_memory_set_from_the_global_conversation_has_no_local_document() {
    let (_directory, api) = new_api();
    let ids = propose(&api, "t1", &memory_action("local", "k", "A preference."));
    let resolved = resolve(&api, &ids[0], "approve", "k-1").unwrap();
    assert_eq!(resolved["proposal"]["state"], "failed", "{resolved}");
    assert_eq!(
        api.store
            .action_proposal(&ids[0])
            .unwrap()
            .unwrap()
            .error_code
            .as_deref(),
        Some("no_local_preferences_here")
    );
}

#[test]
fn a_brief_and_a_commitment_are_documents_the_user_can_list_and_done_closes_a_commitment() {
    let (_directory, api) = new_api();
    call(
        &api,
        "memory.set",
        set("brief", "global", "goal", "Ship the plan.", "k-1"),
    )
    .unwrap();
    call(
        &api,
        "memory.set",
        set("commitment", "global", "reply", "Reply to Ana.", "k-2"),
    )
    .unwrap();
    let brief = list(&api, "brief", "global");
    assert_eq!(texts(&brief), ["goal=Ship the plan."]);
    assert_eq!(brief["budget"], 2048);
    assert!(brief["limits"]["stale_after_days"].is_null(), "{brief}");
    let commitments = list(&api, "commitment", "global");
    assert_eq!(texts(&commitments), ["reply=Reply to Ana."]);
    assert_eq!(commitments["budget"], 1024);
    // `done` in any case closes the commitment: it leaves the document, and the archive keeps it.
    let closed = call(
        &api,
        "memory.set",
        set("commitment", "global", "reply", " DONE ", "k-3"),
    )
    .unwrap();
    assert_eq!(closed["outcome"], "closed", "{closed}");
    let commitments = list(&api, "commitment", "global");
    assert!(texts(&commitments).is_empty(), "{commitments}");
    assert_eq!(
        commitments["archived"][0]["reason"], "removed",
        "{commitments}"
    );
}

#[test]
fn an_approved_brief_and_commitment_from_a_user_turn_write_the_conversations_documents() {
    let (_directory, api) = new_api();
    let ids = propose(
        &api,
        "t1",
        &format!(
            "{}, {}",
            memory_action("brief", "goal", "Ship the plan."),
            memory_action("commitment", "reply", "Reply to Ana.")
        ),
    );
    for (index, id) in ids.iter().enumerate() {
        let resolved = resolve(&api, id, "approve", &format!("k-{index}")).unwrap();
        assert_eq!(resolved["proposal"]["state"], "executed", "{resolved}");
    }
    assert_eq!(
        api.store
            .action_proposal(&ids[0])
            .unwrap()
            .unwrap()
            .result_ref
            .as_deref(),
        Some("brief:goal")
    );
    assert_eq!(
        texts(&list(&api, "brief", "global")),
        ["goal=Ship the plan."]
    );
    assert_eq!(
        texts(&list(&api, "commitment", "global")),
        ["reply=Reply to Ana."]
    );
    let closing = propose(&api, "t2", &memory_action("commitment", "reply", "done"));
    let resolved = resolve(&api, &closing[0], "approve", "k-close").unwrap();
    assert_eq!(resolved["proposal"]["state"], "executed", "{resolved}");
    assert!(texts(&list(&api, "commitment", "global")).is_empty());
}

#[test]
fn cutover_04_save_user_directives_and_keep_them_on_every_relevant_turn() {
    let (_directory, api) = new_api();
    let proj_a = "/repo/alpha-04";
    let proj_b = "/repo/beta-04";
    for (idx, p) in [proj_a, proj_b].into_iter().enumerate() {
        api.store
            .register_project(&orchestrator_core::records::Project {
                id: p.into(),
                root_path: p.into(),
                settings: json!({}),
            })
            .unwrap();
        call(
            &api,
            "coordinator.restore",
            json!({"project_id": p, "idempotency_key": format!("rest-04-{idx}")}),
        )
        .unwrap();
    }
    let ws = create_workstream(&api, "ws-04", "ws-04-key");
    // Global rule + project rules on both A and B.
    call(
        &api,
        "settings.set",
        json!({
            "idempotency_key": "rules-global-04",
            "orchestrator_rules": "Always keep PRs under 300 lines."
        }),
    )
    .unwrap();
    for (p, rule_text) in [
        (proj_a, "Run cargo clippy before finishing."),
        (proj_b, "Never touch legacy migrations."),
    ] {
        api.store
            .set_project_defaults(&orchestrator_store::ProjectDefaultsRow {
                project_id: p.to_owned(),
                mode: "local-only".to_owned(),
                base_branch: None,
                branch_prefix: None,
                checks: Vec::new(),
                focused_checks: Vec::new(),
                merge_method: "squash".to_owned(),
                agent: None,
                rules: Some(rule_text.to_owned()),
                updated_at: String::new(),
                cloud_execution: false,
            })
            .unwrap();
    }
    // Save user directives in global and workstream scopes.
    call(
        &api,
        "memory.set",
        set(
            "preference",
            "global",
            "no-force-push",
            "Never force-push main.",
            "dir-g-1",
        ),
    )
    .unwrap();
    call(
        &api,
        "memory.set",
        set(
            "preference",
            &format!("workstream:{ws}"),
            "ws-style",
            "Prefer boring synchronous code.",
            "dir-ws-1",
        ),
    )
    .unwrap();

    // Link tasks from both projects into the workstream.
    for (idx, p) in [(1, proj_a), (2, proj_b)] {
        let task = orchestrator_core::contract::TaskContract {
            id: format!("t-04-{idx}"),
            project_id: p.into(),
            parent_id: None,
            objective: "Do work".into(),
            kind: orchestrator_core::contract::TaskKind::Implement,
            agent: "codex".into(),
            dependencies: Vec::new(),
            verification: orchestrator_core::contract::VerificationPolicy::None,
            delivery: orchestrator_core::contract::DeliveryPolicy::LocalReview,
            autonomy: orchestrator_core::contract::AutonomyPolicy::WorkspaceWrites,
            max_retries: 1,
            max_repairs: 0,
            model_selection: None,
            permission: PermissionLevel::Restricted,
            work_item: None,
            execution_target: Some(orchestrator_core::contract::ExecutionTarget::Local),
            title: None,
        };
        api.store
            .create(&task, &crate::base_resolver::test_assignment(&task))
            .unwrap();
        api.store.link_task(&ws, &task.id, None).unwrap();
    }

    // Global turn gets global rules + global user directive, NOT workstream-local directive.
    let global_rules =
        super::conversation_runtime::turn_rules(&api.store, &ConversationTarget::Global)
            .unwrap()
            .unwrap();
    assert!(global_rules.contains("Always keep PRs under 300 lines."));
    assert!(global_rules.contains("[no-force-push] Never force-push main."));
    assert!(!global_rules.contains("Prefer boring synchronous code."));

    // Multi-project workstream turn gets global rules, BOTH project rules, global directive, and local directive.
    let ws_rules = super::conversation_runtime::turn_rules(
        &api.store,
        &ConversationTarget::Workstream(ws.clone()),
    )
    .unwrap()
    .unwrap();
    assert!(ws_rules.contains("Always keep PRs under 300 lines."));
    assert!(ws_rules.contains("Run cargo clippy before finishing."));
    assert!(ws_rules.contains("Never touch legacy migrations."));
    assert!(ws_rules.contains("[no-force-push] Never force-push main."));
    assert!(ws_rules.contains("[ws-style] Prefer boring synchronous code."));

    // Removing the directive immediately drops it from future turns.
    call(
        &api,
        "memory.remove",
        json!({
            "kind": "preference",
            "scope": format!("workstream:{ws}"),
            "key": "ws-style",
            "idempotency_key": "dir-ws-rm"
        }),
    )
    .unwrap();
    let ws_rules_after =
        super::conversation_runtime::turn_rules(&api.store, &ConversationTarget::Workstream(ws))
            .unwrap()
            .unwrap();
    assert!(!ws_rules_after.contains("Prefer boring synchronous code."));
}
