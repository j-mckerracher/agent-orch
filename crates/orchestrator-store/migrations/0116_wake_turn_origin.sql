-- DPES-1108 phase 8 (PR2): a wake turn has user authority.
--
-- A task a wake turn starts cites that turn as its origin, so task_origins takes 'wake_turn'.
-- The store checks the turn on insert (record_task_wake_origin). request_text keeps the wake's
-- opening text, as 0086 keeps a user turn's message.
--
-- The autonomous approvals of a wake turn record the actor 'wake', so action_proposal_events takes
-- 'wake' next to 'agent' and 'user'. The table is rebuilt with every row; its counter, index and
-- append-only triggers are carried over.

CREATE TABLE task_origins_new (
    task_id TEXT PRIMARY KEY REFERENCES tasks(id),
    origin_kind TEXT NOT NULL CHECK (origin_kind IN ('user_turn', 'routed_request', 'wake_turn')),
    origin_ref TEXT NOT NULL CHECK (length(origin_ref) BETWEEN 1 AND 128),
    proposal_id TEXT NOT NULL CHECK (length(proposal_id) BETWEEN 1 AND 128),
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    request_text TEXT
        CHECK (request_text IS NULL OR length(CAST(request_text AS BLOB)) BETWEEN 1 AND 8192)
);

INSERT INTO task_origins_new
    (task_id, origin_kind, origin_ref, proposal_id, created_at, request_text)
SELECT task_id, origin_kind, origin_ref, proposal_id, created_at, request_text
FROM task_origins;

DROP TABLE task_origins;
ALTER TABLE task_origins_new RENAME TO task_origins;

CREATE TRIGGER task_origins_no_update BEFORE UPDATE ON task_origins
BEGIN SELECT RAISE(ABORT, 'a task origin never changes'); END;

CREATE TRIGGER task_origins_no_delete BEFORE DELETE ON task_origins
BEGIN SELECT RAISE(ABORT, 'a task origin is never deleted'); END;

CREATE TABLE action_proposal_events_new (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    proposal_id TEXT NOT NULL CHECK (length(proposal_id) > 0),
    scope TEXT NOT NULL CHECK (length(scope) > 0),
    from_state TEXT CHECK (from_state IS NULL OR from_state IN
        ('pending', 'approved', 'executed', 'failed', 'rejected', 'superseded', 'expired')),
    to_state TEXT NOT NULL CHECK (to_state IN
        ('pending', 'approved', 'executed', 'failed', 'rejected', 'superseded', 'expired')),
    -- 'grant:<id>' is phase 5; 'wake' is the autonomous approval of a wake turn (PR2).
    actor TEXT NOT NULL CHECK (actor IN ('agent', 'user', 'wake')
        OR (actor GLOB 'grant:?*' AND length(actor) <= 134)),
    digest TEXT NOT NULL CHECK (length(digest) = 64 AND digest NOT GLOB '*[^0-9a-f]*'),
    error_code TEXT CHECK (error_code IS NULL OR length(error_code) BETWEEN 1 AND 64),
    result_ref TEXT CHECK (result_ref IS NULL OR length(result_ref) BETWEEN 1 AND 256),
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CHECK (from_state IS NOT NULL OR to_state = 'pending')
);

INSERT INTO action_proposal_events_new
    (sequence, proposal_id, scope, from_state, to_state, actor, digest, error_code, result_ref,
     created_at)
SELECT sequence, proposal_id, scope, from_state, to_state, actor, digest, error_code, result_ref,
       created_at
FROM action_proposal_events;

-- The counter may be ahead of the newest row, so it is carried over before the old table goes.
-- The rename then names the counter row too.
DELETE FROM sqlite_sequence WHERE name = 'action_proposal_events_new';
INSERT INTO sqlite_sequence (name, seq)
SELECT 'action_proposal_events_new', seq FROM sqlite_sequence WHERE name = 'action_proposal_events';

DROP TABLE action_proposal_events;
ALTER TABLE action_proposal_events_new RENAME TO action_proposal_events;

CREATE INDEX action_proposal_events_by_proposal ON action_proposal_events(proposal_id, sequence);

CREATE TRIGGER action_proposal_events_no_update
BEFORE UPDATE ON action_proposal_events
BEGIN
    SELECT RAISE(ABORT, 'action proposal events are append-only');
END;

CREATE TRIGGER action_proposal_events_no_delete
BEFORE DELETE ON action_proposal_events
BEGIN
    SELECT RAISE(ABORT, 'action proposal events are append-only');
END;

-- A question's stance is fixed as it was raised (0107), except for the always_decide reroute: an
-- open question an orchestrator raised may move to always_decide, and nothing else changes it
-- (DPES-1108 Section G). The 0106 fixed-fields trigger is recreated without stance.
DROP TRIGGER decision_holds_fixed;

CREATE TRIGGER decision_holds_fixed
BEFORE UPDATE OF id, subject_kind, subject_id, until_date, until_ms, set_by, created_at,
    question, options_json, question_key, question_scope, question_turn_id, recommended_option
ON decision_holds
BEGIN SELECT RAISE(ABORT, 'a decision hold changes only by release'); END;

CREATE TRIGGER decision_holds_stance_fixed
BEFORE UPDATE OF stance ON decision_holds
WHEN NOT (
    NEW.stance = 'always_decide' AND OLD.stance <> 'always_decide'
    AND OLD.subject_kind = 'question' AND OLD.state = 'active' AND OLD.set_by = 'orchestrator'
)
BEGIN SELECT RAISE(ABORT, 'a question stance changes only to always_decide, for an open orchestrator question'); END;
