-- The settings row predates the switch. Do not override a recorded opt-out or
-- enable publication for work submitted while the switch was off.
UPDATE orchestrator_settings SET auto_create_pull_requests = 1
WHERE id = 1 AND auto_create_pull_requests = 0
  AND NOT EXISTS (
      SELECT 1 FROM process_audit
      WHERE kind = 'settings.changed'
        AND json_extract(payload, '$.setting') = 'auto_create_pull_requests'
  )
  AND NOT EXISTS (
      SELECT 1 FROM tasks WHERE json_extract(contract_json, '$.delivery') = 'PullRequest'
  );
