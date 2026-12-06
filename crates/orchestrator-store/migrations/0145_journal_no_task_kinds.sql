-- DPES-739: journal rows for the changes that had none. Each row has no task and no session, so
-- it lives in `process_audit`: a machine-level posture setting (`settings.changed`), a hold on a
-- proposal (`decision_hold.*`), and a standing grant created, revoked or deleted
-- (`standing_grant.*`). A hold on an approval names a task, so it goes to `durable_events`, which
-- takes any kind. A watcher stop is a `watcher.health` row, which the table already allows.
--
-- The table's CHECK on `kind` cannot be altered, so it is rebuilt the way 0052 rebuilt
-- standing_grants. Every row keeps its sequence and its values. The append-only triggers are
-- created again below, because DROP TABLE removes them.

CREATE TABLE process_audit_new (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    kind TEXT NOT NULL CHECK (kind IN (
        'daemon.health', 'watcher.health', 'tool.call_finished',
        'settings.changed', 'decision_hold.set', 'decision_hold.released',
        'standing_grant.created', 'standing_grant.revoked', 'standing_grant.deleted')),
    payload TEXT NOT NULL CHECK (json_valid(payload)),
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);

INSERT INTO process_audit_new (sequence, kind, payload, created_at)
SELECT sequence, kind, payload, created_at FROM process_audit;

DROP TABLE process_audit;
ALTER TABLE process_audit_new RENAME TO process_audit;

CREATE TRIGGER process_audit_no_update
BEFORE UPDATE ON process_audit
BEGIN
    SELECT RAISE(ABORT, 'process audit is append-only');
END;

CREATE TRIGGER process_audit_no_delete
BEFORE DELETE ON process_audit
BEGIN
    SELECT RAISE(ABORT, 'process audit is append-only');
END;
