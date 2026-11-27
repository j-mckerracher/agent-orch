-- DPES-1220: orchestrator record lifecycle, part one: the record kinds and their tables.
--
-- Memory gains two kinds. 'brief' is the orchestrator's standing brief of a scope; a replaced
-- version is archived like any entry, and retention keeps the newest few. 'commitment' is what was
-- committed to; removing one closes it, and the archive keeps it as 'removed'.
--
-- SQLite cannot alter a CHECK, so memory_entries and memory_archive are rebuilt with every row.
-- The archive keeps its id counter (the AUTOINCREMENT sequence is carried over, as 0074 did for
-- conversation_entries) and its triggers. Its delete trigger is replaced in 0087, which lets
-- retention delete brief versions and nothing else.
--
-- decision_log and session_handoffs are new. A decision is never changed, except that its task
-- link is dropped when the task is pruned. A handoff is never changed.
--
-- task_origins.request_text keeps the user's words for a task the orchestrator started, so the
-- origin still says why the task exists after the transcript is cleared.

CREATE TABLE memory_entries_new (
    kind TEXT NOT NULL CHECK (kind IN ('preference', 'learning', 'brief', 'commitment')),
    scope TEXT NOT NULL
        CHECK (scope = 'global' OR scope GLOB 'workstream:?*' OR scope GLOB 'project:?*'),
    key TEXT NOT NULL CHECK (length(key) >= 1),
    text TEXT NOT NULL CHECK (length(CAST(text AS BLOB)) >= 1),
    written_by TEXT NOT NULL CHECK (written_by IN ('user', 'orchestrator')),
    created_at_ms INTEGER NOT NULL,
    confirmed_at_ms INTEGER NOT NULL,
    PRIMARY KEY (kind, scope, key)
);

INSERT INTO memory_entries_new
    (kind, scope, key, text, written_by, created_at_ms, confirmed_at_ms)
SELECT kind, scope, key, text, written_by, created_at_ms, confirmed_at_ms
FROM memory_entries;

DROP TABLE memory_entries;
ALTER TABLE memory_entries_new RENAME TO memory_entries;

CREATE TABLE memory_archive_new (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    kind TEXT NOT NULL CHECK (kind IN ('preference', 'learning', 'brief', 'commitment')),
    scope TEXT NOT NULL,
    key TEXT NOT NULL,
    text TEXT NOT NULL,
    written_by TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    confirmed_at_ms INTEGER NOT NULL,
    archived_at_ms INTEGER NOT NULL,
    reason TEXT NOT NULL CHECK (reason IN ('removed', 'replaced')),
    archived_by TEXT NOT NULL CHECK (archived_by IN ('user', 'orchestrator')),
    restored_at_ms INTEGER
);

INSERT INTO memory_archive_new
    (id, kind, scope, key, text, written_by, created_at_ms, confirmed_at_ms, archived_at_ms,
     reason, archived_by, restored_at_ms)
SELECT id, kind, scope, key, text, written_by, created_at_ms, confirmed_at_ms, archived_at_ms,
       reason, archived_by, restored_at_ms
FROM memory_archive;

-- The counter may be ahead of the newest row (archived rows are never deleted by a clear), so it
-- is carried over before the old table goes. The rename then names the counter row too.
DELETE FROM sqlite_sequence WHERE name = 'memory_archive_new';
INSERT INTO sqlite_sequence (name, seq)
SELECT 'memory_archive_new', seq FROM sqlite_sequence WHERE name = 'memory_archive';

DROP TABLE memory_archive;
ALTER TABLE memory_archive_new RENAME TO memory_archive;

CREATE INDEX memory_archive_by_document ON memory_archive(kind, scope, id);

CREATE TRIGGER memory_archive_no_delete BEFORE DELETE ON memory_archive
BEGIN
    SELECT RAISE(ABORT, 'archived memory entries are never deleted');
END;

