//! `knowledge.list`, `knowledge.get`, `knowledge.set`, `knowledge.confirm`, `knowledge.remove` and
//! `knowledge.restore` (DPES-1108), and the knowledge actions, driven in process. The user-only gate
//! is the transport's and is proved on a real daemon in `tests/conversation_runtime.rs`.

use orchestrator_core::knowledge::{
    DocumentKind, REPOSITORY_BUDGET_BYTES, WORKSTREAM_BUDGET_BYTES,
};
use orchestrator_core::memory::{MemoryKind, MemoryScope};
use orchestrator_core::permission::PermissionLevel;
use orchestrator_core::records::Project;
use orchestrator_store::{
    ConversationTarget, DocumentInput, DocumentWriter, MemoryWriter, ProposalState, SqliteStore,
};

use super::actions::project_code;
use super::actions_task_tests::{register_project, ALPHA};
use super::actions_tests::{
    call, create_workstream, new_api, proposal, propose, propose_in, resolve,
};
use super::*;

fn set(workstream: &str, key: &str, kind: &str, body: &str, idempotency: &str) -> Value {
    json!({"workstream_id": workstream, "key": key, "kind": kind, "title": "Title",
        "summary": "Summary.", "body": body, "idempotency_key": idempotency})
}

fn action_set(workstream: &str, key: &str, kind: &str, body: &str) -> String {
    json!({"kind": "knowledge.set", "workstream_id": workstream, "document": kind, "key": key,
        "title": "Title", "summary": "Summary.", "body": body})
    .to_string()
}

fn action_set_by_ref(reference: &str, key: &str, body: &str) -> String {
    json!({"kind": "knowledge.set", "workstream_ref": reference, "key": key,
        "title": "Title", "summary": "Summary.", "body": body})
    .to_string()
}

/// Words, not one unbroken run: 32 letters or digits in a row read as a token.
fn prose(bytes: usize) -> String {
    "word ".repeat(bytes / 5 + 1)[..bytes].to_owned()
}

fn listed(api: &DaemonApi, workstream: &str) -> Value {
    call(api, "knowledge.list", json!({"workstream_id": workstream})).unwrap()
}

