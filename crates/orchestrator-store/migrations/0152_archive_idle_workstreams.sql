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
    OR EXISTS (SELECT 1 FROM workstreams c
        WHERE c.parent_id = NEW.id AND c.state <> 'archived'))
BEGIN
    SELECT RAISE(ABORT, 'a workstream with open work cannot be archived');
END;

CREATE TRIGGER coordinator_reports_need_unarchived_workstream
BEFORE INSERT ON coordinator_reports
WHEN NEW.author = 'coordinator' AND NEW.target_kind = 'workstream' AND EXISTS (
    SELECT 1 FROM workstreams WHERE id = NEW.target_id AND state = 'archived')
BEGIN
    SELECT RAISE(ABORT, 'a coordinator cannot report for an archived workstream');
END;
