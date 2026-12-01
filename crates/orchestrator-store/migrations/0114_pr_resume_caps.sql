-- DPES-1108: the caps on how often pull-request events resume a worker (migration 0111).
--
-- A worker is resumed for its pull request's events at most `pr_resume_max_per_check` times in a row
-- for one failing check, and at most `pr_resume_max_per_pr` times in all. At a cap the watch queues
-- nothing and asks the user what to do. Both are constant DEFAULTs, so an existing install takes them.
-- Forward-only: there is no down migration.

ALTER TABLE orchestrator_settings ADD COLUMN pr_resume_max_per_check INTEGER NOT NULL DEFAULT 3
    CHECK (pr_resume_max_per_check BETWEEN 1 AND 50);
ALTER TABLE orchestrator_settings ADD COLUMN pr_resume_max_per_pr INTEGER NOT NULL DEFAULT 10
    CHECK (pr_resume_max_per_pr BETWEEN 1 AND 50);
