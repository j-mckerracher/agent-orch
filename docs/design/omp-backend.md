# Bundled OMP Backend Contract

This document is the shared contract for replacing the Codex, Claude Code, GitHub Copilot, and Pi adapters with one bundled **OMP** (`omp --mode rpc` / `--mode rpc-ui`) backend across the stacked PRs (PR0 through PR4 and PR-P).

## 1. Goals and Boundaries

- **Single external harness:** MCAO launches one bundled OMP binary for all orchestrator chat turns and worker tasks (`agent = "omp"`). Users pick `provider/model` selectors rather than separate agent CLIs.
- **No OS sandbox at Auto:** Permission levels restrict OMP tools and approval modes; they do not OS-sandbox execution. Docs and UI warning copy state this explicitly.
- **User configuration preserved:** OMP runs inherit the user's `~/.omp` configuration (extensions, MCP servers, skills). The daemon forces only `--model`, `--approval-mode`, `--thinking`, `--session-dir` / `--resume`, and (for Auto) `--config <data>/omp/auto-v1.yml`.
- **Self-update disabled:** The daemon disables OMP self-update on every launch so the bundled binary keeps its upstream signature.
- **Version gate:** Minimum OMP version is `19.3.0` and `ready.supportedProtocolVersions` must include `2`.

## 2. Wire Protocol (OMP RPC v2)

OMP speaks newline-delimited JSON over stdin/stdout when launched with `--mode rpc` (task workers) or `--mode rpc-ui` (interactive chat).

### 2.1 Startup and Protocol Negotiation

1. Child emits `ready` (typically ~4 s after spawn):

   ```json
   {
     "type": "ready",
     "protocolVersion": 1,
     "supportedProtocolVersions": [1, 2],
     "maxFrameBytes": 1048576
   }
   ```

2. Adapter verifies `supportedProtocolVersions` contains `2`, then sends:

   ```json
   { "id": "req-1", "type": "negotiate_protocol", "protocolVersion": 2 }
   ```

3. Responses larger than `maxFrameBytes` (such as `get_available_models`, ~1.45 MB) arrive as base64 chunks:

   ```json
   {
     "type": "rpc_chunk",
     "chunkId": "c1",
     "index": 0,
     "count": 3,
     "byteLength": 1480000,
     "data": "<base64>"
   }
   ```

   The transport reassembles chunks per `chunkId` with bounded total bytes (`MAX_REASSEMBLED_BYTES = 16 MiB`) and bounded concurrent chunk buffers (`MAX_IN_FLIGHT_CHUNKS = 8`), validates `index < count`, detects duplicate/missing indices, and parses the reassembled UTF-8 JSON frame.

### 2.2 Session State, Turn Lifecycle, and Usage

- `get_state` returns `.data.{sessionId, model, thinkingLevels, isStreaming}`. The adapter emits `AgentEvent::SessionStarted` from `sessionId` (UUIDv7).
- A turn ends on `agent_end` when `isTerminal != false`, or on `prompt_result` with `agentInvoked: false`. (`agent_settled` from Pi is not a turn terminator.)
- Per-turn token usage is read from `message_end.usage`; cumulative totals come from `get_session_stats` (`tokens.{input, output, reasoning, cacheRead, cacheWrite}`, `cost`). Model is recorded as `provider/model` and OMP's reported cost is marked `ReportedCost::Estimated`. `usage_prices::canonical_model` strips the `provider/` prefix.

### 2.3 Extension UI Dialogs (`extension_ui_request`)

`extension_ui_request` frames can arrive in both `rpc` and `rpc-ui` modes. Dialog methods (`select`, `confirm`, `input`, `editor`) must always receive an `extension_ui_response` or the child deadlocks.

- In `--mode rpc` (task workers): every dialog method is auto-cancelled (`{ "type": "extension_ui_response", "id": ..., "cancelled": true }`), failing closed.
- In `--mode rpc-ui` (interactive chat): `confirm` requests translate to `AgentEvent::ApprovalRequested` (or `AgentEvent::PlanProposed` for plan-mode confirmations) and block until the caller answers via `ApprovalDecision`, which is sent back as `extension_ui_response`. All other dialog methods (`select`, `input`, `editor`) are auto-cancelled.

