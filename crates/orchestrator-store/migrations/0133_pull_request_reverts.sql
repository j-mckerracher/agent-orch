-- DPES-748: the merge commit of a merged pull request, and the reverts a base branch received.
--
-- A revert commit names the commit it reverts ("This reverts commit <sha>"), so the poller keeps
-- a merged pull request's merge commit from the first read that sees the merge. Both tables key on
-- the project and the pull request number, so a task's retry, which replaces its row, keeps them.
CREATE TABLE pull_request_merge_shas (
    project_id TEXT NOT NULL,
    number INTEGER NOT NULL CHECK (number BETWEEN 1 AND 999999),
    merge_sha TEXT NOT NULL CHECK (length(merge_sha) = 40),
    PRIMARY KEY (project_id, number)
);

-- A revert the forge reports: `reverting` reverts `reverted`. Each side is `pull:<number>` or
-- `commit:<sha>`. A change that names two targets is kept once per target.
CREATE TABLE pull_request_reverts (
    project_id TEXT NOT NULL,
    reverting TEXT NOT NULL CHECK (reverting LIKE 'pull:%' OR reverting LIKE 'commit:%'),
    reverted TEXT NOT NULL CHECK (reverted LIKE 'pull:%' OR reverted LIKE 'commit:%'),
    PRIMARY KEY (project_id, reverting, reverted)
);

CREATE INDEX pull_request_reverts_by_reverted ON pull_request_reverts (project_id, reverted);
