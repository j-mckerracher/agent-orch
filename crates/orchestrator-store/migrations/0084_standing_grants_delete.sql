-- Soft-delete standing grants while preserving rows and standing_grant_events audit trail.

ALTER TABLE standing_grants ADD COLUMN deleted_at_ms INTEGER
    CHECK (deleted_at_ms IS NULL OR deleted_at_ms >= created_at_ms);

CREATE TRIGGER standing_grants_delete_once
BEFORE UPDATE OF deleted_at_ms ON standing_grants
WHEN OLD.deleted_at_ms IS NOT NULL OR NEW.deleted_at_ms IS NULL
BEGIN
    SELECT RAISE(ABORT, 'a standing grant is deleted once and never restored');
END;

CREATE INDEX standing_grants_visible ON standing_grants(created_at_ms DESC) WHERE deleted_at_ms IS NULL;
