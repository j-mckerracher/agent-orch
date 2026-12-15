ALTER TABLE tasks ADD COLUMN delivery_repository TEXT CHECK (length(delivery_repository) BETWEEN 3 AND 140);
ALTER TABLE task_messages ADD COLUMN pull_request_head_sha TEXT
    CHECK (pull_request_head_sha IS NULL OR (author = 'pull_request'
        AND length(pull_request_head_sha) = 40 AND pull_request_head_sha NOT GLOB '*[^0-9a-f]*'));

CREATE INDEX task_messages_pending_pr_repair ON task_messages(id)
    WHERE author = 'pull_request' AND delivered_session_id IS NULL AND pull_request_head_sha IS NOT NULL;

CREATE TRIGGER task_messages_pull_request_head_fixed
BEFORE UPDATE OF pull_request_head_sha ON task_messages
WHEN OLD.pull_request_head_sha IS NOT NEW.pull_request_head_sha
BEGIN
    SELECT RAISE(ABORT, 'a pull request message keeps its observed head');
END;

CREATE TABLE cloud_pr_repairs (
    task_id TEXT PRIMARY KEY REFERENCES tasks(id),
    parent_id TEXT NOT NULL REFERENCES tasks(id),
    -- Retention may prune task_messages, so keep the claim without a foreign key to the inbox.
    message_id INTEGER NOT NULL,
    repository TEXT NOT NULL,
    number INTEGER NOT NULL CHECK (number BETWEEN 1 AND 999999),
    branch TEXT NOT NULL,
    head_sha TEXT NOT NULL CHECK (length(head_sha) = 40 AND head_sha NOT GLOB '*[^0-9a-f]*'),
    base_branch TEXT NOT NULL,
    merge_from_sha TEXT CHECK (length(merge_from_sha) = 40 AND merge_from_sha NOT GLOB '*[^0-9a-f]*'),
    publication_sha TEXT CHECK (length(publication_sha) = 40 AND publication_sha NOT GLOB '*[^0-9a-f]*'),
    outcome TEXT CHECK (outcome IN ('published', 'unchanged', 'stale', 'failed', 'cancelled', 'unconfirmed')),
    UNIQUE (parent_id, message_id),
    CHECK (parent_id <> task_id)
);

CREATE UNIQUE INDEX cloud_pr_repairs_one_open ON cloud_pr_repairs(parent_id) WHERE outcome IS NULL;

-- Ownership is independent of current permission: disabling Cloud First must not start local babysits.
CREATE VIEW cloud_first_delivered_pull_requests AS
SELECT p.task_id, p.project_id, p.number, p.branch, p.head_sha, p.base_branch, p.state
FROM pull_requests p JOIN tasks t ON t.id = p.task_id AND t.project_id = p.project_id
WHERE t.placement = 'cloud' AND json_extract(t.placement_reason_json, '$.source') = 'cloud_first'
  AND t.delivery_check = 'verified' AND t.delivery_branch = p.branch;

CREATE VIEW cloud_pr_repair_parents AS
SELECT p.task_id, p.project_id, p.number, p.branch, p.head_sha, p.base_branch,
       r.owner || '/' || r.name AS repository, w.last_head_sha AS watched_head_sha
FROM cloud_first_delivered_pull_requests p
JOIN tasks t ON t.id = p.task_id
JOIN projects pr ON pr.id = p.project_id
JOIN pull_request_repos r ON r.task_id = p.task_id
JOIN pull_request_watch w ON w.task_id = p.task_id
JOIN orchestrator_settings s ON s.id = 1
JOIN effective_project_defaults d ON d.project_id = p.project_id
WHERE p.state = 'open' AND w.watch_state = 'active' AND t.state = '"Succeeded"'
  AND t.archived_at IS NULL AND pr.archived_at IS NULL
  AND t.delivery_repository = (r.owner || '/' || r.name) COLLATE NOCASE
  AND s.cloud_first = 1 AND s.autonomous_actions = 1 AND s.work_paused = 0
  AND d.cloud_execution = 1 AND d.mode <> 'local-only'
  AND NOT EXISTS (SELECT 1 FROM task_discards x WHERE x.task_id = p.task_id)
  AND NOT EXISTS (SELECT 1 FROM decision_holds h
      WHERE h.subject_id = p.task_id AND h.subject_kind = 'question' AND h.state = 'active')
  AND NOT EXISTS (SELECT 1 FROM workstream_tasks l JOIN workstreams ws ON ws.id = l.workstream_id
      LEFT JOIN workstreams ancestor ON ancestor.id = ws.parent_id
      WHERE l.task_id = p.task_id AND (ws.state <> 'active' OR ancestor.state <> 'active'));
