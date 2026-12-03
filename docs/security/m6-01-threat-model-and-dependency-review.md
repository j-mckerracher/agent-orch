# M6-01 Threat model and dependency security review

Scope: board item M6-01, dependencies and plugins, environment allowlists,
untrusted inputs, authorization, and protected delivery boundaries. This
extends the M0-04 model in [`../security.md`](../security.md); read that
first. Base: M5-05 round 3 (`efa5e8af3`). Method: code reading of every
trust boundary, `cargo audit`, `cargo deny`, `npm audit`, then fixes with
tests for the in-scope findings.

## 1. Findings

| ID | Severity | Area | Finding | Status |
|----|----------|------|---------|--------|
| F1 | High | Env allowlist | Agent and validation children inherited the full parent environment (plan section 13 requires an allowlist). Any API key, cloud credential, or `AGENT_ORCH_DATA_DIR` (which locates the IPC token) reached agent-controlled code. | Fixed: `orchestrator_git::env_policy`, section 3. |
| F2 | Medium | Authorization | `tasks.submit` accepted `AutonomyPolicy::ReadOnly` but the executor always launches a writing agent, so the policy the user chose was not the policy enforced. | Fixed: the daemon returns `Forbidden`. |
| F3 | Low/Medium | Untrusted input | `contract::validate` had no size or NUL bounds on objective, agent, ids, dependencies, or verification commands. Oversized or NUL-bearing values failed late (spawn, SQL, argv) instead of at the boundary. | Fixed: `contract::limits`. |
| F4 | Low | Untrusted input | `Repository::resolve_base_ref` passed the caller's refspec to `git rev-parse` unchecked; a leading `-` is an option. Delivery already rejected this; worktree creation and verification did not. | Fixed: rejected in `resolve_base_ref`. |
| F5 | Medium | Dependency | RUSTSEC-2026-0459: `libsqlite3-sys` 0.37.0 bundles SQLite older than 3.54 (uninitialized memory returned for a crafted db plus `-wal` pair). Patched in `libsqlite3-sys` 0.39, but `sqlx-sqlite` 0.9.0 (latest) requires `< 0.38`. | Not fixable here. Accepted and recorded in `deny.toml`; residual risk R6. |
| F6 | Info | Dependency policy | No machine-checked policy existed. | Added `deny.toml`; `publish = false` on every crate. |
| F7 | Info | Dependency | Tauri tree warnings: `proc-macro-error` (unmaintained) and `glib` 0.18.5 (unsound `VariantStrIter`). Both are transitive through the GTK/Linux backend; the shipped targets are macOS and Windows. | Accepted; not compiled on supported targets. |
| F8 | Medium (Windows) | Authorization | The Windows named-pipe client opens the pipe without `SECURITY_SQOS_PRESENT` and does not verify the server's identity before sending the token; the Windows data-directory ACL and token owner are not validated as on Unix (already noted in `windows_transport.rs`). A local process that creates the pipe before the daemon could receive the token. | Not fixed: Windows-only code that cannot be run or tested on this Mac. Residual risk R11 with a concrete follow-up. |

Reviewed and found sound (no change): IPC token and framing, daemon request
parsing, diff path validation, delivery gating, Tauri capability and CSP, and
the Claude adapter flags. Details in section 2.

## 2. Trust boundaries

Assets: the user's repositories, the IPC token, provider credentials in the
user's environment, and the integrity of the approval record.

