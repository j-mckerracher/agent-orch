# Skills inventory

Status. Spike, 2026-12-03. Branch `feat/DPES-940_skills-inventory`. Probe `scripts/skills/skills-root-probe.mjs`, run `node scripts/skills/skills-root-probe.mjs --help` for options.

## Context

MCAO launches four harnesses. Claude Code, codex and Copilot run as task workers. OMP is not a task agent (`crates/orchestrator-agents/src/permission.rs`, `TASK_AGENTS`). OMP is probed the way the daemon runs its orchestrator and chat sessions, with `--mode rpc` and the handshake in `omp/adapter.rs`.

Versions observed. Claude Code 2.1.323, codex-cli 0.171.0, GitHub Copilot CLI 1.0.116, OMP 19.4.2.

The Skills view needs three answers. It needs the folders each harness reads. It needs the copy that wins a name clash. It needs a definition of adding a skill, and the root that install writes to.

Two launch flags change what loads. Claude runs with `--restricted` at Auto, and Codex runs with `--ignore-user-config` at Auto. Both are in the daemon argv, so the observation below keeps them.

Method. The probe replays the argv and env that each adapter builds, in a scratch git repository that stands in for the worktree. It does not drive the daemon itself. It plants one canary skill in each candidate root. Each harness runs once per level. A root counts as loaded when the harness's own record lists that root's canary.

## Sources

| Source | Establishes | Location |
| --- | --- | --- |
| Agent Skills spec | name, description, optional fields | <https://agentskills.io/specification> |
| Agent Skills client guide | scan paths, collision rule | <https://agentskills.io/client-implementation/adding-skills-support.md> (lines 42-54, 83-89, 134-143) |
| skills-ref validator at 83021e2 | rules enforced | <https://raw.githubusercontent.com/agentskills/agentskills/83021e2be457a9b6679148719c1f6074f0ad975e/skills-ref/src/skills_ref/validator.py> and `parser.py` in the same folder |
| Claude Code skills docs | roots, collisions, frontmatter | <https://code.claude.com/docs/en/skills> |
| Claude Code plugin docs | installed-plugin state, marketplace sources, pinning, auto-update | <https://code.claude.com/docs/en/plugins/loading.md> (lines 225-262), <https://code.claude.com/docs/en/plugins/cli-reference.md> (line 735), <https://code.claude.com/docs/en/plugins/host-marketplace.md> |
| Claude Code env vars | `CLAUDE_CONFIG_DIR` | <https://code.claude.com/docs/en/env-vars.md> (line 457) |
| Claude Agent SDK | init message fields | <https://code.claude.com/docs/en/agent-sdk/typescript.md> (`SDKSystemMessage`, line 2140) |
| Claude CLI help | `--bare`, `--restricted`, `--disable-slash-commands`, `--safe-mode`, `--setting-sources` | `/opt/homebrew/Caskroom/claude-code/2.1.323/claude --help` |
| Codex skills docs | documented roots | <https://developers.openai.com/codex/skills> (redirects to <https://learn.chatgpt.com/docs/build-skills>) |
| Codex source at tag rust-v0.171.0 | root list, scope rank, parser, bundled install | <https://github.com/openai/codex/tree/rust-v0.171.0/codex-rs> (`ext/skills/src/host_roots.rs`, `ext/skills/src/loader/host_merge.rs`, `skills/src/parser.rs`, `skills/src/lib.rs`) |
| Codex CLI help | `--ignore-user-config`, `--add-dir`, `--approve-for-me` | `codex exec --help` |
| Copilot CLI help (vendor, 1.0.116) | roots, precedence, `COPILOT_HOME`, `COPILOT_SKILLS_DIRS` | `copilot help skills`, `copilot help environment` |
| Copilot CLI docs | roots, plugin loading order, sha pinning | <https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-command-reference>, <https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-plugin-reference>, <https://docs.github.com/en/copilot/how-tos/copilot-cli/customize-copilot/add-skills> |
| OMP source at tag v19.4.2 | user, project and provider roots, priorities, managed skills | <https://github.com/can1357/oh-my-pi> (tag v19.4.2): `packages/coding-agent/src/discovery/builtin.ts` (`loadSkills`, about line 311), `discovery/agents.ts`, `discovery/claude.ts` (lines 95-122), `discovery/helpers.ts` (lines 45-48, `scanSkillsFromDir` about line 380), `autolearn/managed-skills.ts`, `docs/skills.md`; npm `@oh-my-pi/pi-coding-agent@19.4.2` |
| OMP CLI help | `--no-skills`, `--skills`, `--no-rules` | `omp --help` |
| Daemon launch code | argv and env per harness, roots model | `crates/orchestrator-agents/src/catalog.rs` (`ClaudeCodeAdapter::args_for_task` line 1171, `args_for_session` line 1425, `conversation_level_flags` line 1457), `codex_adapter.rs` (`args_for_task` line 996), `copilot_adapter.rs` (`task_args` line 242, `base_args` line 586, `common_run_flags` line 463), `omp/args.rs` (`build_argv`), `omp/adapter.rs` (`PROVIDER_ENV` line 40, `perform_handshake` line 266), `omp/transport.rs` (`negotiate_v2_command` line 91), `workflow_agent.rs` (`locate` line 33, `resolve_for_mode` line 60, `stage` line 91), `task_session.rs` (`add_dir_args` line 81, `copilot_dir_args` line 90), `crates/orchestrator-daemon/src/executor.rs` (plugin dir line 2244, argv assembly lines 2980-3080), `crates/orchestrator-git/src/env_policy.rs` (`BASELINE` line 42), `crates/orchestrator-daemon/src/api_skills.rs` (`roots_from` line 93), `api_conversation_agent.rs` (`claude_home` line 199, `copilot_home` line 207), `docs/design/agent-permission-levels.md` |
| Installers | vercel `skills` CLI | <https://github.com/vercel-labs/skills> (`docs/agents.md`, `src/agents/definitions.ts`, `src/lock/global.ts`, `src/lock/local.ts`), <https://www.skills.sh/docs> |
| Observation | canary matrix, collisions, costs | `scripts/skills/skills-root-probe.mjs`, runs of 2026-12-03 |

