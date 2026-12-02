//! The identity a running audit export carries is validated when the export starts. An identity the
//! exporter refuses stops the start, so the daemon never holds an identity that no envelope could carry.

use std::sync::Arc;

use orchestrator_diagnostics::Diagnostics;
use orchestrator_store::audit_envelope::ProjectionError;
use orchestrator_store::siem_export::{self, ExportError, CONFIG_FILE};
use orchestrator_store::SqliteStore;
use serde_json::json;

#[test]
fn an_identity_that_is_not_a_pseudonym_stops_the_start() {
    let dir = tempfile::tempdir().expect("temporary data directory");
    let key_path = dir.path().join("siem-signing.key");
    let config = json!({
        "enabled": true,
        "endpoint": "https://ingest.example.com/v1/ingest/audit-batches",
        "signing_principal_id": "firstmate-test",
        "signing_key_id": "ed25519-test-1",
        "key_path": key_path.to_str().expect("UTF-8 key path"),
        "home": {
            "home_id": "6f1c2a4e-9b3d-4c5e-8f60-718293a4b5c6",
            "timezone": "UTC",
            "user_id": "local-user",
            "identity_source": "local_account",
            "role": "firstmate",
        },
    });
    std::fs::write(dir.path().join(CONFIG_FILE), config.to_string())
        .expect("write siem-export.json");
    let store = Arc::new(SqliteStore::new(&dir.path().join("store.sqlite")).expect("open store"));
    let error = siem_export::start(store, dir.path(), Diagnostics::stderr())
        .err()
        .expect("an identity that is not a pseudonym refuses the start");
    assert!(
        matches!(error, ExportError::Context(ProjectionError::InvalidUserId)),
        "{error:?}"
    );
}