fn keys(listed: &Value) -> Vec<String> {
    listed["documents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|document| document["key"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn a_write_creates_updates_confirms_and_archives_the_replaced_version() {
    let (_directory, api) = new_api();
    let workstream = create_workstream(&api, "Alpha", "w-1");
    let body = "Under 400 lines.";
    let created = call(
        &api,
        "knowledge.set",
        set(&workstream, "pr-size", "reference", body, "k-1"),
    )
    .unwrap();
    assert_eq!(created["outcome"], "created", "{created}");
    assert_eq!(
        created["bytes"],
        json!(36),
        "key, title, summary and body bytes"
    );
    assert_eq!(created["budget"], json!(WORKSTREAM_BUDGET_BYTES));
    let updated = call(
        &api,
        "knowledge.set",
        set(
            &workstream,
            "pr-size",
            "reference",
            "Under 300 lines.",
            "k-2",
        ),
    )
    .unwrap();
    assert_eq!(updated["outcome"], "updated", "{updated}");
    let confirmed = call(
        &api,
        "knowledge.set",
        set(
            &workstream,
            "pr-size",
            "reference",
            "Under 300 lines.",
            "k-3",
        ),
    )
    .unwrap();
    assert_eq!(confirmed["outcome"], "confirmed", "{confirmed}");
    for reply in [&created, &updated, &confirmed] {
        assert!(
            reply.get("title").is_none()
                && reply.get("summary").is_none()
                && reply.get("body").is_none(),
            "{reply}"
        );
    }
    let index = listed(&api, &workstream);
    assert_eq!(keys(&index), ["pr-size"]);
    assert_eq!(index["archived"][0]["reason"], "replaced");
    assert_eq!(index["archived"][0]["restored"], false);
}

#[test]
fn a_refused_write_answers_its_code_and_field_and_never_the_text() {
    let (_directory, api) = new_api();
    let workstream = create_workstream(&api, "Alpha", "w-1");
    let bad_key = call(
        &api,
        "knowledge.set",
        set(&workstream, "Bad Key", "reference", "Body.", "r-1"),
    )
    .unwrap();
    assert_eq!(bad_key["outcome"], "refused", "{bad_key}");
    assert_eq!(bad_key["refusal"], "bad_key");
    assert_eq!(bad_key["field"], "key");

    let hidden = call(
        &api,
        "knowledge.set",
        json!({"workstream_id": workstream, "key": "pr-size", "kind": "reference",
            "title": "PR\u{200b}size", "summary": "Summary.", "body": "Body.",
            "idempotency_key": "r-2"}),
    )
    .unwrap();
    assert_eq!(hidden["refusal"], "control_character");
    assert_eq!(hidden["field"], "title");

    let secret = call(
        &api,
        "knowledge.set",
        set(
            &workstream,
            "pr-size",
            "reference",
            "token ghp_abcdefghijklmnop",
            "r-3",
        ),
    )
    .unwrap();
    assert_eq!(secret["refusal"], "looks_sensitive");
    assert_eq!(secret["field"], "body");
    assert!(!secret.to_string().contains("ghp_"), "{secret}");
    assert_eq!(listed(&api, &workstream)["count"], 0);
}

#[test]
fn a_workstream_holds_one_instructions_document_and_a_key_keeps_its_kind() {
    let (_directory, api) = new_api();
    let workstream = create_workstream(&api, "Alpha", "w-1");
    let first = call(
        &api,
        "knowledge.set",
        set(
            &workstream,
            "standing",
            "instructions",
            "Run the tests.",
            "i-1",
        ),
    )
    .unwrap();
    assert_eq!(first["outcome"], "created", "{first}");
    let second = call(
        &api,
        "knowledge.set",
        set(
            &workstream,
            "rules",
            "instructions",
            "Run the lints.",
            "i-2",
        ),
    )
    .unwrap();
    assert_eq!(second["refusal"], "instructions_exists", "{second}");
    let kind_change = call(
        &api,
        "knowledge.set",
        set(
            &workstream,
            "standing",
            "reference",
            "Run the tests.",
            "i-3",
        ),
    )
    .unwrap();
    assert_eq!(kind_change["refusal"], "key_in_use", "{kind_change}");
    assert_eq!(keys(&listed(&api, &workstream)), ["standing"]);
}

#[test]
fn the_index_lists_instructions_first_flags_stale_and_never_a_body() {
    let (_directory, api) = new_api();
    let workstream = create_workstream(&api, "Alpha", "w-1");
    api.store
        .set_workstream_document(
            &workstream,
            DocumentInput {
                key: "old".into(),
                kind: DocumentKind::Reference,
                title: "Old".into(),
                summary: "Old one.".into(),
                body: "BODY-OLD".into(),
            },
            DocumentWriter::User,
            1,
        )
        .unwrap();
    call(
        &api,
        "knowledge.set",
        set(&workstream, "fresh", "reference", "BODY-NEW", "k-1"),
    )
    .unwrap();
    call(
        &api,
        "knowledge.set",
        set(
            &workstream,
            "standing",
            "instructions",
            "Run the tests.",
            "k-2",
        ),
    )
    .unwrap();
    let index = listed(&api, &workstream);
    assert_eq!(keys(&index), ["standing", "fresh", "old"]);
    assert_eq!(index["documents"][0]["kind"], "instructions");
    assert_eq!(index["documents"][1]["stale"], false);
    assert_eq!(index["documents"][2]["stale"], true);
    assert_eq!(index["workstream_archived"], false);
    assert_eq!(index["max_documents"], 50);
    assert_eq!(index["limits"]["max_instructions_bytes"], 4 * 1024);
    assert_eq!(index["limits"]["stale_after_days"], 180);
    assert!(!index.to_string().contains("BODY-"), "{index}");
}

#[test]
fn get_returns_the_body_and_an_unknown_key_or_workstream_is_not_found() {
    let (_directory, api) = new_api();
    let workstream = create_workstream(&api, "Alpha", "w-1");
    call(
        &api,
        "knowledge.set",
        set(
            &workstream,
            "pr-size",
            "reference",
            "Under 400 lines.",
            "k-1",
        ),
    )
    .unwrap();
    let got = call(
        &api,
        "knowledge.get",
        json!({"workstream_id": workstream, "key": "pr-size"}),
    )
    .unwrap();
    assert_eq!(got["body"], "Under 400 lines.");
    assert_eq!(got["kind"], "reference");
    assert_eq!(got["stale"], false);
    assert_eq!(
        call(
            &api,
            "knowledge.get",
            json!({"workstream_id": workstream, "key": "absent"})
        )
        .unwrap_err(),
        RpcError::NotFound
    );
    assert_eq!(
        call(
            &api,
            "knowledge.get",
            json!({"workstream_id": "no-such", "key": "pr-size"})
        )
        .unwrap_err(),
        RpcError::NotFound
    );
    assert_eq!(
        call(
            &api,
            "knowledge.get",
            json!({"workstream_id": workstream, "key": "Bad Key"})
        )
        .unwrap_err(),
        RpcError::InvalidParams
    );
}

#[test]
fn a_removed_document_is_archived_and_restores_once() {
    let (_directory, api) = new_api();
    let workstream = create_workstream(&api, "Alpha", "w-1");
    call(
        &api,
        "knowledge.set",
        set(
            &workstream,
            "pr-size",
            "reference",
            "Under 400 lines.",
            "k-1",
        ),
    )
    .unwrap();
    let removed = call(
        &api,
        "knowledge.remove",
        json!({"workstream_id": workstream, "key": "pr-size", "idempotency_key": "rm-1"}),
    )
    .unwrap();
    assert_eq!(removed["outcome"], "removed", "{removed}");
    let archive_id = listed(&api, &workstream)["archived"][0]["id"]
        .as_i64()
        .unwrap();
    assert!(keys(&listed(&api, &workstream)).is_empty());
    let restored = call(
        &api,
        "knowledge.restore",
        json!({"archive_id": archive_id, "idempotency_key": "rs-1"}),
    )
    .unwrap();
    assert_eq!(restored["outcome"], "restored", "{restored}");
    assert_eq!(keys(&listed(&api, &workstream)), ["pr-size"]);
    let again = call(
        &api,
        "knowledge.restore",
        json!({"archive_id": archive_id, "idempotency_key": "rs-2"}),
    )
    .unwrap();
    assert_eq!(again["outcome"], "refused", "{again}");
    assert_eq!(again["refusal"], "already_restored");
    assert_eq!(
        call(
            &api,
            "knowledge.remove",
            json!({"workstream_id": workstream, "key": "absent", "idempotency_key": "rm-2"}),
        )
        .unwrap_err(),
        RpcError::NotFound
    );
}

#[test]
fn a_restore_whose_key_is_taken_again_is_refused_as_key_in_use() {
    let (_directory, api) = new_api();
    let workstream = create_workstream(&api, "Alpha", "w-1");
    call(
        &api,
        "knowledge.set",
        set(
            &workstream,
            "pr-size",
            "reference",
            "Under 400 lines.",
            "k-1",
        ),
    )
    .unwrap();
    call(
        &api,
        "knowledge.remove",
        json!({"workstream_id": workstream, "key": "pr-size", "idempotency_key": "rm-1"}),
    )
    .unwrap();
    let archive_id = listed(&api, &workstream)["archived"][0]["id"]
        .as_i64()
        .unwrap();
    call(
        &api,
        "knowledge.set",
        set(
            &workstream,
            "pr-size",
            "reference",
            "Under 300 lines.",
            "k-2",
        ),
    )
    .unwrap();
    let refused = call(
        &api,
        "knowledge.restore",
        json!({"archive_id": archive_id, "idempotency_key": "rs-1"}),
    )
    .unwrap();
    assert_eq!(refused["refusal"], "key_in_use", "{refused}");
    assert_eq!(keys(&listed(&api, &workstream)), ["pr-size"]);
}

#[test]
fn an_archived_workstream_refuses_writes_and_keeps_its_documents_readable() {
    let (_directory, api) = new_api();
    let workstream = create_workstream(&api, "Alpha", "w-1");
    call(
        &api,
        "knowledge.set",
        set(
            &workstream,
            "pr-size",
            "reference",
            "Under 400 lines.",
            "k-1",
        ),
    )
    .unwrap();
    call(
        &api,
        "workstreams.update",
        json!({"workstream_id": workstream, "expected_revision": 1, "state": "archived",
            "idempotency_key": "w-2"}),
    )
    .unwrap();
    let refused = call(
        &api,
        "knowledge.set",
        set(&workstream, "other", "reference", "Body.", "k-3"),
    )
    .unwrap();
    assert_eq!(refused["refusal"], "workstream_archived", "{refused}");
    let readable = call(
        &api,
        "knowledge.get",
        json!({"workstream_id": workstream, "key": "pr-size"}),
    )
    .unwrap();
    assert_eq!(readable["body"], "Under 400 lines.");
    assert_eq!(listed(&api, &workstream)["workstream_archived"], true);
}

#[test]
fn an_unknown_workstream_is_not_found_for_every_knowledge_method() {
    let (_directory, api) = new_api();
    for (method, params) in [
        ("knowledge.list", json!({"workstream_id": "no-such"})),
        (
            "knowledge.get",
            json!({"workstream_id": "no-such", "key": "k"}),
        ),
        (
            "knowledge.set",
            set("no-such", "k", "reference", "Body.", "x-1"),
        ),
        (
            "knowledge.confirm",
            json!({"workstream_id": "no-such", "key": "k", "idempotency_key": "x-2"}),
        ),
        (
            "knowledge.remove",
            json!({"workstream_id": "no-such", "key": "k", "idempotency_key": "x-3"}),
        ),
    ] {
        assert_eq!(
            call(&api, method, params).unwrap_err(),
            RpcError::NotFound,
            "{method}"
        );
    }
    assert_eq!(
        call(
            &api,
            "knowledge.restore",
            json!({"archive_id": 999, "idempotency_key": "x-4"})
        )
        .unwrap_err(),
        RpcError::NotFound
    );
}

#[test]
fn a_worker_brief_reads_the_instructions_and_the_index_in_one_call() {
    let (_directory, api) = new_api();
    let workstream = create_workstream(&api, "Alpha", "w-1");
    call(
        &api,
        "knowledge.set",
        set(
            &workstream,
            "pr-size",
            "reference",
            "Under 400 lines.",
            "k-1",
        ),
    )
    .unwrap();
    call(
        &api,
        "knowledge.set",
        set(
            &workstream,
            "standing",
            "instructions",
            "Run the tests.",
            "k-2",
        ),
    )
    .unwrap();
    let knowledge = api.workstream_knowledge(&workstream).unwrap();
    assert_eq!(knowledge.instructions.unwrap().body, "Run the tests.");
    assert_eq!(knowledge.index.len(), 2);
    assert_eq!(knowledge.index[0].key, "standing");
}

#[test]
fn a_reference_document_runs_on_its_own_and_an_instructions_one_waits_for_the_user() {
    let (_directory, api) = new_api();
    let workstream = create_workstream(&api, "Alpha", "w-1");
    let target = ConversationTarget::Workstream(workstream.clone());
    let block = format!(
        "{}, {}",
        action_set(&workstream, "pr-size", "reference", "Under 400 lines."),
        action_set(&workstream, "standing", "instructions", "Run the tests."),
    );
    let ids = propose_in(&api, &target, "user-1", PermissionLevel::Restricted, &block);
    assert_eq!(
        api.run_autonomous("user-1", &ids, crate::executor::unix_now_ms()),
        1
    );
    assert_eq!(proposal(&api, &ids[0]).state, ProposalState::Executed);
    assert_eq!(proposal(&api, &ids[1]).state, ProposalState::Pending);
    assert_eq!(keys(&listed(&api, &workstream)), ["pr-size"]);

    let approved = resolve(&api, &ids[1], "approve", "k-1").unwrap();
    assert_eq!(approved["proposal"]["state"], "executed", "{approved}");
    assert_eq!(keys(&listed(&api, &workstream)), ["standing", "pr-size"]);
}

#[test]
fn the_global_conversation_sets_a_reference_document_of_any_workstream_on_its_own() {
    let (_directory, api) = new_api();
    let workstream = create_workstream(&api, "Alpha", "w-1");
    let ids = propose(
        &api,
        "user-1",
        &action_set(&workstream, "pr-size", "reference", "Under 400 lines."),
    );
    assert_eq!(
        api.run_autonomous("user-1", &ids, crate::executor::unix_now_ms()),
        1
    );
    assert_eq!(proposal(&api, &ids[0]).state, ProposalState::Executed);
    assert_eq!(keys(&listed(&api, &workstream)), ["pr-size"]);
}

#[test]
fn a_knowledge_remove_waits_for_the_users_word() {
    let (_directory, api) = new_api();
    let workstream = create_workstream(&api, "Alpha", "w-1");
    call(
        &api,
        "knowledge.set",
        set(
            &workstream,
            "pr-size",
            "reference",
            "Under 400 lines.",
            "k-1",
        ),
    )
    .unwrap();
    let ids = propose(
        &api,
        "user-1",
        &format!(
            r#"{{"kind": "knowledge.remove", "workstream_id": "{workstream}", "key": "pr-size"}}"#
        ),
    );
    assert_eq!(
        api.run_autonomous("user-1", &ids, crate::executor::unix_now_ms()),
        0
    );
    assert_eq!(proposal(&api, &ids[0]).state, ProposalState::Pending);
    resolve(&api, &ids[0], "approve", "k-2").unwrap();
    assert!(keys(&listed(&api, &workstream)).is_empty());
}

#[test]
fn a_knowledge_set_by_ref_writes_into_the_workstream_its_block_creates() {
    let (_directory, api) = new_api();
    let block = format!(
        r#"{{"kind": "workstream.create", "ref": "w", "title": "Docs"}}, {}"#,
        action_set_by_ref("w", "pr-size", "Under 400 lines.")
    );
    let ids = propose(&api, "user-1", &block);
    resolve(&api, &ids[0], "approve", "k-1").unwrap();
    let created = proposal(&api, &ids[0]).result_ref.unwrap();
    let approved = resolve(&api, &ids[1], "approve", "k-2").unwrap();
    assert_eq!(approved["proposal"]["state"], "executed", "{approved}");
    assert_eq!(keys(&listed(&api, &created)), ["pr-size"]);
}

#[test]
fn an_approved_knowledge_set_the_store_refuses_fails_with_its_stable_code() {
    let (_directory, api) = new_api();
    let workstream = create_workstream(&api, "Alpha", "w-1");
    let large = prose(30 * 1024);
    for index in 0..8 {
        api.store
            .set_workstream_document(
                &workstream,
                DocumentInput {
                    key: format!("big-{index}"),
                    kind: DocumentKind::Reference,
                    title: "Big".into(),
                    summary: "Big.".into(),
                    body: large.clone(),
                },
                DocumentWriter::User,
                1,
            )
            .unwrap();
    }
    // Leaves 2,000 bytes of the budget free: a 2,100-byte document does not fit.
    let fill = WORKSTREAM_BUDGET_BYTES - 2_000 - 8 * (5 + 3 + 4 + large.len());
    api.store
        .set_workstream_document(
            &workstream,
            DocumentInput {
                key: "last".into(),
                kind: DocumentKind::Reference,
                title: "Big".into(),
                summary: "Big.".into(),
                body: prose(fill - (4 + 3 + 4)),
            },
            DocumentWriter::User,
            1,
        )
        .unwrap();
    let ids = propose(
        &api,
        "user-1",
        &action_set(&workstream, "extra", "reference", &prose(2_100)),
    );
    resolve(&api, &ids[0], "approve", "k-1").unwrap();
    let failed = proposal(&api, &ids[0]);
    assert_eq!(failed.state, ProposalState::Failed);
    assert_eq!(failed.error_code.as_deref(), Some("over_budget"));
    assert!(!keys(&listed(&api, &workstream)).contains(&"extra".to_owned()));
}

fn stored(key: &str, kind: DocumentKind, body: &str) -> DocumentInput {
    DocumentInput {
        key: key.into(),
        kind,
        title: "Title".into(),
        summary: "Summary.".into(),
        body: body.into(),
    }
}

#[test]
fn the_archive_pages_back_by_archive_before_id_and_says_when_older_rows_remain() {
    let (_directory, api) = new_api();
    let workstream = create_workstream(&api, "Alpha", "w-1");
    for n in 0..51 {
        let key = format!("doc-{n}");
        api.store
            .set_workstream_document(
                &workstream,
                stored(&key, DocumentKind::Reference, "Body."),
                DocumentWriter::User,
                1,
            )
            .unwrap();
        api.store
            .remove_workstream_document(&workstream, &key, DocumentWriter::User, 1)
            .unwrap();
    }
    let newest = listed(&api, &workstream);
    assert_eq!(newest["archived"].as_array().unwrap().len(), 50);
    assert_eq!(newest["archive_has_more"], true);
    let oldest_shown = newest["archived"][49]["id"].as_i64().unwrap();
    let older = call(
        &api,
        "knowledge.list",
        json!({"workstream_id": workstream, "archive_before_id": oldest_shown}),
    )
    .unwrap();
    assert_eq!(older["archived"].as_array().unwrap().len(), 1);
    assert_eq!(older["archived"][0]["key"], "doc-0");
    assert_eq!(older["archive_has_more"], false);
}

/// A stop after a removal committed, before its claim completed. The next start finds the key
/// gone, the removal holds, and the proposal completes once.
#[test]
fn a_removal_whose_stop_left_its_claim_open_completes_on_restart() {
    let directory = tempfile::tempdir().unwrap();
    let (workstream, proposal_id) = {
        let api = DaemonApi::new(directory.path()).unwrap();
        let workstream = create_workstream(&api, "Alpha", "w-1");
        api.store
            .set_workstream_document(
                &workstream,
                stored("pr-size", DocumentKind::Reference, "Under 400 lines."),
                DocumentWriter::User,
                1,
            )
            .unwrap();
        let ids = propose(
            &api,
            "user-1",
            &format!(
                r#"{{"kind": "knowledge.remove", "workstream_id": "{workstream}", "key": "pr-size"}}"#
            ),
        );
        api.store.approve_action_proposal(&ids[0], "user").unwrap();
        let key = idempotency::stable_id("action", &ids[0]);
        let params = json!({"workstream_id": workstream, "key": "pr-size", "idempotency_key": key});
        let held = api.idempotency_gate.lock().unwrap();
        let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            idempotency::run_locked(&held, &api.store, "knowledge.remove", &key, &params, || {
                api.store
                    .remove_workstream_document(
                        &workstream,
                        "pr-size",
                        DocumentWriter::Orchestrator,
                        2,
                    )
                    .unwrap();
                panic!("stopped before the claim completed")
            })
        }));
        assert!(stopped.is_err());
        drop(held);
        (workstream, ids[0].clone())
    };

    let api = DaemonApi::new(directory.path()).unwrap();
    assert_eq!(proposal(&api, &proposal_id).state, ProposalState::Executed);
    assert!(keys(&listed(&api, &workstream)).is_empty());
}

