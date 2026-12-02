-- DPES-1250: images in a conversation message.
--
-- A user message may carry up to three images, pasted or picked in the workspace composer. Each
-- image is one row here, written in the same transaction as its user_message entry, so the message
-- and its images commit together. The transcript reads the metadata only; the bytes come one image
-- at a time.
--
-- The rows are append-only, as the entries they belong to. Only a history clear (0032) and
-- transcript retention (0087) delete them, and both delete an entry's images before the entry. A
-- message without images has no rows, so every message written before this migration reads as it
-- did.

CREATE TABLE conversation_attachments (
    id TEXT PRIMARY KEY CHECK (length(id) > 0),
    entry_id TEXT NOT NULL REFERENCES conversation_entries(id),
    conversation_id TEXT NOT NULL REFERENCES conversations(id),
    turn_id TEXT NOT NULL REFERENCES conversation_turns(id),
    ordinal INTEGER NOT NULL CHECK (ordinal >= 0),
    mime_type TEXT NOT NULL CHECK (
        mime_type IN ('image/png', 'image/jpeg', 'image/gif', 'image/webp')
    ),
    byte_size INTEGER NOT NULL CHECK (byte_size BETWEEN 1 AND 4194304),
    bytes BLOB NOT NULL CHECK (length(bytes) = byte_size),
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    UNIQUE (entry_id, ordinal)
);

CREATE INDEX conversation_attachments_by_conversation
    ON conversation_attachments(conversation_id);
CREATE INDEX conversation_attachments_by_turn ON conversation_attachments(turn_id);

CREATE TRIGGER conversation_attachments_no_update
BEFORE UPDATE ON conversation_attachments
BEGIN
    SELECT RAISE(ABORT, 'conversation attachments are append-only');
END;

-- The same two gates as conversation_entries (0087): a history clear or a retention pass.
CREATE TRIGGER conversation_attachments_gated_delete
BEFORE DELETE ON conversation_attachments
WHEN NOT EXISTS (SELECT 1 FROM conversation_clear_gate WHERE id = 1 AND open = 1)
  AND NOT EXISTS (SELECT 1 FROM retention_gate WHERE id = 1 AND open = 1)
BEGIN
    SELECT RAISE(ABORT, 'conversation attachments are deleted only by a history clear or retention');
END;
