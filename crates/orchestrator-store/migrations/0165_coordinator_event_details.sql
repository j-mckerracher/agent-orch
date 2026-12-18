-- Redacted details are separate from the audit journal. A snapshot belongs to exactly
-- one transition and follows that event's retention.
CREATE TABLE coordinator_event_details (
    event_sequence INTEGER PRIMARY KEY REFERENCES durable_events(sequence) ON DELETE CASCADE,
    detail TEXT NOT NULL CHECK (length(CAST(detail AS BLOB)) <= 4096)
);

CREATE TRIGGER coordinator_event_details_immutable BEFORE UPDATE ON coordinator_event_details
BEGIN
    SELECT RAISE(ABORT, 'a coordinator event detail never changes');
END;

DROP TRIGGER coordinator_reports_only_woken;
CREATE TRIGGER coordinator_reports_only_woken BEFORE UPDATE ON coordinator_reports
WHEN NOT (OLD.woken = 0 AND NEW.woken = 1)
  OR NEW.id IS NOT OLD.id OR NEW.target_kind IS NOT OLD.target_kind
  OR NEW.target_id IS NOT OLD.target_id OR NEW.project_id IS NOT OLD.project_id
  OR NEW.author IS NOT OLD.author OR NEW.verb IS NOT OLD.verb
  OR NEW.request_id IS NOT OLD.request_id OR NEW.task_id IS NOT OLD.task_id
  OR NEW.report_key IS NOT OLD.report_key OR NEW.note IS NOT OLD.note
  OR NEW.detail IS NOT OLD.detail
  OR NEW.origin_proposal_id IS NOT OLD.origin_proposal_id
  OR NEW.created_at IS NOT OLD.created_at
BEGIN
    SELECT RAISE(ABORT, 'a coordinator report only becomes woken, once');
END;
