-- DPES-692: the machine-wide task policy, the bottom layer under a project's row and a task's
-- own choice (docs/project-defaults.md). The row holds `local-only` with no checks, the
-- behavior before this migration. Additive: no existing column changes.
ALTER TABLE orchestrator_settings ADD COLUMN default_mode TEXT NOT NULL DEFAULT 'local-only'
    CHECK (default_mode IN ('local-only', 'direct-pr', 'no-mistakes'));

-- Argument arrays, as project_defaults.checks_json holds them. [] means no checks.
ALTER TABLE orchestrator_settings ADD COLUMN default_checks_json TEXT NOT NULL DEFAULT '[]'
    CHECK (json_valid(default_checks_json) AND length(default_checks_json) <= 4096);
