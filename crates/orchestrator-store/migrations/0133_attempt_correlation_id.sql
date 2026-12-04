-- DPES-741: the audit correlation id belongs to the attempt, so the commit trailers stamped when a
-- local candidate is created and the handoff receipt written at delivery name the same id.
--
-- The store mints a UUIDv7 the first time an attempt needs one: when its local candidate is created,
-- or when a cloud attempt's receipt is claimed. The receipt copies it, and it never changes after that
-- (the trigger below). An attempt recorded before this migration takes the id of its receipt when it
-- has one. No id is invented for an attempt that has no receipt.
--
-- The CHECK admits only the canonical form that migration 0119 admits for a receipt.

ALTER TABLE attempts ADD COLUMN correlation_id TEXT
    CHECK (
        correlation_id IS NULL
        OR correlation_id GLOB '[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-7[0-9a-f][0-9a-f][0-9a-f]-[89ab][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]'
    );

CREATE UNIQUE INDEX attempts_correlation_id ON attempts (correlation_id)
    WHERE correlation_id IS NOT NULL;

UPDATE attempts
SET correlation_id = (
    SELECT handoff_receipts.correlation_id
    FROM handoff_receipts
    WHERE handoff_receipts.task_id = attempts.task_id
      AND handoff_receipts.attempt = attempts.attempt_number
      AND handoff_receipts.correlation_id IS NOT NULL
)
WHERE correlation_id IS NULL;

CREATE TRIGGER attempts_correlation_id_fixed
BEFORE UPDATE OF correlation_id ON attempts
WHEN OLD.correlation_id IS NOT NULL AND OLD.correlation_id IS NOT NEW.correlation_id
BEGIN
    SELECT RAISE(ABORT, 'an attempt never changes its correlation id');
END;
