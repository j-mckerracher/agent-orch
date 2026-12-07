-- DPES-1292: a queued local task that overflow wants on the cloud waits here for the owner's GitHub connection, and the
-- wait names the controller's code for it. A placement, or a revert that is not a GitHub wait, clears it.
ALTER TABLE tasks ADD COLUMN placement_wait TEXT CHECK (placement_wait IS NULL OR placement_wait IN ('github_not_connected', 'github_authorization_expired'));
