//! Persistent result mapping shared by every mutating RPC method.
//!
//! The database claim prevents duplicate execution across retries and restarts.
//! A process-wide mutex serializes claims and effects within the daemon.
//! Updated: 2026-11-08T12:21:37-07:00.

use std::sync::{Mutex, MutexGuard};

use orchestrator_core::force_stop::ForceStopProof;
use orchestrator_ipc::RpcError;
use orchestrator_store::{IdempotencyStart, SqliteStore, StoreError};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

#[derive(Deserialize, Serialize)]
#[serde(tag = "status", content = "body", rename_all = "snake_case")]
enum CachedReply {
    Success(Value),
    Failure(RpcError),
}

#[derive(Deserialize)]
struct CachedForceStop {
    outcome: ForceStopProof,
    audit_recorded: bool,
}

pub(super) fn success_record(value: Value) -> Result<Value, RpcError> {
    serde_json::to_value(CachedReply::Success(value)).map_err(|_| RpcError::Internal)
}

/// Key prefix reserved for execution claims made by approved action proposals
/// (DPES-1105). Clients may not use it, so they cannot pre-claim one.
pub(crate) const ACTION_KEY_PREFIX: &str = "action-";

/// A completed request must not be re-resolved against subsequently changed defaults.
pub(crate) fn replay<P: Serialize>(
    store: &SqliteStore,
    method: &str,
    key: &str,
    params: &P,
) -> Result<Option<Value>, RpcError> {
    if !valid_key(key) || key.starts_with(ACTION_KEY_PREFIX) {
        return Err(RpcError::InvalidParams);
    }
    match store
        .lookup_idempotency(key, method, &fingerprint(method, params)?)
        .map_err(map_store_error)?
    {
        Some(IdempotencyStart::Completed(reply)) => decode_reply(reply).map(Some),
        Some(IdempotencyStart::InProgress) => Err(RpcError::IdempotencyInProgress),
        Some(IdempotencyStart::Started) => Err(RpcError::Internal),
        None => Ok(None),
    }
}

pub(crate) fn run<P: Serialize>(
    store: &SqliteStore,
    gate: &Mutex<()>,
    method: &str,
    key: &str,
    params: &P,
    operation: impl FnOnce() -> Result<Value, RpcError>,
) -> Result<Value, RpcError> {
    run_guarded(store, gate, method, key, params, || Ok(()), operation)
}

/// `run`, with `guard` checked under the gate before the key is claimed. A refusal from `guard` stores
/// no reply, so the same key may be sent again once the refusal no longer holds (DPES-882). A completed
/// reply for the same key and request is returned. A conflicting key or an in-progress claim is
/// refused, both without running `guard` (DPES-882).
pub(crate) fn run_guarded<P: Serialize>(
    store: &SqliteStore,
    gate: &Mutex<()>,
    method: &str,
    key: &str,
    params: &P,
    guard: impl FnOnce() -> Result<(), RpcError>,
    operation: impl FnOnce() -> Result<Value, RpcError>,
) -> Result<Value, RpcError> {
    if key.starts_with(ACTION_KEY_PREFIX) {
        return Err(RpcError::InvalidParams);
    }
    let held = gate.lock().unwrap_or_else(|error| error.into_inner());
    // The reply a completed request already got stands, even if the capacity it was given under is gone.
    // A different request or a claim still in progress is refused here, before the guard runs.
    if let Some(reply) = replay(store, method, key, params)? {
        return Ok(reply);
    }
    guard()?;
    run_locked(&held, store, method, key, params, operation)
}