Blog posts and memory are not sources for this doc.

## Per-harness roots and precedence

Each section gives the documented or source roots, then what the probe observed. Where they differ, the observation is the one this design follows.

### Claude Code 2.1.323

Documented roots.

- Enterprise, in the managed settings folder. The macOS path `/Library/Application Support/ClaudeCode/.claude/skills` is inferred from two pages and is not printed in either.
- Personal, `~/.claude/skills/<name>/SKILL.md`. `CLAUDE_CONFIG_DIR` replaces `~/.claude`. Whether user skills follow it is not stated.
- Project, `.claude/skills` in the start folder and in each parent up to the repository root. A linked worktree stops at its own root.
- Plugin, `<plugin>/skills/<name>/SKILL.md` or the manifest's `skills` list. Plugin skills are named `plugin:skill`.
- Folders passed with `--add-dir` load their `.claude/skills`. Nested folders load on first file access.
- The docs do not mention `~/.agents/skills` or `.agents/skills`.

Precedence, documented. Enterprise beats personal, and personal beats project. Plugin skills are namespaced, so they never collide.

Observed at Full. The init event lists personal and project skills, and the plugin skill. The user's installed plugins load as well (claude-mem, context-mode, codex, mattpocock-skills). `~/.agents/skills` does not load. The parent folder above the repository root does not load.

Observed at Auto, with `--restricted`. Personal and project skills do not load. The init event lists 61 names. Forty-three are pstack plugin skills, and eighteen are Claude's bundled skills, such as `simplify`, `batch` and `claude-api`. The 247 names at Full show what the user's configuration adds.

Observed precedence. A personal copy beats a project copy of the same name. The Skill tool loaded the personal body.

### Codex 0.171.0

Source roots (`ext/skills/src/host_roots.rs` at rust-v0.171.0).

- `$CODEX_HOME/skills`, default `~/.codex/skills`. Scope User. The source calls it a deprecated location that is still read.
- `$HOME/.agents/skills`. Scope User.
- `$CODEX_HOME/skills/.system`. Scope System. Bundled skills are rewritten when their marker does not match (`skills/src/lib.rs`).
- `.agents/skills` in the repository, from the project root down to the working folder. Scope Repo.
- `.codex/skills` in the project. Scope Repo.
- `<config folder>/skills` for admin. Scope Admin. The docs name `/etc/codex/skills`. Not observed.
- Plugin skill roots. Scope User. Installed plugins live under `$CODEX_HOME/plugins/cache`.

Precedence, source (`loader/host_merge.rs`). Skills sort by scope rank Repo 0, User 1, System 2, Admin 3, then by name. Duplicates are not merged, so both copies stay in the catalog. A `$name` mention resolves only when exactly one enabled skill has that name.