/// A stop before a save wrote anything, with its claim left open. The next start writes the same
/// content again, so the document's confirmed time moves to that write.
#[test]
fn a_save_whose_stop_left_its_claim_open_is_written_again_on_restart() {
    let directory = tempfile::tempdir().unwrap();
    let (workstream, proposal_id) = {
        let api = DaemonApi::new(directory.path()).unwrap();
        let workstream = create_workstream(&api, "Alpha", "w-1");
        api.store
            .set_workstream_document(
                &workstream,
                stored("pr-size", DocumentKind::Reference, "Under 400 lines."),
                DocumentWriter::User,
                1,
            )
            .unwrap();
        let ids = propose(
            &api,
            "user-1",
            &action_set(&workstream, "pr-size", "reference", "Under 400 lines."),
        );
        api.store.approve_action_proposal(&ids[0], "user").unwrap();
        let key = idempotency::stable_id("action", &ids[0]);
        let params = json!({"workstream_id": workstream, "key": "pr-size",
            "document": "reference", "title": "Title", "summary": "Summary.",
            "body": "Under 400 lines.", "idempotency_key": key});
        let held = api.idempotency_gate.lock().unwrap();
        let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            idempotency::run_locked(&held, &api.store, "knowledge.set", &key, &params, || {
                panic!("stopped before the claim completed")
            })
        }));
        assert!(stopped.is_err());
        drop(held);
        (workstream, ids[0].clone())
    };

    let api = DaemonApi::new(directory.path()).unwrap();
    assert_eq!(proposal(&api, &proposal_id).state, ProposalState::Executed);
    let saved = api
        .store
        .workstream_document(&workstream, "pr-size")
        .unwrap()
        .unwrap();
    assert!(saved.confirmed_at_ms > 1, "{saved:?}");
}

