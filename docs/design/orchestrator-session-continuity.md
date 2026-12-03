# Orchestrator session continuity and record lifecycle (DPES-1220)

Status: built on `feat/DPES-1220_orchestrator-session-continuity` as of commit `79aa6d26`. Section 8 lists what is open. Live checks ran on 2026-11-25 with Claude Code 2.1.323 and GitHub Copilot 1.0.115. Disk figures come from one developer machine with 9 tasks, so they show proportions, not typical sizes.

## 1. Problem

Every orchestrator turn was a fresh agent run. The daemon rebuilt its context from the store each time: the app-state snapshot, preferences, learnings, a coordinator's charter, and recent exchanges. That caused two problems.

- **The user's words fell out of view.** The history window kept the newest 6 completed turns of any kind. Each wake turn that reported something took a slot. With one running task, a work check every 10 minutes pushed the user's last message out in about an hour. With 4 tasks the check interval is 75 seconds.
- **Understanding was rebuilt from conclusions.** A turn saw what was decided, never why, what was tried, or what the user stressed. Wake turns also had no read-only tools, so they could not look anything up.

Firstmate avoids the first problem because its orchestrator is one long session. It does not trust that session, though. Its files are authoritative, and each worker brief carries the user's own words. This design takes both halves: a long session for working memory, and a record the daemon owns as the source of truth.

It reverses the per-turn choice in the "Wake-up loop" section of `orchestrator-actions.md`, which said MCAO starts the chat CLI per turn. The first version of this plan cited line 56 of that file for that statement. The statement is at line 75.

## 2. Design

The session is working memory. The record is the source of truth. A lost session is rebuilt from the record, and nothing flows the other way.

### 2.1 The record

The daemon stores the record for each conversation scope: Global, each workstream, and each project coordinator. The user can read and edit it.

| Part | Content | Built as | Budget |
| --- | --- | --- | --- |
| Standing brief | Goals, direction, constraints, current plan | Memory entries of kind `brief`, keyed and replaced in place. Each replaced version is archived. | 2,048 bytes per conversation |
| Decision log | Each decision, its reason and its actor | `decision_log` table (migration 0086). A decision is written once. Only its task link may be dropped. | None of its own |
| Task intent | The user's words for a task the orchestrator started | `task_origins.request_text` (migration 0086), kept after the transcript is cleared | None of its own |
| Open commitments | Things promised and not yet done | Memory entries of kind `commitment`. Text `done` closes one. Removing one archives it as removed. | 1,024 bytes per conversation |
| Session handoff | Notes the outgoing session wrote before a planned stop | `session_handoffs` table (migration 0086), never updated | 8 KiB per handoff |

Each scope has its own record. Shared preferences are the one thing every orchestrator reads, and they stay in the existing preference lists.

### 2.2 The session

Each orchestrator scope has at most one live agent process. In production it is a Claude Code stream session or a GitHub Copilot ACP session, both in `orchestrator-agents`. A Codex app-server session is built and tested against fakes but is off in production (section 8, item 1).

Claude sessions run with `--no-session-persistence`. Copilot sessions write their state under the Copilot home, and the daemon removes that state by session id (section 8, item 7). Every session runs in its own working directory (section 4, item 4).

### 2.3 Which turns enter a session

`session_route_allowed` decides. A turn enters its agent's session when all of these hold:

- The agent is in `session_agents`. In production that is Claude Code and GitHub Copilot.
- Copilot and Codex turns have a model pinned.
- The turn runs at Restricted or Auto.
- It is not a Restricted turn with the read-only tools setting on, because those tools are wired per turn. Auto turns are not excluded, and they get no tools (section 8, item 3).
- The turn was not marked as having read a report before it started. A scout report relay is marked that way, so it never enters a session.
- A wake turn enters a session only when the wake pipeline routes it there.

Other turns run one-shot. The session catches up on its next turn with the exchanges it missed (`catch_up`).

Wake routes come from `wake_route(kind)` in `wake.rs`. Its match has no wildcard, so a new kind must choose a route.

| Route | Wake kinds |
| --- | --- |
| Session | `TaskFailed`, `TaskStalled`, `ProposalWaiting`, `SignInNeeded`, `WorkerNeedsDecision`, `WorkerBlocked`, `RoutedRequest`, `CoordinatorReport`. `AgentFailing` also routes here, but it is a notice and never starts a turn. |
| One-shot | `DeliveryWaiting`, `ScoutReportReady`, `CandidateReady`, `WorkCheck`, `DaemonStart` |