Observed at Auto and Full. Catalog entries resolve through the `rN` alias table the catalog prints. `$CODEX_HOME/skills` loads, and so does `$HOME/.agents/skills`. The bundled skill-creator from `.system` loads. Repo `.agents/skills` and repo `.codex/skills` load. Plugin caches load (openai-curated-remote and openai-primary-runtime). These roots do not load, and they are `~/.claude/skills`, `~/.copilot/skills`, `.claude/skills`, `.github/skills`, `~/.omp/*`, and the folders above the repository root.

Observed. `--ignore-user-config` at Auto keeps every root above. Full adds two plugin skill paths from the user's config under `openai-primary-runtime/spreadsheets`, so the catalog holds 223 paths at Auto and 225 at Full.

Observed. Both copies of a shared name are listed.

### Copilot CLI 1.0.116

Vendor help roots (`copilot help skills`).

- Project, `.github/skills`, `.agents/skills` and `.claude/skills` in the working folder and in each parent up to the repository root.
- Personal, `~/.copilot/skills` (or `$COPILOT_HOME/skills` when set), and `~/.agents/skills` unless `COPILOT_HOME` points elsewhere.
- Plugins, the skills of installed plugins.
- Added, from `copilot skill add <dir>`, the `skillDirectories` setting, `COPILOT_SKILLS_DIRS`, or `--add-dir`.

Precedence, help. The first skill found wins. Within the project, every `.github/skills` is searched before `.agents/skills`, and both before `.claude/skills`. The nearest folder wins only among folders of the same kind.

Observed at Auto and Full, from the system message. Personal `~/.copilot/skills` loads, and so does personal `~/.agents/skills`. Project `.github/skills`, `.agents/skills` and `.claude/skills` load. The `--plugin-dir` plugin loads. These roots do not load, and they are `~/.claude/skills`, `~/.agent/skills`, `.codex/skills`, `.omp/skills`, and the folders above the repository root.

Observed precedence. The project `.github` copy beats the personal copy of the same name, and only the project copy is listed.

Observed, not loaded. The installed plugins under `~/.copilot/installed-plugins` did not appear in the skill index. The cause is not established.

### OMP 19.4.2, session path

Source roots (v19.4.2).

- Native user root, `<agentDir>/skills`. `agentDir` is `~/.omp/agent` unless `PI_CODING_AGENT_DIR` is set. `~/.omp/skills` is not scanned.
- Managed skills, `~/.omp/agent/managed-skills`. Always discovered, and always lose to an authored skill.
- Native project root, `.omp/skills`, walking up to the repository root.
- The `agents` provider reads `~/.agents/skills` and `~/.agent/skills` at user scope, and `.agents/skills` and `.agent/skills` walking up at project scope.
- The `claude` provider reads project `.claude/skills` walking up. `~/.claude/skills` is never read.
- The `codex` provider reads project `.codex/skills` in the working folder.
- Plugins live under `~/.omp/plugins`.

Precedence, source. Provider priorities are native 100, skillshare 95, omp-plugins 90, claude 80, agent-plugins 75, the 70 group (claude-plugins, agents, codex), opencode 55, and managed 5. Within native, project scans come before user scans. The winner keeps the bare name, and the loser is re-admitted as `<namespace>/<name>`. Identical copies collapse.

Observed. The structured skill list has 334 entries at both levels. `~/.omp/agent/skills` loads, and so do the managed skills, `~/.agents/skills` and `~/.agent/skills`. The project `.omp/skills`, `.agents/skills`, `.agent/skills`, `.codex/skills` and `.claude/skills` load. These roots do not load, and they are `~/.omp/skills` (present on this machine with 38 skills, never scanned), `.github/skills`, `~/.claude/skills`, `~/.codex/skills`, `~/.copilot/skills`, and the parent folders.

Observed precedence. The project copy keeps the bare name, and the user copy is listed as `agent/mcao-canary-coll-omp`.

## Observation matrix

Run of 2026-12-03 with `node scripts/skills/skills-root-probe.mjs`. Each cell says whether the harness's own record lists that root's canary. Copilot ran with `--model auto`, see Disagreements.

