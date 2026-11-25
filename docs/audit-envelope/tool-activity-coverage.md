# Tool and command activity: audit coverage

Scope: DPES-743. An adapter reports a tool call as a `ToolStarted` event and its end as a `ToolFinished` event. The task executor passes each agent event to `ToolAudit` (`crates/orchestrator-daemon/src/tool_audit.rs`) except stderr lines and the process exit. `ToolAudit` journals only those two events, as `tool.call_started` or `tool.call_finished` rows on the task's session. The executor is the only caller.

The SIEM projection maps both kinds to category `status`. A start projects with outcome `not_applicable`. A finish projects with `success` or `failure` from the adapter's success flag. A finish row without a `success` field is refused by the projection with `MissingToolSuccess`; the local journal keeps it. Tool rows always carry a session, so the session requirement that refuses approval rows does not apply.

## What is recorded

| Field | Row | Local journal | SIEM projection |
| --- | --- | --- | --- |
| `tool_id`: provider id, sanitized, whitespace removed, cut to 64 characters, not redacted so a start joins its finish | start, finish | kept | not projected |
| `tool_name`: cut to 64 characters and redacted | start | kept; the store redacts it again | not projected |
| `command_summary`: the adapter's command or argument summary, sanitized, redacted, cut to 160 characters | start | kept; the store redacts it again | not projected |
| `success`: the adapter's flag | finish | kept | `data.outcome` |
| `duration_ms`: daemon wall clock from the start event to the finish event | finish | kept when this run saw the start | not projected |

Never recorded: tool output and result text. A finish's result summary is dropped before the store; only its tool id, success flag and duration (when this run saw the start) reach it. Never recorded: file contents and diffs. Adapter summaries are a command, a file path, or a list of changed paths. Environment variables are not read into any field. A command string may still contain an inline assignment; that text stays inside `command_summary` and is redacted only where a redaction pattern matches (see Gaps).

Every row's payload passes through `durable_payload` (`audit_sanitize.rs`) before it is written. Keys outside its allowlist are dropped. An unlisted string keeps only its byte length under `<key>_bytes`, so an `output` string is stored as `output_bytes`. Only `command_summary`, `reason` and `tool_name` are run through `redact`. Ids are never redacted.

A tool id that is empty after sanitizing writes no row. A second start for a tool id already journaled in the session, or a second finish for it, writes nothing. The store checks the journal inside a `BEGIN IMMEDIATE` transaction (`sqlite_tool_calls.rs`).

## Coverage by harness

**supported**: a test asserts the adapter's event for the shape. **partial**: the adapter maps the shape, but a field is missing, no test covers the shape, or the adapter's policy blocks it. **not available**: the stream does not carry the fact. Every harness goes through the same recorder, so coverage is set by what each adapter emits.

| Harness | Tool call | Command exec | File write | Result |
| --- | --- | --- | --- | --- |
| Codex (`CodexAdapter`) | **supported**: `command_execution`, `file_change`, `mcp_tool_call` and `web_search` items are asserted in `tests/tool_events.rs`. The fixture `tests/fixtures/codex/tool_items.jsonl` is assembled from captured `command_execution` items and documented shapes for the other item types, because the local Codex CLI could not run a model turn. | **supported**: name `shell`; summary is the command. | **supported**: `file_change` maps to `apply_patch`; summary is the changed paths. The item shape is documented, not captured. | **partial**: success is false for a `failed` or `declined` status, a non-null `error`, or a non-zero `exit_code`. The numeric exit code is not recorded. |
| Claude Code (`ClaudeCodeAdapter`) | **supported** for `Read`: `tests/fixtures/claude/tool_use_read.jsonl` has a Read result with `is_error: true` ("File does not exist") and one without; asserted in `tests/tool_events.rs`. Other tool names pass through unchanged. | **partial**: `Bash` takes its `command` input as the summary. No captured Bash stream; the daemon test uses a synthetic stream. | **partial**: `Write` and `Edit` have no special case: the name passes through and `file_path` is the summary. No captured stream. | **partial**: `is_error` true means failure, otherwise success. Claude tool results carry no exit code, so it is not available and not recorded. |
| Copilot (`CopilotAdapter`) | **supported** for `view`: `tests/fixtures/copilot/tool_view.jsonl` has two view calls, one failing (`success: false`) and one succeeding; asserted in `tests/tool_events.rs`. | **partial**: whether a shell call can start depends on the permission level in `task_args` (`copilot_adapter.rs`). Restricted denies `shell`, Extended allows only named `git` commands, Full allows all. No captured shell stream exists. | **partial**: the name passes through unchanged. Restricted allows writes only under the worktree. No captured write stream exists. | **partial**: success is `data.success` on `tool.execution_complete`; a missing value counts as failure. The per-tool exit code is not available: the adapter reads `exitCode` only from the run's `result` event. |

There is a Copilot adapter in the repo (`CopilotAdapter`, constructed in `executor.rs`), and this matrix describes it. This change adds no Copilot-specific code: `ToolAudit` matches only the generic `AgentEvent` variants.

Pi (`PiRpcAdapter`) maps `tool_execution_start` and `tool_execution_end` to the same two events (`pi_rpc_adapter.rs`), so its calls take the same recorder path. No test in this change covers a Pi stream.

## Gaps (listed, not faked)

- **Numeric exit code.** `ToolFinished` carries only `success`, so no harness stores an exit code.
- **Start with no finish.** A run cancelled or killed mid-tool leaves a `tool.call_started` row with no finish. Nothing synthesizes one.
- **Finish with no start.** Journaled without `duration_ms`.
- **Duration.** The daemon's wall clock between the two events, not a provider timing.
- **Unreported work.** Only tool events an adapter emits are journaled.
- **Inline secrets.** Redaction is pattern-based. A credential in a command string, in a format no pattern matches, stays in `command_summary`. Inline environment assignments are not parsed out.
- **Journal write failure.** Logged as `orchestrator-daemon: cannot record tool audit for session {session_id}: {error}`; the run continues.
- **Display rows.** The live activity preview keeps up to 400 characters of a finished tool's result (`ToolEnd` in `activity.rs`). That preview is not an audit row.
- **History.** Runs before this change have no tool rows, and existing rows are not rewritten.

## Conversation turns

A conversation turn's tool call journals one `tool.call_finished` row in `process_audit`, written when the call finishes. It holds the tool name, the adapter's success flag and the duration, measured in this run from the start to the finish. A call whose start this run did not see journals nothing, because the row needs the tool name.

The row has no session and no task. It shares the kind name `tool.call_finished` with the task rows above, but its payload is `tool_name`, `success` and `duration_ms` only, and no projection reads `process_audit`. Its write is best effort and never fails the turn: a failed write is logged as `orchestrator-daemon: cannot record tool call outcome for turn {turn_id}: {error}`, as `ToolAudit` failures are.
