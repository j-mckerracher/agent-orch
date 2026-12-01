-- DPES-1108: the watch of a pull request a worker opened, and the items it has already settled.
--
-- pull_request_watch holds, per task, the head whose failed checks the watch last reported, the head
-- whose conflict it last reported, and how many resumes it queued. The first pass that watches a
-- waiting task writes its row. A conflict or a failed check is reported once per head, so a sha
-- here is the only memory of it.
--
-- pull_request_handled_items holds the key of each review, comment and thread comment the watch has
-- settled: the ones it queued for the worker, and the ones the worker wrote itself. Items are keyed
-- by id, so an edit to a settled item never reads as a new one.

CREATE TABLE pull_request_watch (
    task_id TEXT PRIMARY KEY REFERENCES tasks(id),
    attempt_id TEXT NOT NULL,
    last_head_sha TEXT CHECK (last_head_sha IS NULL OR length(last_head_sha) = 40),
    ci_reported_sha TEXT CHECK (ci_reported_sha IS NULL OR length(ci_reported_sha) = 40),
    conflict_reported_sha TEXT CHECK (conflict_reported_sha IS NULL
        OR length(conflict_reported_sha) = 40),
    resumes_total INTEGER NOT NULL DEFAULT 0 CHECK (resumes_total >= 0),
    check_streaks_json TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(check_streaks_json)),
    stopped_reason TEXT CHECK (stopped_reason IS NULL OR length(stopped_reason) BETWEEN 1 AND 64),
    FOREIGN KEY (task_id, attempt_id) REFERENCES attempts(task_id, id)
);

CREATE TABLE pull_request_handled_items (
    task_id TEXT NOT NULL REFERENCES tasks(id),
    item_key TEXT NOT NULL CHECK (length(item_key) BETWEEN 1 AND 256),
    PRIMARY KEY (task_id, item_key)
);