| Boundary | Untrusted side | Control | Evidence |
|----------|----------------|---------|----------|
| IPC transport | Other local processes and users | 32-byte random token, constant-time comparison; Unix: token file 0600 in a 0700 data directory with identity checks, sockets 0600; Windows: named pipe and token file with a protected DACL for the current user SID, remote clients rejected, first-instance flag (but see F8); request frames capped at 1 MiB, response and event frames capped at 16 MiB | `orchestrator-ipc` tests (45) |
| Data directory contents | Other local users | Unix: the daemon, the CLI, the store and the desktop launcher create the data directory 0700 and `store.sqlite`, its `-wal` and `-shm` files, `.orchestrator.lock` and `daemon.log` 0600, and tighten ones that already exist (F-Q2). Windows (Priority 12 remediation): the same code creates and tightens them with a protected DACL (inheritance disabled) that grants only the current user's SID full control, because a native Windows run found the inherited profile ACL carried a `CodexSandboxUsers` Modify entry. SYSTEM and Administrators are deliberately not granted. | `orchestrator-private-fs` tests (Unix modes; Windows DACL, Windows only) |
| RPC parsing | Any authenticated client | `deny_unknown_fields` on `RpcRequest`, `Handshake`, and every params struct; capabilities negotiated at handshake; idempotency keys validated | daemon `api` tests |
| Task contract | UI and CLI input | `contract::validate`: required fields, size caps, no NUL (F3); the objective refuses control characters other than newline, carriage return and tab, and bidirectional formatting characters; `max_retries` and `max_repairs` are capped at 10 (F-Q7, F-Q9); `tasks.submit` refuses `ReadOnly` (F2) and the UI no longer offers it (F-Q6) | core and daemon tests |
| Repository paths | Task input | `task_repositories` forbids the primary checkout; diff paths reject `..`, absolute paths, leading `-`, and require canonical containment | git and daemon tests |
| Git refs | Task input | `resolve_base_ref` rejects option-like and control-character refs (F4); worktree branch names go through `sanitize_task_id`; delivery refs are limited to `refs/heads/orchestrator/review/` | git tests |
| Agent processes | Agent output and agent actions | Environment allowlist (F1); the supervisor caps each captured stdout line at 16 MiB (a JSONL record must arrive whole, and one tool result can hold a whole file) and each stderr line at 64 KiB; Claude runs `dontAsk`, restricted, strict MCP config, tools Read/Edit/Write only | supervisor and adapter tests |
| Validation commands | Contract content | Deny by default: exact argv plus digest must match a trusted entry; environment allowlist (F1) | git verification tests |
| Delivery | A completed agent attempt | Requires an approval, a passing verification run, and a digest-bound approval; only `report_only` and `local_review` exist; the approval actor is fixed server-side as `local-user` | store and daemon delivery tests |
| Desktop shell | The web view | Capability `default` allows only daemon open, send, and close; no shell, fs, or other plugins; strict CSP; the bridge forbids `handshake` and `shutdown` and caps connections at 8; the sidecar path override is debug-only | `apps/desktop/src-tauri` |
| Agent skill roots | Workers at Full, the orchestrator's sessions, and other local processes that run as the user | Only the person installs or removes, through user-only methods behind the approver secret; the review shows every file before confirm; staging refuses links and oversize folders; each change is audited | section 8 |

## 3. Environment allowlist (F1)

Implementation: `crates/orchestrator-git/src/env_policy.rs`, applied by the
supervisor (agent launches) and by `verification::run_command` (validation
commands). Both call `env_clear()` and then add only allowed names.

A child receives:

1. A baseline: `PATH`, `HOME`, `USER`, `LOGNAME`, `SHELL`, locale (`LANG`,
   `LANGUAGE`, and the exact `LC_*` names `LC_ALL`, `LC_CTYPE`, `LC_COLLATE`,
   `LC_MESSAGES`, `LC_MONETARY`, `LC_NUMERIC`, `LC_TIME`, `LC_PAPER`,
   `LC_NAME`, `LC_ADDRESS`, `LC_TELEPHONE`, `LC_MEASUREMENT`,
   `LC_IDENTIFICATION`; an arbitrary `LC_*` name is not forwarded), `TERM`,
   `TZ`, temp and `XDG_*` locations, proxy and CA
   settings (`*_PROXY`, `SSL_CERT_FILE`, `SSL_CERT_DIR`,
   `NODE_EXTRA_CA_CERTS`), and the Windows system and profile variables.
2. Provider names added by the adapter. Codex: `OPENAI_API_KEY`,
   `OPENAI_BASE_URL`, `OPENAI_ORG_ID`, `OPENAI_PROJECT`, `CODEX_HOME`. Claude:
   `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_BASE_URL`,
   `CLAUDE_CONFIG_DIR`. Pi: none. Pi users list the variables they need.
3. Validation commands also receive toolchain names (`CARGO_HOME`,
   `RUSTUP_HOME`, `RUSTUP_TOOLCHAIN`, `CARGO_TARGET_DIR`, `RUSTFLAGS`, `CI`,
   `NODE_PATH`, `NVM_DIR`, `VOLTA_HOME`, `GOPATH`, `GOROOT`, `GOCACHE`,
   `GOFLAGS`, `VIRTUAL_ENV`, `PYTHONPATH`, `JAVA_HOME`, `DOTNET_ROOT`).
