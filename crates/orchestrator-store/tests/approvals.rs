use orchestrator_core::approval::{
    ActionMismatch, Actor, ApprovalAction, ApprovalActionKind, ApprovalError, ApprovalEvent,
    ApprovalState, ApprovalStateKind, ApproverAllowlist, DecisionAuthority, ParameterDigest,
};
use orchestrator_core::assignment_profile::{AssignmentProfile, TaskAssignment};
use orchestrator_core::authorization::ActionKind;
use orchestrator_core::contract::{
    AutonomyPolicy, DeliveryPolicy, TaskContract, TaskKind, VerificationPolicy,
};
use orchestrator_core::records::Project;
use orchestrator_store::{SqliteStore, Store};

const COMMIT_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const COMMIT_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn assignment_for(contract: &TaskContract) -> TaskAssignment {
    TaskAssignment::provisional(
        AssignmentProfile::Standard,
        contract,
        "1111111111111111111111111111111111111111",
    )
    .expect("provisional standard assignment")
}

fn new_store() -> (tempfile::TempDir, SqliteStore) {
    let directory = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(&directory.path().join("store.sqlite")).unwrap();
    store.register_project(&project()).unwrap();
    store
        .create(&contract(), &assignment_for(&contract()))
        .unwrap();
    (directory, store)
}

fn project() -> Project {
    Project {
        id: "p1".into(),
        root_path: "/work/project".into(),
        settings: serde_json::json!({"branch": "main"}),
    }
}

fn contract() -> TaskContract {
    TaskContract {
        cloud_overflow: None,
        id: "t1".into(),
        project_id: "p1".into(),
        parent_id: None,
        objective: "Approve a candidate action".into(),
        kind: TaskKind::Implement,
        agent: "codex".into(),
        dependencies: Vec::new(),
        verification: VerificationPolicy::Commands {
            commands: vec![vec!["cargo".into(), "test".into()]],
        },
        delivery: DeliveryPolicy::LocalReview,
        autonomy: AutonomyPolicy::WorkspaceWrites,
        max_retries: 1,
        max_repairs: 1,
        model_selection: None,
        permission: Default::default(),
        work_item: None,
        execution_target: Some(orchestrator_core::contract::ExecutionTarget::Local),
        title: None,
    }
}

fn action(digest: u8, commit: &str, kind: ApprovalActionKind) -> ApprovalAction {
    ApprovalAction::new(
        kind,
        ParameterDigest::from_sha256([digest; 32]),
        commit,
        "t1",
    )
    .unwrap()
}

fn delivery_action(digest: u8, commit: &str) -> ApprovalAction {
    action(
        digest,
        commit,
        ApprovalActionKind::Delivery(ActionKind::PullRequestCreate),
    )
}

fn allowlist() -> ApproverAllowlist {
    ApproverAllowlist::new("user-1", ["reviewer-1"]).unwrap()
}

fn agent() -> Actor {
    Actor::Agent("agent-1".into())
}

fn user() -> Actor {
    Actor::User("user-1".into())
}

fn reviewer() -> Actor {
    Actor::Approved("reviewer-1".into())
}

#[test]
fn request_approve_and_check_round_trip() {
    let (_directory, store) = new_store();
    let policy = allowlist();
    let proposed = delivery_action(1, COMMIT_A);

    let requested = store
        .request_approval("approval-1", &proposed, &agent(), &policy)
        .unwrap();
    assert_eq!(requested.state, ApprovalState::Requested);

    let approved = store
        .approve_approval("approval-1", &user(), &policy)
        .unwrap();
    assert_eq!(approved.state, ApprovalState::Approved { by: user() });
    assert_eq!(store.check_approval("approval-1", &proposed), Ok(()));
    assert_eq!(
        store.approval_events("approval-1").unwrap(),
        vec![
            ApprovalEvent::Requested { by: agent() },
            ApprovalEvent::Approved { by: user() },
        ]
    );
}

