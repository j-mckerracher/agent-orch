-- DPES-741: a per-delivery correlation id on the handoff receipt.
--
-- A receipt is one delivery: its key (task_id, run_id, attempt) names one push and one pull request.
-- The store mints a UUIDv7 when it writes the receipt, and the column never changes after that, so a
-- pull request, a commit trailer or a delivery event can name the receipt it came from. A receipt
-- written before this migration has no id (NULL). The store never backfills one: SQLite cannot mint a
-- UUIDv7, and an invented id would not name a delivery.
--
-- The CHECK admits only the canonical form: lower-case hexadecimal in the 8-4-4-4-12 groups, version
-- nibble 7 at the start of the third group, and variant nibble 8, 9, a or b at the start of the fourth.

ALTER TABLE handoff_receipts ADD COLUMN correlation_id TEXT
    CHECK (
        correlation_id IS NULL
        OR correlation_id GLOB '[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-7[0-9a-f][0-9a-f][0-9a-f]-[89ab][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]'
    );

CREATE TRIGGER handoff_receipts_correlation_fixed
BEFORE UPDATE OF correlation_id ON handoff_receipts
WHEN OLD.correlation_id IS NOT NEW.correlation_id
BEGIN
    SELECT RAISE(ABORT, 'a handoff receipt never changes its correlation id');
END;