4. Names the user lists in `AGENT_ORCH_ENV_PASSTHROUGH` (comma separated).
   This is the documented escape hatch for any other variable.

Rules: names that start with `AGENT_ORCH_` are never forwarded, even when
listed, because the data directory path locates the IPC token. Names match
case-sensitively on Unix and case-insensitively on Windows. A list entry must
be a bare variable name: `NAME=value` and `*` are rejected, and so is any
other invalid entry. Only names are handled. A rejected entry is reported on
stderr (`daemon.log` under the desktop host) by its position and, when the
text before any `=` is a plausible name (ASCII letters, digits and `_`, at
most 64 characters), that name, plus a fixed reason. The rest of the entry,
including any value, is never logged or recorded (F-Q1).

Passthrough is an explicit trust decision. A name listed there is forwarded
as is, including loader and git variables such as `LD_PRELOAD`,
`DYLD_INSERT_LIBRARIES`, `GIT_SSH_COMMAND` and `GIT_CONFIG_*`, which change
what the child executes. List only names whose values you trust.

Provider names that are not forwarded by default and are not checked against
a provider's documentation here: other Codex, Claude Code, Bedrock or Vertex
variables (for example a Claude OAuth token or cloud credentials) fail
closed. List the names you need in `AGENT_ORCH_ENV_PASSTHROUGH` (R8).

Limit: this narrows what a child inherits. It does not contain it (R1).

## 4. Dependency and plugin review

Tool availability (all run on the Mac with network access; raw output is in
the evidence directory):

| Tool | Available | Version | Result |
|------|-----------|---------|--------|
| `cargo audit` | Not preinstalled; installed into a private tool root for this run | 0.22.2, 1430 advisories | Workspace lockfile (187 crates): 1 vulnerability, RUSTSEC-2026-0459 (F5). Tauri lockfile (413 crates): 0 vulnerabilities, 2 warnings (F7). |
| `cargo deny` | Not preinstalled; installed into the same root | 0.20.2 | New `deny.toml`: workspace and Tauri tree both report `advisories ok, bans ok, licenses ok, sources ok`. The Tauri run prints one `advisory-not-detected` warning for the F5 ignore, which is correct because that tree has no SQLite. |
| `npm audit` | Present | npm 11.20.0 | `apps/desktop`: 0 vulnerabilities, with and without `--omit=dev`. |

Rust: all direct dependencies are pinned with `=`; `Cargo.lock` is committed
and every command here uses `--locked`. Licenses are permissive (MIT,
Apache-2.0, BSD-3-Clause, Zlib, Unicode-3.0, Unlicense, MIT-0, CC0-1.0, 0BSD,
and MPL-2.0 in the Tauri tree only); `r-efi` offers LGPL-2.1-or-later only as
an `OR` alternative next to MIT and Apache-2.0. The only `build.rs` is the
Tauri shell's `tauri-build` call, which lists the three allowed app commands.
Only the crates.io registry is allowed; there are no git dependencies.

npm: every dependency is pinned to an exact version and `package-lock.json`
is committed. Production dependencies are `react`, `react-dom`, and
`@tauri-apps/api`. Since this review, chat rendering added `react-markdown`,
`remark-gfm`, and `remark-breaks`: raw HTML in a message is shown as text,
links are not followed, and images are not fetched. One optional package has
an install script (`fsevents`, a macOS file-watch helper pulled in by vite for
development); it is not in the shipped bundle.

Plugins: the Tauri host registers the notification and window-state plugins.
Release builds that carry an updater public key (DPES-1044) also register the
updater and single-instance plugins. The updater runs natively through the
user's `gh` login and verifies a minisign signature before installing; the
webview gets only the two `desktop_update_*` commands and no shell, fs, http,
or opener permissions. Builds without a key have no updater. Agent
"plugins" are the three adapters (Codex, Claude Code, Pi). Their programs are
chosen by `AGENT_ORCH_{CODEX,CLAUDE,PI}_PROGRAM` in the daemon's own
environment, which a child never sees after F1.

Policy going forward: run `cargo deny --locked check` for the root and
`cargo deny --manifest-path apps/desktop/src-tauri/Cargo.toml --locked check`,
plus `npm audit`, before each release. M6-02 owns wiring this into CI; this
change does not edit workflows.

