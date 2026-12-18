//! Migration 0142 retires every repository coordinator and freezes repository coordination. It
//! keeps every history row and leaves workstream and sub-workstream coordination as it was.
//!
//! The databases here are built by the migrations before 0142 and seeded with raw SQL, as a store
//! that predates the migration holds them. `SqliteStore::new` then applies the migration.

use std::fs;
use std::path::{Path, PathBuf};

use orchestrator_core::contract::{
    AutonomyPolicy, DeliveryPolicy, ExecutionTarget, TaskContract, TaskKind, VerificationPolicy,
};
use orchestrator_core::question::QuestionRouting;
use orchestrator_store::{ConversationTarget, CoordinatorTarget, OpenItemKind, SqliteStore};
use sqlx::migrate::Migrator;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::Connection;

const RETIRE: i64 = 142;

/// The clock the open-item reads take. No seeded row depends on it.
const NOW: u64 = 1_794_901_798_000;

/// Two repository coordinators and one already retired. `p1` owns a Waiting task and an open
/// request, `p2` is idle. Under workstream `w1` sits sub-workstream `w1-kid` with its own routed
/// request, task and report. The memory entries cover every kind in a repository scope, plus a
/// workstream and a global entry that must stay.
const SEED: &str = "
INSERT INTO projects (id, root_path, settings) VALUES
    ('p1', '/work/p1', '{}'), ('p2', '/work/p2', '{}'), ('p3', '/work/p3', '{}'),
    ('p4', '/work/p4', '{}');
INSERT INTO coordinator_scopes (project_id, removed, clear_generation, scope_sentence) VALUES
    ('p1', 0, 0, 'Repository one.'), ('p2', 0, 2, NULL), ('p3', 1, 5, NULL);
INSERT INTO workstreams (id, title, summary, state, revision) VALUES
    ('w1', 'Top', 'kept', 'active', 1);
INSERT INTO workstreams (id, title, summary, state, revision, parent_id) VALUES
    ('w1-kid', 'Kid', 'kept', 'active', 1, 'w1');
INSERT INTO conversations (id, target_kind) VALUES ('conversation:global', 'global');
INSERT INTO conversations (id, target_kind, project_id) VALUES
    ('conversation:project:p1', 'project', 'p1'), ('conversation:project:p2', 'project', 'p2');
INSERT INTO conversations (id, target_kind, workstream_id) VALUES
    ('conversation:workstream:w1', 'workstream', 'w1'),
    ('conversation:workstream:w1-kid', 'workstream', 'w1-kid');
INSERT INTO conversation_turns (id, conversation_id, state, runtime_name, runtime_version) VALUES
    ('turn-g', 'conversation:global', 'completed', 'test-runtime', '1.0.0'),
    ('turn-p1', 'conversation:project:p1', 'completed', 'test-runtime', '1.0.0'),
    ('turn-p2', 'conversation:project:p2', 'completed', 'test-runtime', '1.0.0');
INSERT INTO conversation_entries (id, conversation_id, turn_id, kind, author, body) VALUES
    ('e-p1-user', 'conversation:project:p1', 'turn-p1', 'user_message', 'user', 'Fix the export.'),
    ('e-p1-reply', 'conversation:project:p1', 'turn-p1', 'reply_chunk', 'orchestrator', 'On it.'),
    ('e-p2-user', 'conversation:project:p2', 'turn-p2', 'user_message', 'user', 'Anything open?');
INSERT INTO tasks (id, project_id, parent_id, state, contract_json, version) VALUES
    ('t-busy', 'p1', NULL, '\"Waiting\"', '{}', 1),
    ('t-idle', 'p2', NULL, '\"Succeeded\"', '{}', 1),
    ('t-ws', 'p1', NULL, '\"Queued\"', '{}', 1);
