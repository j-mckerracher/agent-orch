-- DPES-881: whether an earlier send under this request uuid may have started a run that the record does not hold. An
-- unknown outcome sets it, and an answer that starts or replays the run clears it. While it is set, an expired id is
-- not rotated, so the task waits for the run to be settled (DPES-882 Part B).
ALTER TABLE cloud_requests ADD COLUMN outcome_unknown INTEGER NOT NULL DEFAULT 0 CHECK (outcome_unknown IN (0, 1));

-- A request with no recorded run may hold a lost answer from before this column existed, so it starts unknown.
-- New rows keep the default of 0; a send marks its own row before it goes out.
UPDATE cloud_requests SET outcome_unknown = 1 WHERE run_id IS NULL;
