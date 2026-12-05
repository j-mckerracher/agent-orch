-- DPES-1108: sub-workstreams, step I3. A worker question held for the parent of a sub-workstream
-- gets its own routing tier, parent_workstream, between the dispatching coordinator and Global.
-- decision_holds.routing is CHECKed, and SQLite cannot alter a CHECK, so the table is rebuilt as
-- migration 0107 left it, with every row kept and its rowid. routed_at_ms records when the
-- question reached its current tier, so the 15-minute idle escalation measures from there.
-- It is backfilled from created_at. The decision_answers trigger that reads the table is dropped
-- first and created again unchanged. Forward-only: there is no down migration.

DROP TRIGGER decision_answers_open_question;
DROP TRIGGER decision_holds_open_decision;

CREATE TABLE decision_holds_new (
    id TEXT PRIMARY KEY CHECK (length(id) BETWEEN 1 AND 128),
    subject_kind TEXT NOT NULL CHECK (subject_kind IN ('approval', 'proposal', 'question')),
    subject_id TEXT NOT NULL CHECK (length(subject_id) BETWEEN 1 AND 160),
    until_date TEXT
        CHECK (until_date IS NULL OR until_date GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]'),
    until_ms INTEGER CHECK (until_ms IS NULL
        OR (until_ms BETWEEN 1 AND 4102444800000 AND until_ms % 86400000 = 86399999)),
    set_by TEXT NOT NULL CHECK (set_by IN ('user', 'orchestrator', 'worker')),
    state TEXT NOT NULL DEFAULT 'active' CHECK (state IN ('active', 'released')),
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    released_at TEXT,
    question TEXT CHECK (question IS NULL OR length(question) BETWEEN 1 AND 1024),
    options_json TEXT CHECK (options_json IS NULL OR (json_valid(options_json)
        AND json_type(options_json) = 'array' AND json_array_length(options_json) <= 6
        AND length(options_json) <= 2048)),
    question_key TEXT CHECK (question_key IS NULL OR (length(question_key) BETWEEN 1 AND 64
        AND question_key NOT GLOB '*[^a-z0-9-]*')),
    question_scope TEXT
        CHECK (question_scope IS NULL OR length(question_scope) BETWEEN 1 AND 256),
    question_turn_id TEXT
        CHECK (question_turn_id IS NULL OR length(question_turn_id) BETWEEN 1 AND 128),
    recommended_option INTEGER
        CHECK (recommended_option IS NULL OR recommended_option BETWEEN 0 AND 5),
    routing TEXT NOT NULL DEFAULT 'user'
        CHECK (routing IN ('dispatching_orchestrator', 'parent_workstream', 'global_orchestrator',
            'user')),
    stance TEXT NOT NULL DEFAULT 'always_ask_user'
        CHECK (stance IN (
            'always_decide', 'decide_when_confident', 'escalate_uncertain', 'always_ask_user')),
    routed_at_ms INTEGER NOT NULL DEFAULT 0 CHECK (routed_at_ms >= 0),
    CHECK ((state = 'released') = (released_at IS NOT NULL)),
    CHECK ((until_date IS NULL) = (until_ms IS NULL)),
    CHECK (CASE WHEN subject_kind = 'question'
        THEN question IS NOT NULL AND options_json IS NOT NULL AND until_date IS NULL
             AND set_by IN ('orchestrator', 'worker')
        ELSE question IS NULL AND options_json IS NULL AND question_key IS NULL
             AND until_date IS NOT NULL AND set_by = 'user'
        END)
);

INSERT INTO decision_holds_new
    (rowid, id, subject_kind, subject_id, until_date, until_ms, set_by, state, created_at,
     released_at, question, options_json, question_key, question_scope, question_turn_id,
     recommended_option, routing, stance, routed_at_ms)