| root | claude auto | claude full | codex auto | codex full | copilot auto | copilot full | omp auto | omp full |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| user `~/.claude/skills` | no | yes | no | no | no | no | no | no |
| user `~/.agents/skills` | no | no | yes | yes | yes | yes | yes | yes |
| user `~/.codex/skills` | no | no | yes | yes | no | no | no | no |
| user `~/.copilot/skills` | no | no | no | no | yes | yes | no | no |
| user `~/.omp/agent/skills` | no | no | no | no | no | no | yes | yes |
| user `~/.omp/agent/managed-skills` | no | no | no | no | no | no | yes | yes |
| user `~/.omp/skills` | no | no | no | no | no | no | no | no |
| user `~/.agent/skills` | no | no | no | no | no | no | yes | yes |
| project `.claude/skills` | no | yes | no | no | yes | yes | yes | yes |
| project `.agents/skills` | no | no | yes | yes | yes | yes | yes | yes |
| project `.github/skills` | no | no | no | no | yes | yes | no | no |
| project `.codex/skills` | no | no | yes | yes | no | no | yes | yes |
| project `.omp/skills` | no | no | no | no | no | no | yes | yes |
| project `.agent/skills` | no | no | no | no | no | no | yes | yes |
| parent of repo, `.claude/skills` | no | no | no | no | no | no | no | no |
| parent of repo, `.agents/skills` | no | no | no | no | no | no | no | no |
| parent of repo, `.github/skills` | no | no | no | no | no | no | no | no |
| parent of repo, `.omp/skills` | no | no | no | no | no | no | no | no |
| plugin (`--plugin-dir`) | yes | yes | n-a | n-a | yes | yes | n-a | n-a |

n-a means the daemon passes no plugin folder to that harness. Codex has no plugin-folder flag. The OMP argv built by `omp/args.rs` has none. Claude and Copilot receive `--plugin-dir` for the pstack workflow agent (`catalog.rs` line 1290, `copilot_adapter.rs` line 301).

Signals used. Claude uses the init event's `skills` array. Codex uses catalog entries, with the path decided after alias expansion. Copilot uses the system message's name index. OMP uses the canary token, which sits in each skill's description.

Collisions. Each row is one shared name in two roots.

| harness | name | copies | what the record shows |
| --- | --- | --- | --- |
| claude (full) | `mcao-canary-coll-claude` | `~/.claude/skills`, `.claude/skills` | personal copy, read through the Skill tool |
| claude (auto) | same | same | neither copy loads at Auto |
| codex (auto, full) | `mcao-canary-coll-codex` | `~/.codex/skills`, repo `.agents/skills` | both listed |
| copilot (auto, full) | `mcao-canary-coll-copilot` | `~/.copilot/skills`, `.github/skills` | project copy only |
| omp (auto, full) | `mcao-canary-coll-omp` | `~/.omp/agent/skills`, `.omp/skills` | project keeps the bare name, user copy listed as `agent/`-prefixed |

Claude's init event lists a shared name once, so the copy comes from a Skill tool call in the collision run. A control run showed that the model cannot read descriptions in print mode, so asking for descriptions is not a valid probe.

Cost per launch, from the usage events of the same runs.

| harness | level | cost and tokens | listed skills |
| --- | --- | --- | --- |
| Claude | auto | $0.004 with 3.5K cache read and 0.6K cache write on a warm cache. $0.021 with 4.2K cache write in an earlier cold run | 61 names |
| Claude | full | $0.049 with 18.8K cache write and 20.7K cache read | 247 names |
| Codex | auto | 29.9K input tokens | 223 paths |
| Codex | full | 32.0K input tokens, 9.1K of them cached | 225 paths |
| Copilot | auto, full | 1 premium request per run | 150 names in the index |
| OMP | auto, full | about 58K tokens per session, 47K of them cache write, about $0.19 | 334 entries with descriptions |

The skill listing is the main cost driver. OMP sends every skill's description in every session, which is the largest figure measured here.

## Disagreements

Each item says what was documented or read, what was observed, and which one this design follows.

