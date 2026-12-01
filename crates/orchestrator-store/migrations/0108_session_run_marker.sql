-- DPES-1106: Run marker for each session's process tree.
--
-- session_process_identities.run_marker holds the MCAO_RUN value that the session's processes
-- carry. A stop uses it to end every process the session started, including descendants that
-- left the leader's process group. NULL for identities recorded before this migration; those
-- keep the leader-only rule. Forward-only: no down migration.

ALTER TABLE session_process_identities ADD COLUMN run_marker TEXT;
