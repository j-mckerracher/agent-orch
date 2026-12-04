-- DPES-748: the merge commit of a merged pull request, the reverts a base branch received, and how
-- far each base branch's revert scan has read.
--
-- A revert commit names the commit it reverts ("This reverts commit <sha>"), so the poller keeps a
-- merged pull request's merge commit from the first read that sees the merge. The tables key on the
-- project and the pull request number, or the base branch, so a task's retry keeps them.
CREATE TABLE pull_request_merge_shas (
    project_id TEXT NOT NULL,
    number INTEGER NOT NULL CHECK (number BETWEEN 1 AND 999999),
    merge_sha TEXT NOT NULL CHECK (length(merge_sha) = 40),
    PRIMARY KEY (project_id, number)
);

-- A revert the forge reports on `base_branch`: `reverting` reverts `reverted`. Each side is
-- `pull:<number>` or `commit:<sha>`. A revert counts only for an outcome row on the same base branch.
CREATE TABLE pull_request_reverts (
    project_id TEXT NOT NULL,
    reverting TEXT NOT NULL CHECK (reverting LIKE 'pull:%' OR reverting LIKE 'commit:%'),
    reverted TEXT NOT NULL CHECK (reverted LIKE 'pull:%' OR reverted LIKE 'commit:%'),
    base_branch TEXT NOT NULL,
    PRIMARY KEY (project_id, reverting, reverted)
);

CREATE INDEX pull_request_reverts_by_reverted ON pull_request_reverts (project_id, reverted);

-- The last finished revert scan of each base branch: when it ran, and whether it read every list to
-- its end. A scan that fails stores nothing and leaves the previous row as it was.
CREATE TABLE pull_request_revert_scans (
    project_id TEXT NOT NULL,
    base_branch TEXT NOT NULL,
    scanned_at TEXT NOT NULL,
    complete INTEGER NOT NULL CHECK (complete IN (0, 1)),
    PRIMARY KEY (project_id, base_branch)
);

-- The base branch a settled row merged into, kept with its outcome. Rows moved here before this
-- migration have none, so a revert cannot be matched to them.
ALTER TABLE pull_request_outcome_history ADD COLUMN base_branch TEXT;
