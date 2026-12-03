# Permission levels

A permission level sets how much an agent may do without asking you. In the desktop app you choose it for each chat message, in the model picker's panel.

## The four levels

| Level | OMP flags | Meaning |
| --- | --- | --- |
| Restricted | `--approval-mode always-ask --tools read,grep,find` | Read-only tools only. Prompts and shell commands fail closed. |
| Extended | `--approval-mode write` | File writes allowed; shell commands fail closed. |
| Auto | `--approval-mode write --config <data>/omp/auto-v1.yml` | Default. Allows writes and bash in the worktree; denies browser, computer, and eval. |
| Full | `--approval-mode yolo` | Unrestricted tool execution. |

## What levels do and do not guarantee

Permission levels restrict which tools OMP can run and how approvals are enforced. They do **not** OS-sandbox execution. Auto relies on tool restrictions, the worktree boundary, and the task git guard, not an OS container or sandbox.

## What Full does

Full gives OMP the same access as your account (`--approval-mode yolo`): any command and any file you can edit. MCAO adds no sandbox, no approval checks, and no review step. OMP runs inherit your `~/.omp` configuration (extensions, MCP servers, skills).

## External MCP servers

Settings > Agent Permissions lets you configure external MCP servers (see [Settings](settings.md#mcp-servers)). Active machine-scoped and project-matching servers are wired into Auto and Full chats and tasks for Claude Code, Codex, and GitHub Copilot. Restricted and Extended never receive them. OMP chat does not yet have a CLI flag for external MCP servers, so it is not wired in there.

## What is remembered and how wakes run

The desktop app saves each conversation's composer selection (agent, model, effort, and mode or permission level) in the daemon per conversation scope. Automatic wakes run at that stored selection rather than forcing Restricted, and if the selected agent is unavailable or signed out the wake is skipped with a visible notice instead of silently switching agents or levels.

Wakes act with the same standing authority as a message you type in the composer at that level, and Full and Extended turns run their autonomous actions on their own too. Actions that require your word (`cancel`, `discard`, `merge`, `remove`), the web-content guard (`WebContentRead`), the unattended task policy, the per-turn cap, repository bounds, and the load gate still apply to every turn. Reading an agent report stays recorded in the audit trail but no longer revokes authority for user turns or wakes. Choosing Full opens a confirmation first, which also states that Full runs proposed actions without asking except those needing your word.

## Older daemons

A daemon that predates permission levels runs chats as Restricted and shows a notice. Update the daemon, or choose Restricted, to clear the notice.

## Optional Copilot spend cap

Set `AGENT_ORCH_COPILOT_CREDIT_CAP=1` to pass `--max-ai-credits 30` to every Copilot run. The cap is soft, so one response can exceed it. See [Configuration](configuration.md#chat-behavior).

## Workers that own their pull request (DPES-1108)

A task that delivers by pull request, in a repository that is not local-only and not MCAO's own upstream (`motif-mcao`), with `auto_create_pull_requests` enabled, opens its own pull request when its agent can both resume at its level and enforce pre-execution merge denials: Claude and Copilot at Auto and Full. Codex and OMP keep the old lifecycle because neither enforces per-command merge denials. The worker pushes its branch, opens the pull request against the repository's resolved base branch (`gh pr create --base <target>`) and ends its turn. MCAO watches the pull request and resumes the worker with its events. A worker never merges and never force-pushes.

Which guards change:

| Guard | Owning worker | Other tasks | Chats |
| --- | --- | --- | --- |
| `git push` denial (Auto) | Lifted | Kept | Kept |
| Merge denial (`gh pr merge`, `gh api *merge*`) | Kept at Auto and Full | Unchanged | Added at Auto |
| Force-push denial (`git push` and `git * push` forms) | Kept at Auto and Full | Unchanged | Unchanged |
| `gh` CLI denial (Auto) | Denial lifted (no blanket pre-approval; ungranted `gh` calls stay checked) | Kept | Kept |
| Git credentials | `gh auth git-credential` only (`GH_CONFIG_DIR` forwarded; `SSH_AUTH_SOCK` not forwarded) | Blank helper (the task guard) | Unchanged |
| Git hooks | Off at every level | Off below Full | Unchanged |

Which agents enforce the merge and force-push denials:

| Agent | Enforcement | Gap |
| --- | --- | --- |
| Claude | Rules on each command (`--disallowedTools`, covering `git push` and `git * push` force-push forms) | A rule matches a command prefix, so `gh -R <repo> pr merge` is not matched by the merge rule |
| Copilot | Rules on each command (`--deny-tool`) | A rule matches leading words, so a `gh api` merge and a force flag placed after the remote cannot be named |
| OMP | None: its config sets approval modes only | Not eligible for pull request ownership |
| Codex | None: no per-command rule, and Full adds no sandbox | Not eligible for pull request ownership |

The owner's pushes and pull requests use whichever `gh` account is active. MCAO does not pin one, so the account that owns a pull request is the account the daemon's user is signed in to.

## Design details

The per-agent flags are in the [design record](design/agent-permission-levels.md). It is a design document, and it marks some items as open.