#[test]
fn changed_parameters_fail_check_and_require_reapproval() {
    let (_directory, store) = new_store();
    let policy = allowlist();
    let original = delivery_action(2, COMMIT_A);
    let changed = delivery_action(3, COMMIT_A);

    store
        .request_approval("approval-old", &original, &agent(), &policy)
        .unwrap();
    store
        .approve_approval("approval-old", &user(), &policy)
        .unwrap();
    assert_eq!(
        store.check_approval("approval-old", &changed),
        Err(ApprovalError::ActionMismatch(ActionMismatch::Parameters))
    );

    store
        .request_approval("approval-new", &changed, &agent(), &policy)
        .unwrap();
    assert_eq!(
        store.get_approval("approval-old").unwrap().state,
        ApprovalState::Superseded {
            approved_by: Some(user())
        }
    );
    assert_eq!(
        store.check_approval("approval-old", &original),
        Err(ApprovalError::NotApproved {
            approval_id: "approval-old".into(),
            state: ApprovalStateKind::Superseded,
        })
    );
    store
        .approve_approval("approval-new", &reviewer(), &policy)
        .unwrap();
    assert_eq!(store.check_approval("approval-new", &changed), Ok(()));
}
#[test]
fn changed_candidate_commit_fails_check_and_supersedes_old_approval() {
    let (_directory, store) = new_store();
    let policy = allowlist();
    let original = delivery_action(4, COMMIT_A);
    let changed = delivery_action(4, COMMIT_B);

    store
        .request_approval("approval-old", &original, &agent(), &policy)
        .unwrap();
    store
        .approve_approval("approval-old", &user(), &policy)
        .unwrap();
    assert_eq!(
        store.check_approval("approval-old", &changed),
        Err(ApprovalError::ActionMismatch(
            ActionMismatch::CandidateCommit
        ))
    );

    store
        .request_approval("approval-new", &changed, &agent(), &policy)
        .unwrap();
    assert_eq!(
        store.get_approval("approval-old").unwrap().state.kind(),
        ApprovalStateKind::Superseded
    );
}

#[test]
fn agent_cannot_approve_its_own_request() {
    let (_directory, store) = new_store();
    let policy = allowlist();
    let proposed = delivery_action(5, COMMIT_A);

    store
        .request_approval("approval-1", &proposed, &agent(), &policy)
        .unwrap();
    assert_eq!(
        store.approve_approval("approval-1", &agent(), &policy),
        Err(ApprovalError::UnauthorizedActor {
            actor_id: "agent-1".into(),
        })
    );
    assert_eq!(
        store.get_approval("approval-1").unwrap().state,
        ApprovalState::Requested
    );
}

#[test]
fn rejected_approval_cannot_transition_to_approved() {
    let (_directory, store) = new_store();
    let policy = allowlist();
    let proposed = delivery_action(6, COMMIT_A);

    store
        .request_approval("approval-1", &proposed, &agent(), &policy)
        .unwrap();
    store
        .reject_approval("approval-1", &user(), &policy)
        .unwrap();
    assert_eq!(
        store.approve_approval("approval-1", &reviewer(), &policy),
        Err(ApprovalError::IllegalTransition {
            from: Some(ApprovalStateKind::Rejected),
            event: orchestrator_core::approval::ApprovalEventKind::Approved,
        })
    );
}

#[test]
fn superseded_approval_cannot_be_reused() {
    let (_directory, store) = new_store();
    let policy = allowlist();
    let original = delivery_action(7, COMMIT_A);
    let replacement = delivery_action(8, COMMIT_A);

    store
        .request_approval("approval-old", &original, &agent(), &policy)
        .unwrap();
    store
        .approve_approval("approval-old", &user(), &policy)
        .unwrap();
    store
        .request_approval("approval-new", &replacement, &agent(), &policy)
        .unwrap();

    assert_eq!(
        store.check_approval("approval-old", &original),
        Err(ApprovalError::NotApproved {
            approval_id: "approval-old".into(),
            state: ApprovalStateKind::Superseded,
        })
    );
}

