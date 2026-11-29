-- Firstmate cutover step 1: generalize routed_requests and coordinator_reports
-- to support both project coordinators and workstream coordinators under Global.
--
-- Migration version 0103 leaves 0101 and 0102 free for origin/main.
-- Preserves all existing routed_requests and coordinator_reports rows as
-- target_kind = 'project', target_id = project_id.

CREATE TABLE routed_requests_new (
    id TEXT PRIMARY KEY CHECK (length(id) BETWEEN 3 AND 64 AND id GLOB 'r-*'
        AND id NOT GLOB '*[^a-z0-9-]*'),
    target_kind TEXT NOT NULL CHECK (target_kind IN ('project', 'workstream')),
    target_id TEXT NOT NULL CHECK (length(target_id) > 0),
    project_id TEXT REFERENCES projects(id),
    work TEXT NOT NULL CHECK (length(trim(work)) > 0 AND length(work) <= 4096),
    origin_proposal_id TEXT NOT NULL UNIQUE CHECK (length(origin_proposal_id) BETWEEN 1 AND 128),
    woken INTEGER NOT NULL DEFAULT 0 CHECK (woken IN (0, 1)),
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CHECK ((target_kind = 'project') = (project_id IS NOT NULL)),
    CHECK (target_kind <> 'project' OR project_id = target_id)
);

INSERT INTO routed_requests_new (id, target_kind, target_id, project_id, work, origin_proposal_id, woken, created_at)
SELECT id, 'project', project_id, project_id, work, origin_proposal_id, woken, created_at
FROM routed_requests;

CREATE TABLE coordinator_reports_new (
    id TEXT PRIMARY KEY CHECK (length(id) BETWEEN 1 AND 128),
    target_kind TEXT NOT NULL CHECK (target_kind IN ('project', 'workstream')),
    target_id TEXT NOT NULL CHECK (length(target_id) > 0),
    project_id TEXT REFERENCES projects(id),
    author TEXT NOT NULL CHECK (author IN ('daemon', 'coordinator')),
    verb TEXT NOT NULL CHECK (verb IN
        ('task_ready', 'report_ready', 'task_done', 'task_failed', 'worker_blocked',
         'question_raised', 'question_answered', 'merged', 'answer', 'caveat', 'blocked')),
    request_id TEXT REFERENCES routed_requests_new(id),
    task_id TEXT REFERENCES tasks(id),
    report_key TEXT CHECK (report_key IS NULL OR (length(report_key) BETWEEN 1 AND 64
        AND report_key NOT GLOB '*[^a-z0-9-]*')),
    note TEXT CHECK (note IS NULL OR (length(trim(note)) > 0 AND length(note) <= 1024)),
    origin_proposal_id TEXT UNIQUE CHECK (origin_proposal_id IS NULL
        OR length(origin_proposal_id) BETWEEN 1 AND 128),
    woken INTEGER NOT NULL DEFAULT 0 CHECK (woken IN (0, 1)),
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CHECK ((target_kind = 'project') = (project_id IS NOT NULL)),
    CHECK (target_kind <> 'project' OR project_id = target_id),
    CHECK ((author = 'daemon') = (task_id IS NOT NULL)),
    CHECK ((author = 'daemon') = (verb IN
        ('task_ready', 'report_ready', 'task_done', 'task_failed', 'worker_blocked',
         'question_raised', 'question_answered', 'merged'))),
    CHECK ((author = 'coordinator') = (origin_proposal_id IS NOT NULL)),
    CHECK ((author = 'coordinator') = (note IS NOT NULL)),
    CHECK (verb <> 'answer' OR request_id IS NOT NULL)
);

INSERT INTO coordinator_reports_new
    (id, target_kind, target_id, project_id, author, verb, request_id, task_id, report_key, note, origin_proposal_id, woken, created_at)
SELECT id, 'project', project_id, project_id, author, verb, request_id, task_id, report_key, note, origin_proposal_id, woken, created_at
FROM coordinator_reports;

DROP TRIGGER IF EXISTS coordinator_scopes_retire_only_idle;
DROP TRIGGER IF EXISTS tasks_coordinator_owner_once;
DROP TRIGGER IF EXISTS tasks_coordinator_owner;
DROP TRIGGER IF EXISTS coordinator_reports_no_delete;
DROP TRIGGER IF EXISTS coordinator_reports_only_woken;
DROP TRIGGER IF EXISTS coordinator_reports_same_project;
DROP TRIGGER IF EXISTS routed_requests_no_delete;
DROP TRIGGER IF EXISTS routed_requests_only_woken;
DROP TRIGGER IF EXISTS routed_requests_need_a_coordinator;

DROP TABLE coordinator_reports;
DROP TABLE routed_requests;

ALTER TABLE routed_requests_new RENAME TO routed_requests;
ALTER TABLE coordinator_reports_new RENAME TO coordinator_reports;

CREATE INDEX routed_requests_by_target ON routed_requests(target_kind, target_id, created_at);
CREATE INDEX routed_requests_by_project ON routed_requests(project_id, created_at);
CREATE INDEX routed_requests_unwoken ON routed_requests(created_at) WHERE woken = 0;

CREATE UNIQUE INDEX coordinator_reports_one_answer
    ON coordinator_reports(request_id) WHERE verb = 'answer';
CREATE INDEX coordinator_reports_by_target ON coordinator_reports(target_kind, target_id, created_at);
CREATE INDEX coordinator_reports_by_project ON coordinator_reports(project_id, created_at);
CREATE INDEX coordinator_reports_unwoken ON coordinator_reports(created_at) WHERE woken = 0;

