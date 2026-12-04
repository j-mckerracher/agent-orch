-- The one-time backfill that declares, on each unarchived workstream, the repositories its linked
-- tasks already run in. From here on a workstream's grants and autonomous cards cover only its
-- declared repositories, so the backfill keeps what they covered before. The daemon runs it at
-- start, in one transaction that also writes this single marker row. A later run finds the row and
-- does nothing, so a repository the person removes is not declared again. Forward-only.

CREATE TABLE workstream_repository_backfill (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    completed_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
