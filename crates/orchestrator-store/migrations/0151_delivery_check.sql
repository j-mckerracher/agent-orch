-- DPES-1292: the pushed commit a GitHub-sourced run's result names, and what the check against origin found. The check
-- stays `pending` until a read settles it, and `delivery_check_attempts` counts the reads that failed.
ALTER TABLE tasks ADD COLUMN delivery_branch TEXT CHECK (delivery_branch IS NULL OR length(delivery_branch) BETWEEN 1 AND 200);
ALTER TABLE tasks ADD COLUMN delivery_pushed_sha TEXT CHECK (delivery_pushed_sha IS NULL OR length(delivery_pushed_sha) = 40);
ALTER TABLE tasks ADD COLUMN delivery_check TEXT CHECK (delivery_check IS NULL OR delivery_check IN ('pending', 'verified', 'not_found', 'unreadable'));
ALTER TABLE tasks ADD COLUMN delivery_check_attempts INTEGER NOT NULL DEFAULT 0 CHECK (delivery_check_attempts >= 0);
CREATE INDEX tasks_pending_delivery_check ON tasks (id) WHERE delivery_check = 'pending';
