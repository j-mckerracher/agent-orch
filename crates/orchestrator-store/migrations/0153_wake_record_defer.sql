-- DPES-1313: delay rerunning a wake record whose turn the user explicitly stopped.
-- Nullable RFC 3339 UTC timestamp; NULL means eligible immediately.
ALTER TABLE wake_records ADD COLUMN defer_until TEXT;
-- Count of batch claims for a wake record. Each claim takes a new generation, so a requeued
-- record never reuses the batch and turn ids of an earlier claim.
ALTER TABLE wake_records ADD COLUMN claims INTEGER NOT NULL DEFAULT 0;
