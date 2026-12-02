-- The model and effort a session launched with (DPES-1106). NULL is the adapter's own default, so a
-- backup session reports the selection it actually ran rather than the admitted contract's.
ALTER TABLE sessions ADD COLUMN launch_model TEXT;
ALTER TABLE sessions ADD COLUMN launch_effort TEXT;
