-- DPES-748: keep a settled pull request's outcome after its task retries.
--
-- Adopting a replacement pull request deletes the task's closed pull_requests row, so the counts
-- read from that table alone would lose the closed outcome. Before the delete, the closed row's
-- outcome moves here. The key is the pull request itself, so a pull request is kept once.
CREATE TABLE pull_request_outcome_history (
    project_id TEXT NOT NULL,
    number INTEGER NOT NULL CHECK (number BETWEEN 1 AND 999999),
    state TEXT NOT NULL CHECK (state IN ('merged', 'closed')),
    merged_at TEXT,
    closed_at TEXT,
    PRIMARY KEY (project_id, number)
);
