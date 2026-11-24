-- DPES-1133: queued follow-up messages for orchestrator conversations while a turn is running.
-- FIFO order is rowid ASC (created_at, id as tiebreaker). Cleared when conversation history clears.

CREATE TABLE IF NOT EXISTS conversation_queued_messages (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) > 0),
    conversation_id TEXT NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,
    idempotency_key TEXT NOT NULL UNIQUE CHECK (length(idempotency_key) > 0),
    text TEXT NOT NULL CHECK (length(text) > 0),
    selection_json TEXT,
    mode_json TEXT NOT NULL,
    actions INTEGER NOT NULL DEFAULT 0 CHECK (actions IN (0, 1)),
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);

CREATE INDEX IF NOT EXISTS idx_conversation_queued_messages_conv
    ON conversation_queued_messages(conversation_id, created_at, id);