## 5. Residual risks

| ID | Risk | Why it remains |
|----|------|----------------|
| R1 | An agent runs as the user's OS account. It can read `daemon.token` and the data directory, call IPC (including `approvals.resolve`), and read any file the user can. Env scrubbing is a speed bump only. | Needs an OS sandbox or a separate account; out of scope for v1 (M0-04 section 5). |
| R2 | A worktree is not a sandbox. | Same as R1. |
| R3 | Codex runs with `--approve-for-me`; `ApprovalRequired` is not enforced per tool call. The executor treats it as workspace-writes with approval before delivery. The CLI hardcodes workspace-writes. | Adapter capability limit. The daemon refuses `ReadOnly` with `Forbidden` and the UI no longer offers it. |
| R4 | No OS-signed release. The Tauri bundle target is `all` and unsigned. In-app updates (DPES-1044) are trusted through a separate minisign key, not OS code signing; losing it requires a manually installed build with a new key (docs/release-ci.md, In-app updates). | Release engineering (M6-02 and M6-03). |
| R5 | Git subprocesses inherit repo-location variables (`GIT_DIR`, `GIT_WORK_TREE`, and similar) from the user's own environment. About ten spawn sites in git, cli, and daemon. | Set by the user, not an attacker; the daemon's environment is trusted. |
| R6 | RUSTSEC-2026-0459 (F5). Exposure needs a crafted database plus `-wal` pair in the per-user data directory, which means the attacker already has the user's file access. | Blocked on a `sqlx` release. Re-check on each sqlx update; remove the ignore when `libsqlite3-sys >= 0.39` resolves. |
| R7 | Proxy URLs in the baseline can embed credentials. | Deliberate: agents must work behind a proxy. |
| R8 | The Pi adapter forwards no provider key by default, and the Codex and Claude lists cover only the names in section 3. | Fails closed. List the needed names in `AGENT_ORCH_ENV_PASSTHROUGH`. |
| R9 | Windows-only code paths were checked on the Mac only by `cargo check --target x86_64-pc-windows-gnu --tests` for git, runtime, core, agents and ipc. The store and daemon cannot be cross-compiled from a Mac (`libsqlite3-sys`); the Windows branch of the store's `private.rs` was compiled alone with `rustc --target x86_64-pc-windows-gnu -D warnings`, and the remaining store changes are `#[cfg(unix)]` additions. | See section 6. |
| R10 | Fixed in M6-01 remediation: the two daemon tests held one connection across a wait for the agent, and the server closes a connection idle for 2 s, so the next call got `Frame(Io(BrokenPipe))`. The tests now reconnect after each wait. A 2.5 s injected sleep fails the old tests and passes the new ones. | None; the IPC crate is unchanged. |
| R11 | F8: Windows pipe-server identity is not verified by the client, and the Windows data-directory ACL and token owner are not validated. The data-directory DACL is now set (owner-only, protected; see the data directory row above) but the pipe-server identity check and the token-owner validation are not. | Data-directory DACL: fixed in Priority 12, pending native Windows confirmation (the code is cross-compile checked only on this Mac). Follow-up: open the pipe with `SECURITY_SQOS_PRESENT \| SECURITY_IDENTIFICATION` and compare `GetNamedPipeServerProcessId` with the daemon pid or its owner SID with the current user SID. |
| R12 | On Windows a whole command line is limited to 32,767 characters. A prompt near the 64 KiB objective cap (passed as one argument to Codex and Claude Code), or large verification arguments, made the OS refuse the launch with an opaque spawn error after validation succeeded. Unix limits are far larger. | Mitigated in Priority 12: `orchestrator-runtime` computes the exact Windows command line (UTF-16 units, `std` quoting; 8,191 for `.cmd`/`.bat`) and `ChildSupervisor` refuses an over-long one before spawning, the daemon refuses it at submit, and the CLI before it writes any record. Nothing is truncated. The prompt is still an argument (stdin is not verified for either provider), so a long objective must be shortened or moved to a file in the repository. |

## 6. Windows verification

Run natively on Windows from a clean checkout of the final commit, with
`--locked`. Expected counts are the passing counts observed on the Mac for
the same filters; Windows must match them unless noted.

