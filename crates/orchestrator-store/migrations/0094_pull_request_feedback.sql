-- DPES-852: review feedback of an open pull request, read by the daemon's feedback poll.
-- One row per pull request. `feedback` is the last good read; `fault` is the typed reason the
-- latest read failed, or NULL. `new_keys` and `seen_keys` are JSON arrays of item keys.
CREATE TABLE pull_request_feedback (
    task_id TEXT PRIMARY KEY REFERENCES pull_requests (task_id),
    next_poll_at_ms INTEGER NOT NULL CHECK (next_poll_at_ms >= 0),
    fetched_at_ms INTEGER CHECK (fetched_at_ms IS NULL OR fetched_at_ms >= 0),
    observed_at_ms INTEGER CHECK (observed_at_ms IS NULL OR observed_at_ms >= 0),
    failures INTEGER NOT NULL DEFAULT 0 CHECK (failures >= 0),
    fault TEXT CHECK (fault IS NULL OR json_valid(fault)),
    feedback TEXT NOT NULL CHECK (json_valid(feedback)),
    new_keys TEXT NOT NULL CHECK (json_valid(new_keys)),
    seen_keys TEXT NOT NULL CHECK (json_valid(seen_keys))
);