#[test]
fn policy_change_requires_approved_policy_approval() {
    let (_directory, store) = new_store();
    let policy = allowlist();
    let change = action(9, COMMIT_A, ApprovalActionKind::PolicyChange);

    assert_eq!(
        store.request_approval("agent-policy", &change, &agent(), &policy),
        Err(ApprovalError::UnauthorizedPolicyChange {
            actor_id: "agent-1".into(),
        })
    );
    assert_eq!(
        store.check_approval("missing-policy", &change),
        Err(ApprovalError::NotFound {
            approval_id: "missing-policy".into(),
        })
    );

    store
        .request_approval("policy-approval", &change, &user(), &policy)
        .unwrap();
    assert_eq!(
        store.check_approval("policy-approval", &change),
        Err(ApprovalError::NotApproved {
            approval_id: "policy-approval".into(),
            state: ApprovalStateKind::Requested,
        })
    );
    store
        .approve_approval("policy-approval", &reviewer(), &policy)
        .unwrap();
    assert_eq!(store.check_approval("policy-approval", &change), Ok(()));
}

#[test]
fn approval_state_and_event_roll_back_together() {
    let (directory, store) = new_store();
    let policy = allowlist();
    let proposed = delivery_action(10, COMMIT_A);
    store
        .request_approval("approval-1", &proposed, &agent(), &policy)
        .unwrap();
    let original_events = store.approval_events("approval-1").unwrap();

    create_failure_trigger(&directory.path().join("store.sqlite"));
    assert!(matches!(
        store.approve_approval("approval-1", &user(), &policy),
        Err(ApprovalError::Persistence(_))
    ));
    assert_eq!(
        store.get_approval("approval-1").unwrap().state,
        ApprovalState::Requested
    );
    assert_eq!(
        store.approval_events("approval-1").unwrap(),
        original_events
    );
}

/// The payloads of one task's `approval.<event>` journal rows, in journal order.
fn approval_payloads(store: &SqliteStore, event: &str) -> Vec<serde_json::Value> {
    store
        .task_events_after("t1", 0, 100)
        .unwrap()
        .into_iter()
        .filter(|row| row.kind == format!("approval.{event}"))
        .map(|row| row.payload)
        .collect()
}

#[test]
fn decisions_journal_the_allowlist_entry_and_policy_digest_that_admitted_them() {
    let (_directory, store) = new_store();
    let policy = allowlist();
    for id in ["approved-by-user", "approved-by-reviewer", "rejected"] {
        store
            .request_approval(id, &delivery_action(12, COMMIT_A), &agent(), &policy)
            .unwrap();
    }
    store
        .approve_approval("approved-by-user", &user(), &policy)
        .unwrap();
    store
        .approve_approval("approved-by-reviewer", &reviewer(), &policy)
        .unwrap();
    store.reject_approval("rejected", &user(), &policy).unwrap();

    let approved = approval_payloads(&store, "approved");
    assert_eq!(approved.len(), 2);
    assert_eq!(approved[0]["approval_id"], "approved-by-user");
    assert_eq!(approved[0]["allowlist_entry"], "user:user-1");
    assert_eq!(approved[0]["policy_digest"], policy.policy_digest());
    assert_eq!(approved[1]["approval_id"], "approved-by-reviewer");
    assert_eq!(approved[1]["allowlist_entry"], "approved:reviewer-1");
    assert_eq!(approved[1]["policy_digest"], policy.policy_digest());

    let rejected = approval_payloads(&store, "rejected");
    assert_eq!(rejected.len(), 1);
    assert_eq!(rejected[0]["approval_id"], "rejected");
    assert_eq!(rejected[0]["allowlist_entry"], "user:user-1");
    assert_eq!(rejected[0]["policy_digest"], policy.policy_digest());
}