1. Claude `--restricted`. The help says it ignores user, project and local settings files. The observation shows that personal and project skills also drop at Auto, so this design follows the observation. The design doc (`docs/design/agent-permission-levels.md`, line 96) says the plugin folder is unreadable under `--restricted`. The plugin skill is listed at Auto. The executor also passes `--add-dir` for the status folder that holds the plugin copy (`executor.rs` lines 2244 and 3026), which makes that folder a working directory. The design claim needs a check with a Read call from an Auto worker.
2. Codex project `.codex/skills`. The source ties project config to trust. The observation shows it loads in the scratch repository, which the Codex stderr reports as untrusted. This design follows the observation.
3. Codex name rules. The docs require `name` and `description`. The source makes `name` optional, falling back to the folder name, and sets no character set. The spec requires lowercase letters, digits and hyphens. Loading follows the source. Corpus validation follows the spec through skills-ref.
4. Copilot parent folders. The web docs say parent `.github/skills` folders are read. The 1.0.116 help says the walk stops at the repository root. The observation shows the parent canary does not load, so this design follows the help.
5. Copilot default model. The daemon passes no `--model` unless the user chose one. On this account the default model in `~/.copilot/config.json`, `claude-opus-4.8`, was refused in `-p` mode with `Model "claude-opus-4.8" is not available`. A Copilot task with no chosen model therefore fails on this account. The probe passes `--model auto`.
6. OMP `~/.omp/skills`. The folder exists on this machine with 38 skills. OMP does not scan it, and neither does `api_skills.rs`. Observation and source agree.
7. OMP `PI_CODING_AGENT_DIR`. `api_skills.rs` reads it from the daemon's own environment. The OMP child never receives it, because `PI_` names are not in the allow list. `OMP_HOME` and `OMP_CONFIG_DIR` are forwarded instead. Under MCAO, OMP reads `~/.omp/agent` unless one of those two moves it. Not tested.
8. The daemon's roots model in `api_skills.rs` (`roots_from`, lines 93-172). It agrees on the user roots of Claude, `~/.agents`, OMP and Copilot. It omits `~/.agent/skills`, which OMP reads, and project `.codex/skills`, which Codex and OMP read. It orders personal roots before project roots (`api_skills.rs` lines 3-5). Copilot and OMP list project copies first, and Codex sorts Repo before User. It models Claude and OMP plugins, and it does not model the Codex plugin caches that Codex loads.
9. Claude built-in plugins (`cc-plugin-*@builtin`) load at Auto. They come from the CLI, not from a disk root, and the daemon does not model them.
10. Copilot installed plugins under `~/.copilot/installed-plugins` did not load in these runs. See the Copilot section.

## Skill rules

### Spec

- A folder with `SKILL.md`. `scripts/`, `references/` and `assets/` are optional.
- The `name` field is required. It has 1 to 64 characters, all lowercase letters, digits or hyphens. It has no leading or trailing hyphen and no doubled hyphen, and it must equal the folder name.
- The `description` field is required. It has 1 to 1024 characters.
- Optional fields are `license`, `compatibility` (1 to 500 characters), `metadata` (a string map) and `allowed-tools` (space-separated, experimental).

### skills-ref at 83021e2

Frontmatter (`parser.py`). The file must start with `---` and close with a second `---`. YAML is read with strictyaml, which rejects flow lists such as `tags: [a, b]`. `SKILL.md` is preferred, and `skill.md` is accepted.

Allowed keys (`validator.py`). `name`, `description`, `license`, `allowed-tools`, `metadata` and `compatibility`. Any other key fails with `Unexpected fields in frontmatter`.

The name (`validator.py`). It is NFKC-normalised, at most 64 characters, lowercase, free of leading or trailing hyphens and of `--`, and every character must pass `isalnum()` or be `-`. It must equal the folder name. `isalnum()` accepts non-ASCII letters, which is wider than the spec's `a-z`.

The description is a non-empty string of at most 1024 characters. The compatibility field is a string of at most 500 characters.

Command.

```sh
uvx --from 'git+https://github.com/agentskills/agentskills@83021e2be457a9b6679148719c1f6074f0ad975e#subdirectory=skills-ref' skills-ref validate <dir>
```

Output. `Valid skill: <path>` with exit 0. `Validation failed for <path>` followed by one indented `- <error>` line per error with exit 1. A path that does not exist exits 2, as a Click usage error.

Currency. The field list and length limits match the spec. The repository's default branch was at 83021e2 when the spike ran. PyPI also publishes `skills-ref` (0.1.1), under a different owner that documents an `agentskills` command, so this doc uses the repository.

### Corpus verdicts

Each real folder under the roots was validated once, in one process, with the pinned commit. Nine probe canary folders were excluded. Hidden folders are not validated. They are 4 in `~/.claude/skills`, 3 in `~/.agents/skills`, 3 in `~/.copilot/skills` and 1 in `~/.codex/skills`. `~/.claude/skills/.archived` holds its own `SKILL.md` and fails on its name.

