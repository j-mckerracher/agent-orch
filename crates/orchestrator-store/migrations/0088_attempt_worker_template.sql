-- DPES-764: the worker template selected for an attempt, `full` or `lightweight`. NULL for
-- attempts recorded before templates existed.
ALTER TABLE attempts ADD COLUMN worker_template TEXT;
