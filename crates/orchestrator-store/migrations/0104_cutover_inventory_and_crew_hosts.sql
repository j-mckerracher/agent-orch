-- Firstmate cutover steps 9 and 10:
-- 1. Scout decision inventory attestation (`report_inventories`).
-- 2. Remote crew hosts registry, scope bindings, idempotency journal, and append-only audit
--    (`crew_hosts`, `crew_host_bindings`, `crew_host_idempotency`, `crew_host_audit`).

CREATE TABLE report_inventories (
    task_id TEXT PRIMARY KEY REFERENCES tasks(id),
    report_digest TEXT NOT NULL CHECK (length(report_digest) = 64),
    decision_ids_json TEXT NOT NULL CHECK (json_valid(decision_ids_json)),
    question_generation INTEGER NOT NULL CHECK (question_generation >= 0),
    attested_by TEXT NOT NULL CHECK (length(attested_by) > 0),
    attested_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);

CREATE TABLE crew_hosts (
    host_id TEXT PRIMARY KEY CHECK (length(host_id) BETWEEN 1 AND 64),
    label TEXT NOT NULL CHECK (length(trim(label)) BETWEEN 1 AND 128),
    ssh_alias TEXT NOT NULL CHECK (length(ssh_alias) BETWEEN 1 AND 128),
    host_public_key TEXT NOT NULL CHECK (length(trim(host_public_key)) > 0),
    identity_file TEXT NOT NULL CHECK (length(trim(identity_file)) > 0),
    project_aliases_json TEXT NOT NULL CHECK (json_valid(project_aliases_json)),
    revoked_at TEXT,
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);

CREATE TABLE crew_host_bindings (
    target_kind TEXT NOT NULL CHECK (target_kind IN ('project', 'workstream')),
    target_id TEXT NOT NULL CHECK (length(target_id) > 0),
    host_id TEXT NOT NULL REFERENCES crew_hosts(host_id),
    bound_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    PRIMARY KEY (target_kind, target_id)
);

CREATE TABLE crew_host_idempotency (
    idempotency_key TEXT PRIMARY KEY CHECK (length(idempotency_key) = 64),
    host_id TEXT NOT NULL REFERENCES crew_hosts(host_id),
    method TEXT NOT NULL CHECK (length(method) > 0),
    payload_digest TEXT NOT NULL CHECK (length(payload_digest) = 64),
    disposition TEXT NOT NULL CHECK (length(disposition) > 0),
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);

CREATE TABLE crew_host_audit (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    host_id TEXT NOT NULL,
    direction TEXT NOT NULL CHECK (direction IN ('outbound', 'inbound')),
    method TEXT NOT NULL CHECK (length(method) > 0),
    payload_digest TEXT NOT NULL CHECK (length(payload_digest) = 64),
    outcome TEXT NOT NULL CHECK (length(outcome) > 0),
    correlation_id TEXT NOT NULL CHECK (length(correlation_id) > 0),
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);

CREATE TRIGGER crew_host_audit_no_update BEFORE UPDATE ON crew_host_audit
BEGIN
    SELECT RAISE(ABORT, 'crew_host_audit is append-only');
END;

CREATE TRIGGER crew_host_audit_no_delete BEFORE DELETE ON crew_host_audit
BEGIN
    SELECT RAISE(ABORT, 'crew_host_audit is append-only');
END;
