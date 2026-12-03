-- DPES-1108: the bytes a workstream's instructions and knowledge index added to an attempt's
-- first brief, 0 when the task has no workstream text. NULL for attempts recorded before this
-- existed.
ALTER TABLE attempts ADD COLUMN workstream_context_bytes INTEGER;