### 2.4 Host Tools (App MCP Replacement)

Instead of spawning a per-turn MCP bridge (`mcp_wiring.rs`), the daemon registers its tools over RPC via `set_host_tools` and answers `host_tool_call` frames in-process with `host_tool_result`.

## 3. Rust Launch API (`crates/orchestrator-agents/src/omp/mod.rs`)

```rust
pub const OMP_AGENT: &str = "omp";
pub const MIN_OMP_VERSION: (u64, u64, u64) = (19, 3, 0);
pub const REQUIRED_PROTOCOL_VERSION: u32 = 2;

pub enum OmpSource {
    Bundled,
    Override,
    Path,
}

pub enum OmpMode {
    Rpc,
    RpcUi,
}

pub struct OmpSession {
    pub session_dir: PathBuf,
    pub resume_session_id: Option<String>,
}

pub struct OmpLaunch {
    pub program: PathBuf,
    pub source: OmpSource,
    pub model: Option<String>,
    pub thinking: Option<String>,
    pub mode: OmpMode,
    pub resolved_mode: ResolvedMode,
    pub session: Option<OmpSession>,
    pub auto_config_path: Option<PathBuf>,
    pub append_system_prompt: Option<PathBuf>,
}
```

### Binary Resolution (`resolve_omp`)

Pure helper `resolve_omp(bundled, override_path, path_lookup) -> Option<ResolvedOmp>`:

- **Release builds (`!cfg!(debug_assertions)`):** bundled binary only (next to `current_exe()`, or on macOS `../Resources/omp/omp`). No `PATH` fallback.
- **Debug builds (`cfg!(debug_assertions)`):** `AGENT_ORCH_OMP_PROGRAM` override first, then bundled binary, then `PATH` via `locate_program`.

## 4. Permission Levels and Composer Modes

| MCAO Level | OMP Flags | Notes |
|---|---|---|
| Restricted | `--approval-mode always-ask --tools read,grep,find` | Read-only tool set; headless dialogs fail closed. `ls` is left out because OMP 19.4.0 exits 2 on it. |
| Extended | `--approval-mode write` | Shell calls fail closed. |
| Auto | `--approval-mode write --config <data>/omp/auto-v1.yml` | Config sets `tools.approval: { bash: allow, browser: deny, computer: deny, eval: deny }`. Paired with git guard and worktree. Not a sandbox. |
| Full | `--approval-mode yolo` | Unrestricted tool execution. |

Composer modes (`modes.rs`) expose one `omp` table with:

- `permission` group (`restricted`, `extended`, `auto`, `full`)
- `work` group (`default`, `plan`)
- Profile format: `omp:<level>:v1` for `work=default` and `omp:<level>+plan:v1` for `work=plan`, matching `modes::resolve` so `choices_of_profile` reconstructs the work mode (retired profiles resolve to `None`).

## 5. Daemon RPC Shapes

### 5.1 `agents.capabilities`

Reports OMP binary provenance and version alongside existing capability flags:

```json
{
  "agent": "omp",
  "available": true,
  "source": "bundled",
  "version": "19.3.0"
}
```

`source` is one of `"bundled" | "override" | "path"`.

### 5.2 `agents.catalog`

