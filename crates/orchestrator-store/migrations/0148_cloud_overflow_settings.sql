-- DPES-1296: the daemon-wide cloud overflow switch and the wait before a held task may overflow. Set through settings.set.
ALTER TABLE orchestrator_settings ADD COLUMN cloud_overflow_enabled INTEGER NOT NULL DEFAULT 1
    CHECK (cloud_overflow_enabled IN (0, 1));
ALTER TABLE orchestrator_settings ADD COLUMN cloud_overflow_after_seconds INTEGER NOT NULL DEFAULT 120
    CHECK (cloud_overflow_after_seconds >= 30);

-- Set by a user's cancel of a running placed task. The reconciler settles the run's cancelled answer as Cancelled when set.
ALTER TABLE cloud_requests ADD COLUMN cancel_requested INTEGER NOT NULL DEFAULT 0
    CHECK (cancel_requested IN (0, 1));
