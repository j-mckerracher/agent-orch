-- DPES-1220: Question routing and the question stance.
--
-- 1. orchestrator_settings.question_stance says how orchestrators handle a question a worker raises:
--    from always_decide (answer and log it, never escalate to the user) to always_ask_user (send
--    it straight to the user's review queue). The default is always_ask_user, so a question reaches
--    the user exactly as it did before routing existed.
-- 2. decision_holds.routing names the tier that owns an open question:
--    dispatching_orchestrator -> global_orchestrator -> user. Existing rows are the user's.
--    decision_holds.stance records the stance the question was raised under, so changing the
--    setting later does not change the rules for a question that is already open.
-- 3. decision_answers.recorded_by also allows 'orchestrator'.
-- 4. action_proposals gains decision.answer and decision.escalate.
--
-- SQLite cannot alter a CHECK, so action_proposals and decision_answers are rebuilt as migrations
-- 0082 and 0064 left them, with every row kept. Only the kind list and the recorded_by list grow.
-- The decision_holds triggers that read either table are dropped first and created again as
-- migration 0106 left them. Forward-only: no down migration.

ALTER TABLE orchestrator_settings ADD COLUMN question_stance TEXT NOT NULL DEFAULT 'always_ask_user'
    CHECK (question_stance IN (
        'always_decide', 'decide_when_confident', 'escalate_uncertain', 'always_ask_user'));

DROP TRIGGER decision_holds_open_decision;

-- action_proposals: the rules of 0069 (0065 plus memory.set), with the two coordinator kinds.
CREATE TABLE action_proposals_new (
    id TEXT PRIMARY KEY CHECK (length(id) > 0),
    scope TEXT NOT NULL REFERENCES conversations(id),
    turn_id TEXT NOT NULL REFERENCES conversation_turns(id),
    idx INTEGER NOT NULL CHECK (idx BETWEEN 0 AND 9),
    kind TEXT NOT NULL CHECK (kind IN
        ('workstream.create', 'workstream.update', 'objective.add', 'objective.revise',
         'task.propose', 'task.cancel', 'task.retry', 'workstream.link_task',
         'task.revise', 'delivery.request', 'delivery.merge', 'project.register',
         'project.remove', 'task.archive', 'task.discard', 'memory.remove',
         'workstream.unlink_task', 'workstream.prioritize', 'decision.hold', 'decision.ask',
         'decision.answer', 'decision.escalate', 'task.message', 'memory.set', 'coordinator.route', 'coordinator.report')),
    params_json TEXT NOT NULL CHECK (json_valid(params_json) AND length(params_json) <= 20480),
    digest TEXT NOT NULL CHECK (length(digest) = 64 AND digest NOT GLOB '*[^0-9a-f]*'),
    subject TEXT NOT NULL CHECK (length(subject) BETWEEN 1 AND 512),
    depends_on TEXT CHECK (depends_on IS NULL OR length(depends_on) > 0),
    state TEXT NOT NULL DEFAULT 'pending' CHECK (state IN
        ('pending', 'approved', 'executed', 'failed', 'rejected', 'superseded', 'expired')),
    result_ref TEXT CHECK (result_ref IS NULL OR length(result_ref) BETWEEN 1 AND 256),
    error_code TEXT CHECK (error_code IS NULL OR length(error_code) BETWEEN 1 AND 64),
    denial TEXT CHECK (denial IS NULL OR length(denial) BETWEEN 1 AND 64),
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    grant_tried INTEGER NOT NULL DEFAULT 0 CHECK (grant_tried IN (0, 1)),
    UNIQUE (turn_id, idx),
    CHECK ((state = 'failed') = (error_code IS NOT NULL)),
    CHECK ((denial IS NOT NULL) = (error_code IS NOT NULL AND error_code = 'action_denied'))
);

INSERT INTO action_proposals_new
    (rowid, id, scope, turn_id, idx, kind, params_json, digest, subject, depends_on, state,
     result_ref, error_code, denial, created_at, updated_at, grant_tried)
SELECT rowid, id, scope, turn_id, idx, kind, params_json, digest, subject, depends_on, state,
       result_ref, error_code, denial, created_at, updated_at, grant_tried
FROM action_proposals;

DROP TABLE action_proposals;
ALTER TABLE action_proposals_new RENAME TO action_proposals;

CREATE INDEX action_proposals_by_scope ON action_proposals(scope, created_at);
CREATE UNIQUE INDEX action_proposals_one_pending_digest
    ON action_proposals(scope, kind, digest) WHERE state = 'pending';
CREATE INDEX action_proposals_pending_subject
    ON action_proposals(scope, kind, subject) WHERE state = 'pending';
CREATE INDEX action_proposals_grant_untried ON action_proposals(created_at)
    WHERE state = 'pending' AND grant_tried = 0;

CREATE TRIGGER action_proposals_gated_delete
BEFORE DELETE ON action_proposals
WHEN NOT EXISTS (SELECT 1 FROM conversation_clear_gate WHERE id = 1 AND open = 1)
BEGIN
    SELECT RAISE(ABORT, 'action proposals are deleted only by a history clear');
END;

CREATE TRIGGER action_proposals_fixed_parameters
BEFORE UPDATE OF id, scope, turn_id, idx, kind, params_json, digest, subject, depends_on, created_at
ON action_proposals
BEGIN
    SELECT RAISE(ABORT, 'action proposal parameters never change');
END;

CREATE TRIGGER action_proposals_denial_once
BEFORE UPDATE OF denial ON action_proposals
WHEN OLD.denial IS NOT NULL OR OLD.state <> 'pending'
BEGIN
    SELECT RAISE(ABORT, 'a proposal denial is written once, on a pending proposal');
END;

CREATE TRIGGER action_proposals_state_transitions
BEFORE UPDATE OF state ON action_proposals
WHEN NOT (
    (OLD.state = 'pending' AND NEW.state IN ('approved', 'rejected', 'superseded', 'expired', 'failed'))
    OR (OLD.state = 'approved' AND NEW.state IN ('executed', 'failed'))
)
BEGIN
    SELECT RAISE(ABORT, 'illegal action proposal state transition');
END;

-- The 0106 trigger, unchanged.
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

-- Add routing column to decision_holds. Existing rows default to 'user'.
-- decision_holds_fixed does not name routing, so an active question can escalate.
ALTER TABLE decision_holds ADD COLUMN routing TEXT NOT NULL DEFAULT 'user'
    CHECK (routing IN ('dispatching_orchestrator', 'global_orchestrator', 'user'));
ALTER TABLE decision_holds ADD COLUMN stance TEXT NOT NULL DEFAULT 'always_ask_user'
    CHECK (stance IN (
        'always_decide', 'decide_when_confident', 'escalate_uncertain', 'always_ask_user'));

-- The 0106 trigger, with the stance fixed like the question text it was raised with.
DROP TRIGGER decision_holds_fixed;

CREATE TRIGGER decision_holds_fixed
BEFORE UPDATE OF id, subject_kind, subject_id, until_date, until_ms, set_by, created_at,
    question, options_json, question_key, question_scope, question_turn_id, recommended_option,
    stance
ON decision_holds
BEGIN SELECT RAISE(ABORT, 'a decision hold changes only by release'); END;

DROP TRIGGER decision_holds_question_closes_by_record;

-- Rebuild decision_answers to allow recorded_by IN ('user', 'orchestrator').
CREATE TABLE decision_answers_new (
    id INTEGER PRIMARY KEY,
    hold_id TEXT NOT NULL REFERENCES decision_holds(id),
    kind TEXT NOT NULL CHECK (kind IN ('answer', 'defer', 'reconcile')),
    text TEXT CHECK (text IS NULL OR length(text) BETWEEN 1 AND 4096),
    until_date TEXT
        CHECK (until_date IS NULL OR until_date GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]'),
    until_ms INTEGER CHECK (until_ms IS NULL
        OR (until_ms BETWEEN 1 AND 4102444800000 AND until_ms % 86400000 = 86399999)),
    recorded_by TEXT NOT NULL CHECK (recorded_by IN ('user', 'orchestrator')),
    recorded_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CHECK ((until_date IS NULL) = (until_ms IS NULL)),
    CHECK (CASE WHEN kind = 'defer' THEN until_date IS NOT NULL AND text IS NULL
        ELSE text IS NOT NULL AND until_date IS NULL END)
);

INSERT INTO decision_answers_new
    (id, hold_id, kind, text, until_date, until_ms, recorded_by, recorded_at)
SELECT id, hold_id, kind, text, until_date, until_ms, recorded_by, recorded_at
FROM decision_answers;

DROP TABLE decision_answers;
ALTER TABLE decision_answers_new RENAME TO decision_answers;

CREATE INDEX decision_answers_by_hold ON decision_answers(hold_id, id);

CREATE TRIGGER decision_answers_open_question BEFORE INSERT ON decision_answers
WHEN NOT EXISTS (SELECT 1 FROM decision_holds
    WHERE id = NEW.hold_id AND subject_kind = 'question' AND state = 'active')
BEGIN SELECT RAISE(ABORT, 'a decision record needs an open question'); END;

CREATE TRIGGER decision_answers_append_only BEFORE UPDATE ON decision_answers
BEGIN SELECT RAISE(ABORT, 'a decision record never changes'); END;

CREATE TRIGGER decision_answers_no_delete BEFORE DELETE ON decision_answers
BEGIN SELECT RAISE(ABORT, 'decision records are never deleted'); END;

CREATE TRIGGER decision_holds_question_closes_by_record BEFORE UPDATE OF state ON decision_holds
WHEN NEW.subject_kind = 'question' AND NEW.state = 'released' AND NOT EXISTS (
    SELECT 1 FROM decision_answers WHERE hold_id = NEW.id AND kind IN ('answer', 'reconcile'))
BEGIN SELECT RAISE(ABORT, 'a question closes only by an answer or reconcile'); END;