#[test]
fn decision_view_names_the_approver_and_the_authority_that_admitted_it() {
    let (_directory, store) = new_store();
    let policy = allowlist();
    for id in ["by-user", "by-reviewer", "rejected"] {
        store
            .request_approval(id, &delivery_action(12, COMMIT_A), &agent(), &policy)
            .unwrap();
    }
    store.approve_approval("by-user", &user(), &policy).unwrap();
    store
        .approve_approval("by-reviewer", &reviewer(), &policy)
        .unwrap();
    store.reject_approval("rejected", &user(), &policy).unwrap();
    // A different action supersedes both approved grants, which keep their approver and authority.
    store
        .request_approval(
            "replacement",
            &delivery_action(13, COMMIT_A),
            &agent(),
            &policy,
        )
        .unwrap();

    let decisions = store.approval_decisions_for_task("t1").unwrap();
    let view = |id: &str| {
        decisions
            .iter()
            .find(|view| view.approval_id == id)
            .unwrap()
    };
    let digest = policy.policy_digest();
    assert_eq!(view("by-user").approved_by, Some(user()));
    assert_eq!(
        view("by-user").authority,
        Some(DecisionAuthority {
            allowlist_entry: "user:user-1".into(),
            policy_digest: digest.clone(),
        })
    );
    assert_eq!(view("by-reviewer").approved_by, Some(reviewer()));
    assert_eq!(
        view("by-reviewer").authority,
        Some(DecisionAuthority {
            allowlist_entry: "approved:reviewer-1".into(),
            policy_digest: digest,
        })
    );
    for id in ["rejected", "replacement"] {
        assert_eq!(view(id).approved_by, None);
        assert_eq!(view(id).authority, None);
    }
}

#[test]
fn a_decision_by_an_actor_off_the_allowlist_journals_refusals_without_authority() {
    let (_directory, store) = new_store();
    let policy = allowlist();
    store
        .request_approval(
            "approval-1",
            &delivery_action(13, COMMIT_A),
            &agent(),
            &policy,
        )
        .unwrap();
    let outsider = Actor::User("outsider".into());

    assert_eq!(
        store.approve_approval("approval-1", &outsider, &policy),
        Err(ApprovalError::UnauthorizedActor {
            actor_id: "outsider".into(),
        })
    );
    assert_eq!(
        store.reject_approval("approval-1", &outsider, &policy),
        Err(ApprovalError::UnauthorizedActor {
            actor_id: "outsider".into(),
        })
    );
    assert_eq!(
        store.get_approval("approval-1").unwrap().state,
        ApprovalState::Requested
    );
    assert!(approval_payloads(&store, "approved").is_empty());
    assert!(approval_payloads(&store, "rejected").is_empty());
    let refusals = approval_payloads(&store, "refused");
    assert_eq!(refusals.len(), 2);
    for refusal in refusals {
        assert!(refusal.get("allowlist_entry").is_none());
        assert!(refusal.get("policy_digest").is_none());
    }
}

#[test]
fn each_decision_records_the_policy_digest_in_force_when_it_was_made() {
    let (_directory, store) = new_store();
    let before = allowlist();
    let widened = ApproverAllowlist::new("user-1", ["reviewer-1", "reviewer-2"]).unwrap();
    assert_eq!(
        ApproverAllowlist::new("user-1", ["reviewer-2", "reviewer-1"])
            .unwrap()
            .policy_digest(),
        widened.policy_digest(),
        "the digest does not depend on the order identities were listed"
    );
    assert_ne!(before.policy_digest(), widened.policy_digest());
    assert_ne!(
        before.policy_digest(),
        ApproverAllowlist::new("user-2", ["reviewer-1"])
            .unwrap()
            .policy_digest()
    );

    store
        .request_approval(
            "approval-1",
            &delivery_action(14, COMMIT_A),
            &agent(),
            &before,
        )
        .unwrap();
    store
        .approve_approval("approval-1", &user(), &before)
        .unwrap();
    store
        .request_approval(
            "approval-2",
            &delivery_action(14, COMMIT_A),
            &agent(),
            &widened,
        )
        .unwrap();
    store
        .approve_approval(
            "approval-2",
            &Actor::Approved("reviewer-2".into()),
            &widened,
        )
        .unwrap();

    let approved = approval_payloads(&store, "approved");
    assert_eq!(approved.len(), 2);
    assert_eq!(approved[0]["policy_digest"], before.policy_digest());
    assert_eq!(approved[1]["policy_digest"], widened.policy_digest());
    assert_eq!(approved[1]["allowlist_entry"], "approved:reviewer-2");
}

