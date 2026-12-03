-- Journal rows the SIEM exporter could not project and set aside when the operator turned on
-- `quarantine_poison_rows`. The spool cursor moves past the row, so export continues with a
-- contiguous seq and an unbroken chain, but the receiver never sees the row. This table is the
-- record of what it never saw. It keeps a copy of the journal payload. Audit rotation refuses to
-- drop a quarantined row from `durable_events`, so the hash chain keeps covering the source row.
CREATE TABLE siem_quarantine (
    journal_sequence INTEGER PRIMARY KEY CHECK (journal_sequence >= 0),
    task_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    event_id TEXT,
    reason TEXT NOT NULL,
    payload TEXT NOT NULL,
    quarantined_at TEXT NOT NULL
);