/// A `knowledge.set` action for a repository, named by its project code.
fn action_set_in_repository(code: &str, key: &str, body: &str) -> String {
    json!({"kind": "knowledge.set", "project": code, "key": key,
        "title": "Title", "summary": "Summary.", "body": body})
    .to_string()
}

/// A `knowledge.remove` action for a repository, named by its project code.
fn action_remove_in_repository(code: &str, key: &str) -> String {
    json!({"kind": "knowledge.remove", "project": code, "key": key}).to_string()
}

/// The keys a repository holds, sorted, so an assertion does not depend on the index order.
fn repository_keys(api: &DaemonApi) -> Vec<String> {
    let mut names = keys(&call(api, "knowledge.list", json!({"project_id": ALPHA})).unwrap());
    names.sort();
    names
}

#[test]
fn a_repository_holds_reference_documents_under_its_project_id() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    let created = call(
        &api,
        "knowledge.set",
        json!({"project_id": ALPHA, "key": "pr-size", "kind": "reference", "title": "Title",
            "summary": "Summary.", "body": "Under 400 lines.", "idempotency_key": "r-1"}),
    )
    .unwrap();
    assert_eq!(created["outcome"], "created", "{created}");
    assert_eq!(created["project_id"], ALPHA);
    assert!(created.get("workstream_id").is_none(), "{created}");
    let index = call(&api, "knowledge.list", json!({"project_id": ALPHA})).unwrap();
    assert_eq!(keys(&index), ["pr-size"]);
    assert_eq!(index["repository_archived"], false);
    assert_eq!(index["budget"], json!(REPOSITORY_BUDGET_BYTES));
    let got = call(
        &api,
        "knowledge.get",
        json!({"project_id": ALPHA, "key": "pr-size"}),
    )
    .unwrap();
    assert_eq!(got["body"], "Under 400 lines.");
    assert_eq!(got["project_id"], ALPHA);
    let confirmed = call(
        &api,
        "knowledge.confirm",
        json!({"project_id": ALPHA, "key": "pr-size", "idempotency_key": "r-2"}),
    )
    .unwrap();
    assert_eq!(confirmed["outcome"], "confirmed", "{confirmed}");
    let removed = call(
        &api,
        "knowledge.remove",
        json!({"project_id": ALPHA, "key": "pr-size", "idempotency_key": "r-3"}),
    )
    .unwrap();
    assert_eq!(removed["outcome"], "removed", "{removed}");
    let archived = call(&api, "knowledge.list", json!({"project_id": ALPHA})).unwrap();
    assert!(keys(&archived).is_empty(), "{archived}");
    let archive_id = archived["archived"][0]["id"].as_i64().unwrap();
    let workstream = create_workstream(&api, "Alpha", "w-1");
    assert_eq!(
        call(
            &api,
            "knowledge.restore",
            json!({"archive_id": archive_id, "workstream_id": workstream, "idempotency_key": "r-4"}),
        ),
        Err(RpcError::NotFound),
        "a version restores only into the owner it was archived from"
    );
    let restored = call(
        &api,
        "knowledge.restore",
        json!({"archive_id": archive_id, "project_id": ALPHA, "idempotency_key": "r-5"}),
    )
    .unwrap();
    assert_eq!(restored["outcome"], "restored", "{restored}");
    assert_eq!(repository_keys(&api), ["pr-size"]);
}

