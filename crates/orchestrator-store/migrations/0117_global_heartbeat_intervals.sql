-- DPES-1108 PR3 (Section D): the global conversation's open-work heartbeat intervals.
--
-- The global orchestrator is checked every `open_work_check_minutes` while anything is open across
-- the fleet, and every `idle_check_minutes` when nothing is. Both are constant DEFAULTs, so an
-- existing install takes them. Forward-only: there is no down migration.

ALTER TABLE orchestrator_settings ADD COLUMN open_work_check_minutes INTEGER NOT NULL DEFAULT 15
    CHECK (open_work_check_minutes BETWEEN 1 AND 1440);
ALTER TABLE orchestrator_settings ADD COLUMN idle_check_minutes INTEGER NOT NULL DEFAULT 60
    CHECK (idle_check_minutes BETWEEN 1 AND 1440);
