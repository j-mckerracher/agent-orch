-- DPES-940: the record of each skill the person installed or removed through the Skills view.
-- Append-only: UPDATE and DELETE abort, as process_audit does. No foreign key, so the history
-- outlives the folder it describes. An uninstall row carries the provenance of the install it
-- removes. `root_created` is set on an install that created its root folder, so the matching
-- uninstall may remove that root again once it is empty.
CREATE TABLE skill_audit (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    event TEXT NOT NULL CHECK (event IN ('install', 'uninstall')),
    name TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 256),
    root_id TEXT NOT NULL CHECK (length(root_id) BETWEEN 1 AND 512),
    path TEXT NOT NULL CHECK (length(path) BETWEEN 1 AND 4096),
    source_kind TEXT NOT NULL CHECK (source_kind IN ('folder', 'git')),
    source TEXT NOT NULL CHECK (length(source) BETWEEN 1 AND 4096),
    commit_sha TEXT CHECK (commit_sha IS NULL
        OR (length(commit_sha) IN (40, 64) AND commit_sha NOT GLOB '*[^0-9a-f]*')),
    digest TEXT NOT NULL CHECK (length(digest) = 64 AND digest NOT GLOB '*[^0-9a-f]*'),
    replaced INTEGER NOT NULL CHECK (replaced IN (0, 1)),
    root_created INTEGER NOT NULL CHECK (root_created IN (0, 1)),
    at_ms INTEGER NOT NULL CHECK (at_ms >= 0)
);
CREATE INDEX skill_audit_by_path ON skill_audit(path, sequence);

CREATE TRIGGER skill_audit_no_update
BEFORE UPDATE ON skill_audit
BEGIN
    SELECT RAISE(ABORT, 'skill audit is append-only');
END;

CREATE TRIGGER skill_audit_no_delete
BEFORE DELETE ON skill_audit
BEGIN
    SELECT RAISE(ABORT, 'skill audit is append-only');
END;
