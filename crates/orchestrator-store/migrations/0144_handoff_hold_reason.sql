-- DPES-880: a retained reason on an open handoff receipt (migration 0144).
--
-- A receipt that a guard holds keeps its state and binding and records why it waits: a host that
-- does not admit the delivery, a worktree another task now holds, or a checkout the user attends.
-- The column takes a short code of `a-z`, `0-9` and `_` only, so no token, URL, path or returned
-- text can be stored here. The daemon names the codes from a fixed list.
--
-- A hold is not a transition: the state and the version do not move. It exists only on `pending` and
-- `adopted`, and the store clears it whenever the receipt moves on.

ALTER TABLE handoff_receipts ADD COLUMN hold_reason TEXT
    CHECK (
        hold_reason IS NULL
        OR (length(hold_reason) BETWEEN 1 AND 64 AND hold_reason NOT GLOB '*[^a-z0-9_]*')
    );

CREATE TRIGGER handoff_receipts_hold_is_open
BEFORE UPDATE OF hold_reason ON handoff_receipts
WHEN NEW.hold_reason IS NOT NULL AND NEW.state NOT IN ('pending', 'adopted')
BEGIN
    SELECT RAISE(ABORT, 'a handoff receipt holds only while it is open');
END;
