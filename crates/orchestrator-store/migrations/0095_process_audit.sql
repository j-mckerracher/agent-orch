-- DPES-739: journal rows for facts with no task and no session: daemon and watcher health, and the
-- tool calls of conversation turns. `durable_events.task_id` is NOT NULL, so these rows live here.
-- Append-only: UPDATE and DELETE abort. No row is projected to the SIEM, which requires a session.
CREATE TABLE process_audit (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    kind TEXT NOT NULL CHECK (kind IN ('daemon.health', 'watcher.health', 'tool.call_finished')),
    payload TEXT NOT NULL CHECK (json_valid(payload)),
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);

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
