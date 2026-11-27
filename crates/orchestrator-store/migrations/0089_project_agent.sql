-- DPES-692: a project's saved agent, the layer between a task's own agent and the machine's
-- dispatch default. NULL inherits the machine default, the behavior before this migration.
-- Canonical agent ids only: lowercase letters and dashes.
ALTER TABLE project_defaults ADD COLUMN agent TEXT
    CHECK (agent IS NULL OR (length(agent) BETWEEN 1 AND 64 AND agent NOT GLOB '*[^a-z-]*'));
