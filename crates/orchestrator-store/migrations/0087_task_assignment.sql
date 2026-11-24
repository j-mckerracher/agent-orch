-- DPES-763: the verification decision admitted with each task. NULL only for tasks admitted
-- before decisions were recorded.
ALTER TABLE tasks ADD COLUMN assignment_json TEXT;
