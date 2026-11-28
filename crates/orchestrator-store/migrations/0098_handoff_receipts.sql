-- DPES-880 S2: the durable handoff receipt for an imported cloud candidate (migration 0098).
--
-- A receipt is written BEFORE any external effect toward a pull request: the local adoption, the
-- push and the create. Its key is (task_id, run_id, attempt). base_sha, candidate_sha and branch are
-- the binding under that key, and the binding never changes. Only state, reason and version move,
-- along the edges the triggers below allow.
--
-- Number: 0097 is taken on the DPES-881 line (PR 791, cloud_requests.outcome_unknown), and 0096 is the
-- last migration on the DPES-882 stack (PR 779 and PR 803), so this takes the next free number, 0098.
--
-- No token, no URL, no diff. The branch is remote text: capped, and without control characters.

CREATE TABLE handoff_receipts (
    task_id TEXT NOT NULL REFERENCES tasks(id),
    run_id TEXT NOT NULL
        CHECK (length(run_id) BETWEEN 1 AND 128 AND run_id NOT GLOB '*[^A-Za-z0-9_-]*'),
    attempt INTEGER NOT NULL CHECK (attempt BETWEEN 1 AND 999999),
    base_sha TEXT NOT NULL CHECK (length(base_sha) = 40 AND base_sha NOT GLOB '*[^0-9a-f]*'),
    candidate_sha TEXT NOT NULL
        CHECK (length(candidate_sha) = 40 AND candidate_sha NOT GLOB '*[^0-9a-f]*'),
    branch TEXT NOT NULL
        CHECK (length(branch) BETWEEN 1 AND 255
            AND branch NOT GLOB ('*[' || char(1) || '-' || char(31) || char(127) || ']*')),
    state TEXT NOT NULL CHECK (state IN ('pending', 'adopted', 'pr_pending', 'pr_opened', 'failed')),
    reason TEXT
        CHECK (reason IS NULL OR (length(reason) BETWEEN 1 AND 64 AND reason NOT GLOB '*[^a-z0-9_]*')),
    -- 1 when written, plus one on every state change.
    version INTEGER NOT NULL DEFAULT 1 CHECK (version >= 1),
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    PRIMARY KEY (task_id, run_id, attempt),
    FOREIGN KEY (task_id, attempt) REFERENCES attempts (task_id, attempt_number),
    CHECK ((state = 'failed') = (reason IS NOT NULL))
);

-- At most one non-failed (open or pr_opened) receipt per task: a second PR cannot be authorized
-- once one is open or opened, while a failed receipt still lets a new key be claimed.
CREATE UNIQUE INDEX handoff_receipts_one_active
    ON handoff_receipts(task_id)
    WHERE state IN ('pending', 'adopted', 'pr_pending', 'pr_opened');

-- Serves the keyset pages by state. Every index entry ends in the rowid, so a page reads in rowid order.
CREATE INDEX handoff_receipts_by_state ON handoff_receipts(state);

-- Every new receipt starts in pending at version 1, and may not replace an existing key or coexist
-- with an open or pr_opened receipt for the same task (even under INSERT OR REPLACE when
-- recursive_triggers is off).
CREATE TRIGGER handoff_receipts_start_pending
BEFORE INSERT ON handoff_receipts
WHEN NEW.state != 'pending' OR NEW.version != 1
BEGIN
    SELECT RAISE(ABORT, 'new handoff receipts start in pending at version 1');
END;

CREATE TRIGGER handoff_receipts_no_replace
BEFORE INSERT ON handoff_receipts
WHEN EXISTS (
    SELECT 1 FROM handoff_receipts
    WHERE (task_id = NEW.task_id AND run_id = NEW.run_id AND attempt = NEW.attempt)
       OR (task_id = NEW.task_id AND state IN ('pending', 'adopted', 'pr_pending', 'pr_opened'))
)
BEGIN
    SELECT RAISE(ABORT, 'handoff receipt key or active task slot is already taken');
END;

-- The binding never changes: the key and the three values fixed under it.
CREATE TRIGGER handoff_receipts_binding_fixed
BEFORE UPDATE OF task_id, run_id, attempt, base_sha, candidate_sha, branch, created_at ON handoff_receipts
BEGIN
    SELECT RAISE(ABORT, 'a handoff receipt never changes its binding');
END;

-- pending -> adopted | failed; adopted -> pr_pending | failed; pr_pending -> pr_opened | failed.
-- Every state change increments version by exactly 1; a non-state update keeps version unchanged.
CREATE TRIGGER handoff_receipts_transitions
BEFORE UPDATE OF state, version ON handoff_receipts
WHEN NOT (
    (OLD.state = NEW.state AND NEW.version = OLD.version)
    OR (NEW.version = OLD.version + 1 AND (
        (OLD.state = 'pending' AND NEW.state IN ('adopted', 'failed'))
        OR (OLD.state = 'adopted' AND NEW.state IN ('pr_pending', 'failed'))
        OR (OLD.state = 'pr_pending' AND NEW.state IN ('pr_opened', 'failed'))
    ))
)
BEGIN
    SELECT RAISE(ABORT, 'illegal handoff receipt transition');
END;

-- pr_opened and failed are final: a settled receipt never changes.
CREATE TRIGGER handoff_receipts_settled_is_final
BEFORE UPDATE ON handoff_receipts
WHEN OLD.state IN ('pr_opened', 'failed')
BEGIN
    SELECT RAISE(ABORT, 'a settled handoff receipt never changes');
END;

CREATE TRIGGER handoff_receipts_no_delete
BEFORE DELETE ON handoff_receipts
BEGIN
    SELECT RAISE(ABORT, 'handoff receipts are never deleted');
END;
