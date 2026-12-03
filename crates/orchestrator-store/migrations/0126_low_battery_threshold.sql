-- DPES-1273: low-battery dispatch pause threshold on orchestrator_settings.
--
-- NULL (the default, and every existing install) turns the pause off. When set, it is the
-- battery percent below which the daemon holds new dispatch while the machine runs on
-- battery power; dispatch resumes at the threshold plus a 5-point margin.
-- Forward-only: there is no down migration.

ALTER TABLE orchestrator_settings ADD COLUMN low_battery_threshold_percent INTEGER NULL
    CHECK (low_battery_threshold_percent IS NULL OR low_battery_threshold_percent BETWEEN 5 AND 95);
