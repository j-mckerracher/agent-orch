-- DPES-1313: delay rerunning a wake record whose turn the user explicitly stopped.
-- Nullable RFC 3339 UTC timestamp; NULL means eligible immediately.
ALTER TABLE wake_records ADD COLUMN defer_until TEXT;