CREATE TRIGGER routed_requests_need_a_coordinator BEFORE INSERT ON routed_requests
WHEN (NEW.target_kind = 'project' AND NOT EXISTS (
        SELECT 1 FROM coordinator_scopes WHERE project_id = NEW.target_id AND removed = 0))
  OR (NEW.target_kind = 'workstream' AND NOT EXISTS (
        SELECT 1 FROM workstreams WHERE id = NEW.target_id AND state <> 'archived'))
BEGIN
    SELECT RAISE(ABORT, 'work is routed only to an active coordinator');
END;

CREATE TRIGGER routed_requests_only_woken BEFORE UPDATE ON routed_requests
WHEN NOT (OLD.woken = 0 AND NEW.woken = 1)
  OR NEW.id IS NOT OLD.id OR NEW.target_kind IS NOT OLD.target_kind
  OR NEW.target_id IS NOT OLD.target_id OR NEW.project_id IS NOT OLD.project_id
  OR NEW.work IS NOT OLD.work OR NEW.origin_proposal_id IS NOT OLD.origin_proposal_id
  OR NEW.created_at IS NOT OLD.created_at
BEGIN
    SELECT RAISE(ABORT, 'a routed request only becomes woken, once');
END;

CREATE TRIGGER routed_requests_no_delete BEFORE DELETE ON routed_requests
BEGIN
    SELECT RAISE(ABORT, 'routed requests are never deleted');
END;

CREATE TRIGGER coordinator_reports_same_target BEFORE INSERT ON coordinator_reports
WHEN (NEW.request_id IS NOT NULL AND NOT EXISTS (
        SELECT 1 FROM routed_requests
        WHERE id = NEW.request_id AND target_kind = NEW.target_kind AND target_id = NEW.target_id))
  OR (NEW.task_id IS NOT NULL AND NEW.target_kind = 'project' AND NOT EXISTS (
        SELECT 1 FROM tasks WHERE id = NEW.task_id AND project_id = NEW.target_id))
  OR (NEW.task_id IS NOT NULL AND NEW.target_kind = 'workstream' AND NOT EXISTS (
        SELECT 1 FROM workstream_tasks WHERE task_id = NEW.task_id AND workstream_id = NEW.target_id))
BEGIN
    SELECT RAISE(ABORT, 'a coordinator report names only its own target');
END;

CREATE TRIGGER coordinator_reports_only_woken BEFORE UPDATE ON coordinator_reports
WHEN NOT (OLD.woken = 0 AND NEW.woken = 1)
  OR NEW.id IS NOT OLD.id OR NEW.target_kind IS NOT OLD.target_kind
  OR NEW.target_id IS NOT OLD.target_id OR NEW.project_id IS NOT OLD.project_id
  OR NEW.author IS NOT OLD.author OR NEW.verb IS NOT OLD.verb
  OR NEW.request_id IS NOT OLD.request_id OR NEW.task_id IS NOT OLD.task_id
  OR NEW.report_key IS NOT OLD.report_key OR NEW.note IS NOT OLD.note
  OR NEW.origin_proposal_id IS NOT OLD.origin_proposal_id
  OR NEW.created_at IS NOT OLD.created_at
BEGIN
    SELECT RAISE(ABORT, 'a coordinator report only becomes woken, once');
END;

CREATE TRIGGER coordinator_reports_no_delete BEFORE DELETE ON coordinator_reports
BEGIN
    SELECT RAISE(ABORT, 'coordinator reports are never deleted');
END;

CREATE TRIGGER tasks_coordinator_owner BEFORE UPDATE OF coordinator_project_id, routed_request_id ON tasks
WHEN (OLD.coordinator_project_id IS NOT NULL AND NEW.coordinator_project_id IS NOT OLD.coordinator_project_id)
  OR (OLD.routed_request_id IS NOT NULL AND NEW.routed_request_id IS NOT OLD.routed_request_id)
  OR (NEW.coordinator_project_id IS NOT NULL AND NEW.coordinator_project_id <> NEW.project_id)
  OR (NEW.routed_request_id IS NOT NULL AND (
      NOT EXISTS (
          SELECT 1 FROM routed_requests r
          WHERE r.id = NEW.routed_request_id
            AND ((r.target_kind = 'project' AND r.target_id = NEW.coordinator_project_id)
              OR (r.target_kind = 'workstream' AND EXISTS (
                    SELECT 1 FROM workstream_tasks wt
                    WHERE wt.task_id = NEW.id AND wt.workstream_id = r.target_id)))
      )
      OR EXISTS (SELECT 1 FROM coordinator_reports c
          WHERE c.request_id = NEW.routed_request_id AND c.verb = 'answer')))
BEGIN
    SELECT RAISE(ABORT, 'a task owner is its own coordinator, written once');
END;

CREATE TRIGGER coordinator_scopes_retire_only_idle
BEFORE UPDATE OF removed ON coordinator_scopes
WHEN NEW.removed = 1 AND OLD.removed = 0 AND (
    EXISTS (SELECT 1 FROM tasks t
        WHERE t.coordinator_project_id = NEW.project_id
          AND NOT EXISTS (SELECT 1 FROM workstream_tasks wt WHERE wt.task_id = t.id)
          AND t.state IN ('"Created"', '"Queued"', '"Running"', '"Waiting"', '"Verifying"'))
    OR EXISTS (SELECT 1 FROM routed_requests r
        WHERE r.target_kind = 'project' AND r.target_id = NEW.project_id
          AND NOT EXISTS (SELECT 1 FROM coordinator_reports c
              WHERE c.request_id = r.id AND c.verb = 'answer')))
BEGIN
    SELECT RAISE(ABORT, 'a coordinator with open work cannot be removed');
END;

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
              WHERE c.request_id = r.id AND c.verb = 'answer')))
BEGIN
    SELECT RAISE(ABORT, 'a workstream with open work cannot be archived');
END;
