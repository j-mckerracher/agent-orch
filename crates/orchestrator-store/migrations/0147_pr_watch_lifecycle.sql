-- DPES-1293: the watch of a pull request keeps a lifecycle of its own, apart from the task's state
-- and from pull_requests.adopted. watch_state is `active` while the watch reads its pull request,
-- `capped` after a resume cap stops it until the user answers, `stopped` after the user stops it,
-- and `ended` once the pull request merged or closed. updated_ms is the time the state last
-- changed, in Unix milliseconds; 0 when no change was recorded.
--
-- A row whose pull request already settled is backfilled to `ended`, with the pull request's last
-- change as its time. A row stopped at a cap is backfilled to `capped`. Every other row stays
-- `active`. The ended rows are set first, so a settled pull request is never `capped`.
--
-- Numbered 0147: open PR 2060 takes 0146 (0146_task_placement.sql), so this file follows it.

ALTER TABLE pull_request_watch ADD COLUMN watch_state TEXT NOT NULL DEFAULT 'active'
    CHECK (watch_state IN ('active', 'capped', 'stopped', 'ended'));
ALTER TABLE pull_request_watch ADD COLUMN updated_ms INTEGER NOT NULL DEFAULT 0
    CHECK (updated_ms >= 0);

UPDATE pull_request_watch
SET watch_state = 'ended',
    updated_ms = COALESCE(
        (SELECT p.changed_ms FROM pull_requests p WHERE p.task_id = pull_request_watch.task_id), 0)
WHERE task_id IN (SELECT task_id FROM pull_requests WHERE state IN ('merged', 'closed'));

UPDATE pull_request_watch
SET watch_state = 'capped'
WHERE watch_state = 'active' AND stopped_reason IS NOT NULL;

CREATE INDEX IF NOT EXISTS pull_requests_open_changed_idx
    ON pull_requests (changed_ms, task_id)
    WHERE state = 'open';
