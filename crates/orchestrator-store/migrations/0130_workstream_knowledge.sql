-- DPES-1108: workstream knowledge. A workstream's documents are keyed markdown bodies, each with
-- a one-line title and summary. At most one of them is the workstream's instructions document,
-- which reaches every worker the workstream dispatches.
--
-- Byte limits, the key shape, the text rules, the workstream budget and the document count are
-- checked in Rust (orchestrator_core::knowledge), not here. Every write and the archive row it
-- leaves commit in one transaction.
--
-- workstream_document_archive keeps every document that left a workstream: replaced by a newer
-- version, or removed. Rows are never deleted, except a replaced version that retention no longer
-- keeps (retention_gate is open only inside that prune). Only restored_at_ms changes, once.

CREATE TABLE workstream_documents (
    workstream_id TEXT NOT NULL REFERENCES workstreams(id),
    key TEXT NOT NULL CHECK (length(key) BETWEEN 1 AND 40),
    kind TEXT NOT NULL CHECK (kind IN ('reference', 'instructions')),
    title TEXT NOT NULL,
    summary TEXT NOT NULL,
    body TEXT NOT NULL,
    written_by TEXT NOT NULL CHECK (written_by IN ('user', 'orchestrator')),
    created_at_ms INTEGER NOT NULL,
    confirmed_at_ms INTEGER NOT NULL,
    PRIMARY KEY (workstream_id, key)
);

CREATE UNIQUE INDEX workstream_documents_one_instructions
    ON workstream_documents(workstream_id) WHERE kind = 'instructions';

CREATE TABLE workstream_document_archive (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    workstream_id TEXT NOT NULL REFERENCES workstreams(id),
    key TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('reference', 'instructions')),
    title TEXT NOT NULL,
    summary TEXT NOT NULL,
    body TEXT NOT NULL,
    written_by TEXT NOT NULL CHECK (written_by IN ('user', 'orchestrator')),
    created_at_ms INTEGER NOT NULL,
    confirmed_at_ms INTEGER NOT NULL,
    archived_at_ms INTEGER NOT NULL,
    reason TEXT NOT NULL CHECK (reason IN ('removed', 'replaced')),
    archived_by TEXT NOT NULL CHECK (archived_by IN ('user', 'orchestrator')),
    restored_at_ms INTEGER
);

CREATE INDEX workstream_document_archive_by_document
    ON workstream_document_archive(workstream_id, key, id);

CREATE TRIGGER workstream_document_archive_no_delete BEFORE DELETE ON workstream_document_archive
WHEN OLD.reason <> 'replaced' OR NOT EXISTS (SELECT 1 FROM retention_gate WHERE id = 1 AND open = 1)
BEGIN
    SELECT RAISE(ABORT, 'archived documents are deleted only by retention, replaced versions only');
END;

CREATE TRIGGER workstream_document_archive_restored_once BEFORE UPDATE ON workstream_document_archive
WHEN OLD.restored_at_ms IS NOT NULL OR NEW.restored_at_ms IS NULL
  OR NEW.id IS NOT OLD.id OR NEW.workstream_id IS NOT OLD.workstream_id
  OR NEW.key IS NOT OLD.key OR NEW.kind IS NOT OLD.kind OR NEW.title IS NOT OLD.title
  OR NEW.summary IS NOT OLD.summary OR NEW.body IS NOT OLD.body
  OR NEW.written_by IS NOT OLD.written_by OR NEW.created_at_ms IS NOT OLD.created_at_ms
  OR NEW.confirmed_at_ms IS NOT OLD.confirmed_at_ms OR NEW.archived_at_ms IS NOT OLD.archived_at_ms
  OR NEW.reason IS NOT OLD.reason OR NEW.archived_by IS NOT OLD.archived_by
BEGIN
    SELECT RAISE(ABORT, 'an archived document only records its restore, once');
END;

-- action_proposals gains knowledge.set and knowledge.remove. SQLite cannot alter a CHECK, so the
-- table is rebuilt as migration 0129 left it, with every row kept and the columns 0110 and 0121
-- added. Only the kind list grows. Its indexes and triggers are created again unchanged, and the
-- decision_holds trigger that reads the table is dropped first and created again.
-- Forward-only: there is no down migration.

DROP TRIGGER decision_holds_open_decision;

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
         'decision.answer', 'decision.escalate', 'task.message', 'memory.set', 'coordinator.route',
         'coordinator.report', 'workstream.add_repository', 'workstream.remove_repository',
         'knowledge.set', 'knowledge.remove')),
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
    error_detail TEXT CHECK (error_detail IS NULL OR length(error_detail) BETWEEN 1 AND 1024),
    why TEXT CHECK (why IS NULL OR length(why) BETWEEN 1 AND 280),
    UNIQUE (turn_id, idx),
    CHECK ((state = 'failed') = (error_code IS NOT NULL)),
    CHECK ((denial IS NOT NULL) = (error_code IS NOT NULL AND error_code = 'action_denied'))
);

INSERT INTO action_proposals_new
    (rowid, id, scope, turn_id, idx, kind, params_json, digest, subject, depends_on, state,
     result_ref, error_code, denial, created_at, updated_at, grant_tried, error_detail, why)
SELECT rowid, id, scope, turn_id, idx, kind, params_json, digest, subject, depends_on, state,
       result_ref, error_code, denial, created_at, updated_at, grant_tried, error_detail, why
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

-- The 0107 trigger, unchanged.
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