A wake turn (session-routed or one-shot) runs the conversation's stored composer selection and mode (`conversations.set_composer`, DPES-1108 phase 8): the agent, model, effort and permission level or mode the composer last chose for that scope. When no selection is stored it falls back to the newest user turn's level, then Restricted. A turn that reads agent text (a worker note or a candidate's evidence) still runs one-shot at Restricted with the default agent, regardless of the stored selection, because that text is read at Restricted only. When the selected agent is unavailable or signed out, the wake service skips the batch and records a visible notice (`agent_unavailable`) instead of falling back to another agent or level. The wake pipeline still applies its 60-second debounce, its limits, and the machine load gate before a wake turn starts.

Routine work checks never start a session. A heartbeat would fill the session with "nothing changed", and every turn in a long session reads the whole context again.

### 2.4 Lifecycle and rotation

A planned stop runs one handoff turn on the live process. The handoff turn has 60 seconds, and its reply is capped at 8 KiB and stored in `session_handoffs`. The next session of that scope starts with that text.

A session stops or rotates for these reasons. Each reason is stored on its handoff.

| Reason | Trigger | Handoff |
| --- | --- | --- |
| `context` | Prompt tokens reach three quarters of the agent's reported window, capped at 150,000 tokens. With no window, 150,000 tokens. With no usage reported, 300 KiB exchanged. | Yes |
| `config` | The runtime identity, the model, the effort, the permission level, the actions flag, or the denied CLI list changes. A change of level is a rotation. | Yes |
| `idle` | No turn for `session_idle_minutes` (default 30) | Yes |
| `cap` | A new session would exceed `max_live_sessions` (default 4). The session idle longest is handed off and stopped. | Yes |
| `shutdown` | The daemon shuts down | Yes |
| None | A crash, a cancel, a timeout, a cleared conversation, or a removed coordinator | No |

The rotation thresholds are code constants in `api_conversation_session.rs`. Section 8, item 10, lists them. The token cap exists because each turn re-sends the full snapshot, so a session's prompt grows every turn. Without it, three quarters of a 1,000,000-token window would let one session reach 750,000 prompt tokens before it rotated.

### 2.5 Crash rebuild

A crash, cancel or timeout leaves no handoff. The next turn starts a new process from the record: the standing brief, the decisions, the open commitments, the recent exchanges, and the app-state snapshot. The snapshot names the newest stored handoff under "Last session handoff", so the rebuilt session can see it.

A clear does not remove handoffs, so the snapshot keeps naming the newest one until retention removes it (section 8, item 4).

### 2.6 History window

`history()` reads two windows. The newest 6 user exchanges (`MAX_HISTORY_TURNS`) and the newest 3 wake exchanges (`MAX_WAKE_HISTORY_TURNS`) are each read in their own window. The total stays within 10 KiB (`MAX_HISTORY_BYTES`), and when it does not, the oldest wake exchanges go first. A stored reply is capped at 4 KiB (`MAX_HISTORY_REPLY_BYTES`).

### 2.7 Every orchestrator

Everything in this design applies to the Global orchestrator, each workstream orchestrator, and each project coordinator (`ConversationTarget`).

- Each one has its own record and its own session. One scope's brief, handoffs and session never reach another's. Direction still flows the existing way: routed requests down to a coordinator, and coordinator reports up to Global.
- A cleared conversation and a removed coordinator both end their session with no handoff. A coordinator restored later starts a new session on its next turn, from its record.
- A session started by a wake turn waits for the machine load gate, as the wake turn does. A session started by a user turn does not wait for the gate, as one-shot user turns never did.
- The live-session cap and the idle time apply across all orchestrators, and the size cap covers the whole database. The Storage section shows use per orchestrator.

## 3. Record lifecycle

### 3.1 What used disk

Measured on one machine with 9 tasks. The numbers show proportions.

| Path | Size | Note |
| --- | --- | --- |
| `worktrees/` | 3.7 GB | Six pooled slots of one repository. Five hold a 672 MB `node_modules` each, and one holds 430 MB. |
| `task-status/` | 6.4 MB | One folder per task, about 824 KB each. |
| `store.sqlite` | 4.0 MB | `conversation_entries` 1.0 MB, `session_activity` 0.55 MB. |

Before this work, finished tasks were never deleted, the store never shrank after deletes, and only the wake ledger was pruned (after 48 hours). The new growth comes from longer transcripts, the decision log, and CLI session state. The existing growth comes from worktrees and finished tasks. The lifecycle covers both.

### 3.2 Rules as built

The eleven settings below are stored as the `retention` group, in `orchestrator_settings.retention` as JSON. A `null` day count means Forever. A `null` size cap means Off. Each value is checked against its choices or range when it is saved.

| Setting | Choices | Default | What it removes or keeps |
| --- | --- | --- | --- |
| `transcript_days` | 7, 14, 30, 90, 180, 365 days, Forever | 90 days | Messages and replies older than the choice. The newest 20 user turns and the newest 20 wake turns of each conversation stay, and so does any running turn. |
| `activity_days` | 7, 14, 30, 90 days | 14 days | Agent activity (tool calls and thinking) older than the choice. A live session keeps its own. |
| `decision_log_days` | 30, 90, 180, 365 days, Forever | 180 days | Decisions older than the choice whose task and workstream are closed. |
| `session_handoffs_keep` | 1, 5, 20 | 5 | Keeps the newest handoffs of each scope. |
| `brief_versions_keep` | 1, 10, 50 | 10 | Keeps the newest archived brief versions of each scope. The current brief is never removed. |
| `finished_task_days` | 30, 90, 180, 365 days, Forever | 90 days | Counted from archive. Removes the activity, status lines, replies and status folder of a finished task. A task with unlanded work, or one named by an open commitment, is kept. |
| `idle_deps_days` | 1, 7, 30 days, Never | 7 days | Removes `node_modules`, `target` and `.venv` from an idle worktree slot, even if the slot holds unlanded work. Only folders that git ignores and that hold no tracked file go, so a tracked `target/` survives (section 3.4). |
| `idle_worktree_days` | 7, 30, 90 days, Never | 30 days | Destroys an idle slot through treehouse, when it is clean and holds no unlanded work. |
| `database_cap_mb` | 100, 250, 500, 1000 MB, Off | 250 MB | Over the cap, the oldest unprotected messages and activity go first, whatever their age. Decisions and handoffs are never removed for the cap. |
| `max_live_sessions` | 1 to 16 | 4 | Live sessions at most. At the cap, the session idle longest is handed off and stopped. |
| `session_idle_minutes` | 5 to 1440 | 30 minutes | A session with no turn for this long is handed off and stopped. The next message rebuilds it. |

The API accepts any whole number from 1 to 1,000,000 for the size cap, and the page offers the choices above. Standing briefs, commitments and preferences never expire, and each is bounded by its byte budget. A task's intent lives and dies with the task.

### 3.3 Passes

- **When.** At daemon start, and then once a day while the daemon runs. The start pass matters because the daemon exits after about a minute without a connection. **Clean up now** runs one more pass.
- **Order.** The store prunes its rows. The status folders of pruned tasks go. Then each idle worktree slot loses its dependency folders or is destroyed, one slot at a time.
- **Protected rows.** Activity of live sessions, decisions whose task or workstream is open, the newest handoffs and brief versions, tasks named by an open commitment, and running turns.
- **Size cap.** Over the cap, the oldest unprotected transcript rows go first, then the oldest unprotected activity, one chunk at a time. If the database is still over the cap after that, the Storage section says that only protected rows are left, and nothing more is removed.
- **Compaction.** A pass runs `VACUUM` when its free space reaches 4 MiB or a tenth of the file, whichever is larger. The file shrinks only after that runs.
- **Deletes.** Each chunk of up to 500 rows is its own transaction. Triggers refuse deletes of these tables outside the retention gate. The history clear keeps its own gate (migration 0087).
- **Notice.** A conversation with removed messages shows "Older messages were removed (kept for N days)." When messages are kept forever, it shows "Older messages were removed."

### 3.4 Finished tasks and worktrees

**Finished tasks.** A pruned task keeps its `tasks` row, its events, its origin, and its attempt and session rows. Its activity, status lines, replies and `task-status/` folder go, and `tasks.pruned_at` is set. A decision that named the task keeps its text and loses the link. A pruned task refuses a follow-up message, because it has no agent session left.

**Worktrees.** Both steps apply only to a slot that treehouse lists as available with no lease, and that the store lists as idle (`is_idle_in`).

1. Dependency folders. Only folders that git ignores and that hold no tracked file are removed. Unlanded work does not block this step, and neither does a changed file in the slot, because removal touches only ignored folders.
2. Destruction. This needs the slot to be clean and to hold no unlanded work. The slot is removed through `treehouse destroy`. The cleanup never runs `git worktree remove` or `prune`.

A slot whose run owner is not provably exited is left alone, as `cleanup_task` already decides (`workflow.rs`).

### 3.5 Storage section

Settings > Storage shows the database against its cap, the task status files, the worktrees, and the use of each record kind, each orchestrator, and each repository. It holds the eleven controls, a preview before any shortening, and **Clean up now**. `docs/settings.md` describes the user view.

## 4. Permission levels in sessions

These are the seven changes the code forces on the plan, as the approved plan lists them. Each names where it is built.

| # | Change | Status |
| --- | --- | --- |
| 1 | Scout reports stay one-shot Restricted. A relay is marked as a report read before it starts and runs at Restricted. A turn marked as having read a report never enters a session, and the session catches up on its next turn. | Built. Scout relays use `start_relay`. |
| 2 | Daemon start and work checks stay one-shot. Otherwise every daemon start would launch a session. | Built (`wake_route`). |
| 3 | A session's level is capped at Auto. A message at Extended or Full runs one-shot and is fed back to the session. A Restricted message with the read-only tools setting on also runs one-shot, because those tools are wired per turn. | Built. Auto turns with the tools setting are an open case (section 8, item 3). |
| 4 | One working directory per session. It lasts for the process, so writes carry over between that session's turns, as its working memory does. It goes when the process stops, rotates or is rebuilt, and a daemon start sweeps leftovers. One-shot turns keep their own per-turn directory. This replaces "writes must not carry over between turns" for sessions. | Built. The folder is `session-<uuid>` under the conversation scratch folder. |
| 5 | Dependency folders are removed only when git ignores them and they hold no tracked file. A tracked `target/` survives. | Built (`is_removable`, commit `acb5adc4`). |
| 6 | Brief and commitment writes run on their own only from a turn with the user's words. From an automatic update they become approval cards, as learnings do. | Built (`autonomy_check`, with a test). |
| 7 | A wake turn, session-routed or one-shot, runs the conversation's stored composer selection and mode (`conversations.set_composer`), falling back to the newest user turn's level, then Restricted, when none is stored. Redaction, the wake trigger and the bounds on autonomous actions stay. Restricted one-shot with the default agent stays only for a turn that reads agent text, such as a scout report relay. `docs/security.md` section 6 records the change. | Built (`wake_composer_selection`, DPES-1108 phase 8). |

## 5. Decisions

| Question | Decision | Status |
| --- | --- | --- |
| Worktrees in the Storage section | Show their size and offer cleanup | Decided by the user, 2026-11-25. Built. |
| Retention for finished tasks | Yes | Decided by the user, 2026-11-25. Built. |
| Transcript 90 days, database cap 250 MB | Yes | Decided by the user, 2026-11-25. Built. |
| Which orchestrators | All of them, including ones added later | Decided by the user, 2026-11-25. Built. |
| Dependency folders after unlanded work | Removed after 7 idle days even when the slot holds unlanded work, if the slot is unleased, the folder is git-ignored, and it holds no tracked file. Destruction after 30 idle days is skipped when the slot is dirty or holds unlanded work. | Decided by the user. Built in `acb5adc4`. |
| Permission level changes | A change hands the session off, as a rotation | Built (`SessionKey` includes the level). |
| Wake turn level | The conversation's stored composer selection, falling back to the newest user turn's level, then Restricted | Built (DPES-1108 phase 8). |
| Default values | The defaults in section 3.2 | Set in the build. Not separately confirmed by the user. |
| Copilot usage counts | Recorded as a known limit, not fixed | Agreed in review (section 8, item 2). |

## 6. Live checks

Run on 2026-11-25 with Claude Code 2.1.323 and Copilot 1.0.115.

| ID | Check | Result | Effect on the design |
| --- | --- | --- | --- |
| L1 | Claude stream-json with `--no-session-persistence`, turns on one process | Ran 2 or more turns on one process. Under MCAO's Auto chat flags, nothing was written under `~/.claude/projects`. Under `acceptEdits` an empty `memory/` folder appeared. | Sessions pass the flag. The daemon still sweeps the session's project folder on stop and at startup. |
| L2 | Claude under the Auto chat flags | Read and Bash ran with zero `control_request` approval prompts. | Deny-only approval is enough for these flags. |
| L3 | Claude `interrupt` control request | Ended a streaming turn and kept the session alive. | Interrupt works for Claude. Cancel still drops the session, because L7 showed that Copilot cannot reuse a cancelled session. |
| L4 | Claude usage | `result.usage` reports per turn `input_tokens + cache_read_input_tokens + cache_creation_input_tokens`, about 21k on turns 1 and 2. `modelUsage.*.contextWindow` gives the window. | The rotation check reads the window from Claude. |
| L5 | Copilot ACP under the Auto flags | `copilot --acp` ran Read with no `session/request_permission` prompt. | Deny-only approval is enough for these flags. |
| L6 | Copilot session state | Written under `~/.copilot/session-state/<sessionId>/` and `.session-operation-locks/<sessionId>.lock`. Both are removable by session id. | Copilot state lives outside the data directory. The daemon removes it by session id. |
| L7 | Copilot `session/cancel` | Returned `stopReason: cancelled` and kept the session. On the next turn Copilot also answered the cancelled prompt. | Cancel ends the process, and the next turn rebuilds from the record. |
| L8 | Copilot usage | `session/prompt` reports cumulative `usage` (`inputTokens`, `outputTokens`, `totalTokens`, `cachedReadTokens`, `cachedWriteTokens`) and `usage_update` notifications. | The build reads each report as one prompt. Section 8, item 2. |
| L9 | Memory | Idle resident memory about 255 MB for Claude Code and 281 MB for Copilot. About 1.1 GB for 4 live sessions. | The default cap of 4 fits. |

## 7. Migrations

| Migration | Adds |
| --- | --- |
| `0086_orchestrator_record.sql` | Memory kinds `brief` and `commitment`. The memory tables are rebuilt with the new CHECK, and the archive keeps its id counter and its triggers. `task_origins.request_text`. `decision_log`, with a trigger that fixes each row except its task link. `session_handoffs`, never updated. |
| `0087_retention.sql` | `orchestrator_settings.retention`, a JSON text column of at most 2,048 bytes, where NULL means the defaults. `tasks.pruned_at`. `retention_gate`, open only inside one retention delete. `retention_state`, for the last run and the cap notice. `worktree_slots`. `conversation_retention`, which counts removals per conversation. Triggers refuse deletes of conversation entries, decisions, handoffs, status events, task messages, session activity and archived memory outside the gate. Retention may delete archived memory only when it is a brief version. |

The numbers 0086 and 0087 follow 0085 on `main`, the latest migration when this work began.

## 8. Known limits and open items

1. **Codex is off in production.** Its session code is built and tested against fakes. `session_agents` names only Claude Code and GitHub Copilot, so Codex turns run one-shot. Pi is not a session agent.
2. **Copilot usage counts are cumulative.** L8 showed cumulative counts, but the build reads each `session/prompt` report as one prompt, and the rotation check uses the latest report as the prompt size (`copilot_prompt_usage`). Copilot reports no context window (only the Claude adapters implement `context_window`), so the 150,000-token default applies. If L8 is right, a Copilot session rotates before its context is full. This is recorded as a known limit, not fixed.
3. **Auto sessions have no read-only MCP tools.** The read-only tools setting makes Restricted turns run one-shot, because the tools are wired per turn. The MCP server is started only on the one-shot path, so an Auto turn in a session runs without them, even with the setting on. The test `read_only_tools_keep_a_restricted_turn_one_shot_and_an_auto_turn_in_its_session` pins that behavior.
4. **A clear keeps handoffs.** `session_handoffs` has no clear generation. Clearing a conversation removes its transcript and turns, but the snapshot still names the newest handoff under "Last session handoff" until retention removes it.
5. **Merge cards are not refused above Restricted.** `level_may_propose_actions` allows every level, and `merge_denial` checks the pull request, not the chat level. A merge card from any level is stored, and the user approves it. The earlier rule that only a Restricted turn's merge card can be approved is not in the code. A merge runs only from an approved card, or under a merge grant the user made.
6. **Two texts still say "clean".** The Storage hint for dependency folders says "in a worktree slot that is clean and unused", and the module comment of `retention.rs` says `git status` must be empty for any slot touch. The code now removes dependency folders from an idle slot whether or not it is clean (section 3.4). Both texts need the same wording.
7. **Copilot writes CLI state outside the data directory.** Its session state lives under the Copilot home, which the daemon removes by session id on stop, rotation and startup (L6). The first plan wanted every byte inside the data directory, and that is not met for Copilot. Claude's project folder is swept the same way (L1).
8. **A user-started session is not gated by load.** Wake turns wait for the machine load gate, and a session they start does too. A session started by a user turn does not, as one-shot user turns never did.
9. **Untrusted text stays in a session's context.** A worker note, a scout report, or an update read into a session stays in its context until rotation. Each injected turn passes through the same sanitizer and data framing as a one-shot turn (`prompt_content`, `sanitize`). Nothing isolates it further.
10. **Rotation constants.** Three quarters of the window, capped at 150,000 tokens, 150,000 tokens without a window, 300 KiB without usage, a 60-second handoff, 8 KiB of handoff text, and a handoff prompt that asks for under 2,000 characters. They sit in `api_conversation_session.rs`.
11. **Task audit rows are kept.** A pruned task keeps its `tasks` row, its events, its origin, and its attempt and session rows. Only activity, status lines, replies and the status folder are removed.
12. **Open verification.** The `--no-session-persistence` equivalents for Codex app-server and Pi are unverified. The Claude stream adapter refuses Approve, so the build denies approvals in sessions. Per-kind sizes use `dbstat` when the build has it and page counts otherwise. The cost of `VACUUM` on a large store is not measured. It is not checked whether task status folders are read after a task finishes.
13. **The live goal-retention check is not run.** Section 9 lists it. It needs signed-in CLIs and costs money.

## 9. Tests

Automated tests in the tree:

- Sessions: `a_killed_session_process_is_rebuilt_from_the_record_on_the_next_turn`, `two_orchestrators_keep_separate_sessions_briefs_and_handoffs`, `the_session_cap_evicts_the_idle_longest_session_with_a_handoff`, `a_level_change_hands_the_session_off_and_the_next_session_starts_with_the_handoff`, `a_context_threshold_hands_the_session_off_before_its_next_turn`, `an_unexpected_approval_in_a_session_is_denied_and_the_turn_completes`, `clearing_a_conversation_drops_its_session_and_the_next_turn_starts_fresh`, and `read_only_tools_keep_a_restricted_turn_one_shot_and_an_auto_turn_in_its_session`.
- Wake routes: `every_wake_kind_has_a_route`, `a_candidate_wake_runs_one_shot_and_a_failure_wake_joins_the_live_session`, `a_session_wake_runs_at_the_chats_auto_level_in_its_session`, `a_mixed_window_runs_its_first_route_and_defers_the_other`, and `each_orchestrator_keeps_its_own_constraint_through_wakes_rotation_and_a_crash`.
- Rotation and sweep: `session_rotation_uses_three_quarters_of_a_window_up_to_a_ceiling_then_default_then_bytes`, `session_sweep_removes_leftover_session_directories_and_their_cli_state`, and `session_copilot_state_removal_refuses_anything_but_a_session_id`.
- Storage and retention: `storage_preview_lists_the_store_kinds_and_the_worktree_and_status_estimates`, `storage_cleanup_runs_a_pass_and_a_second_one_removes_nothing`, `retention_pass_removes_the_status_folders_of_pruned_tasks_and_a_second_pass_does_nothing`, `retention_pass_removes_idle_dependency_folders_and_leaves_dirty_and_leased_slots_alone`, `retention_pass_destroys_an_idle_clean_slot_past_the_worktree_setting`, and the suite in `crates/orchestrator-store/tests/retention.rs`.
- Authority: `a_brief_and_a_commitment_run_on_their_own_only_from_a_user_turn` in `orchestrator_action.rs`.
- Usage: `copilot_prompt_usage_maps_the_acp_counts_per_prompt` in `usage.rs`.

Not run or not written:

- The live goal-retention check: state a constraint in a user turn, run reporting wakes, and check that a later turn follows it. Run it one-shot, mid-session, and straight after a forced rotation. It needs signed-in CLIs.
- The same check for each orchestrator kind, and the crash check on a live process.
- The Settings flows: manual tests TC-ST-23 to TC-ST-26 in `docs/manual-tests/12-settings.md`.

## 10. Build order

The order follows dependencies. Commit subjects and hashes are from this branch.

1. History window fix (section 2.6): built in `1666c4b5`.
2. The record (section 2.1), with memory kinds, decisions, handoffs and origins: built in `f1ebc3da` (schema) and `1666c4b5` (wiring).
3. Retention settings, passes and the Storage section (section 3): built in `f1ebc3da`, `d07483b5`, `9feaa21e` and `1d2aa7b0`.
4. Long-lived sessions and rotation (sections 2.2 to 2.5) for Claude Code and Copilot: built in `abb6da40` and `e18dd39a`.
5. Wake routing into sessions (section 2.3), the scout and candidate one-shot rules, and the unlanded dependency rule (section 3.4): built in `acb5adc4`.
6. Work-check escalation into a session: not verified on this branch. Work checks run one-shot, as decided.