CREATE TRIGGER memory_archive_restored_once BEFORE UPDATE ON memory_archive
WHEN OLD.restored_at_ms IS NOT NULL OR NEW.restored_at_ms IS NULL
  OR NEW.id IS NOT OLD.id OR NEW.kind IS NOT OLD.kind OR NEW.scope IS NOT OLD.scope
  OR NEW.key IS NOT OLD.key OR NEW.text IS NOT OLD.text OR NEW.written_by IS NOT OLD.written_by
  OR NEW.created_at_ms IS NOT OLD.created_at_ms OR NEW.confirmed_at_ms IS NOT OLD.confirmed_at_ms
  OR NEW.archived_at_ms IS NOT OLD.archived_at_ms OR NEW.reason IS NOT OLD.reason
  OR NEW.archived_by IS NOT OLD.archived_by
BEGIN
    SELECT RAISE(ABORT, 'an archived memory entry only records its restore, once');
END;

ALTER TABLE task_origins ADD COLUMN request_text TEXT
    CHECK (request_text IS NULL OR length(CAST(request_text AS BLOB)) BETWEEN 1 AND 8192);

CREATE TABLE decision_log (
    id TEXT PRIMARY KEY CHECK (length(id) > 0),
    scope_kind TEXT NOT NULL CHECK (scope_kind IN ('global', 'workstream', 'project')),
    scope_id TEXT CHECK (scope_id IS NULL OR length(scope_id) > 0),
    task_id TEXT REFERENCES tasks(id),
    workstream_id TEXT REFERENCES workstreams(id),
    actor TEXT NOT NULL CHECK (length(actor) BETWEEN 1 AND 64),
    decision TEXT NOT NULL CHECK (length(decision) BETWEEN 1 AND 64),
    reason TEXT,
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0)
);

CREATE INDEX decision_log_by_scope ON decision_log(scope_kind, scope_id, created_at_ms);
CREATE INDEX decision_log_by_task ON decision_log(task_id) WHERE task_id IS NOT NULL;

-- A decision is written once. Its task link may be set once after a `task.propose` creates the
-- task (NULL -> task id), or dropped when retention prunes the task (task id -> NULL).
CREATE TRIGGER decision_log_fixed BEFORE UPDATE ON decision_log
WHEN NEW.id IS NOT OLD.id OR NEW.scope_kind IS NOT OLD.scope_kind
  OR NEW.scope_id IS NOT OLD.scope_id OR NEW.workstream_id IS NOT OLD.workstream_id
  OR NEW.actor IS NOT OLD.actor OR NEW.decision IS NOT OLD.decision
  OR NEW.reason IS NOT OLD.reason OR NEW.created_at_ms IS NOT OLD.created_at_ms
  OR (OLD.task_id IS NOT NULL AND NEW.task_id IS NOT NULL AND NEW.task_id IS NOT OLD.task_id)
BEGIN
    SELECT RAISE(ABORT, 'a decision never changes, except to set or drop its task link');
END;

CREATE TABLE session_handoffs (
    id TEXT PRIMARY KEY CHECK (length(id) > 0),
    scope_kind TEXT NOT NULL CHECK (scope_kind IN ('global', 'workstream', 'project')),
    scope_id TEXT CHECK (scope_id IS NULL OR length(scope_id) > 0),
    agent TEXT NOT NULL CHECK (length(agent) BETWEEN 1 AND 64),
    model TEXT CHECK (model IS NULL OR length(model) BETWEEN 1 AND 128),
    reason TEXT NOT NULL CHECK (length(reason) BETWEEN 1 AND 64),
    summary TEXT NOT NULL CHECK (length(CAST(summary AS BLOB)) BETWEEN 1 AND 8192),
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0)
);

CREATE INDEX session_handoffs_by_scope ON session_handoffs(scope_kind, scope_id, created_at_ms);

CREATE TRIGGER session_handoffs_no_update BEFORE UPDATE ON session_handoffs
BEGIN
    SELECT RAISE(ABORT, 'a session handoff never changes');
END;
