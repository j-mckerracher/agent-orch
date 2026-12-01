-- DPES-1106: Run markers of verification commands in flight.
--
-- A verification writes its marker here before any command starts, and clears it after the
-- run's processes are swept. A daemon killed mid-run leaves the row behind, so the next start
-- can end those processes before it resumes verification in the same worktree. One row per
-- task, because a task has at most one verification run at a time. Forward-only: no down
-- migration.

CREATE TABLE verification_run_markers (
    task_id TEXT PRIMARY KEY NOT NULL,
    run_marker TEXT NOT NULL
);