INSERT INTO workstream_tasks (task_id, workstream_id) VALUES ('t-ws', 'w1-kid');
INSERT INTO action_proposals (id, scope, turn_id, idx, kind, params_json, digest, subject, state) VALUES
    ('prop-pending', 'conversation:project:p1', 'turn-p1', 0, 'task.propose', '{}',
     '0000000000000000000000000000000000000000000000000000000000000001', 's1', 'pending'),
    ('prop-pending-2', 'conversation:project:p2', 'turn-p2', 0, 'task.propose', '{}',
     '0000000000000000000000000000000000000000000000000000000000000002', 's2', 'pending'),
    ('prop-executed', 'conversation:project:p1', 'turn-p1', 1, 'task.propose', '{}',
     '0000000000000000000000000000000000000000000000000000000000000003', 's3', 'executed'),
    ('prop-global', 'conversation:global', 'turn-g', 0, 'task.propose', '{}',
     '0000000000000000000000000000000000000000000000000000000000000004', 's4', 'pending'),
    ('prop-approved', 'conversation:project:p1', 'turn-p1', 2, 'task.propose', '{}',
     '0000000000000000000000000000000000000000000000000000000000000005', 's5', 'approved');
INSERT INTO decision_holds (id, subject_kind, subject_id, until_date, until_ms, set_by) VALUES
    ('hold-pending', 'proposal', 'prop-pending', '2026-11-18', 1795046399999, 'user'),
    ('hold-global', 'proposal', 'prop-global', '2026-11-18', 1795046399999, 'user');
INSERT INTO routed_requests (id, target_kind, target_id, project_id, work, origin_proposal_id, woken) VALUES
    ('r-open', 'project', 'p1', 'p1', 'Fix the export.', 'origin-open', 0),
    ('r-done', 'project', 'p2', 'p2', 'Look around.', 'origin-done', 1),
    ('r-ws', 'workstream', 'w1-kid', NULL, 'Plan the kid.', 'origin-ws', 0);
UPDATE tasks SET coordinator_project_id = 'p1', routed_request_id = 'r-open' WHERE id = 't-busy';
UPDATE tasks SET routed_request_id = 'r-ws' WHERE id = 't-ws';
INSERT INTO coordinator_reports (id, target_kind, target_id, project_id, author, verb, request_id, task_id, woken) VALUES
    ('rep-project', 'project', 'p1', 'p1', 'daemon', 'task_ready', 'r-open', 't-busy', 0),
    ('rep-ws', 'workstream', 'w1-kid', NULL, 'daemon', 'task_ready', 'r-ws', 't-ws', 0);
INSERT INTO memory_entries (kind, scope, key, text, written_by, created_at_ms, confirmed_at_ms) VALUES
    ('brief', 'project:p1', 'standing', 'Standing brief.', 'orchestrator', 10, 20),
    ('commitment', 'project:p1', 'ship-friday', 'Ship on Friday.', 'user', 30, 40),
    ('learning', 'project:p1', 'cache', 'Never delete the shared cache.', 'orchestrator', 50, 60),
    ('preference', 'project:p1', 'tone', 'Short answers.', 'user', 70, 80),
    ('commitment', 'workstream:w1', 'ws-commit', 'Keep going.', 'orchestrator', 90, 100),
    ('brief', 'global', 'standing', 'Global brief.', 'orchestrator', 110, 120);
";

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

fn connect(path: &Path) -> sqlx::SqliteConnection {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .foreign_keys(false);
    runtime().block_on(async {
        sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap()
    })
}

/// The database as the migration before 0142 left it, seeded with [`SEED`].
fn database_before_retirement(directory: &Path) -> PathBuf {
    let legacy_dir = directory.join("legacy-migrations");
    fs::create_dir(&legacy_dir).unwrap();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    for entry in fs::read_dir(&source).unwrap() {
        let entry = entry.unwrap().path();
        let name = entry.file_name().unwrap().to_str().unwrap().to_owned();
        let version: i64 = name.split('_').next().unwrap().parse().unwrap();
        if version < RETIRE {
            fs::copy(&entry, legacy_dir.join(&name)).unwrap();
        }
    }
    let path = directory.join("store.sqlite");
    let mut connection = connect(&path);
    runtime().block_on(async {
        Migrator::new(legacy_dir.as_path())
            .await
            .unwrap()
            .run(&mut connection)
            .await
            .unwrap();
        sqlx::raw_sql(SEED).execute(&mut connection).await.unwrap();
        connection.close().await.unwrap();
    });
    path
}