/// `run_guarded`, for an operation that may wait on an agent. The claim is taken under `gate`, the
/// operation runs without it, and the reply is stored under it again, so one slow delivery does not hold
/// up every other mutation. A duplicate of a request still in progress is refused as
/// `IdempotencyInProgress`, as under `run_guarded`, because the claim is already stored.
pub(crate) fn run_released<P: Serialize>(
    store: &SqliteStore,
    gate: &Mutex<()>,
    method: &str,
    key: &str,
    params: &P,
    guard: impl FnOnce() -> Result<(), RpcError>,
    operation: impl FnOnce() -> Result<Value, RpcError>,
) -> Result<Value, RpcError> {
    if key.starts_with(ACTION_KEY_PREFIX) {
        return Err(RpcError::InvalidParams);
    }
    let fingerprint = {
        let held = gate.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(reply) = replay(store, method, key, params)? {
            return Ok(reply);
        }
        guard()?;
        let fingerprint = fingerprint(method, params)?;
        match store
            .begin_idempotency(key, method, &fingerprint)
            .map_err(map_store_error)?
        {
            IdempotencyStart::Started => {}
            IdempotencyStart::Completed(result) => return decode_reply(result),
            IdempotencyStart::InProgress => return Err(RpcError::IdempotencyInProgress),
        }
        drop(held);
        fingerprint
    };
    let reply = operation();
    let _held = gate.lock().unwrap_or_else(|error| error.into_inner());
    finish(store, method, key, &fingerprint, reply)
}

/// Runs a person's force stop once, using the outcome journal to recover proof if the receipt
/// cannot be written. The returned flag is true only when the outcome was journaled.
pub(crate) fn run_force_stop(
    store: &SqliteStore,
    gate: &Mutex<()>,
    task_id: &str,
    key: &str,
    params: &impl Serialize,
    operation: impl FnOnce() -> Result<ForceStopProof, RpcError>,
) -> Result<(ForceStopProof, bool), RpcError> {
    const METHOD: &str = "tasks.force_stop";
    if !valid_key(key) || key.starts_with(ACTION_KEY_PREFIX) {
        return Err(RpcError::InvalidParams);
    }
    let fingerprint = fingerprint(METHOD, params)?;
    let claim = {
        let _held = gate
            .lock()
            .map_err(|error| crate::api::internal("force stop claim", &error))?;
        match store.lookup_idempotency(key, METHOD, &fingerprint) {
            Ok(Some(claim)) => claim,
            Ok(None) => store
                .begin_idempotency(key, METHOD, &fingerprint)
                .map_err(map_store_error)?,
            Err(error) => return Err(map_store_error(error)),
        }
    };

    let proof = match claim {
        IdempotencyStart::Started => {
            let proof = match operation() {
                Ok(proof) => proof,
                Err(error) => {
                    return finish(store, METHOD, key, &fingerprint, Err(error.clone()))
                        .and(Err(error));
                }
            };
            let pending = force_stop_record(&proof, false)?;
            if let Err(error) = store.complete_idempotency(key, METHOD, &fingerprint, &pending) {
                crate::api::record_internal_cause("force stop proof receipt", &error);
                let audit_recorded = note_force_stop_write(
                    "force stop outcome journal",
                    store.journal_force_stop_proof(task_id, key, &fingerprint, &proof),
                );
                return Ok((proof, audit_recorded));
            }
            proof
        }
        IdempotencyStart::InProgress => {
            let Some(proof) = store
                .lookup_force_stop_proof(task_id, key)
                .map_err(map_store_error)?
            else {
                return Err(RpcError::IdempotencyInProgress);
            };
            note_force_stop_write(
                "force stop proof receipt repair",
                store.complete_idempotency(
                    key,
                    METHOD,
                    &fingerprint,
                    &force_stop_record(&proof, true)?,
                ),
            );
            return Ok((proof, true));
        }
        IdempotencyStart::Completed(reply) => {
            let cached: CachedForceStop = serde_json::from_value(decode_reply(reply)?)
                .map_err(|error| crate::api::internal("force stop proof receipt", &error))?;
            if cached.audit_recorded {
                return Ok((cached.outcome, true));
            }
            cached.outcome
        }
    };

    let audit_recorded = note_force_stop_write(
        "force stop outcome journal and receipt",
        store.record_force_stop_audit(
            task_id,
            key,
            &proof,
            &force_stop_record(&proof, false)?,
            &force_stop_record(&proof, true)?,
        ),
    ) || note_force_stop_write(
        "force stop outcome journal",
        store.journal_force_stop_proof(task_id, key, &fingerprint, &proof),
    );
    Ok((proof, audit_recorded))
}

