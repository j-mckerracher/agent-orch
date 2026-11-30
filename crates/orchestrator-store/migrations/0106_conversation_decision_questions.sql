-- DPES-1220: Conversation-scoped decision questions, turn link, and recommended option.
--
-- Extends decision_holds so an orchestrator can raise a structured decision.ask bound either to
-- a task or to a conversation (when no task exists yet), record which conversation and turn
-- raised it for inline UI rendering, and optionally mark one recommended option index.
-- Forward-only: there is no down migration.

ALTER TABLE decision_holds ADD COLUMN question_scope TEXT
    CHECK (question_scope IS NULL OR length(question_scope) BETWEEN 1 AND 256);

ALTER TABLE decision_holds ADD COLUMN question_turn_id TEXT
    CHECK (question_turn_id IS NULL OR length(question_turn_id) BETWEEN 1 AND 128);

ALTER TABLE decision_holds ADD COLUMN recommended_option INTEGER
    CHECK (recommended_option IS NULL OR recommended_option BETWEEN 0 AND 5);

DROP TRIGGER decision_holds_open_decision;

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

DROP TRIGGER decision_holds_fixed;

CREATE TRIGGER decision_holds_fixed
BEFORE UPDATE OF id, subject_kind, subject_id, until_date, until_ms, set_by, created_at,
    question, options_json, question_key, question_scope, question_turn_id, recommended_option
ON decision_holds
BEGIN SELECT RAISE(ABORT, 'a decision hold changes only by release'); END;