| root | folders | valid | invalid |
| --- | --- | --- | --- |
| `~/.claude/skills` | 259 | 73 | 186 |
| `~/.agents/skills` | 264 | 72 | 192 |
| `~/.copilot/skills` | 133 | 22 | 111 |
| `~/.omp/agent/managed-skills` | 54 | 50 | 4 |
| `~/.codex/skills` | 43 | 23 | 20 |
| `~/.codex/skills/.system` | 6 | 6 | 0 |
| `~/.omp/skills` | 38 | 17 | 21 |
| total | 797 | 263 | 534 |

Failure classes, each folder counted once per class.

- 295 folders have no `SKILL.md` at the folder top. Most are reference or container folders, such as `alloydb-basics`, which holds only `references/`.
- 200 folders use keys outside the allowed six. The seen keys are `sources` (165), `report_count` (139), `version` (21), `disable-model-invocation` (6), `user-invocable` (6), `triggers` (4), `x-omp-provenance` (4), `author` (2) and `argument-hint` (2).
- 14 folders have a name that differs from the folder name.
- 6 folders have no `name`.
- 19 folders have invalid YAML, mostly flow lists.
- 1 folder does not start with `---`.

199 folders fail only on extra keys. Extra keys do not stop loading. `cloud-iam-deep` fails only on keys and loads in all four harnesses.

## Add a skill

### How real installers work

1. Claude plugin marketplaces. `claude plugin marketplace add` takes an `owner/repo`, a git URL, a path or a `marketplace.json` URL. Then `claude plugin install name@marketplace` installs a plugin. State lives in `~/.claude/plugins/installed_plugins.json` (version 2), `known_marketplaces.json`, `marketplaces/<name>/` and `cache/<marketplace>/<plugin>/<version>/`. Pins come from `ref` or `sha` on a marketplace entry, or from `#ref` at add time. Official marketplaces auto-update by default. `DISABLE_AUTOUPDATER` or `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC` turns that off.
2. vercel `skills` CLI. Sources include `owner/repo[@ref]`, git URLs (SSH too), GitHub, GitLab and Azure URLs, local paths, direct `SKILL.md` or archive URLs, skills.sh pack URLs, and well-known indexes. By default each agent folder is a symlink to one canonical copy in `~/.agents/skills`. This machine shows the same pattern, since `~/.claude/skills/<name>` links to `../../.agents/skills/<name>`. Agent folders are claude-code `~/.claude/skills`, codex `~/.agents/skills`, github-copilot `~/.copilot/skills`, universal `~/.config/agents/skills`, and pi `~/.agents/skills`. There is no OMP id. Locks are `~/.agents/.skill-lock.json` (version 3, recording `source`, `sourceType`, `sourceUrl`, `ref`, `commit`, `skillPath` and `skillFolderHash`) and the project `skills-lock.json` (version 2, recording `commit` and `computedHash`). `install` fetches the locked commit.
3. Codex plugins. `codex plugin marketplace add`, `list`, `upgrade` and `remove`. The cache lives under `~/.codex/plugins/cache/<marketplace>/<plugin>/<version>`.
4. Copilot plugins and skills. `copilot plugin install` takes `plugin@marketplace`, `OWNER/REPO[:PATH]`, a git URL or a local path. `copilot plugin marketplace add` registers a marketplace, and `copilot skill add <dir>` adds one bare skill. Installs go to `~/.copilot/installed-plugins/<marketplace>/<plugin>`. Pins are a 40-character `sha` on github and url sources.
5. OMP. `omp plugin install`, `upgrade` and the marketplace commands, and `omp skill install` (registry at skills.omp.sh). Marketplaces are listed in `~/.omp/marketplaces.json`, and plugins live in `~/.omp/plugins`.

### Definition (proposal)

Adding a skill copies one folder that holds a valid `SKILL.md` into one root that a harness reads. It also writes one provenance record in MCAO's own data folder. The record holds the source, the subfolder, the resolved full commit SHA, and a content hash of the folder. MCAO never writes into a harness's installed-plugin state.

Source types for v1.

- A local folder, by absolute path. It is copied, not linked, so the root holds a snapshot. The folder is checked against the skills-ref rules first.
- A git URL, with an optional subfolder and an optional ref. The ref resolves to a full commit SHA through the user's own git or `gh` sign-in, and that SHA is fetched and recorded. Updates happen only on user action.