fn force_stop_record(proof: &ForceStopProof, audit_recorded: bool) -> Result<Value, RpcError> {
    success_record(json!({"outcome": proof, "audit_recorded": audit_recorded}))
}

fn note_force_stop_write(source: &str, result: Result<(), StoreError>) -> bool {
    match result {
        Ok(()) => true,
        Err(error) => {
            crate::api::record_internal_cause(source, &error);
            false
        }
    }
}

/// `run` for a caller that already holds the gate. The guard is the proof.
pub(crate) fn run_locked<P: Serialize>(
    _held: &MutexGuard<'_, ()>,
    store: &SqliteStore,
    method: &str,
    key: &str,
    params: &P,
    operation: impl FnOnce() -> Result<Value, RpcError>,
) -> Result<Value, RpcError> {
    if !valid_key(key) {
        return Err(RpcError::InvalidParams);
    }
    let fingerprint = fingerprint(method, params)?;
    match store
        .begin_idempotency(key, method, &fingerprint)
        .map_err(map_store_error)?
    {
        IdempotencyStart::Completed(result) => return decode_reply(result),
        IdempotencyStart::InProgress => {
            // 2026-11-08 -07:00. A crash after an effect can leave a claimed key
            // without a result; retry fails closed as `IdempotencyInProgress`.
            // Recovery requires reconciliation at startup.
            return Err(RpcError::IdempotencyInProgress);
        }
        IdempotencyStart::Started => {}
    }

    finish(store, method, key, &fingerprint, operation())
}

/// Startup only: stores `reply` for a key that a stopped process claimed and never completed.
pub(crate) fn complete_interrupted_locked<P: Serialize>(
    _held: &MutexGuard<'_, ()>,
    store: &SqliteStore,
    method: &str,
    key: &str,
    params: &P,
    reply: Result<Value, RpcError>,
) -> Result<Value, RpcError> {
    let fingerprint = fingerprint(method, params)?;
    finish(store, method, key, &fingerprint, reply)
}

/// The ids a stored action run acts on. The first call makes them, stores them under `key` before any
/// effect, and returns them. A later call, a run resumed after a crash, gets the stored ids unchanged.
/// A claim left open with no ids made no effect yet, so it is refused as in progress.
pub(crate) fn stored_batch(
    store: &SqliteStore,
    method: &str,
    key: &str,
    params: &impl Serialize,
    make: impl FnOnce() -> Result<Vec<String>, RpcError>,
) -> Result<Vec<String>, RpcError> {
    let fingerprint = fingerprint(method, params)?;
    match store
        .begin_idempotency(key, method, &fingerprint)
        .map_err(map_store_error)?
    {
        IdempotencyStart::Completed(stored) => {
            serde_json::from_value(stored).map_err(|_| RpcError::Internal)
        }
        IdempotencyStart::InProgress => Err(RpcError::IdempotencyInProgress),
        IdempotencyStart::Started => {
            let ids = match make() {
                Ok(ids) => ids,
                Err(error) => {
                    store
                        .release_idempotency(key, method, &fingerprint)
                        .map_err(map_store_error)?;
                    return Err(error);
                }
            };
            let stored = serde_json::to_value(&ids).map_err(|_| RpcError::Internal)?;
            store
                .complete_idempotency(key, method, &fingerprint, &stored)
                .map_err(map_store_error)?;
            Ok(ids)
        }
    }
}

