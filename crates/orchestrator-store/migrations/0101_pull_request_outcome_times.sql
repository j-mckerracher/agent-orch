-- DPES-748: when GitHub says a watched pull request merged or closed. Both are nullable: an open
-- pull request has neither, a merged one has merged_at, and a closed one unmerged has closed_at.
ALTER TABLE pull_requests ADD COLUMN merged_at TEXT;
ALTER TABLE pull_requests ADD COLUMN closed_at TEXT;
