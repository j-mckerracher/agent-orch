-- Keep the latest proven placement's journal sequence on the task row. Audit rotation may remove
-- the placement event, but cloud replay still needs this stable identity to reject stale snapshots.
ALTER TABLE tasks ADD COLUMN placement_generation INTEGER
    CHECK (placement_generation IS NULL OR placement_generation > 0);

-- Backfill only a placement event newer than the latest revert. If rotation removed the event,
-- leave the generation unknown so replay fails closed instead of guessing from incomplete history.
UPDATE tasks
SET placement_generation = (
    SELECT e.sequence
    FROM durable_events e
    WHERE e.task_id = tasks.id
      AND e.kind IN ('placement.cloud_first', 'placement.overflowed')
      AND e.sequence > COALESCE((
          SELECT MAX(r.sequence)
          FROM durable_events r
          WHERE r.task_id = tasks.id AND r.kind = 'placement.reverted'
      ), 0)
    ORDER BY e.sequence DESC
    LIMIT 1
)
WHERE placement = 'cloud'
  AND EXISTS (
      SELECT 1
      FROM durable_events e
      WHERE e.task_id = tasks.id
        AND e.kind IN ('placement.cloud_first', 'placement.overflowed')
        AND e.sequence > COALESCE((
            SELECT MAX(r.sequence)
            FROM durable_events r
            WHERE r.task_id = tasks.id AND r.kind = 'placement.reverted'
        ), 0)
  );