fn finish(
    store: &SqliteStore,
    method: &str,
    key: &str,
    fingerprint: &str,
    reply: Result<Value, RpcError>,
) -> Result<Value, RpcError> {
    // A capacity refusal is transient and wrote nothing: release the claim so the key can rerun.
    // CapacityExhausted has no other producer, so no other refusal is affected (DPES-882).
    if matches!(reply, Err(RpcError::CapacityExhausted)) {
        store
            .release_idempotency(key, method, fingerprint)
            .map_err(map_store_error)?;
        return reply;
    }
    let reply = match reply {
        Ok(value) => CachedReply::Success(value),
        Err(error) => CachedReply::Failure(error),
    };
    let cached = serde_json::to_value(&reply).map_err(|_| RpcError::Internal)?;
    store
        .complete_idempotency(key, method, fingerprint, &cached)
        .map_err(map_store_error)?;
    match reply {
        CachedReply::Success(value) => Ok(value),
        CachedReply::Failure(error) => Err(error),
    }
}

pub(crate) fn stable_id(prefix: &str, key: &str) -> String {
    format!("{prefix}-{}", hex(&Sha256::digest(key.as_bytes())))
}

fn fingerprint<P: Serialize>(method: &str, params: &P) -> Result<String, RpcError> {
    let encoded = serde_json::to_vec(&(method, params)).map_err(|_| RpcError::Internal)?;
    Ok(hex(&Sha256::digest(encoded)))
}

fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 128
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':'))
}

fn decode_reply(value: Value) -> Result<Value, RpcError> {
    match serde_json::from_value::<CachedReply>(value).map_err(|_| RpcError::Internal)? {
        CachedReply::Success(result) => Ok(result),
        CachedReply::Failure(error) => Err(error),
    }
}

pub(crate) fn map_store_error(error: StoreError) -> RpcError {
    match error {
        StoreError::InvalidIdempotencyKey => RpcError::InvalidParams,
        StoreError::IdempotencyConflict => RpcError::IdempotencyConflict,
        _ => crate::api::internal("idempotency", &error),
    }
}

