-- DPES-880 S3: the pull request facts on the handoff receipt (migration 0099).
--
-- A receipt that reaches pr_opened records the pull request it opened: its number, URL, repository,
-- base branch and pushed head. Those five columns are NULL in every other state and all set in
-- pr_opened (the table CHECK). Only the one update that moves pr_pending to pr_opened writes them,
-- so a pull request is recorded only on the receipt that opened it.
--
-- ALTER TABLE cannot add a table-level CHECK, so the table is rebuilt. The key, binding, foreign key,
-- indexes and triggers of 0098 are recreated unchanged. The rowid is kept, because the keyset pages
-- read in rowid order.
--
-- Number: 0097 is taken by the DPES-881 replacement (PR 828), and 0098 is this store's first
-- migration. Recheck origin/main and the open pull requests before a push.

CREATE TABLE handoff_receipts_new (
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
    pr_number INTEGER CHECK (pr_number IS NULL OR pr_number BETWEEN 1 AND 999999),
    pr_url TEXT
        CHECK (pr_url IS NULL OR (length(pr_url) BETWEEN 1 AND 512
            AND pr_url NOT GLOB '*[^A-Za-z0-9/:._-]*')),
    repository TEXT
        CHECK (repository IS NULL OR (length(repository) BETWEEN 3 AND 201
            AND repository NOT GLOB '*[^A-Za-z0-9/._-]*')),
    base_branch TEXT
        CHECK (base_branch IS NULL OR (length(base_branch) BETWEEN 1 AND 255
            AND base_branch NOT GLOB ('*[' || char(1) || '-' || char(31) || char(127) || ']*'))),
    pushed_sha TEXT
        CHECK (pushed_sha IS NULL OR (length(pushed_sha) = 40 AND pushed_sha NOT GLOB '*[^0-9a-f]*')),
    -- 1 when written, plus one on every state change.
    version INTEGER NOT NULL DEFAULT 1 CHECK (version >= 1),
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    PRIMARY KEY (task_id, run_id, attempt),
    FOREIGN KEY (task_id, attempt) REFERENCES attempts (task_id, attempt_number),
    CHECK ((state = 'failed') = (reason IS NOT NULL)),
    CHECK (
        CASE WHEN state = 'pr_opened' THEN
            pr_number IS NOT NULL AND pr_url IS NOT NULL AND repository IS NOT NULL
            AND base_branch IS NOT NULL AND pushed_sha IS NOT NULL
        ELSE
            pr_number IS NULL AND pr_url IS NULL AND repository IS NULL
            AND base_branch IS NULL AND pushed_sha IS NULL
        END
    )
);

INSERT INTO handoff_receipts_new (
    rowid, task_id, run_id, attempt, base_sha, candidate_sha, branch, state, reason, version,
    created_at, updated_at
)
SELECT
    rowid, task_id, run_id, attempt, base_sha, candidate_sha, branch, state, reason, version,
    created_at, updated_at
FROM handoff_receipts;

DROP TABLE handoff_receipts;
ALTER TABLE handoff_receipts_new RENAME TO handoff_receipts;

-- At most one non-failed (open or pr_opened) receipt per task: a second pull request cannot be
-- authorized once one is open or opened, while a failed receipt still lets a new key be claimed.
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