Not in v1. Marketplace and plugin installs, because they are harness-owned state with their own auto-update. The vercel `skills` CLI, because it adds a Node dependency and a second lock format. skills.sh packs and well-known indexes, because no standard exists (see Registry finding). Archives and bare `SKILL.md` URLs, because they have no commit pin.

### Target roots

The matrix decides the roots.

- `~/.agents/skills`. Codex, Copilot and OMP read it at both levels. Claude does not read it at any level. One root reaches three of the four harnesses at both levels.
- `~/.claude/skills`. Claude reads it at Full only, because Auto drops personal skills under `--restricted`. It adds one harness at one level. Add it only if Claude Full needs the skill. Link `~/.claude/skills/<name>` to `~/.agents/skills/<name>` so there is one copy, the pattern the vercel CLI uses.
- Project `.agents/skills` in a worktree reaches the same three harnesses, but it is per task and cannot be shared. It is not the default.
- Claude at Auto has no user or project root that loads. The only route is a plugin passed with `--plugin-dir`, which the daemon already does for pstack. A skill that must reach Auto Claude workers has to ship in a plugin.

The default target is `~/.agents/skills`. The optional second target is `~/.claude/skills`, for Claude at Full only. The reason is that one root gives the widest reach at both levels, and the second root adds only Claude at Full.

A same-name install fails unless the user chooses to replace. Every harness picks a different winner, so MCAO does not rely on any of them.

## Registry finding

- The spec defines no registry and no install protocol. The client guide says cloud agents need "an API, a remote registry, or bundled assets" and defines none (`adding-skills-support.md` line 13).
- skills.sh is a leaderboard fed by CLI telemetry. Listing is automatic from CLI installs, and no submission form was found. It hosts packs and reads `skills.sh.json` discovery files.
- The vercel CLI reads well-known indexes at `/.well-known/agent-skills/index.json`. That format is informal, and its authority is unclear.
- No standard public registry exists. Any registry is a proposal only. MCAO v1 uses explicit sources, a local folder or a git URL pinned to a SHA.

## Design

This section turns the findings into the build. It is the contract the daemon and the desktop share.

### Alignment

The change meets the alignment criterion that it makes the evidence easier to see. Today the person cannot tell which skills a worker loads at its level, and the matrix shows that the answer differs by harness and level. The view shows each skill's real reach and marks levels nobody observed as not observed.

No resist criterion applies.

- Only the person installs or removes a skill. `skills.stage`, `skills.install`, `skills.uninstall` and `skills.discard` are user-only methods. The daemon refuses them to any session that lacks the desktop approver secret (`orchestrator-ipc/src/approver.rs`). No MCP tool, orchestrator action or CLI command reaches them.
- Every install and uninstall writes a row to the append-only `skill_audit` table and a diagnostics line. The Skills view shows that history.
- No agent step needs the person's watch. Listing is read-only.

### Data shape

A root is one folder in one scope. The daemon keeps a static table of root kinds. Each kind carries the matrix cells observed above, one per harness and level. A skill is one entry in one root. Its reach is its root's cells, minus the harnesses where another copy wins.

- Root kinds. User roots are `~/.claude/skills`, `~/.agents/skills`, `~/.agent/skills`, `~/.codex/skills` (with `.system`), `~/.copilot/skills`, `~/.omp/agent/skills`, `~/.omp/agent/managed-skills` and `~/.omp/skills`. Project roots are `.claude`, `.agents`, `.agent`, `.github`, `.codex` and `.omp` skills folders in each registered project. Plugin roots are the bundled pstack plugin, Claude and OMP installed plugins, and the Codex plugin cache.
- Levels. Only Auto and Full were observed. Restricted and Extended read as not observed, never as loaded or not loaded.
- Shadowing follows each harness's observed rule. Claude keeps the personal copy. Copilot keeps the first copy in its project-then-personal order. Codex keeps both copies, so nothing is shadowed and the duplicate is noted. OMP keeps the winner's bare name and renames the loser.
- Description cost is the length of `name` plus `description` divided by four, rounded up. It is an estimate, labelled as one.
- A folder that cannot be read, or whose `SKILL.md` is missing or malformed, is an entry with errors. It is never dropped.

### Methods

All methods share a new `skills` capability. `skills.list` is open. The others are user-only.

