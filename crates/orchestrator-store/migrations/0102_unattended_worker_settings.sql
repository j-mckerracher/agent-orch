-- DPES-1105: unattended worker settings, worker limits, and the task on a wake record.
--
-- Every new settings column is a constant DEFAULT, so an existing row takes the defaults and
-- no existing install changes behavior. Off by default: pull-request tasks and elevated
-- permission still need the user's click unless the user turns these on.
--
-- `default_task_permission` and the worker limits are read at the moment they apply: a task
-- submitted without a level takes the stored default; the scheduler reads the limits each pass.
-- `task_id` is not a foreign key: a task pruned or discarded later must not break a wake record.
-- Forward-only: there is no down migration.

ALTER TABLE orchestrator_settings ADD COLUMN unattended_pr_tasks INTEGER NOT NULL DEFAULT 0
    CHECK (unattended_pr_tasks IN (0, 1));
ALTER TABLE orchestrator_settings ADD COLUMN unattended_full_permission INTEGER NOT NULL DEFAULT 0
    CHECK (unattended_full_permission IN (0, 1));
ALTER TABLE orchestrator_settings ADD COLUMN default_task_permission TEXT NOT NULL DEFAULT 'auto'
    CHECK (default_task_permission IN ('restricted', 'auto', 'full'));
ALTER TABLE orchestrator_settings ADD COLUMN max_concurrent_workers INTEGER NOT NULL DEFAULT 10
    CHECK (max_concurrent_workers BETWEEN 1 AND 64);
ALTER TABLE orchestrator_settings ADD COLUMN max_workers_per_project INTEGER NOT NULL DEFAULT 10
    CHECK (max_workers_per_project BETWEEN 1 AND 64);
ALTER TABLE orchestrator_settings ADD COLUMN auto_create_pull_requests INTEGER NOT NULL DEFAULT 0
    CHECK (auto_create_pull_requests IN (0, 1));

ALTER TABLE wake_records ADD COLUMN task_id TEXT;