`CATALOG_AGENTS = ["omp"]`. Models come from `omp models --json` (using each entry's `selector` as `ModelOption.id`, e.g. `anthropic/claude-sonnet-4-5`, and its `thinking` list as `ModelOption.efforts`), filtered to providers that RPC `get_login_providers` reports with `authenticated: true`.

```json
{
  "agent": "omp",
  "provider": null,
  "state": "available",
  "detail": "Listed by bundled OMP.",
  "models": {
    "state": "available",
    "detail": "Filtered to authenticated providers.",
    "items": [
      {
        "id": "anthropic/claude-sonnet-4-5",
        "display_name": "Claude Sonnet 4.5",
        "efforts": ["low", "medium", "high"],
        "default_effort": "medium"
      }
    ]
  },
  "efforts": {
    "state": "unsupported",
    "detail": "thinking levels are reported per model",
    "items": []
  },
  "modes": []
}
```

### 5.3 `agents.check_sign_in`

Request:

```json
{ "provider": "anthropic" }
```

When `provider` is omitted, returns all providers reported by `get_login_providers`. The daemon drops its cached OMP catalog only when the signed-in providers differ from the ones that catalog was read with, so the next `agents.catalog` reflects a sign-in or sign-out without re-reading OMP on every check.

Response:

```json
{
  "providers": [
    {
      "id": "anthropic",
      "name": "Anthropic",
      "available": true,
      "authenticated": true
    }
  ],
  "logins": [
    {
      "provider": "openai-codex",
      "state": "failed",
      "verification_url": null,
      "user_code": null,
      "detail": "The sign-in was not finished within 10 minutes."
    }
  ]
}
```

`logins` lists each sign-in this daemon started that is still `pending`, or that failed after its browser page was returned. A failed entry stays until the next `agents.login` for that provider. An older daemon omits the field.

`agents.check_copilot_sign_in` remains as a deprecated alias in PR2 (delegating to `provider: "github-copilot"`) and is removed in PR4.

### 5.4 `agents.login`

Request:

```json
{ "provider": "anthropic" }
```

Runs OMP RPC `login` for the requested provider and returns a `LoginResponse`:

- When authentication completes without a device challenge (or is already active), returns `state: "authenticated"` with `verification_url: null` and `user_code: null`.
- When OMP opens a browser page, returns within 60 s with `state: "pending"`, the https `verification_url`, and OMP's instructions in `detail`. The OMP child keeps running for up to 10 minutes until the browser callback finishes the login. The user presses Refresh, which reads `agents.check_sign_in`: the provider turns `authenticated: true`, or `logins` reports the failure. A second request while a flow is pending returns the same pending response. OMP refuses providers that need a prompt before the browser step, such as `github-copilot`, over RPC; their failure detail says so.
- On immediate failure, returns `state: "failed"` with a sanitized `detail`.

OMP stores credentials in its own `agent.db`; MCAO stores no credentials.

Response:

```json
{
  "provider": "anthropic",
  "state": "pending",
  "verification_url": "https://...",
  "user_code": "ABCD-1234",
  "detail": null
}
```

## 6. Read-Time Data Migration Table

No SQLite schema migration is required because agent columns have no `CHECK` constraints. A single read-time normalizer in `orchestrator-core` maps legacy persisted values:

| Stored Legacy Agent | Normalized Agent | Provider Prefix | Legacy Model Mapping |
|---|---|---|---|
| `codex` | `omp` | `openai-codex` | `<id>` -> `Some("openai-codex/<id>")` (idempotent if already prefixed) |
| `claude-code` | `omp` | `anthropic` | Alias (`opus`, `sonnet`, `haiku`) -> `None` + one-time re-select notice; full model id -> `Some("anthropic/<id>")` |
| `github-copilot` | `omp` | `github-copilot` | `<id>` -> `Some("github-copilot/<id>")` (idempotent if already prefixed) |
| `pi` | `omp` | `None` | `None` |
| `omp` | `omp` | unchanged | unchanged |

Applies to:

- `DispatchDefaults` (`crates/orchestrator-store/src/sqlite_settings.rs`): `default_agent` normalizes to `"omp"`. Because `providers` is keyed by agent id, merging multiple legacy entries into `"omp"` uses deterministic precedence: if an `"omp"` entry already exists, keep it; otherwise take the entry matching the original pre-normalized `default_agent` (keeping its `(model, effort)` pair together, with `model` mapped per the table above and `effort` cleared if `model` maps to `None`); if that entry is absent, fall back to the first non-empty legacy entry in canonical order (`codex`, `claude-code`, `github-copilot`, `pi`) and drop remaining legacy keys.
- `project_defaults.agent`
- Orchestrator records
- `TASK_AGENTS` (`orchestrator_action.rs`)
- `AGENT_ORCH_CONVERSATION_*` environment variables

Historical rows (`tasks.contract_json.agent`, `sessions.adapter`, `conversation_turns`) are not rewritten. Resuming a session whose `sessions.adapter` is a legacy backend returns a clear refusal from `resume_refusal`. Desktop UI `agentDisplayNames.ts` marks only the legacy `pi` id with `(retired)`; the other legacy ids show their plain names.
