# Permission levels

A permission level sets how much an agent may do without asking you. In the desktop app you choose it for each chat message, in the model picker's panel.

## The four levels

| Level | OMP flags | Meaning |
| --- | --- | --- |
| Restricted | `--approval-mode always-ask --tools read,grep,find,ls` | Read-only tools only. Prompts and shell commands fail closed. |
| Extended | `--approval-mode write` | File writes allowed; shell commands fail closed. |
| Auto | `--approval-mode write --config <data>/omp/auto-v1.yml` | Default. Allows writes and bash in the worktree; denies browser, computer, and eval. |
| Full | `--approval-mode yolo` | Unrestricted tool execution. |

## What levels do and do not guarantee

Permission levels restrict which tools OMP can run and how approvals are enforced. They do **not** OS-sandbox execution. Auto relies on tool restrictions, the worktree boundary, and the task git guard, not an OS container or sandbox.

## What Full does

Full gives OMP the same access as your account (`--approval-mode yolo`): any command and any file you can edit. MCAO adds no sandbox, no approval checks, and no review step. OMP runs inherit your `~/.omp` configuration (extensions, MCP servers, skills).

## What is remembered

Only Restricted is kept across a reload. Auto, Extended, and Full reset to Auto. Choosing Full opens a confirmation first.

## Older daemons

A daemon that predates permission levels runs chats as Restricted and shows a notice. Update the daemon, or choose Restricted, to clear the notice.

## Optional Copilot spend cap

Set `AGENT_ORCH_COPILOT_CREDIT_CAP=1` to pass `--max-ai-credits 30` to every Copilot run. The cap is soft, so one response can exceed it. See [Configuration](configuration.md#chat-behavior).

## Workers that own their pull request (DPES-1108)

A task that delivers by pull request, in a project that is not local-only, opens its own pull request when its agent can resume at its level: Claude and Copilot at Auto and Full, OMP at Auto and Full, and Codex at Full. Codex at Auto keeps the old lifecycle, because its resume cannot keep the level. The worker pushes its branch, opens the pull request and ends its turn. MCAO watches the pull request and resumes the worker with its events. A worker never merges and never force-pushes.

Which guards change:

| Guard | Owning worker | Other tasks | Chats |
| --- | --- | --- | --- |
| `git push` denial (Auto) | Lifted | Kept | Kept |
| Merge denial (`gh pr merge`, `gh api *merge*`) | Kept at Auto and Full | Unchanged | Added at Auto |
| Force-push denial | Kept at Auto and Full, where the agent enforces rules | Unchanged | Unchanged |
| `gh` CLI denial (Auto) | Lifted | Kept | Kept |
| Git credentials | `gh auth git-credential` only, through the push guard | Blank helper (the task guard) | Unchanged |
| Git hooks | Off at every level | Off below Full | Unchanged |

Which agents enforce the merge and force-push denials:

| Agent | Enforcement | Gap |
| --- | --- | --- |
| Claude | Rules on each command (`--disallowedTools`) | A rule matches a command prefix, so `gh -R <repo> pr merge` is not matched by the merge rule |
| Copilot | Rules on each command (`--deny-tool`) | A rule matches leading words, so a `gh api` merge and a force flag placed after the remote cannot be named |
| OMP | None: its config sets approval modes only | The brief and detection are the only controls |
| Codex | None: no per-command rule, and Full adds no sandbox | The brief and detection are the only controls |

The owner's pushes and pull requests use whichever `gh` account is active. MCAO does not pin one, so the account that owns a pull request is the account the daemon's user is signed in to.

## Design details

The per-agent flags are in the [design record](design/agent-permission-levels.md). It is a design document, and it marks some items as open.
