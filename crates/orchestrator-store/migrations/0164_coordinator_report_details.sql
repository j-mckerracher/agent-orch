-- Daemon facts can carry the task's failure reason or worker wait note. Keep these
-- separate from coordinator-authored report notes, which have different provenance.
ALTER TABLE coordinator_reports
    ADD COLUMN detail TEXT CHECK (detail IS NULL OR length(detail) <= 4096);
