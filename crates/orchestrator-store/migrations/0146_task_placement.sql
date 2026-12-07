-- DPES-1296: a queued local task may be placed on the cloud when this machine is over its limits. `placement` is
-- written only by the placement compare-and-set and cleared only before a cloud request row exists. A task's
-- effective target is COALESCE(placement, contract execution_target), and every reader of the target uses it.
ALTER TABLE tasks ADD COLUMN placement TEXT CHECK (placement IS NULL OR placement = 'cloud');
ALTER TABLE tasks ADD COLUMN placement_base TEXT;
ALTER TABLE tasks ADD COLUMN placement_reason_json TEXT CHECK (placement_reason_json IS NULL OR json_valid(placement_reason_json));
-- Set by a refusal the cloud made before any run existed: the task stays local and is never offered overflow again.
ALTER TABLE tasks ADD COLUMN overflow_ineligible INTEGER NOT NULL DEFAULT 0 CHECK (overflow_ineligible IN (0, 1));

-- A project's overflow consent. On by default; the cloud grant (`cloud_execution`) still decides whether any of its
-- tasks can reach the cloud.
ALTER TABLE project_defaults ADD COLUMN cloud_overflow INTEGER NOT NULL DEFAULT 1 CHECK (cloud_overflow IN (0, 1));

-- Replaces the target-state index of migration 0096 with one on the effective target. Every index entry ends in the
-- rowid, so a page reads in rowid order.
DROP INDEX tasks_by_execution_target_state;
CREATE INDEX tasks_by_effective_target_state ON tasks (COALESCE(placement, json_extract(contract_json, '$.execution_target')), state);