fn create_failure_trigger(path: &std::path::Path) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(false)
            .foreign_keys(true)
            .busy_timeout(std::time::Duration::from_secs(5));
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        sqlx::query(
            "CREATE TRIGGER reject_approval_events BEFORE INSERT ON approval_events \
             BEGIN SELECT RAISE(ABORT, 'forced approval event failure'); END",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;
    });
}

#[test]
fn approvals_and_events_survive_reopen() {
    let (directory, store) = new_store();
    let path = directory.path().join("store.sqlite");
    let policy = allowlist();
    let proposed = delivery_action(11, COMMIT_A);
    store
        .request_approval("approval-1", &proposed, &agent(), &policy)
        .unwrap();
    store
        .approve_approval("approval-1", &reviewer(), &policy)
        .unwrap();
    let expected = store.get_approval("approval-1").unwrap();
    let expected_events = store.approval_events("approval-1").unwrap();
    drop(store);

    let reopened = SqliteStore::new(&path).unwrap();
    assert_eq!(reopened.get_approval("approval-1").unwrap(), expected);
    assert_eq!(
        reopened.approval_events("approval-1").unwrap(),
        expected_events
    );
    assert_eq!(reopened.check_approval("approval-1", &proposed), Ok(()));
}

fn refused_events(store: &SqliteStore) -> Vec<orchestrator_store::StreamEvent> {
    store
        .stream_events_after(0, 100)
        .unwrap()
        .into_iter()
        .filter(|event| event.kind == "approval.refused")
        .collect()
}

fn assert_refusal_payload(
    event: &orchestrator_store::StreamEvent,
    task_id: &str,
    approval_id: &str,
    action_kind: &str,
    by: &str,
    reason: &str,
) {
    assert_eq!(event.kind, "approval.refused");
    assert_eq!(event.task_id, task_id);
    let object = event.payload.as_object().expect("object payload");
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, ["action_kind", "actor_kind", "approval_id", "by", "reason"]);
    assert_eq!(object["actor_kind"], actor_kind_of(by));
    assert_eq!(object["approval_id"], approval_id);
    assert_eq!(object["action_kind"], action_kind);
    assert_eq!(object["by"], by);
    assert_eq!(object["reason"], reason);
}

/// The kind of the actor each refusal fixture names. The fixtures use one identity per kind.
fn actor_kind_of(by: &str) -> &'static str {
    match by {
        "stranger" | "user-1" => "user",
        "agent-1" => "agent",
        "reviewer-1" => "approved",
        other => panic!("no actor kind fixture for {other:?}"),
    }
}

fn create_durable_event_failure_trigger(path: &std::path::Path) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(false)
            .foreign_keys(true)
            .busy_timeout(std::time::Duration::from_secs(5));
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        sqlx::query(
            "CREATE TRIGGER reject_durable_events BEFORE INSERT ON durable_events \
             BEGIN SELECT RAISE(ABORT, 'forced durable event failure'); END",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;
    });
}

#[test]
fn unauthorized_rejection_is_journaled_with_reason() {
    let (_directory, store) = new_store();
    let policy = allowlist();
    let proposed = delivery_action(20, COMMIT_A);
    let stranger = Actor::User("stranger".into());

    store
        .request_approval("approval-1", &proposed, &agent(), &policy)
        .unwrap();
    assert_eq!(
        store.reject_approval("approval-1", &stranger, &policy),
        Err(ApprovalError::UnauthorizedActor {
            actor_id: "stranger".into(),
        })
    );
    assert_eq!(
        store.get_approval("approval-1").unwrap().state,
        ApprovalState::Requested
    );

    let refused = refused_events(&store);
    assert_eq!(refused.len(), 1);
    assert_refusal_payload(
        &refused[0],
        "t1",
        "approval-1",
        "delivery.pull_request_create",
        "stranger",
        "unauthorized_actor",
    );
}