fn hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut value = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        value.push(HEX[(byte >> 4) as usize] as char);
        value.push(HEX[(byte & 15) as usize] as char);
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;
    use orchestrator_core::contract::{
        AutonomyPolicy, DeliveryPolicy, ExecutionTarget, TaskContract, TaskKind, VerificationPolicy,
    };
    use orchestrator_core::force_stop::{ForceStopProof, UnconfirmedReason};
    use orchestrator_core::records::Project;
    use orchestrator_store::Store;
    use serde_json::json;
    use sqlx::Connection;
    use tempfile::TempDir;

    fn store() -> (TempDir, SqliteStore) {
        let dir = TempDir::new().unwrap();
        let store = SqliteStore::new(&dir.path().join("store.sqlite")).unwrap();
        (dir, store)
    }

    fn force_stop_store() -> (TempDir, SqliteStore) {
        let (dir, store) = store();
        store
            .register_project(&Project {
                id: "project-1".into(),
                root_path: "/repo".into(),
                settings: json!({}),
            })
            .unwrap();
        let contract = TaskContract {
            id: "task-1".into(),
            project_id: "project-1".into(),
            parent_id: None,
            objective: "Stop a task".into(),
            kind: TaskKind::Implement,
            agent: "codex".into(),
            dependencies: Vec::new(),
            verification: VerificationPolicy::None,
            delivery: DeliveryPolicy::LocalReview,
            autonomy: AutonomyPolicy::WorkspaceWrites,
            max_retries: 0,
            max_repairs: 0,
            model_selection: None,
            permission: Default::default(),
            work_item: None,
            execution_target: Some(ExecutionTarget::Local),
            title: None,
            cloud_overflow: None,
        };
        store
            .create(&contract, &crate::base_resolver::test_assignment(&contract))
            .unwrap();
        (dir, store)
    }

    fn execute_sql(dir: &TempDir, statement: &'static str) {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let options = sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(dir.path().join("store.sqlite"));
                let mut connection = sqlx::SqliteConnection::connect_with(&options)
                    .await
                    .unwrap();
                sqlx::query(statement)
                    .execute(&mut connection)
                    .await
                    .unwrap();
            });
    }

    const REFUSE_RECEIPT: &str = "CREATE TRIGGER refuse_receipt \
        BEFORE UPDATE OF result ON idempotency_records \
        BEGIN SELECT RAISE(ABORT, 'receipt unavailable'); END";
    const REFUSE_OUTCOME: &str = "CREATE TRIGGER refuse_outcome \
        BEFORE INSERT ON durable_events WHEN NEW.kind = 'task.force_stop_proved' \
        BEGIN SELECT RAISE(ABORT, 'outcome journal unavailable'); END";

    #[test]
    fn force_stop_recovers_journaled_proof_after_restart_without_a_receipt() {
        let (dir, store) = force_stop_store();
        let gate = Mutex::new(());
        let params = json!({"task_id": "task-1"});
        let proof = ForceStopProof::unconfirmed(
            UnconfirmedReason::CloudStopPending,
            Some("cancel_requested".to_owned()),
        );
        execute_sql(&dir, REFUSE_RECEIPT);

        assert_eq!(
            run_force_stop(&store, &gate, "task-1", "key-1", &params, || Ok(
                proof.clone()
            )),
            Ok((proof.clone(), true))
        );
        drop(store);
        let store = SqliteStore::new(&dir.path().join("store.sqlite")).unwrap();
        execute_sql(&dir, "DROP TRIGGER refuse_receipt");

        let no_action = || panic!("a known outcome must not repeat the stop");
        assert_eq!(
            run_force_stop(&store, &gate, "task-1", "key-1", &params, no_action),
            Ok((proof, true))
        );
        assert!(matches!(
            store.lookup_idempotency(
                "key-1",
                "tasks.force_stop",
                &fingerprint("tasks.force_stop", &params).unwrap()
            ),
            Ok(Some(IdempotencyStart::Completed(_)))
        ));
        assert_eq!(
            run_force_stop(
                &store,
                &gate,
                "task-2",
                "key-1",
                &json!({"task_id": "task-2"}),
                no_action
            ),
            Err(RpcError::IdempotencyConflict)
        );
        assert_eq!(
            store
                .stream_events_after(0, 20)
                .unwrap()
                .iter()
                .filter(|event| event.kind == "task.force_stop_unconfirmed")
                .count(),
            1
        );
    }

    #[test]
    fn force_stop_returns_known_proof_and_fails_closed_when_both_writes_fail() {
        let (dir, store) = force_stop_store();
        let gate = Mutex::new(());
        let params = json!({"task_id": "task-1"});
        execute_sql(&dir, REFUSE_RECEIPT);
        execute_sql(&dir, REFUSE_OUTCOME);

        assert_eq!(
            run_force_stop(&store, &gate, "task-1", "key-1", &params, || Ok(
                ForceStopProof::CloudCancelled
            )),
            Ok((ForceStopProof::CloudCancelled, false))
        );
        execute_sql(&dir, "DROP TRIGGER refuse_receipt");
        execute_sql(&dir, "DROP TRIGGER refuse_outcome");

        assert_eq!(
            run_force_stop(&store, &gate, "task-1", "key-2", &params, || Ok(
                ForceStopProof::CloudCancelled
            )),
            Ok((ForceStopProof::CloudCancelled, true))
        );
        assert_eq!(
            run_force_stop(&store, &gate, "task-1", "key-1", &params, || panic!(
                "an unknown outcome must not repeat the stop"
            )),
            Err(RpcError::IdempotencyInProgress)
        );
    }

    #[test]
    fn run_refuses_a_client_key_in_the_action_namespace() {
        let (_dir, store) = store();
        let gate = Mutex::new(());
        let result = run(
            &store,
            &gate,
            "workstreams.create",
            "action-abc",
            &json!({}),
            || panic!("the operation must not run"),
        );
        assert_eq!(result, Err(RpcError::InvalidParams));
    }

    #[test]
    fn run_locked_accepts_a_key_in_the_action_namespace() {
        let (_dir, store) = store();
        let gate = Mutex::new(());
        let held = gate.lock().unwrap();
        let result = run_locked(
            &held,
            &store,
            "workstreams.create",
            "action-abc",
            &json!({}),
            || Ok(json!({"ok": true})),
        );
        assert_eq!(result, Ok(json!({"ok": true})));
    }

    #[test]
    fn a_completed_reply_is_replayed_even_when_the_guard_now_refuses() {
        let (_dir, store) = store();
        let gate = Mutex::new(());
        let params = json!({"task": "t1"});
        let first = run_guarded(
            &store,
            &gate,
            "tasks.submit",
            "key-1",
            &params,
            || Ok(()),
            || Ok(json!({"id": "t1"})),
        );
        assert_eq!(first, Ok(json!({"id": "t1"})));

        // The last cloud slot is taken now: the identical second submission replays the success.
        let second = run_guarded(
            &store,
            &gate,
            "tasks.submit",
            "key-1",
            &params,
            || Err(RpcError::CapacityExhausted),
            || panic!("the operation must not run"),
        );
        assert_eq!(second, Ok(json!({"id": "t1"})));

        // A different request under the same key is still a conflict, whatever the guard says.
        let conflict = run_guarded(
            &store,
            &gate,
            "tasks.submit",
            "key-1",
            &json!({"task": "t2"}),
            || Ok(()),
            || panic!("the operation must not run"),
        );
        assert_eq!(conflict, Err(RpcError::IdempotencyConflict));
    }

    #[test]
    fn a_conflicting_or_in_progress_key_is_refused_before_the_guard_runs() {
        let (_dir, store) = store();
        let gate = Mutex::new(());
        let params = json!({"task": "t1"});
        run_guarded(
            &store,
            &gate,
            "tasks.submit",
            "key-1",
            &params,
            || Ok(()),
            || Ok(json!({"id": "t1"})),
        )
        .unwrap();
        let conflict = run_guarded(
            &store,
            &gate,
            "tasks.submit",
            "key-1",
            &json!({"task": "t2"}),
            || Err(RpcError::CapacityExhausted),
            || panic!("the operation must not run"),
        );
        assert_eq!(conflict, Err(RpcError::IdempotencyConflict));

        let claim = fingerprint("tasks.submit", &params).unwrap();
        store
            .begin_idempotency("key-2", "tasks.submit", &claim)
            .unwrap();
        let in_progress = run_guarded(
            &store,
            &gate,
            "tasks.submit",
            "key-2",
            &params,
            || Err(RpcError::Forbidden),
            || panic!("the operation must not run"),
        );
        assert_eq!(in_progress, Err(RpcError::IdempotencyInProgress));
    }
    #[test]
    fn run_released_leaves_the_gate_free_while_the_operation_runs() {
        let (_dir, store) = store();
        let gate = Mutex::new(());
        let reply = run_released(
            &store,
            &gate,
            "conversations.steer",
            "steer-1",
            &json!({"n": 1}),
            || Ok(()),
            || {
                assert!(
                    gate.try_lock().is_ok(),
                    "the gate must be free during delivery"
                );
                Ok(json!({"ok": true}))
            },
        );
        assert_eq!(reply, Ok(json!({"ok": true})));
    }

    #[test]
    fn run_released_refuses_a_duplicate_in_flight_and_replays_the_finished_reply() {
        let (_dir, store) = store();
        let gate = Mutex::new(());
        let params = json!({"n": 1});
        let first = run_released(
            &store,
            &gate,
            "conversations.steer",
            "steer-2",
            &params,
            || Ok(()),
            || {
                let duplicate = run_released(
                    &store,
                    &gate,
                    "conversations.steer",
                    "steer-2",
                    &params,
                    || Ok(()),
                    || panic!("the duplicate must not run"),
                );
                assert_eq!(duplicate, Err(RpcError::IdempotencyInProgress));
                Ok(json!({"steered": true}))
            },
        );
        assert_eq!(first, Ok(json!({"steered": true})));
        let again = run_released(
            &store,
            &gate,
            "conversations.steer",
            "steer-2",
            &params,
            || Ok(()),
            || panic!("a finished request must not run again"),
        );
        assert_eq!(again, Ok(json!({"steered": true})));
    }
}