#[test]
fn a_repository_refuses_instructions_archived_writes_and_unknown_or_ambiguous_owners() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    let instructions = call(
        &api,
        "knowledge.set",
        json!({"project_id": ALPHA, "key": "standing", "kind": "instructions", "title": "Standing",
            "summary": "Rules.", "body": "Run the tests.", "idempotency_key": "i-1"}),
    )
    .unwrap();
    assert_eq!(instructions["outcome"], "refused", "{instructions}");
    assert_eq!(
        instructions["refusal"], "instructions_not_allowed",
        "{instructions}"
    );
    assert!(repository_keys(&api).is_empty());
    assert_eq!(
        call(&api, "knowledge.list", json!({"project_id": "/nowhere"})),
        Err(RpcError::NotFound)
    );
    assert_eq!(
        call(
            &api,
            "knowledge.get",
            json!({"project_id": "/nowhere", "key": "pr-size"})
        ),
        Err(RpcError::NotFound)
    );
    assert_eq!(
        call(
            &api,
            "knowledge.list",
            json!({"workstream_id": "w-1", "project_id": ALPHA})
        ),
        Err(RpcError::InvalidParams)
    );
    assert_eq!(
        call(&api, "knowledge.list", json!({})),
        Err(RpcError::InvalidParams)
    );
    api.store.archive_project(ALPHA).unwrap();
    let listed = call(&api, "knowledge.list", json!({"project_id": ALPHA})).unwrap();
    assert_eq!(listed["repository_archived"], true, "{listed}");
    let refused = call(
        &api,
        "knowledge.set",
        json!({"project_id": ALPHA, "key": "pr-size", "kind": "reference", "title": "Title",
            "summary": "Summary.", "body": "Under 400 lines.", "idempotency_key": "a-1"}),
    )
    .unwrap();
    assert_eq!(refused["refusal"], "repository_archived", "{refused}");
    assert!(repository_keys(&api).is_empty());
}

