-- DPES-1108: sub-workstreams, step I1 (schema and guards only; nothing creates a child yet).
--
-- 1. workstreams.parent_id points a sub-workstream at its parent. A column, not a link table: a
--    workstream has at most one parent, the parent never changes, and every read of a workstream
--    gets it with no join. NULL is a top-level workstream.
-- 2. Depth is capped at 3 (Global, top-level workstream, sub-workstream) and breadth at 8
--    non-archived children per parent. These numbers are MAX_WORKSTREAM_DEPTH and
--    MAX_CHILD_WORKSTREAMS in orchestrator_core::workstream; the triggers repeat them because
--    SQLite cannot read a Rust constant. Archiving a child frees its slot.
-- 3. A child's declared repositories are a subset of its parent's, and a parent cannot stop
--    declaring a repository an active or suspended child still declares.
-- 4. A parent with an active or suspended child cannot archive. Migration 0103's guard is rebuilt
--    with that one extra condition and is otherwise unchanged.
-- 5. workstream_cap_hits is an append-only record of every refused depth or breadth, with ids and
--    numbers only, no free text. A refused create rolls back, so the row is written by the store
--    in a separate transaction after it.
--
-- Additive: no existing row changes, parent_id reads NULL on every workstream that exists now.
-- Forward-only: there is no down migration.

ALTER TABLE workstreams ADD COLUMN parent_id TEXT REFERENCES workstreams(id);

CREATE INDEX workstreams_by_parent ON workstreams(parent_id) WHERE parent_id IS NOT NULL;

CREATE TRIGGER workstreams_parent_valid_insert
BEFORE INSERT ON workstreams
WHEN NEW.parent_id IS NOT NULL
BEGIN
    SELECT RAISE(ABORT, 'workstream cannot be its own parent')
    WHERE NEW.parent_id = NEW.id;
    SELECT RAISE(ABORT, 'parent workstream must be active or suspended')
    WHERE NOT EXISTS (
        SELECT 1 FROM workstreams p WHERE p.id = NEW.parent_id AND p.state <> 'archived');
    SELECT RAISE(ABORT, 'workstream depth cap reached')
    WHERE EXISTS (SELECT 1 FROM workstreams p WHERE p.id = NEW.parent_id AND p.parent_id IS NOT NULL);
    SELECT RAISE(ABORT, 'workstream child cap reached')
    WHERE (SELECT COUNT(*) FROM workstreams c
           WHERE c.parent_id = NEW.parent_id AND c.state <> 'archived') >= 8;
END;

CREATE TRIGGER workstreams_parent_immutable
BEFORE UPDATE OF parent_id ON workstreams
WHEN OLD.parent_id IS NOT NEW.parent_id
BEGIN
    SELECT RAISE(ABORT, 'workstream parent cannot be changed');
END;

DROP TRIGGER workstreams_archive_only_idle;

CREATE TRIGGER workstreams_archive_only_idle
BEFORE UPDATE OF state ON workstreams
WHEN NEW.state = 'archived' AND OLD.state <> 'archived' AND (
    EXISTS (SELECT 1 FROM workstream_tasks wt
        JOIN tasks t ON t.id = wt.task_id
        JOIN routed_requests r ON r.id = t.routed_request_id
        WHERE wt.workstream_id = NEW.id
          AND r.target_kind = 'workstream' AND r.target_id = NEW.id
          AND t.state IN ('"Created"', '"Queued"', '"Running"', '"Waiting"', '"Verifying"'))
    OR EXISTS (SELECT 1 FROM routed_requests r
        WHERE r.target_kind = 'workstream' AND r.target_id = NEW.id
          AND NOT EXISTS (SELECT 1 FROM coordinator_reports c
              WHERE c.request_id = r.id AND c.verb = 'answer'))
    OR EXISTS (SELECT 1 FROM workstreams c
        WHERE c.parent_id = NEW.id AND c.state <> 'archived'))
BEGIN
    SELECT RAISE(ABORT, 'a workstream with open work cannot be archived');
END;

CREATE TRIGGER workstream_repositories_child_subset
BEFORE INSERT ON workstream_repositories
WHEN (SELECT parent_id FROM workstreams WHERE id = NEW.workstream_id) IS NOT NULL
 AND NOT EXISTS (
     SELECT 1 FROM workstream_repositories p
     WHERE p.workstream_id = (SELECT parent_id FROM workstreams WHERE id = NEW.workstream_id)
       AND p.project_id = NEW.project_id)
BEGIN
    SELECT RAISE(ABORT, 'child workstream repository must be declared on parent');
END;

CREATE TRIGGER workstream_repositories_parent_in_use
BEFORE DELETE ON workstream_repositories
WHEN EXISTS (
    SELECT 1 FROM workstreams c
    JOIN workstream_repositories cr ON cr.workstream_id = c.id
    WHERE c.parent_id = OLD.workstream_id AND c.state <> 'archived'
      AND cr.project_id = OLD.project_id)
BEGIN
    SELECT RAISE(ABORT, 'repository is declared by a sub-workstream');
END;

-- turn_id has no foreign key on purpose: a history clear deletes conversation turns, and this
-- table accepts no update or delete, so a reference would make every clear fail.
CREATE TABLE workstream_cap_hits (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    cap_kind TEXT NOT NULL CHECK (cap_kind IN ('depth', 'breadth')),
    workstream_id TEXT NOT NULL REFERENCES workstreams(id),
    observed_value INTEGER NOT NULL CHECK (observed_value >= 0),
    cap_limit INTEGER NOT NULL CHECK (cap_limit > 0),
    turn_id TEXT CHECK (turn_id IS NULL OR length(turn_id) > 0),
    recorded_at_ms INTEGER NOT NULL CHECK (recorded_at_ms >= 0)
);

CREATE INDEX workstream_cap_hits_by_time ON workstream_cap_hits(recorded_at_ms);
CREATE INDEX workstream_cap_hits_by_workstream
    ON workstream_cap_hits(workstream_id, recorded_at_ms);

CREATE TRIGGER workstream_cap_hits_no_update
BEFORE UPDATE ON workstream_cap_hits
BEGIN
    SELECT RAISE(ABORT, 'workstream_cap_hits is append-only');
END;

CREATE TRIGGER workstream_cap_hits_no_delete
BEFORE DELETE ON workstream_cap_hits
BEGIN
    SELECT RAISE(ABORT, 'workstream_cap_hits is append-only');
END;