| Method | Params | Result |
| --- | --- | --- |
| `skills.list` | none | `roots`, `skills` and `history`, shapes below |
| `skills.stage` | `source` (`{kind: "folder", path}` or `{kind: "git", url, ref?, subpath?}`), `targets` (root ids) | `stage_id`, `name`, `description`, `commit`, `digest`, `files`, `errors`, `warnings`, `conflicts`, `expires_at_ms` |
| `skills.install` | `stage_id`, `overwrite`, `idempotency_key` | `installed`, a list of `{root_id, path}` |
| `skills.uninstall` | `root_id`, `name`, `idempotency_key` | `removed`, one `{root_id, path}` |
| `skills.discard` | `stage_id` | `{}` |

- A root is `{id, label, path, scope, project_id, exists, install_target, loads, skill_count, error_count, skipped}`. `loads` is a list of `{agent, level, loaded}`, one per observed cell. `skipped` lists hidden entries as `{path, reason}`, where `path` is the entry's full path.
- A skill is `{name, description, root_id, path, loaded_by, shadowed_by, description_tokens, errors, warnings, installed}`. `loaded_by` is a list of `{agent, levels}`. `shadowed_by` is a list of `{agent, root_id, path, effect}`, where `effect` is `hidden` or `renamed`. `installed` holds the latest install record for that path, or null.
- A history row is `{event, name, root_id, path, source_kind, source, commit, digest, replaced, at_ms}`. `event` is `install` or `uninstall`. `digest` is the SHA-256 over the sorted relative paths, bytes and executable bits of the staged folder.
- A staged file is `{path, bytes, executable, text}`. `text` is null for a file that is not UTF-8 or is over 64 KiB.

### Install rules

- Install targets are `~/.agents/skills` by default and `~/.claude/skills` as an option. Each target gets its own copy, not a link, because Windows links need extra privileges and a link would make uninstall touch two roots.
- Staging copies the source into the daemon's data folder. It refuses symlinks, special files, more than 500 files, or more than 5 MiB.
- Validation follows skills-ref at 83021e2, and each error is `{code, message}`. Any error makes the skill invalid, so MCAO's verdict matches skills-ref. Every error blocks an install except `unexpected_fields`. 199 skills on this machine fail only on extra keys and still load in all four harnesses, so refusing them would block real skills for no loading reason. The review screen shows that error before the person confirms.
- A git source runs the user's own `git` with prompts off and a timeout. The resolved commit SHA is recorded.
- A name that already exists in a target is a conflict. Install refuses it unless `overwrite` is true.
- Install copies into a hidden temporary folder inside the target root, then renames it into place. A replaced folder is moved aside first and deleted only after every target and its audit rows are written, and a failure in any step puts every target back as it was. MCAO writes no lock or manifest into a root, so an install followed by an uninstall leaves the root as it was.
- Uninstall removes one skill folder from an install-target root, and only a folder whose latest audit row is an MCAO install. A skill the person put there by hand stays theirs to remove. When the install created the root folder and the root is empty afterwards, uninstall removes the root too.

## Open questions

1. Claude `--add-dir` skill loading, `--setting-sources`, `--bare` and `--disable-slash-commands` were read from help and docs. They were not observed.
2. The `CLAUDE_CONFIG_DIR` and `CODEX_HOME` overrides were not observed. MCAO forwards both, and testing them needs a second login. `PI_CODING_AGENT_DIR` is not forwarded to OMP.
3. Enterprise (Claude), admin (Codex `/etc/codex/skills`) and Copilot built-in roots were not observed. Creating them needs root.
4. The design-doc claim that the plugin folder is unreadable under `--restricted` (disagreement 1) needs a Read call from an Auto worker.
5. Copilot installed plugins did not load in `-p` runs. Whether a `copilot plugin enable` step or a session flag is needed is not known.
6. The probe replays the daemon's argv and env. It does not drive the daemon. A run through a shim would confirm argv equality for each harness.
7. Follow-up. `api_skills.rs` should add `~/.agent/skills`, project `.codex/skills` and the Codex plugin roots, and its precedence should follow each harness's own order. Not changed here.
8. OMP lists all 334 skills in each session. Whether to trim roots is a product decision.

## Real-root verification

The spike snapshotted the 12 real roots before and after, with a SHA-256 per file. Every `SKILL.md` and plugin file matched. Live Claude sessions added two `.in_use/<pid>` markers. The spike also deleted one Claude UI-state file by mistake, `~/.claude/plugins/store/cc-plugin-agents-md_builtin-b049b47b3618.json`. Claude wrote that file again later with new content, and the original bytes are lost. `~/.agent/skills` was not in the snapshot set. The probe added and removed one canary there.