#[test]
fn agent_rejection_is_journaled_with_agent_cannot_decide() {
    let (_directory, store) = new_store();
    let policy = allowlist();
    let proposed = delivery_action(21, COMMIT_A);

    store
        .request_approval("approval-1", &proposed, &agent(), &policy)
        .unwrap();
    assert_eq!(
        store.reject_approval("approval-1", &agent(), &policy),
        Err(ApprovalError::UnauthorizedActor {
            actor_id: "agent-1".into(),
        })
    );
    assert_eq!(
        store.get_approval("approval-1").unwrap().state,
        ApprovalState::Requested
    );

    let refused = refused_events(&store);
    assert_eq!(refused.len(), 1);
    assert_refusal_payload(
        &refused[0],
        "t1",
        "approval-1",
        "delivery.pull_request_create",
        "agent-1",
        "agent_cannot_decide",
    );
}

#[test]
fn unauthorized_policy_change_is_journaled_with_reason() {
    let (_directory, store) = new_store();
    let policy = allowlist();
    let change = action(22, COMMIT_A, ApprovalActionKind::PolicyChange);

    assert_eq!(
        store.request_approval("agent-policy", &change, &agent(), &policy),
        Err(ApprovalError::UnauthorizedPolicyChange {
            actor_id: "agent-1".into(),
        })
    );

    let refused = refused_events(&store);
    assert_eq!(refused.len(), 1);
    assert_refusal_payload(
        &refused[0],
        "t1",
        "agent-policy",
        "policy_change",
        "agent-1",
        "unauthorized_policy_change",
    );
}

#[test]
fn redeciding_rejected_and_superseded_approvals_is_journaled_as_illegal_transition() {
    let (_directory, store) = new_store();
    let policy = allowlist();
    let first = delivery_action(23, COMMIT_A);
    let second = delivery_action(24, COMMIT_B);

    store
        .request_approval("approval-rej", &first, &agent(), &policy)
        .unwrap();
    store
        .reject_approval("approval-rej", &user(), &policy)
        .unwrap();
    assert!(matches!(
        store.reject_approval("approval-rej", &reviewer(), &policy),
        Err(ApprovalError::IllegalTransition { .. })
    ));
    assert_eq!(
        store.get_approval("approval-rej").unwrap().state,
        ApprovalState::Rejected
    );
    assert!(matches!(
        store.approve_approval("approval-rej", &reviewer(), &policy),
        Err(ApprovalError::IllegalTransition { .. })
    ));
    assert_eq!(
        store.get_approval("approval-rej").unwrap().state,
        ApprovalState::Rejected
    );

    store
        .request_approval("approval-sup", &first, &agent(), &policy)
        .unwrap();
    store
        .request_approval("approval-new", &second, &agent(), &policy)
        .unwrap();
    assert!(matches!(
        store.reject_approval("approval-sup", &user(), &policy),
        Err(ApprovalError::IllegalTransition { .. })
    ));
    assert_eq!(
        store.get_approval("approval-sup").unwrap().state,
        ApprovalState::Superseded { approved_by: None }
    );
    assert!(matches!(
        store.approve_approval("approval-sup", &user(), &policy),
        Err(ApprovalError::IllegalTransition { .. })
    ));
    assert_eq!(
        store.get_approval("approval-sup").unwrap().state,
        ApprovalState::Superseded { approved_by: None }
    );

    let refused = refused_events(&store);
    assert_eq!(refused.len(), 4);
    assert_refusal_payload(
        &refused[0],
        "t1",
        "approval-rej",
        "delivery.pull_request_create",
        "reviewer-1",
        "illegal_transition",
    );
    assert_refusal_payload(
        &refused[1],
        "t1",
        "approval-rej",
        "delivery.pull_request_create",
        "reviewer-1",
        "illegal_transition",
    );
    assert_refusal_payload(
        &refused[2],
        "t1",
        "approval-sup",
        "delivery.pull_request_create",
        "user-1",
        "illegal_transition",
    );
    assert_refusal_payload(
        &refused[3],
        "t1",
        "approval-sup",
        "delivery.pull_request_create",
        "user-1",
        "illegal_transition",
    );
}

#[test]
fn missing_approval_refusal_writes_no_event() {
    let (_directory, store) = new_store();
    let policy = allowlist();
    let stranger = Actor::User("stranger".into());

    assert_eq!(
        store.reject_approval("missing", &stranger, &policy),
        Err(ApprovalError::UnauthorizedActor {
            actor_id: "stranger".into(),
        })
    );
    assert_eq!(
        store.reject_approval("missing", &user(), &policy),
        Err(ApprovalError::NotFound {
            approval_id: "missing".into(),
        })
    );
    assert!(refused_events(&store).is_empty());
}

