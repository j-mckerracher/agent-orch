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

## Pull request owners

An implementation task that owns its pull request ([Project defaults](project-defaults.md#who-opens-the-pull-request)) runs with these guards:

- **Loosened:** `git push` and `gh` are allowed. Claude drops its `git push` deny, Copilot drops its `shell(git push)` deny, and Codex Full has no sandbox to lift. For `gh`, the CLI guard moves it from denied to allowed.
- **Kept at every level, Full included:** Claude denies `gh pr merge`, `gh api` calls with `merge` in them, and force, delete, mirror and refspec pushes. It keeps its `git remote`, `git credential` and `git config` denies. Chats are unchanged.
- **Not enforced per command:** Codex has no per-command deny, and Copilot cannot express the `gh api` merge form. Merges and force-pushes there rely on the brief and on MCAO's detection. A new head that is not a descendant of the last one MCAO saw stops resumes and asks you.
- **Git credentials:** pushes run through `gh auth git-credential`, with the terminal prompt and the hooks off.

Codex at Auto keeps the old rules: `git push` and `gh` stay denied.

## Older daemons

A daemon that predates permission levels runs chats as Restricted and shows a notice. Update the daemon, or choose Restricted, to clear the notice.

## Optional Copilot spend cap

Set `AGENT_ORCH_COPILOT_CREDIT_CAP=1` to pass `--max-ai-credits 30` to every Copilot run. The cap is soft, so one response can exceed it. See [Configuration](configuration.md#chat-behavior).

## Design details

The per-agent flags are in the [design record](design/agent-permission-levels.md). It is a design document, and it marks some items as open.
