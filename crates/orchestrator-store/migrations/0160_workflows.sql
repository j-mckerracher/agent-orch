-- Workflows feature (DPES-940): incremental Capture Lessons checkpoints and
-- Lessons Audit review batches.

CREATE TABLE workflow_lesson_checkpoints (
    scope TEXT PRIMARY KEY CHECK (length(scope) > 0),
    last_swept_at_ms INTEGER NOT NULL CHECK (last_swept_at_ms >= 0),
    last_turn_id TEXT,
    pending_turn_id TEXT,
    pending_swept_at_ms INTEGER CHECK (pending_swept_at_ms IS NULL OR pending_swept_at_ms >= 0)
);

CREATE TABLE workflow_lesson_audit_batches (
    id TEXT PRIMARY KEY CHECK (length(id) > 0),
    state TEXT NOT NULL CHECK (state IN ('pending', 'applied', 'dismissed')),
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    applied_at_ms INTEGER CHECK (applied_at_ms IS NULL OR applied_at_ms >= 0),
    items_json TEXT NOT NULL CHECK (json_valid(items_json)),
    results_json TEXT CHECK (results_json IS NULL OR json_valid(results_json))
);

CREATE INDEX workflow_lesson_audit_batches_by_state
    ON workflow_lesson_audit_batches(state, created_at_ms DESC);
