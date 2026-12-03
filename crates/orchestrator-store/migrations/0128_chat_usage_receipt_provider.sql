-- The daily usage summary counts chat-turn receipts per provider. A receipt keeps the
-- provider itself, because a history clear deletes the turn that names it. NULL means the
-- turn was already gone when the receipt was written or backfilled.
ALTER TABLE conversation_usage_receipts ADD COLUMN provider TEXT
    CHECK (provider IS NULL OR length(provider) > 0);

UPDATE conversation_usage_receipts SET provider = (
    SELECT runtime_name FROM conversation_turns WHERE conversation_turns.id = conversation_usage_receipts.turn_id
);

-- usage.summary selects chat receipts by time across every conversation.
CREATE INDEX conversation_usage_receipts_by_time
    ON conversation_usage_receipts(reported_at_ms);