| # | Command | Expected |
|---|---------|----------|
| 1 | `cargo test --locked -p orchestrator-git --lib env_policy` | 11 passed (8 before the M6-01 remediation, plus the wildcard, exact-locale and no-value-in-report tests). Includes the name-case test, which asserts case-insensitive matching on Windows. |
| 2 | `cargo test --locked -p orchestrator-git --lib validation_commands_do_not_inherit_unlisted_environment` | 1 passed. |
| 3 | `cargo test --locked -p orchestrator-git --lib resolve_base_ref_refuses_option_like_and_control_character_refs` | 1 passed. |
| 4 | `cargo test --locked -p orchestrator-runtime --test env_isolation` | 1 passed. Runs `cmd.exe /C set`; confirms `PATH`, the launcher-listed name, and the passthrough name arrive, and that an unlisted secret and `AGENT_ORCH_DATA_DIR` do not. |
| 5 | `cargo test --locked -p orchestrator-core --lib contract` | 17 passed (16 before the remediation, plus the control and bidi character test; the retry and repair caps extend existing tests). |
| 6 | `cargo test --locked -p orchestrator-daemon --bins submit_` | 2 passed. |
| 7 | `cargo test --locked -p orchestrator-git --lib` | 47 passed (44 plus the 3 new env_policy tests). |
| 8 | `cargo test --locked -p orchestrator-ipc --lib` | 45 passed (unchanged). |
| 9 | `cargo test --locked -p orchestrator-daemon --test lifecycle` | Exit 0 (custom harness that reports 0 tests; every STEP must print through the last). The agent pid-file variable was renamed to `LIFECYCLE_AGENT_PID_FILE` and is forwarded through `AGENT_ORCH_ENV_PASSTHROUGH`. |
| 10 | `cargo test --locked -p orchestrator-cli --test portable_acceptance --test cleanup_safety --test engine_reconciliation_gate --test crash_concurrency` | Exit 0. Mac: 2, 4, 22, 6 passed. These fixtures now pass their fake-agent and git-config variables through `AGENT_ORCH_ENV_PASSTHROUGH`; a Windows failure here means a variable the fixture needs is missing from that list. |
| 11 | `cargo test --locked -p orchestrator-store --lib` | 32 passed. The Mac count is 37; the five tests added by the remediation (`private::` x3, the data-lock directory test and the database-file test) are `#[cfg(unix)]`, so they do not run on Windows. |
| 12 | `cargo test --locked --workspace --no-fail-fast` | Exit 0. Mac total: 654 passed, 0 failed, 1 ignored before the remediation. After it the Mac total is higher by the new tests, of which the five store tests and the whole daemon `tests/daemon.rs` file (10 tests, one new) are Unix-only. No Windows total was ever measured, so judge this item by exit code and by items 1 to 11. |

Items 1 to 6 are the new tests. Items 7 to 12 show that existing Windows
coverage still passes with the allowlist in force. If item 4 or 10 fails,
first check that `SystemRoot`, `ComSpec`, and `PATHEXT` reach the child;
`cmd.exe` and most Windows tools do not start without them.

## 7. Evidence

Raw outputs live in `.agent-worktrees/evidence-m6-01-20261110T045853Z/`
(first pass) and `.agent-worktrees/evidence-m6-01r-20261110T060117Z/`
(remediation, including `REMEDIATION-REPORT.md`):
`cargo-audit-workspace.txt`, `cargo-audit-tauri.txt`,
`cargo-deny-workspace.txt`, `cargo-deny-tauri.txt`, `npm-audit.txt`,
`workspace-test-final.log`, `vitest.log`, `e2e.log`, `clippy-final.log`,
`windows-cross-check.log`, and `OWNER-REPORT.md`.

## 8. Agent skills

This section covers the Skills view: listing the skills on the machine, and installing or removing one. A skill is a folder with a `SKILL.md` and any scripts, references and assets it holds. The decision record is [`../design/skills-inventory.md`](../design/skills-inventory.md). It holds the observation matrix, the install roots and the IPC methods. The manual tests are in [`../manual-tests/13-skills.md`](../manual-tests/13-skills.md), and the acceptance checks are in `scripts/skills/skills-acceptance.mjs`.

### 8.1 A skill is executable instruction

A harness copies a skill's name and description into the context of every session that loads its root. It follows the body when a session loads the skill. A script in the skill folder runs only when something runs it, and then with that process's permissions: the user's account, its files and its network.