fn scalars(path: &Path, statement: &'static str) -> Vec<String> {
    let mut connection = connect(path);
    runtime().block_on(async {
        sqlx::query_scalar::<_, String>(statement)
            .fetch_all(&mut connection)
            .await
            .unwrap()
    })
}

/// Runs `sql`, which the database must refuse, and returns the reason it gave.
fn refused(path: &Path, sql: &'static str) -> String {
    let mut connection = connect(path);
    runtime()
        .block_on(async { sqlx::raw_sql(sql).execute(&mut connection).await })
        .expect_err(sql)
        .to_string()
}

fn accepted(path: &Path, sql: &'static str) {
    let mut connection = connect(path);
    runtime()
        .block_on(async { sqlx::raw_sql(sql).execute(&mut connection).await })
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

/// Everything the migration must leave byte-identical, one JSON line per row.
const HISTORY: [&str; 8] = [
    "SELECT json_array(sequence, id, conversation_id, turn_id, kind, author, body)
     FROM conversation_entries ORDER BY sequence",
    "SELECT json_array(id, conversation_id, state) FROM conversation_turns ORDER BY id",
    "SELECT json_array(id, target_kind, target_id, project_id, work, origin_proposal_id)
     FROM routed_requests ORDER BY id",
    "SELECT json_array(id, target_kind, target_id, author, verb, request_id, task_id)
     FROM coordinator_reports ORDER BY id",
    "SELECT json_array(id, project_id, state, coordinator_project_id, routed_request_id)
     FROM tasks ORDER BY id",
    "SELECT json_array(kind, scope, key, text, written_by, created_at_ms, confirmed_at_ms)
     FROM memory_entries WHERE kind IN ('learning', 'preference') OR scope NOT GLOB 'project:*'
     ORDER BY kind, scope, key",
    "SELECT json_array(id, scope, kind, state) FROM action_proposals
     WHERE scope NOT GLOB 'conversation:project:*' OR state = 'executed' ORDER BY id",
    "SELECT json_array(id, target_kind, workstream_id, project_id) FROM conversations ORDER BY id",
];

fn history(path: &Path) -> Vec<Vec<String>> {
    HISTORY
        .iter()
        .map(|statement| scalars(path, statement))
        .collect()
}

#[test]
fn retiring_keeps_every_history_row_and_closes_what_has_no_one_to_act_on_it() {
    let directory = tempfile::tempdir().unwrap();
    let path = database_before_retirement(directory.path());
    let before = history(&path);

    let store = SqliteStore::new(&path).unwrap();

    // Both active coordinators are retired, and the one that already was keeps its generation.
    assert_eq!(
        scalars(
            &path,
            "SELECT json_array(project_id, removed, clear_generation, scope_sentence)
             FROM coordinator_scopes ORDER BY project_id"
        ),
        [
            r#"["p1",1,1,"Repository one."]"#,
            r#"["p2",1,3,null]"#,
            r#"["p3",1,5,null]"#
        ]
    );
    let audit: Vec<(String, String, i64, i64)> = store
        .conversation_audit()
        .unwrap()
        .into_iter()
        .map(|row| {
            (
                row.action,
                row.scope,
                row.entries_deleted,
                row.turns_deleted,
            )
        })
        .collect();
    assert_eq!(
        audit,
        [
            ("remove".to_owned(), "coordinator:p1".to_owned(), 0, 0),
            ("remove".to_owned(), "coordinator:p2".to_owned(), 0, 0),
        ]
    );

    // No conversation, entry, turn, request, report, task or kept memory row changed.
    assert_eq!(history(&path), before);

    // Unwoken repository requests are woken, because no coordinator is left to wake. A workstream
    // request is not touched. A repository report is not touched either, and no wake scan reads it.
    assert_eq!(
        scalars(
            &path,
            "SELECT json_array(id, woken) FROM routed_requests ORDER BY id"
        ),
        [r#"["r-done",1]"#, r#"["r-open",1]"#, r#"["r-ws",0]"#]
    );
    assert_eq!(
        scalars(
            &path,
            "SELECT json_array(id, woken) FROM coordinator_reports ORDER BY id"
        ),
        [r#"["rep-project",0]"#, r#"["rep-ws",0]"#]
    );
    let mut unwoken: Vec<String> = store
        .unwoken_coordinator_reports(10)
        .unwrap()
        .into_iter()
        .map(|report| report.id)
        .collect();
    unwoken.sort();
    assert_eq!(unwoken, ["rep-ws"]);

    // An open proposal of a repository conversation can never run. A pending one expires and its
    // hold is released, and an approved one that has not run fails. A decided one, and one in the
    // global conversation with its hold, stay as they were.
    assert_eq!(
        scalars(
            &path,
            "SELECT json_array(id, state, error_code, failure_woken) FROM action_proposals ORDER BY id"
        ),
        [
            r#"["prop-approved","failed","repository_coordinator_retired",1]"#,
            r#"["prop-executed","executed",null,0]"#,
            r#"["prop-global","pending",null,0]"#,
            r#"["prop-pending","expired",null,0]"#,
            r#"["prop-pending-2","expired",null,0]"#
        ]
    );
    assert_eq!(
        scalars(
            &path,
            "SELECT json_array(proposal_id, scope, from_state, to_state, actor, error_code, digest)
             FROM action_proposal_events ORDER BY proposal_id"
        ),
        [
            r#"["prop-approved","conversation:project:p1","approved","failed","agent","repository_coordinator_retired","0000000000000000000000000000000000000000000000000000000000000005"]"#,
            r#"["prop-pending","conversation:project:p1","pending","expired","agent",null,"0000000000000000000000000000000000000000000000000000000000000001"]"#,
            r#"["prop-pending-2","conversation:project:p2","pending","expired","agent",null,"0000000000000000000000000000000000000000000000000000000000000002"]"#
        ]
    );
    assert_eq!(
        scalars(
            &path,
            "SELECT json_array(id, state, released_at IS NOT NULL) FROM decision_holds ORDER BY id"
        ),
        [
            r#"["hold-global","active",0]"#,
            r#"["hold-pending","released",1]"#
        ]
    );

    // A retired coordinator's requests are history, not open work for Global. The sub-workstream's
    // request still is.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let open_requests: Vec<String> = store
        .global_open_items(now, 100)
        .unwrap()
        .into_iter()
        .filter(|item| item.kind == OpenItemKind::RoutedRequest)
        .map(|item| item.id)
        .collect();
    assert_eq!(open_requests, ["r-ws"]);

    // The brief and the commitment are archived once each and leave the live document.
    assert_eq!(
        scalars(
            &path,
            "SELECT json_array(kind, scope, key, text, written_by, created_at_ms, confirmed_at_ms,
                    reason, archived_by, restored_at_ms) FROM memory_archive ORDER BY kind"
        ),
        [
            r#"["brief","project:p1","standing","Standing brief.","orchestrator",10,20,"removed","orchestrator",null]"#,
            r#"["commitment","project:p1","ship-friday","Ship on Friday.","user",30,40,"removed","orchestrator",null]"#
        ]
    );
    assert_eq!(
        scalars(
            &path,
            "SELECT json_array(kind, scope, key) FROM memory_entries ORDER BY scope, kind"
        ),
        [
            r#"["brief","global","standing"]"#,
            r#"["learning","project:p1","cache"]"#,
            r#"["preference","project:p1","tone"]"#,
            r#"["commitment","workstream:w1","ws-commit"]"#
        ]
    );
    assert_eq!(
        scalars(
            &path,
            "SELECT CAST(COUNT(*) AS TEXT) FROM pragma_foreign_key_check"
        ),
        ["0"]
    );
}

#[test]
fn a_task_of_a_retired_coordinator_has_no_supervisor_and_a_workstream_task_keeps_its_own() {
    let directory = tempfile::tempdir().unwrap();
    let path = database_before_retirement(directory.path());
    let store = SqliteStore::new(&path).unwrap();

    // The Waiting task keeps its owner as history and goes to Global: there is no active scope.
    assert_eq!(store.task_supervisor("t-busy").unwrap(), None);
    assert_eq!(store.task_supervisor("t-idle").unwrap(), None);
    // A task of the sub-workstream stays with it, and so does the request it serves.
    assert_eq!(
        store.task_supervisor("t-ws").unwrap(),
        Some((
            CoordinatorTarget::Workstream("w1-kid".to_owned()),
            Some("r-ws".to_owned())
        ))
    );
}

#[test]
fn nothing_can_create_or_reactivate_repository_coordination_after_it() {
    let directory = tempfile::tempdir().unwrap();
    let path = database_before_retirement(directory.path());
    drop(SqliteStore::new(&path).unwrap());

    let retired = "repository coordinators are retired";
    assert!(refused(
        &path,
        "INSERT INTO coordinator_scopes (project_id, removed) VALUES ('p4', 0)"
    )
    .contains(retired));
    assert!(refused(
        &path,
        "UPDATE coordinator_scopes SET removed = 0 WHERE project_id = 'p1'"
    )
    .contains(retired));
    assert!(refused(
        &path,
        "UPDATE coordinator_scopes SET scope_sentence = 'New.' WHERE project_id = 'p1'"
    )
    .contains(retired));
    assert!(refused(
        &path,
        "DELETE FROM coordinator_scopes WHERE project_id = 'p3'"
    )
    .contains(retired));
    assert!(refused(
        &path,
        "INSERT INTO conversations (id, target_kind, project_id)
         VALUES ('conversation:project:p4', 'project', 'p4')"
    )
    .contains(retired));
    // Naming a conversation that exists is the no-op the store relies on.
    accepted(
        &path,
        "INSERT INTO conversations (id, target_kind, project_id)
         VALUES ('conversation:project:p1', 'project', 'p1') ON CONFLICT(id) DO NOTHING",
    );

    // The older rule also refuses a request for a retired coordinator, so it goes first to show
    // that the new trigger refuses on its own.
    accepted(&path, "DROP TRIGGER routed_requests_need_a_coordinator");
    assert!(refused(
        &path,
        "INSERT INTO routed_requests (id, target_kind, target_id, project_id, work, origin_proposal_id)
         VALUES ('r-new', 'project', 'p1', 'p1', 'More work.', 'origin-new')"
    )
    .contains("work is not routed to a repository coordinator"));
    assert!(refused(
        &path,
        "INSERT INTO coordinator_reports
            (id, target_kind, target_id, project_id, author, verb, note, origin_proposal_id)
         VALUES ('rep-new', 'project', 'p1', 'p1', 'coordinator', 'caveat', 'Note.', 'origin-rep')"
    )
    .contains("repository coordinators no longer report"));
    assert!(refused(
        &path,
        "UPDATE tasks SET coordinator_project_id = 'p2' WHERE id = 't-idle'"
    )
    .contains("a task has no repository coordinator to own it"));
    // Writing the owner a task already has changes nothing, so it still passes.
    accepted(
        &path,
        "UPDATE tasks SET coordinator_project_id = 'p1', routed_request_id = 'r-open' WHERE id = 't-busy'",
    );
}

#[test]
fn report_detail_cannot_change_when_marking_report_woken() {
    let directory = tempfile::tempdir().unwrap();
    let path = database_before_retirement(directory.path());
    drop(SqliteStore::new(&path).unwrap());

    accepted(
        &path,
        "INSERT INTO coordinator_reports
            (id, target_kind, target_id, project_id, author, verb, request_id, task_id, detail)
         VALUES ('rep-detail', 'workstream', 'w1-kid', NULL, 'daemon', 'worker_blocked',
                 'r-ws', 't-ws', 'Original detail.')",
    );
    assert!(refused(
        &path,
        "UPDATE coordinator_reports SET woken = 1, detail = NULL WHERE id = 'rep-detail'",
    )
    .contains("a coordinator report only becomes woken, once"));
    assert!(refused(
        &path,
        "UPDATE coordinator_reports SET woken = 1, detail = 'Changed' WHERE id = 'rep-detail'",
    )
    .contains("a coordinator report only becomes woken, once"));
    accepted(
        &path,
        "UPDATE coordinator_reports SET woken = 1 WHERE id = 'rep-detail'",
    );
    assert_eq!(
        scalars(
            &path,
            "SELECT json_array(woken, detail) FROM coordinator_reports WHERE id = 'rep-detail'"
        ),
        [r#"[1,"Original detail."]"#]
    );
}

#[test]
fn workstreams_and_sub_workstreams_keep_routing_reporting_and_owning_after_it() {
    let directory = tempfile::tempdir().unwrap();
    let path = database_before_retirement(directory.path());
    drop(SqliteStore::new(&path).unwrap());

    accepted(
        &path,
        "INSERT INTO routed_requests (id, target_kind, target_id, project_id, work, origin_proposal_id)
         VALUES ('r-top', 'workstream', 'w1', NULL, 'Top work.', 'origin-top'),
                ('r-kid', 'workstream', 'w1-kid', NULL, 'More for the kid.', 'origin-kid')",
    );
    accepted(
        &path,
        "INSERT INTO coordinator_reports (id, target_kind, target_id, project_id, author, verb, request_id, task_id)
         VALUES ('rep-kid', 'workstream', 'w1-kid', NULL, 'daemon', 'task_done', 'r-ws', 't-ws')",
    );
    accepted(
        &path,
        "INSERT INTO coordinator_reports
            (id, target_kind, target_id, project_id, author, verb, request_id, note, origin_proposal_id)
         VALUES ('rep-answer', 'workstream', 'w1-kid', NULL, 'coordinator', 'answer', 'r-kid',
                 'Done.', 'origin-answer')",
    );
    accepted(
        &path,
        "INSERT INTO tasks (id, project_id, parent_id, state, contract_json, version)
         VALUES ('t-top', 'p1', NULL, '\"Queued\"', '{}', 1);
         INSERT INTO workstream_tasks (task_id, workstream_id) VALUES ('t-top', 'w1');
         UPDATE tasks SET routed_request_id = 'r-top' WHERE id = 't-top'",
    );
    assert_eq!(
        scalars(
            &path,
            "SELECT json_array(id, coordinator_project_id, routed_request_id) FROM tasks
             WHERE id = 't-top'"
        ),
        [r#"["t-top",null,"r-top"]"#]
    );
}

#[test]
fn a_store_with_no_coordinators_is_left_as_it_was() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let store = SqliteStore::new(&path).unwrap();

    assert!(store.conversation_audit().unwrap().is_empty());
    for statement in [
        "SELECT CAST(COUNT(*) AS TEXT) FROM coordinator_scopes",
        "SELECT CAST(COUNT(*) AS TEXT) FROM memory_archive",
        "SELECT CAST(COUNT(*) AS TEXT) FROM action_proposals",
    ] {
        assert_eq!(scalars(&path, statement), ["0"], "{statement}");
    }
}

/// A valid contract, so the store can read the wake facts of a task seeded in this file.
fn contract(id: &str, project_id: &str) -> TaskContract {
    TaskContract {
        cloud_overflow: None,
        id: id.into(),
        project_id: project_id.into(),
        parent_id: None,
        objective: "Export the report.".into(),
        kind: TaskKind::Implement,
        agent: "codex".into(),
        dependencies: Vec::new(),
        verification: VerificationPolicy::None,
        delivery: DeliveryPolicy::LocalReview,
        autonomy: AutonomyPolicy::WorkspaceWrites,
        max_retries: 0,
        max_repairs: 0,
        model_selection: None,
        work_item: None,
        permission: Default::default(),
        execution_target: Some(ExecutionTarget::Local),
        title: None,
    }
}

/// Inserts a task before 0142, owned by `owner` when given. `state` is the stored JSON of a
/// `TaskState`, such as `"Waiting"`.
fn insert_task(path: &Path, state: &str, contract: &TaskContract, owner: Option<&str>) {
    let contract_json = serde_json::to_string(contract).unwrap();
    let mut connection = connect(path);
    runtime().block_on(async {
        sqlx::query(
            "INSERT INTO tasks (id, project_id, parent_id, state, contract_json, version, \
             coordinator_project_id) VALUES (?, ?, NULL, ?, ?, 1, ?)",
        )
        .bind(&contract.id)
        .bind(&contract.project_id)
        .bind(state)
        .bind(contract_json)
        .bind(owner)
        .execute(&mut connection)
        .await
        .unwrap();
    });
}

/// AC4, store side. A Waiting task of a retired coordinator, with no workstream and an open
/// question, has no supervisor, and its wake facts name Global.
#[test]
fn a_waiting_task_of_a_retired_coordinator_is_supervised_by_global() {
    let directory = tempfile::tempdir().unwrap();
    let path = database_before_retirement(directory.path());
    insert_task(&path, r#""Waiting""#, &contract("t-asks", "p1"), Some("p1"));
    accepted(
        &path,
        r#"INSERT INTO decision_holds
            (id, subject_kind, subject_id, set_by, question, options_json, routing)
           VALUES ('q-asks', 'question', 't-asks', 'worker', 'Which format?',
                   '["csv","json"]', 'dispatching_orchestrator')"#,
    );
    let store = SqliteStore::new(&path).unwrap();

    assert_eq!(store.task_supervisor("t-asks").unwrap(), None);
    let facts = store.task_wake_facts("t-asks").unwrap().unwrap();
    assert_eq!(facts.scope, "conversation:global");
    assert_eq!(
        facts.question_routing,
        Some(QuestionRouting::DispatchingOrchestrator)
    );
}

/// AC5. A Running task of a retired coordinator, with no workstream, is Global's work, and no
/// scope names a repository conversation.
#[test]
fn a_running_task_of_a_retired_coordinator_counts_as_global_work() {
    let directory = tempfile::tempdir().unwrap();
    let path = database_before_retirement(directory.path());
    insert_task(&path, r#""Running""#, &contract("t-run", "p1"), Some("p1"));
    let store = SqliteStore::new(&path).unwrap();

    let loads = store.supervision_load().unwrap();
    let global = loads
        .iter()
        .find(|load| load.scope == "conversation:global")
        .unwrap();
    assert_eq!(global.running_tasks, 1);
    assert!(
        loads
            .iter()
            .all(|load| !load.scope.starts_with("conversation:project:"))
    );
}

/// AC6. A request of a retired repository coordinator is history, so no open item lists it.
#[test]
fn a_request_of_a_retired_coordinator_is_not_open_work() {
    let directory = tempfile::tempdir().unwrap();
    let path = database_before_retirement(directory.path());
    let store = SqliteStore::new(&path).unwrap();

    let requests: Vec<String> = store
        .global_open_items(NOW, 100)
        .unwrap()
        .into_iter()
        .filter(|item| item.kind == OpenItemKind::RoutedRequest)
        .map(|item| item.id)
        .collect();
    assert_eq!(requests, ["r-ws"]);
}

/// AC8. A legacy repository request and report read as nothing, and a workstream's still read.
#[test]
fn a_legacy_request_and_report_read_as_nothing() {
    let directory = tempfile::tempdir().unwrap();
    let path = database_before_retirement(directory.path());
    let store = SqliteStore::new(&path).unwrap();

    assert!(store.routed_request("r-open").unwrap().is_none());
    assert!(store.coordinator_report("rep-project").unwrap().is_none());
    assert!(store.routed_request("r-ws").unwrap().is_some());
    assert!(store.coordinator_report("rep-ws").unwrap().is_some());
}

/// Legacy rows of the kinds the repository coordinators left, added to [`SEED`] before 0142.
const LEGACY_ROWS: &str = r#"
INSERT INTO coordinator_entries (id, project_id, kind, author, body) VALUES
    ('ce-legacy', 'p1', 'message', 'user', 'Legacy note.');
INSERT INTO wake_records (id, scope, event_kind, subject, dedupe_key, notice, needs_model, state)
    VALUES ('wake-legacy', 'conversation:project:p1', 'task_failed', 't-busy', 'legacy-wake',
            'Task t-busy waits.', 1, 'pending');
INSERT INTO idempotency_records (key, method, fingerprint, result) VALUES
    ('k-legacy', 'coordinator.send_message',
     '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef',
     '{"status":"success","body":{"entry_id":"ce-legacy"}}');
INSERT INTO conversation_audit (action, scope, entries_deleted, turns_deleted) VALUES
    ('clear', 'conversation:project:p1', 3, 1);
"#;

/// The tables migration 0142 leaves in place, each counted as one JSON row.
const COUNTED: [&str; 13] = [
    "SELECT json_array('routed_requests', COUNT(*)) FROM routed_requests",
    "SELECT json_array('coordinator_reports', COUNT(*)) FROM coordinator_reports",
    "SELECT json_array('coordinator_scopes', COUNT(*)) FROM coordinator_scopes",
    "SELECT json_array('conversations', COUNT(*)) FROM conversations",
    "SELECT json_array('conversation_entries', COUNT(*)) FROM conversation_entries",
    "SELECT json_array('conversation_turns', COUNT(*)) FROM conversation_turns",
    "SELECT json_array('coordinator_entries', COUNT(*)) FROM coordinator_entries",
    "SELECT json_array('wake_records', COUNT(*)) FROM wake_records",
    "SELECT json_array('idempotency_records', COUNT(*)) FROM idempotency_records",
    "SELECT json_array('action_proposals', COUNT(*)) FROM action_proposals",
    "SELECT json_array('memory_entries', COUNT(*)) FROM memory_entries",
    "SELECT json_array('memory_archive', COUNT(*)) FROM memory_archive",
    "SELECT json_array('conversation_audit', COUNT(*)) FROM conversation_audit",
];

fn row_counts(path: &Path) -> Vec<String> {
    let mut counts = Vec::new();
    for statement in COUNTED {
        counts.extend(scalars(path, statement));
    }
    counts
}

/// AC10. A store migrated through 0142 and seeded with legacy project rows keeps every one of
/// them when the E4 read and clear paths run against it. Migration 0142 moves two memory rows
/// and writes its own remove audits, so the counts are taken once it has applied.
#[test]
fn the_e4_read_and_clear_paths_keep_every_legacy_row() {
    let directory = tempfile::tempdir().unwrap();
    let path = database_before_retirement(directory.path());
    accepted(&path, LEGACY_ROWS);
    let store = SqliteStore::new(&path).unwrap();
    let before = row_counts(&path);

    assert!(store.routed_request("r-open").unwrap().is_none());
    assert!(store.coordinator_report("rep-project").unwrap().is_none());
    assert_eq!(store.task_supervisor("t-busy").unwrap(), None);
    let requests: Vec<String> = store
        .unwoken_routed_requests(10)
        .unwrap()
        .into_iter()
        .map(|request| request.id)
        .collect();
    assert_eq!(requests, ["r-ws"]);
    let reports: Vec<String> = store
        .unwoken_coordinator_reports(10)
        .unwrap()
        .into_iter()
        .map(|report| report.id)
        .collect();
    assert_eq!(reports, ["rep-ws"]);
    store.supervision_load().unwrap();
    store.global_open_items(NOW, 100).unwrap();

    // Both workstream conversations hold nothing, so each clear is a no-op with no audit row.
    for id in ["w1", "w1-kid"] {
        let outcome = store
            .clear_conversation_history(&ConversationTarget::Workstream(id.to_owned()))
            .unwrap();
        assert!(!outcome.cleared, "{id}");
    }

    assert_eq!(row_counts(&path), before);
}
