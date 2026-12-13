-- Keep private work approval metadata out of the task event and SIEM cursors.
CREATE TABLE cloud_work_audit (
    sequence INTEGER PRIMARY KEY,
    kind TEXT NOT NULL CHECK (kind IN ('cloud_work.export_authorized', 'cloud_work.run_admitted')),
    payload TEXT NOT NULL CHECK (json_valid(payload)),
    observed_at TEXT NOT NULL,
    prev_hash TEXT,
    record_hash TEXT NOT NULL
);

CREATE TABLE cloud_work_audit_head (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    sequence INTEGER NOT NULL,
    record_hash TEXT
);

INSERT INTO cloud_work_audit_head (id, sequence, record_hash) VALUES (1, 0, NULL);