SELECT rowid, id, subject_kind, subject_id, until_date, until_ms, set_by, state, created_at,
       released_at, question, options_json, question_key, question_scope, question_turn_id,
       recommended_option, routing, stance, CAST(strftime('%s', created_at) AS INTEGER) * 1000
FROM decision_holds;

DROP TABLE decision_holds;
ALTER TABLE decision_holds_new RENAME TO decision_holds;

CREATE UNIQUE INDEX decision_holds_one_active
    ON decision_holds(subject_kind, subject_id)
    WHERE state = 'active' AND subject_kind <> 'question';
CREATE UNIQUE INDEX decision_holds_one_open_key
    ON decision_holds(subject_id, question_key)
    WHERE subject_kind = 'question' AND state = 'active' AND question_key IS NOT NULL;
CREATE INDEX decision_holds_open_questions
    ON decision_holds(subject_id) WHERE subject_kind = 'question' AND state = 'active';

CREATE TRIGGER decision_holds_fixed
BEFORE UPDATE OF id, subject_kind, subject_id, until_date, until_ms, set_by, created_at,
    question, options_json, question_key, question_scope, question_turn_id, recommended_option
ON decision_holds
BEGIN SELECT RAISE(ABORT, 'a decision hold changes only by release'); END;

CREATE TRIGGER decision_holds_no_delete BEFORE DELETE ON decision_holds
BEGIN SELECT RAISE(ABORT, 'decision holds are released, not deleted'); END;

CREATE TRIGGER decision_holds_open_decision BEFORE INSERT ON decision_holds
WHEN (NEW.subject_kind = 'approval' AND NOT EXISTS (
        SELECT 1 FROM approvals WHERE task_id = NEW.subject_id AND status = 'requested'))
  OR (NEW.subject_kind = 'proposal' AND NOT EXISTS (
        SELECT 1 FROM action_proposals WHERE id = NEW.subject_id AND state = 'pending'))
  OR (NEW.subject_kind = 'question' AND NOT EXISTS (
        SELECT 1 FROM tasks WHERE id = NEW.subject_id)
      AND NOT EXISTS (
        SELECT 1 FROM conversations WHERE id = NEW.subject_id))
BEGIN SELECT RAISE(ABORT, 'a hold needs an open decision'); END;

CREATE TRIGGER decision_holds_question_closes_by_record BEFORE UPDATE OF state ON decision_holds
WHEN NEW.subject_kind = 'question' AND NEW.state = 'released' AND NOT EXISTS (
    SELECT 1 FROM decision_answers WHERE hold_id = NEW.id AND kind IN ('answer', 'reconcile'))
BEGIN SELECT RAISE(ABORT, 'a question closes only by an answer or reconcile'); END;

CREATE TRIGGER decision_holds_question_raised_open BEFORE INSERT ON decision_holds
WHEN NEW.subject_kind = 'question' AND NEW.state <> 'active'
BEGIN SELECT RAISE(ABORT, 'a question is raised open'); END;

CREATE TRIGGER decision_holds_released_stays_released BEFORE UPDATE ON decision_holds
WHEN OLD.state = 'released'
BEGIN SELECT RAISE(ABORT, 'a released hold stays released'); END;

CREATE TRIGGER decision_holds_stance_fixed
BEFORE UPDATE OF stance ON decision_holds
WHEN NOT (
    NEW.stance = 'always_decide' AND OLD.stance <> 'always_decide'
    AND OLD.subject_kind = 'question' AND OLD.state = 'active' AND OLD.set_by = 'orchestrator'
)
BEGIN SELECT RAISE(ABORT, 'a question stance changes only to always_decide, for an open orchestrator question'); END;

CREATE TRIGGER decision_answers_open_question BEFORE INSERT ON decision_answers
WHEN NOT EXISTS (SELECT 1 FROM decision_holds
    WHERE id = NEW.hold_id AND subject_kind = 'question' AND state = 'active')
BEGIN SELECT RAISE(ABORT, 'a decision record needs an open question'); END;
