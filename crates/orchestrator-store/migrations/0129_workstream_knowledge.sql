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
