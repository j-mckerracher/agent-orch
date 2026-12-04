-- DPES-1108: repository knowledge. A repository's reference documents are keyed markdown bodies,
-- each with a one-line title and summary, as a workstream's are. A repository holds no instructions
-- document (its AGENTS.md or CLAUDE.md owns that); workers receive an index of staged reference files.
--
-- Byte limits, the key shape, the text rules, the repository budget and the document count are
-- checked in Rust (orchestrator_core::knowledge), not here. Every write and the archive row it
-- leaves commit in one transaction. A project's learnings and preferences move here once, in
-- orchestrator_store::migrate_project_memory_to_repository_knowledge, which archives each entry it
-- moves as replaced.
--
-- repository_document_archive keeps every document that left a repository: replaced by a newer
-- version, or removed. Rows are never deleted, except a replaced version that retention no longer
-- keeps (retention_gate is open only inside that prune). Only restored_at_ms changes, once.

CREATE TABLE repository_documents (
    project_id TEXT NOT NULL REFERENCES projects(id),
    key TEXT NOT NULL CHECK (length(key) BETWEEN 1 AND 40),
    kind TEXT NOT NULL CHECK (kind = 'reference'),
    title TEXT NOT NULL,
    summary TEXT NOT NULL,
    body TEXT NOT NULL,
    written_by TEXT NOT NULL CHECK (written_by IN ('user', 'orchestrator')),
    created_at_ms INTEGER NOT NULL,
    confirmed_at_ms INTEGER NOT NULL,
    PRIMARY KEY (project_id, key)
);

CREATE TABLE repository_document_archive (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id TEXT NOT NULL REFERENCES projects(id),
    key TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind = 'reference'),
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

CREATE INDEX repository_document_archive_by_document
    ON repository_document_archive(project_id, key, id);

CREATE TRIGGER repository_document_archive_no_delete BEFORE DELETE ON repository_document_archive
WHEN OLD.reason <> 'replaced' OR NOT EXISTS (SELECT 1 FROM retention_gate WHERE id = 1 AND open = 1)
BEGIN
    SELECT RAISE(ABORT, 'archived documents are deleted only by retention, replaced versions only');
END;

CREATE TRIGGER repository_document_archive_restored_once BEFORE UPDATE ON repository_document_archive
WHEN OLD.restored_at_ms IS NOT NULL OR NEW.restored_at_ms IS NULL
  OR NEW.id IS NOT OLD.id OR NEW.project_id IS NOT OLD.project_id
  OR NEW.key IS NOT OLD.key OR NEW.kind IS NOT OLD.kind OR NEW.title IS NOT OLD.title
  OR NEW.summary IS NOT OLD.summary OR NEW.body IS NOT OLD.body
  OR NEW.written_by IS NOT OLD.written_by OR NEW.created_at_ms IS NOT OLD.created_at_ms
  OR NEW.confirmed_at_ms IS NOT OLD.confirmed_at_ms OR NEW.archived_at_ms IS NOT OLD.archived_at_ms
  OR NEW.reason IS NOT OLD.reason OR NEW.archived_by IS NOT OLD.archived_by
BEGIN
    SELECT RAISE(ABORT, 'an archived document only records its restore, once');
END;
