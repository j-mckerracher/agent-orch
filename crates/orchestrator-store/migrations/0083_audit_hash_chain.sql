-- DPES-738: per-record hash chain over durable_events.
--
-- Records appended after this migration carry prev_hash (the previous chained record's
-- record_hash, NULL at the chain start) and record_hash. Records at or below
-- audit_chain_anchor.anchor_sequence sit outside the chain: legacy rows written before this
-- migration, and rows removed by rotation. head_* pins the newest chained record, so a removed
-- tail is detected too.
ALTER TABLE durable_events ADD COLUMN prev_hash TEXT CHECK (
    prev_hash IS NULL OR (
        length(prev_hash) = 71 AND prev_hash GLOB 'sha256:*'
        AND substr(prev_hash, 8) NOT GLOB '*[^0-9a-f]*'
    )
);
ALTER TABLE durable_events ADD COLUMN record_hash TEXT CHECK (
    record_hash IS NULL OR (
        length(record_hash) = 71 AND record_hash GLOB 'sha256:*'
        AND substr(record_hash, 8) NOT GLOB '*[^0-9a-f]*'
    )
);

CREATE TABLE audit_chain_anchor (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    anchor_sequence INTEGER NOT NULL,
    anchor_hash TEXT,
    head_sequence INTEGER NOT NULL CHECK (head_sequence >= anchor_sequence),
    head_hash TEXT
);

INSERT INTO audit_chain_anchor (id, anchor_sequence, anchor_hash, head_sequence, head_hash)
SELECT 1, COALESCE(MAX(sequence), 0), NULL, COALESCE(MAX(sequence), 0), NULL
FROM durable_events;
