-- DPES-1220: work_paused switch on orchestrator_settings.
--
-- Default 0 (running): existing installs keep assigning work as before.
-- When 1 (paused), the daemon stops all orchestrators from assigning work to agents
-- (autonomous actions and standing-grant approvals do not run) and the scheduler
-- does not launch or dispatch queued tasks until resumed.
-- Forward-only: there is no down migration.

ALTER TABLE orchestrator_settings ADD COLUMN work_paused INTEGER NOT NULL DEFAULT 0
    CHECK (work_paused IN (0, 1));