#[test]
fn a_workstream_sets_a_repository_document_only_where_it_declares_the_repository() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    let code = project_code(ALPHA);
    let declaring = create_workstream(&api, "Declaring", "w-1");
    let other = create_workstream(&api, "Other", "w-2");
    let revision = api.store.get_workstream(&declaring).unwrap().revision;
    api.store
        .add_workstream_repository(&declaring, revision, ALPHA, "test")
        .unwrap();
    let now = crate::executor::unix_now_ms();

    let global = propose(
        &api,
        "g-1",
        &action_set_in_repository(&code, "from-global", "Global body."),
    );
    assert_eq!(api.run_autonomous("g-1", &global, now), 1);
    assert_eq!(proposal(&api, &global[0]).state, ProposalState::Executed);

    let declared = propose_in(
        &api,
        &ConversationTarget::Workstream(declaring),
        "d-1",
        PermissionLevel::Restricted,
        &action_set_in_repository(&code, "from-declaring", "Declared body."),
    );
    assert_eq!(api.run_autonomous("d-1", &declared, now), 1);
    assert_eq!(proposal(&api, &declared[0]).state, ProposalState::Executed);

    let undeclared = propose_in(
        &api,
        &ConversationTarget::Workstream(other),
        "o-1",
        PermissionLevel::Restricted,
        &action_set_in_repository(&code, "from-other", "Undeclared body."),
    );
    api.run_autonomous("o-1", &undeclared, now);
    let refused = proposal(&api, &undeclared[0]);
    assert_eq!(refused.state, ProposalState::Failed, "{refused:?}");
    assert_eq!(
        refused.error_code.as_deref(),
        Some("repository_not_declared")
    );

    api.store.thaw_repository_coordination().unwrap();
    api.store.restore_coordinator(ALPHA).unwrap();
    let coordinator = propose_in(
        &api,
        &ConversationTarget::Project(ALPHA.to_owned()),
        "c-1",
        PermissionLevel::Restricted,
        &action_set_in_repository(&code, "from-coordinator", "Coordinator body."),
    );
    resolve(&api, &coordinator[0], "approve", "c-1").unwrap();
    assert_eq!(
        proposal(&api, &coordinator[0]).error_code.as_deref(),
        Some("invalid")
    );

    assert_eq!(repository_keys(&api), ["from-declaring", "from-global"]);
}

