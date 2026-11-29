-- Firstmate cutover step 9: scout decision inventory attestation (`report_inventories`).

CREATE TABLE report_inventories (
    task_id TEXT PRIMARY KEY REFERENCES tasks(id),
    report_digest TEXT NOT NULL CHECK (length(report_digest) = 64),
    decision_ids_json TEXT NOT NULL CHECK (json_valid(decision_ids_json)),
    question_generation INTEGER NOT NULL CHECK (question_generation >= 0),
    attested_by TEXT NOT NULL CHECK (length(attested_by) > 0),
    attested_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
