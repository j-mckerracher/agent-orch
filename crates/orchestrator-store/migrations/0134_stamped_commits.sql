-- DPES-741: the commits MCAO stamped with a task's trailers, and the requester and audit id it wrote.
--
-- Delivery trusts a commit only when this table records that MCAO stamped it. A worker can write any
-- trailer text into a commit, so the trailers in a commit do not show who asked for the work. A row is
-- written before the candidate's branch moves to the stamped commit. It never changes or goes away, and a replacement
-- insert is refused too, so the first row written for a commit is the one kept.
--
-- There is no foreign key to tasks, so a retention sweep that removes a task is never blocked by these rows.

CREATE TABLE stamped_commits (
    task_id TEXT NOT NULL,
    commit_sha TEXT NOT NULL
        CHECK (length(commit_sha) IN (40, 64) AND commit_sha NOT GLOB '*[^0-9a-f]*'),
    requester TEXT NOT NULL CHECK (length(requester) BETWEEN 1 AND 128),
    correlation_id TEXT NOT NULL
        CHECK (
            length(correlation_id) = 36
            AND correlation_id GLOB '[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-7[0-9a-f][0-9a-f][0-9a-f]-[89ab][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]'
        ),
    PRIMARY KEY (task_id, commit_sha)
);

CREATE TRIGGER stamped_commits_never_updated
BEFORE UPDATE ON stamped_commits
BEGIN
    SELECT RAISE(ABORT, 'a stamped commit record never changes');
END;

CREATE TRIGGER stamped_commits_never_deleted
BEFORE DELETE ON stamped_commits
BEGIN
    SELECT RAISE(ABORT, 'a stamped commit record is never deleted');
END;

CREATE TRIGGER stamped_commits_never_replaced
BEFORE INSERT ON stamped_commits
WHEN EXISTS (
    SELECT 1 FROM stamped_commits WHERE task_id = NEW.task_id AND commit_sha = NEW.commit_sha
)
BEGIN
    SELECT RAISE(ABORT, 'a stamped commit keeps the record it was first given');
END;