#[test]
fn a_repository_document_is_removed_only_with_the_users_word() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    let code = project_code(ALPHA);
    let workstream = create_workstream(&api, "Declaring", "w-1");
    let revision = api.store.get_workstream(&workstream).unwrap().revision;
    api.store
        .add_workstream_repository(&workstream, revision, ALPHA, "test")
        .unwrap();
    call(
        &api,
        "knowledge.set",
        json!({"project_id": ALPHA, "key": "pr-size", "kind": "reference", "title": "Title",
            "summary": "Summary.", "body": "Under 400 lines.", "idempotency_key": "r-1"}),
    )
    .unwrap();
    let ids = propose_in(
        &api,
        &ConversationTarget::Workstream(workstream),
        "d-1",
        PermissionLevel::Restricted,
        &action_remove_in_repository(&code, "pr-size"),
    );
    assert_eq!(
        api.run_autonomous("d-1", &ids, crate::executor::unix_now_ms()),
        0
    );
    assert_eq!(proposal(&api, &ids[0]).state, ProposalState::Pending);
    resolve(&api, &ids[0], "approve", "k-1").unwrap();
    assert!(repository_keys(&api).is_empty());
}

#[test]
fn startup_moves_a_project_learning_into_its_repository_documents() {
    let directory = tempfile::tempdir().unwrap();
    {
        let store = SqliteStore::new(&directory.path().join("store.sqlite")).unwrap();
        store
            .register_project(&Project {
                id: ALPHA.to_owned(),
                root_path: ALPHA.to_owned(),
                settings: json!({}),
            })
            .unwrap();
        store
            .set_memory_entry(
                MemoryKind::Learning,
                &MemoryScope::Project(ALPHA.to_owned()),
                "pr-size",
                "Keep changes under 400 lines.",
                MemoryWriter::Orchestrator,
                1,
            )
            .unwrap();
    }
    let api = DaemonApi::new(directory.path()).unwrap();
    assert_eq!(repository_keys(&api), ["pr-size"]);
}
