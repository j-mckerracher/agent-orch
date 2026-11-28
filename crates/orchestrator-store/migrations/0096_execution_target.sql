-- DPES-882: where a task runs, and whether a project may run tasks in the cloud.
-- Deny by default: a project with no row, or a row written before this migration, gets no cloud grant.
ALTER TABLE project_defaults ADD COLUMN cloud_execution INTEGER NOT NULL DEFAULT 0 CHECK (cloud_execution IN (0, 1));

-- One row per cloud task that reaches its first attempt: the request uuid every submit replays (persisted
-- before the first attempt, so a restarted daemon replays the same request id, DPES-882 decision 002-3),
-- the durable attempt count, and the run id once the run starts.
CREATE TABLE cloud_requests (
    task_id TEXT PRIMARY KEY REFERENCES tasks(id),
    request_uuid TEXT NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    run_id TEXT
);

-- The only place a legacy task becomes an explicit local target: a missing key or a JSON null. Rows that already name a target keep it.
UPDATE tasks SET contract_json = json_set(contract_json, '$.execution_target', 'local')
WHERE json_type(contract_json, '$.execution_target') IS NULL
   OR json_type(contract_json, '$.execution_target') = 'null';

-- Serves the bounded cloud counts and the keyset pages. Every index entry ends in the rowid, so a page reads in rowid order.
CREATE INDEX tasks_by_execution_target_state ON tasks (json_extract(contract_json, '$.execution_target'), state);