A skill is therefore code and prompt text, not data. Installing one changes what each later session is told, and it can change what a worker runs. Section 8.6 lists the sessions each root reaches.

### 8.2 Who can install and remove

Only the person installs or removes a skill. The Skills view is the only caller the design allows.

- `skills.stage`, `skills.install`, `skills.uninstall` and `skills.discard` are user-only methods. They are listed in `USER_ONLY_METHODS` (`crates/orchestrator-ipc/src/approver.rs`), and the daemon refuses each one to a session that lacks the desktop approver secret. Removing a name from that list removes the protection, so a test pins the list.
- No MCP tool, orchestrator action or CLI command reaches these methods (design, Alignment).
- `skills.list` is open to any session. Its response holds the roots, the skill entries (names, descriptions, paths, errors) and the history, and no file content (design, Data shape).

The desktop host generates the approver secret and writes it to the daemon's stdin, then closes the pipe. It is never written to disk or to the environment. This stops misuse through the IPC protocol. It does not stop a process that runs as the user and reads the daemon's memory or store (S9, and R1 in section 5).

### 8.3 What the person sees before confirming

Staging copies the source into MCAO's data folder, and the review shows that copy. Before confirm the person sees:

- the full `SKILL.md` text;
- every other staged file, with its path, size, executable flag and text;
- the resolved source: the folder path, or the git URL, subfolder and full commit SHA;
- every validation error and warning.

Staging refuses symbolic links, special files, folders with more than 500 files, and folders over 5 MiB in total. A symbolic link is refused because it can make the copy read a file outside the folder.

A file that is not valid UTF-8, or is over 64 KiB, shows no text. The review shows only its name and size (S4).

Every validation error blocks an install except `unexpected_fields`. Extra frontmatter keys do not stop a skill from loading in any of the four harnesses. On the machine the design was measured on, 199 skills have only those errors. Such a skill installs after the person confirms, with the error on screen.

A name that already exists in a target is a conflict, and the install refuses it. Replacing the copy is a separate, explicit choice. The install then records `replaced`.

### 8.4 Provenance

- A folder install copies the folder. Later edits to the source folder do not reach the installed copy. The audit row records the source path and the content digest.
- A git install resolves a ref to a full commit SHA, with the user's own `git` and sign-in, with prompts off and a timeout. The audit row records the URL, the commit and the digest. It does not record the subfolder, so it does not say which folder of the repository was installed (S10).
- Every install and uninstall writes one row to the append-only `skill_audit` table and one diagnostics line. The Skills view shows the history.
- MCAO writes no lock or manifest into a skill root. The record of who installed a skill, and from where, lives only in MCAO's data folder. Nothing in the root records it.

The design calls the digest "a content hash of the folder". The audit table stores it as 64 hexadecimal characters, which fits SHA-256, but the design does not name the algorithm or say whether the hash covers paths, modes and bytes. This section assumes it covers every staged file. That assumption needs a test before anyone relies on the digest as evidence (S6).

### 8.5 Supply chain

A pinned SHA fixes the bytes the person reviewed. It does not make the repository trustworthy. A commit that passes review installs as reviewed. The review is the only check on git content.

Refs move, so content can change later. MCAO does not update an installed skill in the background. An update resolves the ref again, produces a new stage, and shows a new review before any install. Nothing installs from a source that changed after review unless the person confirms that new stage.

A local folder changes too. The install is a copy, so a later edit to the source changes nothing that is installed. Refreshing from the same path is a new review.

Marketplace and plugin installs are out of v1 (design, Definition), because they auto-update and their state lives in folders the harness owns. The vercel `skills` CLI and skills.sh packs are out of v1 as well. They add a second lock format, or they have no pin.

Staging runs git and nothing from the skill. Install and uninstall never run a file from the skill. Git filters that the user's own git configuration defines can still run during a checkout (S7).

### 8.6 Where a skill reaches

Installs go to `~/.agents/skills` by default. The Skills view can also target `~/.claude/skills`. The reach below follows the observation matrix in the design, run on 2026-12-03 at Auto and Full.

| Install target | Claude Code | Codex | Copilot | OMP sessions |
| --- | --- | --- | --- | --- |
| `~/.agents/skills` | no, at Auto or Full | yes, at Auto and Full | yes, at Auto and Full | yes, at Auto and Full |
| `~/.claude/skills` | yes, at Full only | no | no | no |

