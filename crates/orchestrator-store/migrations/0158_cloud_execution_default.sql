-- Unsaved repositories inherit the machine policy. Preserve saved overrides and keep
-- the home directory out of the cloud because it cannot make a candidate.
CREATE VIEW effective_project_defaults AS
SELECT p.id AS project_id,
       COALESCE(d.mode, CASE WHEN json_type(p.settings, '$.in_place') IS 'true'
                            THEN 'local-only' ELSE s.default_mode END) AS mode,
       d.base_branch, d.branch_prefix,
       COALESCE(d.checks_json, CASE WHEN json_type(p.settings, '$.in_place') IS 'true'
                                  THEN '[]' ELSE s.default_checks_json END) AS checks_json,
       COALESCE(d.merge_method, 'squash') AS merge_method, d.agent, d.rules,
       CASE WHEN json_type(p.settings, '$.in_place') IS 'true'
                 OR COALESCE(d.mode, s.default_mode) = 'local-only' THEN 0
            ELSE COALESCE(d.cloud_execution, 1) END AS cloud_execution,
       COALESCE(d.cloud_overflow, 1) AS cloud_overflow,
       COALESCE(d.updated_at, '') AS updated_at
FROM projects p
JOIN orchestrator_settings s ON s.id = 1
LEFT JOIN project_defaults d ON d.project_id = p.id;

-- Replace the old stock machine policy, retaining any mode or checks that differ from it.
UPDATE orchestrator_settings SET default_mode = 'direct-pr'
WHERE id = 1 AND default_mode = 'local-only' AND json_array_length(default_checks_json) = 0;
