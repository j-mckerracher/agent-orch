-- DPES-1108: workstream coordinators, step E1. Workstreams are the only coordinators under the
-- global orchestrator (D4), and E0 stopped all new repository-level coordination. This migration
-- retires every repository coordinator that is still active, then freezes repository coordination
-- so that nothing, not even an older daemon binary, can create or reactivate it.
--
-- It retires in SQL and keeps all history. `coordinator.remove` and `coordinator.clear` are not
-- used, because both delete the conversation log. The existing removed-coordinator code paths
-- (supervision falls back to Global, wakes for a removed scope are dropped, begin-turn is refused)
-- then do the rest.
--
-- No table is rebuilt and no history row is deleted. Conversations, entries, turns, reports, wake
-- records, idempotency records and the legacy coordinator entries are untouched, and so is every
-- CHECK that names 'project'. Workstream and sub-workstream rows are never matched: each trigger
-- below names a project target or owner.
--
-- A task that a retired coordinator owns keeps coordinator_project_id as history and carries on
-- under Global. Forward-only: there is no down migration.

-- 1. Retire. The idle-only guard would abort the update for a coordinator with open work.
DROP TRIGGER coordinator_scopes_retire_only_idle;

INSERT INTO conversation_audit (action, scope, entries_deleted, turns_deleted)
SELECT 'remove', 'coordinator:' || project_id, 0, 0
FROM coordinator_scopes
WHERE removed = 0
ORDER BY project_id;

UPDATE coordinator_scopes
SET removed = 1, clear_generation = clear_generation + 1, changed_at = CURRENT_TIMESTAMP
WHERE removed = 0;

-- 2. No coordinator is left to wake for a routed request, so each unwoken one is marked woken,
-- the one change its guard allows. A coordinator report is left alone: the wake service writes
-- its notice for Global, not for the coordinator, so an undelivered failure, question or caveat
-- still reaches Global on the next scan.
UPDATE routed_requests SET woken = 1 WHERE woken = 0 AND target_kind = 'project';

-- 3. A proposal that is still open in a repository conversation can never be decided or run.
-- A pending one expires (its active hold is released first) and an approved one that has not run
-- fails, so the startup replay of approved proposals cannot create a task nobody owns. The failed
-- ones count as woken, as 0141 counted every earlier failure: no retry wake goes to a retired
-- coordinator's conversation. Each transition gets the audit event the store writes for it.
UPDATE decision_holds
SET state = 'released', released_at = CURRENT_TIMESTAMP
WHERE state = 'active' AND subject_kind = 'proposal'
  AND subject_id IN (SELECT id FROM action_proposals
                     WHERE scope GLOB 'conversation:project:*' AND state = 'pending');

INSERT INTO action_proposal_events (proposal_id, scope, from_state, to_state, actor, digest, error_code)
SELECT id, scope, 'pending', 'expired', 'agent', digest, NULL
FROM action_proposals
WHERE scope GLOB 'conversation:project:*' AND state = 'pending'
ORDER BY rowid;

INSERT INTO action_proposal_events (proposal_id, scope, from_state, to_state, actor, digest, error_code)
SELECT id, scope, 'approved', 'failed', 'agent', digest, 'repository_coordinator_retired'
FROM action_proposals
WHERE scope GLOB 'conversation:project:*' AND state = 'approved'
ORDER BY rowid;

UPDATE action_proposals
SET state = 'expired', updated_at = CURRENT_TIMESTAMP
WHERE scope GLOB 'conversation:project:*' AND state = 'pending';

UPDATE action_proposals
SET state = 'failed', error_code = 'repository_coordinator_retired', failure_woken = 1,
    updated_at = CURRENT_TIMESTAMP
WHERE scope GLOB 'conversation:project:*' AND state = 'approved';

-- 4. A brief and a commitment belong to the coordinator and have no reader after it retires.
-- Each is archived once as 'removed', so the person can restate it in a workstream, and then
-- leaves the live document. Learnings and preferences stay: repository knowledge reads them
-- (migrate_project_memory_to_repository_knowledge).
INSERT INTO memory_archive
    (kind, scope, key, text, written_by, created_at_ms, confirmed_at_ms, archived_at_ms,
     reason, archived_by)
SELECT kind, scope, key, text, written_by, created_at_ms, confirmed_at_ms,
       CAST(strftime('%s', 'now') AS INTEGER) * 1000, 'removed', 'orchestrator'
FROM memory_entries
WHERE scope GLOB 'project:?*' AND kind IN ('brief', 'commitment')
ORDER BY scope, kind, key;

DELETE FROM memory_entries
WHERE scope GLOB 'project:?*' AND kind IN ('brief', 'commitment');

-- 5. Freeze repository coordination. SQLite triggers have one event each, so the scope table has
-- three.
CREATE TRIGGER coordinator_scopes_frozen_insert BEFORE INSERT ON coordinator_scopes
BEGIN
    SELECT RAISE(ABORT, 'repository coordinators are retired');
END;

CREATE TRIGGER coordinator_scopes_frozen_update BEFORE UPDATE ON coordinator_scopes
BEGIN
    SELECT RAISE(ABORT, 'repository coordinators are retired');
END;

CREATE TRIGGER coordinator_scopes_frozen_delete BEFORE DELETE ON coordinator_scopes
BEGIN
    SELECT RAISE(ABORT, 'repository coordinators are retired');
END;

-- The four existing conversations stay as history. An insert of one of them again is a no-op for
-- the store (ON CONFLICT DO NOTHING), so only a conversation that does not exist yet is refused.
CREATE TRIGGER conversations_no_new_project BEFORE INSERT ON conversations
WHEN NEW.target_kind = 'project'
  AND NOT EXISTS (SELECT 1 FROM conversations WHERE id = NEW.id)
BEGIN
    SELECT RAISE(ABORT, 'repository coordinators are retired');
END;

CREATE TRIGGER routed_requests_no_project_target BEFORE INSERT ON routed_requests
WHEN NEW.target_kind = 'project'
BEGIN
    SELECT RAISE(ABORT, 'work is not routed to a repository coordinator');
END;

CREATE TRIGGER coordinator_reports_no_project_target BEFORE INSERT ON coordinator_reports
WHEN NEW.target_kind = 'project'
BEGIN
    SELECT RAISE(ABORT, 'repository coordinators no longer report');
END;

-- Writing the same owner again stays a no-op. Another owner is already refused by
-- tasks_coordinator_owner.
CREATE TRIGGER tasks_no_new_project_owner BEFORE UPDATE OF coordinator_project_id ON tasks
WHEN NEW.coordinator_project_id IS NOT NULL
  AND NEW.coordinator_project_id IS NOT OLD.coordinator_project_id
BEGIN
    SELECT RAISE(ABORT, 'a task has no repository coordinator to own it');
END;