OMP is not a task agent. Its sessions are the ones the daemon runs for the orchestrator and for chat. Those sessions list every installed skill, so a skill in `~/.agents/skills` reaches the orchestrator at both levels. The engine still validates the orchestrator's actions, and an action that needs the user's word waits for it (`docs/security.md` section 6). The skill text is still prompt text that the orchestrator reads.

Restricted and Extended were not observed. The design reads them as not observed, never as loaded or not loaded.

Each installed skill adds its name and description to every session that loads its root. OMP sends every description in every session, so the listing also costs context on each run (design, Observation).

### 8.7 Workers at Full can write skill roots

The vision says permission levels "harden what an agent does but are not a sandbox" (`STRATEGY.md`, Autonomy). A worker at Full runs as the user. It can add, change or delete any file under `~/.agents/skills` or `~/.claude/skills`, with no review, install or audit row. The next listing shows the change. Nothing marks it as unreviewed (S1).

The design has no drift check. A check that compares each installed folder with its recorded digest would detect such a change, and it is the first follow-up for this section.

The design does not establish that Auto keeps writes out of the skill roots for every harness. This section does not assume that it does.

### 8.8 Staging limits

- A staged copy lives in MCAO's data folder until the person installs or discards it. The stage carries an expiry time.
- Symbolic links, special files, more than 500 files and more than 5 MiB in total are refused.
- An install copies into a hidden temporary folder in the target root, then renames it into place. A replaced folder is moved aside first and deleted after the rename. A partly written skill never appears under its name.
- Uninstall removes one skill folder from an install-target root. It runs no file from the skill.

### 8.9 Residual risks

| ID | Risk | Why it remains | Follow-up |
| --- | --- | --- | --- |
| S1 | A worker at Full, or another process that runs as the user, changes a skill root. The change is not reviewed, audited or marked. | Full is not a sandbox (R1, R2). No drift check in v1. | Compare each installed folder with its recorded digest on each listing. |
| S2 | Skill text reaches every later session that loads its root, including the orchestrator at both levels. | A skill is prompt text by design. Review happens at install, and the engine still validates orchestrator actions. | Keep descriptions short. Review each skill as code. |
| S3 | A commit that passes review installs as reviewed, whatever its author meant. | The person's review is the only check on git content. | None in v1. |
| S4 | Files over 64 KiB or not valid UTF-8 show no text, so the reviewer sees only the name and size. | The design sends `text` as null for them. | Refuse an executable file without text, or show a hash and require an explicit acknowledgement. |
| S5 | A skill whose only errors are `unexpected_fields` installs after confirmation. | Skills with only those errors load in every harness, which is why the design allows them. | Recheck the rule when skills-ref or the spec changes. |
| S6 | The digest algorithm and what it covers are not specified. The audit table fixes its length at 64 hexadecimal characters. | The design says only "a content hash of the folder". | Specify the algorithm, test that it changes when any staged file changes, and record it in the design. |
| S7 | Git filters that the user's git configuration defines can run during a checkout. | The user's git configuration is trusted, as the daemon's environment is (R5). | Find out whether the clone can run without filters. |
| S8 | The canary check (`skills-acceptance.mjs canary`) installs a skill into the real roots while it runs. A SIGKILL cannot run its cleanup, so the canary skill can stay until someone uninstalls it. | Every other exit path uninstalls the copy and checks the roots. Without the daemon, the canary removes a copy only when it still holds the run's token. | Run the canary only where a stray canary folder is easy to spot. |
| S9 | The approver secret stops misuse through IPC. It does not stop a process that runs as the user and reads daemon memory or the store. | The same limit as R1. | Out of scope for v1 (`docs/security.md` section 5). |
| S10 | A git install's audit row does not name the subfolder, so the URL and commit do not say which folder was installed. | The audit table has no subfolder column (migration 0126). | Record the subfolder in the audit row. |

### 8.10 Open items

1. Record the subfolder of a git install in its audit row (S10).
2. Specify the digest (S6).
3. Decide how files without text are reviewed (S4).
4. Decide whether the drift check is part of v1 (S1).
5. Observe the two overrides the design leaves untested, `CLAUDE_CONFIG_DIR` and `CODEX_HOME`, and whether Claude's `--restricted` leaves the plugin folder readable (design, open questions 2 and 4).
