-- SIEM export spool. The journal gains the writer-owned event ID (UUIDv7, minted once per row)
-- and the append instant (RFC 3339 UTC, milliseconds). Rows journaled before this migration have
-- neither: no value is invented for them, and the spool cursor starts past them, so they are never
-- exported.
ALTER TABLE durable_events ADD COLUMN event_id TEXT;
ALTER TABLE durable_events ADD COLUMN observed_at TEXT;
CREATE UNIQUE INDEX durable_events_by_event_id ON durable_events (event_id);

-- One projected record per exported journal row, keyed by its spool-allocated seq. Acknowledged
-- records are deleted; the next seq and chain head live in siem_export_state, so deleting records
-- never resets the chain.
CREATE TABLE siem_spool (
    seq INTEGER PRIMARY KEY CHECK (seq >= 0),
    event_id TEXT NOT NULL UNIQUE,
    event_json BLOB NOT NULL
);

-- armed is set once the exporter starts; from then on audit rotation refuses to drop journal rows
-- the spool has not projected.
CREATE TABLE siem_export_state (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    projected_through INTEGER NOT NULL CHECK (projected_through >= 0),
    next_seq INTEGER NOT NULL CHECK (next_seq >= 0),
    chain_head TEXT CHECK (chain_head IS NULL OR chain_head LIKE 'sha256:%'),
    acked_seq INTEGER NOT NULL CHECK (acked_seq >= -1),
    armed INTEGER NOT NULL DEFAULT 0 CHECK (armed IN (0, 1))
);

INSERT INTO siem_export_state (id, projected_through, next_seq, chain_head, acked_seq, armed)
VALUES (1, COALESCE((SELECT MAX(sequence) FROM durable_events), 0), 0, NULL, -1, 0);