#[test]
fn refusal_persistence_failure_returns_persistence_error_and_denies_action() {
    let (directory, store) = new_store();
    let policy = allowlist();
    let proposed = delivery_action(25, COMMIT_A);
    let change = action(26, COMMIT_A, ApprovalActionKind::PolicyChange);
    let stranger = Actor::User("stranger".into());

    store
        .request_approval("approval-1", &proposed, &agent(), &policy)
        .unwrap();
    create_durable_event_failure_trigger(&directory.path().join("store.sqlite"));

    assert!(matches!(
        store.reject_approval("approval-1", &stranger, &policy),
        Err(ApprovalError::Persistence(_))
    ));
    assert_eq!(
        store.get_approval("approval-1").unwrap().state,
        ApprovalState::Requested
    );
    assert!(matches!(
        store.request_approval("agent-policy", &change, &agent(), &policy),
        Err(ApprovalError::Persistence(_))
    ));
}

const PULL_REQUEST_CREATE: &str = "delivery.pull_request_create";

fn decision_rows(
    store: &SqliteStore,
    task_id: &str,
) -> Vec<(String, &'static str, ApprovalStateKind, Option<Actor>)> {
    store
        .approval_decisions_for_task(task_id)
        .unwrap()
        .into_iter()
        .map(|row| (row.approval_id, row.action_kind, row.state, row.approved_by))
        .collect()
}

#[test]
fn approval_decisions_for_task_names_the_approver_of_a_superseded_grant() {
    let (_directory, store) = new_store();
    let policy = allowlist();
    store
        .request_approval(
            "approval-1",
            &delivery_action(6, COMMIT_A),
            &agent(),
            &policy,
        )
        .unwrap();
    store
        .approve_approval("approval-1", &user(), &policy)
        .unwrap();
    store
        .request_approval(
            "approval-2",
            &delivery_action(7, COMMIT_A),
            &agent(),
            &policy,
        )
        .unwrap();

    assert_eq!(
        decision_rows(&store, "t1"),
        vec![
            (
                "approval-1".to_owned(),
                PULL_REQUEST_CREATE,
                ApprovalStateKind::Superseded,
                Some(user()),
            ),
            (
                "approval-2".to_owned(),
                PULL_REQUEST_CREATE,
                ApprovalStateKind::Requested,
                None,
            ),
        ]
    );
}

#[test]
fn approval_decisions_for_task_report_rejected_and_approved_states() {
    let (_directory, store) = new_store();
    let policy = allowlist();
    store
        .request_approval(
            "approval-1",
            &delivery_action(8, COMMIT_A),
            &agent(),
            &policy,
        )
        .unwrap();
    store
        .reject_approval("approval-1", &reviewer(), &policy)
        .unwrap();
    store
        .request_approval(
            "approval-2",
            &delivery_action(9, COMMIT_B),
            &agent(),
            &policy,
        )
        .unwrap();
    store
        .approve_approval("approval-2", &reviewer(), &policy)
        .unwrap();

    assert_eq!(
        decision_rows(&store, "t1"),
        vec![
            (
                "approval-1".to_owned(),
                PULL_REQUEST_CREATE,
                ApprovalStateKind::Rejected,
                None,
            ),
            (
                "approval-2".to_owned(),
                PULL_REQUEST_CREATE,
                ApprovalStateKind::Approved,
                Some(reviewer()),
            ),
        ]
    );
}

#[test]
fn approval_decisions_for_an_unknown_task_are_empty() {
    let (_directory, store) = new_store();
    assert!(decision_rows(&store, "no-such-task").is_empty());
}

#[test]
fn approval_decisions_refuse_an_empty_task_id() {
    let (_directory, store) = new_store();
    assert_eq!(
        store.approval_decisions_for_task("").map(|rows| rows.len()),
        Err(ApprovalError::InvalidTaskId)
    );
}
