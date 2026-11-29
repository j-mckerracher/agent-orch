-- DPES-880 S4: a pr_pending receipt may return to adopted (migration 0100).
--
-- The settle pass reads the host before an uncertain receipt is retried. When no pull request is on
-- the branch and the remote branch is absent or at the candidate, nothing reached the host as a pull
-- request. The settle pass then moves the receipt back to adopted, and the executor claims it again
-- through issue_handoff_pr, the one compare-and-set that moves adopted to pr_pending. The push is
-- idempotent for a branch already at the candidate.
--
-- This migration adds that one edge and nothing else. The trigger is rebuilt; the table is not. It is
-- forward-only: there is no down migration.
--
-- Number: 0098 is on origin/main and 0099 is on the S3 branch (PR 843). Both were re-listed before
-- this file was written.

DROP TRIGGER handoff_receipts_transitions;

-- pending -> adopted | failed; adopted -> pr_pending | failed; pr_pending -> pr_opened | failed | adopted.
-- Every state change increments version by exactly 1; a non-state update keeps version unchanged.
CREATE TRIGGER handoff_receipts_transitions
BEFORE UPDATE OF state, version ON handoff_receipts
WHEN NOT (
    (OLD.state = NEW.state AND NEW.version = OLD.version)
    OR (NEW.version = OLD.version + 1 AND (
        (OLD.state = 'pending' AND NEW.state IN ('adopted', 'failed'))
        OR (OLD.state = 'adopted' AND NEW.state IN ('pr_pending', 'failed'))
        OR (OLD.state = 'pr_pending' AND NEW.state IN ('pr_opened', 'failed', 'adopted'))
    ))
)
BEGIN
    SELECT RAISE(ABORT, 'illegal handoff receipt transition');
END;
