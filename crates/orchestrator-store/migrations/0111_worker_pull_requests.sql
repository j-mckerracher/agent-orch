-- DPES-1108: a worker opens its own pull request, MCAO adopts it and watches it through the wait.
--
-- A `pr-opened` status line is a new verb, so task_status_events is rebuilt to accept it. SQLite
-- cannot alter a CHECK. Every row keeps its id, nothing references the table, and its append-only
-- and retention-gated triggers are created again unchanged.
--
-- pull_request_claims holds each pull request a run reported, per attempt and URL. A `claimed`
-- row is checked against the forge, then becomes `adopted` (its pull_requests row is watched) or
-- `refused` (the worker is told why). A claim moves once, from `claimed`.
--
-- pull_requests.adopted is 1 for the row of a pull request a worker opened. The watch follows
-- those through the wait. A pull request the user opened for a finished task keeps adopted = 0.

DROP TRIGGER task_status_events_append_only;
DROP TRIGGER task_status_events_gated_delete;

CREATE TABLE task_status_events_new (
    id INTEGER PRIMARY KEY,
    task_id TEXT NOT NULL REFERENCES tasks(id),
    attempt_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    line_no INTEGER NOT NULL CHECK (line_no BETWEEN 1 AND 200),
    verb TEXT NOT NULL CHECK (verb IN
        ('working', 'needs-decision', 'blocked', 'pr-opened', 'done', 'failed')),
    status_key TEXT CHECK (status_key IS NULL OR (length(status_key) BETWEEN 1 AND 64
        AND status_key NOT GLOB '*[^a-z0-9-]*')),
    note TEXT CHECK (note IS NULL OR length(note) BETWEEN 1 AND 1024),
    recorded_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    UNIQUE (task_id, attempt_id, line_no),
    CHECK (verb <> 'needs-decision' OR note IS NOT NULL),
    CHECK (verb <> 'pr-opened' OR note IS NOT NULL),
    FOREIGN KEY (task_id, attempt_id) REFERENCES attempts(task_id, id)
);

INSERT INTO task_status_events_new
    (id, task_id, attempt_id, session_id, line_no, verb, status_key, note, recorded_at)
SELECT id, task_id, attempt_id, session_id, line_no, verb, status_key, note, recorded_at
FROM task_status_events;

DROP TABLE task_status_events;
ALTER TABLE task_status_events_new RENAME TO task_status_events;

CREATE TRIGGER task_status_events_append_only BEFORE UPDATE ON task_status_events
BEGIN SELECT RAISE(ABORT, 'a status event never changes'); END;

CREATE TRIGGER task_status_events_gated_delete BEFORE DELETE ON task_status_events
WHEN NOT EXISTS (SELECT 1 FROM retention_gate WHERE id = 1 AND open = 1)
BEGIN
    SELECT RAISE(ABORT, 'status events are deleted only by retention');
END;

CREATE TABLE pull_request_claims (
    task_id TEXT NOT NULL REFERENCES tasks(id),
    attempt_id TEXT NOT NULL CHECK (length(attempt_id) BETWEEN 1 AND 128),
    url TEXT NOT NULL CHECK (length(url) BETWEEN 1 AND 512 AND url LIKE 'https://%'),
    head_branch TEXT NOT NULL CHECK (length(head_branch) BETWEEN 1 AND 255),
    state TEXT NOT NULL CHECK (state IN ('claimed', 'adopted', 'refused')),
    reason TEXT CHECK (reason IS NULL OR length(reason) BETWEEN 1 AND 64),
    created_ms INTEGER NOT NULL CHECK (created_ms > 0),
    PRIMARY KEY (attempt_id, url),
    CHECK ((state = 'refused') = (reason IS NOT NULL)),
    FOREIGN KEY (task_id, attempt_id) REFERENCES attempts(task_id, id)
);

CREATE INDEX pull_request_claims_claimed ON pull_request_claims(state) WHERE state = 'claimed';

CREATE TRIGGER pull_request_claims_fixed
BEFORE UPDATE OF task_id, attempt_id, url ON pull_request_claims
BEGIN
    SELECT RAISE(ABORT, 'a pull request claim never changes its identity');
END;

CREATE TRIGGER pull_request_claims_branch_fixed_unless_reclaimed
BEFORE UPDATE OF head_branch, created_ms ON pull_request_claims
WHEN NOT (OLD.state = 'refused' AND NEW.state = 'claimed')
BEGIN
    SELECT RAISE(ABORT, 'a pull request claim updates its branch or timer only when re-reported after refusal');
END;

-- A claim is checked from `claimed`, and ends `adopted` or `refused`. A refused claim goes back to
-- `claimed` only when its worker reports the same pull request again, after fixing what was wrong.
CREATE TRIGGER pull_request_claims_moves_once
BEFORE UPDATE OF state ON pull_request_claims
WHEN NOT ((OLD.state = 'claimed' AND NEW.state IN ('adopted', 'refused'))
       OR (OLD.state = 'refused' AND NEW.state = 'claimed'))
BEGIN
    SELECT RAISE(ABORT, 'a pull request claim moves from claimed, and a refused one back to claimed');
END;

ALTER TABLE pull_requests ADD COLUMN adopted INTEGER NOT NULL DEFAULT 0
    CHECK (adopted IN (0, 1));
