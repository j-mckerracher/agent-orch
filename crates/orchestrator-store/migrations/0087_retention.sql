-- DPES-1220: orchestrator record lifecycle, part two: retention.
--
-- Settings: one nullable JSON column, where NULL means the defaults. Rust validates it.
--
-- Retention deletes rows that the triggers keep otherwise: conversation entries, decisions,
-- session handoffs, brief versions, worker status lines, task replies and agent activity.
-- retention_gate is open only inside the transaction of one retention delete, and it closes
-- before that transaction commits. The history clear (0032) keeps its own gate. Any other delete
-- of these rows is refused.
--
-- Also: tasks.pruned_at marks a finished task whose activity was pruned; worktree_slots tracks
-- the slots of each project; conversation_retention counts what retention removed per
-- conversation; retention_state keeps the last-run time and the database-cap notice state.

ALTER TABLE orchestrator_settings ADD COLUMN retention TEXT
    CHECK (retention IS NULL OR (json_valid(retention) AND length(retention) <= 2048));

ALTER TABLE tasks ADD COLUMN pruned_at INTEGER CHECK (pruned_at IS NULL OR pruned_at >= 0);

CREATE TABLE retention_gate (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    open INTEGER NOT NULL DEFAULT 0 CHECK (open IN (0, 1))
);

INSERT INTO retention_gate (id, open) VALUES (1, 0);

CREATE TABLE retention_state (
    key TEXT PRIMARY KEY CHECK (length(key) BETWEEN 1 AND 64),
    value TEXT NOT NULL CHECK (length(value) <= 256),
    updated_at_ms INTEGER NOT NULL
);

-- One row per worktree slot: when it was last used, when its dependency directories were removed,
-- and when it went back to the pool (NULL while it is in use).
CREATE TABLE worktree_slots (
    slot_path TEXT PRIMARY KEY CHECK (length(slot_path) > 0),
    project_id TEXT NOT NULL REFERENCES projects(id),
    last_used_at_ms INTEGER NOT NULL,
    deps_cleaned_at_ms INTEGER,
    released_at_ms INTEGER
);

CREATE INDEX worktree_slots_by_project ON worktree_slots(project_id);

CREATE TABLE conversation_retention (
    scope_kind TEXT NOT NULL CHECK (scope_kind IN ('global', 'workstream', 'project')),
    scope_id TEXT NOT NULL,
    pruned_count INTEGER NOT NULL DEFAULT 0 CHECK (pruned_count >= 0),
    last_pruned_at_ms INTEGER NOT NULL,
    retention_days INTEGER CHECK (retention_days IS NULL OR retention_days > 0),
    PRIMARY KEY (scope_kind, scope_id)
);

DROP TRIGGER conversation_entries_gated_delete;

CREATE TRIGGER conversation_entries_gated_delete BEFORE DELETE ON conversation_entries
WHEN NOT EXISTS (SELECT 1 FROM conversation_clear_gate WHERE id = 1 AND open = 1)
  AND NOT EXISTS (SELECT 1 FROM retention_gate WHERE id = 1 AND open = 1)
BEGIN
    SELECT RAISE(ABORT, 'conversation entries are deleted only by a history clear or retention');
END;

-- Archived entries are never deleted, except a brief version that retention keeps no longer.
DROP TRIGGER memory_archive_no_delete;

CREATE TRIGGER memory_archive_no_delete BEFORE DELETE ON memory_archive
WHEN OLD.kind <> 'brief' OR NOT EXISTS (SELECT 1 FROM retention_gate WHERE id = 1 AND open = 1)
BEGIN
    SELECT RAISE(ABORT, 'archived memory entries are deleted only by retention, brief versions only');
END;

CREATE TRIGGER decision_log_gated_delete BEFORE DELETE ON decision_log
WHEN NOT EXISTS (SELECT 1 FROM retention_gate WHERE id = 1 AND open = 1)
BEGIN
    SELECT RAISE(ABORT, 'decisions are deleted only by retention');
END;

CREATE TRIGGER session_handoffs_gated_delete BEFORE DELETE ON session_handoffs
WHEN NOT EXISTS (SELECT 1 FROM retention_gate WHERE id = 1 AND open = 1)
BEGIN
    SELECT RAISE(ABORT, 'session handoffs are deleted only by retention');
END;

-- A finished task's worker status lines, replies and agent activity go with its retention.
DROP TRIGGER task_status_events_no_delete;

CREATE TRIGGER task_status_events_gated_delete BEFORE DELETE ON task_status_events
WHEN NOT EXISTS (SELECT 1 FROM retention_gate WHERE id = 1 AND open = 1)
BEGIN
    SELECT RAISE(ABORT, 'status events are deleted only by retention');
END;

DROP TRIGGER task_messages_no_delete;

CREATE TRIGGER task_messages_gated_delete BEFORE DELETE ON task_messages
WHEN NOT EXISTS (SELECT 1 FROM retention_gate WHERE id = 1 AND open = 1)
BEGIN
    SELECT RAISE(ABORT, 'task messages are deleted only by retention');
END;

CREATE TRIGGER session_activity_gated_delete BEFORE DELETE ON session_activity
WHEN NOT EXISTS (SELECT 1 FROM retention_gate WHERE id = 1 AND open = 1)
BEGIN
    SELECT RAISE(ABORT, 'session activity is deleted only by retention');
END;
