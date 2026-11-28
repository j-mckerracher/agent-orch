-- DPES-881: whether an earlier send under this request uuid may have started a run that the record does not hold. An
-- unknown outcome sets it, and an answer that starts or replays the run clears it. While it is set, an expired id is
-- not rotated, so the task waits for the run to be settled (DPES-882 Part B).
ALTER TABLE cloud_requests ADD COLUMN outcome_unknown INTEGER NOT NULL DEFAULT 0 CHECK (outcome_unknown IN (0, 1));
