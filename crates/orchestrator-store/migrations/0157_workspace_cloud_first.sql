ALTER TABLE orchestrator_settings ADD COLUMN cloud_first INTEGER NOT NULL DEFAULT 0
    CHECK (cloud_first IN (0, 1));

ALTER TABLE tasks ADD COLUMN orchestrator_proposed INTEGER NOT NULL DEFAULT 0
    CHECK (orchestrator_proposed IN (0, 1));

UPDATE tasks SET orchestrator_proposed = 1
    WHERE id IN (
        SELECT result_ref FROM action_proposals
        WHERE kind IN ('task.propose', 'task.revise') AND state = 'executed'
    );
