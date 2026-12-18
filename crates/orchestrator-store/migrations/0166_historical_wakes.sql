-- Once a pending wake's cause is resolved, keep its notice without starting a turn.
DROP TRIGGER wake_records_state_transitions;
CREATE TRIGGER wake_records_state_transitions
BEFORE UPDATE OF state ON wake_records
WHEN NOT (
    (OLD.state = 'pending' AND NEW.state IN ('running', 'skipped', 'noticed'))
    OR (OLD.state = 'running' AND NEW.state IN ('handled', 'failed', 'pending', 'skipped'))
)
BEGIN
    SELECT RAISE(ABORT, 'illegal wake record state transition');
END;

-- Daemon reports about a wait or failure only need judgment for that transition.
-- The original report remains readable after that transition is superseded.
ALTER TABLE coordinator_reports ADD COLUMN source_transition INTEGER;
CREATE TRIGGER coordinator_reports_source_transition_fixed
BEFORE UPDATE OF source_transition ON coordinator_reports
BEGIN
    SELECT RAISE(ABORT, 'a coordinator report source transition never changes');
END;
