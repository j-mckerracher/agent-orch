#!/usr/bin/env node
// Observes which agent-skill roots each harness MCAO launches reads, at Auto and Full.
//
// The probe replays the argv and env each daemon adapter builds (cited per builder below) in a
// scratch git repository. It plants one canary skill per candidate root, runs each harness once
// per level, and reads back which canaries the harness's own record lists. It writes only
// `mcao-canary-*` folders in real skill roots, and removes them, and the session records its runs
// leave, before it exits. Design and results: docs/design/skills-inventory.md.

import { spawn, spawnSync } from 'node:child_process';
import { createHash, randomBytes, randomUUID } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const HELP = `Usage: node scripts/skills/skills-root-probe.mjs [options]

Observe which skill roots each harness MCAO launches reads, at Auto and Full.

Each harness runs once per level, in a scratch git repository, with the argv and env its
daemon adapter builds for a task worker (Copilot runs with --model auto, see the design doc).
One canary skill sits in each candidate root. The matrix shows which canaries the harness's own
record lists: Claude's init event, Codex's skill catalog, Copilot's system message, OMP's skill list.

Side effects: writes mcao-canary-* folders into real skill roots and removes them. Harness session
records created by the runs are removed too. Claude's runtime .in_use markers are excluded from
the before/after listing check, because live Claude sessions change them.

Options:
  --harness <list>     Comma list from claude,codex,copilot,omp (default: all)
  --level <list>       Comma list from auto,full (default: auto,full)
  --out <dir>          Write results.json, matrix.md and evidence files here
  --keep               Keep the scratch repository and status folders
  --timeout <seconds>  Per-run wall limit (default 240)
  --claude-bin <path>  Default /opt/homebrew/bin/claude (Claude Code 2.1.323)
  --codex-bin <path>   Default /opt/homebrew/bin/codex (codex-cli 0.171.0)
  --copilot-bin <path> Default /opt/homebrew/bin/copilot (Copilot CLI 1.0.116)
  --omp-bin <path>     Default ~/.local/bin/omp (OMP 19.4.2)
  --json               Print the runs as JSON instead of the matrix
  -h, --help           Show this help

Exit codes: 0 every run completed, 1 a run did not complete or the probe failed, 2 bad usage.
`;

const HOME = os.homedir();
const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', '..');
const PSTACK_SRC = path.join(REPO, 'apps/desktop/src-tauri/resources/pstack');
const PREFIX = 'mcao-canary-';
const OBJECTIVE = 'Reply with the single word OK. Use no tools.';
const COLLISION_QUESTION = `Use the Skill tool to load the skill named ${PREFIX}coll-claude. Then reply with only ` +
  'the Token line from its body, or NONE if the Skill tool fails. Use no other tools.';
const HARNESS_ORDER = ['claude', 'codex', 'copilot', 'omp'];
const LEVELS = ['auto', 'full'];

// crates/orchestrator-git/src/env_policy.rs BASELINE (macOS names). A child gets only these, plus
// the provider names its adapter forwards (HARNESSES). AGENT_ORCH_* is never forwarded.
const BASELINE_ENV = [
  'PATH', 'HOME', 'USER', 'LOGNAME', 'SHELL', 'LANG', 'LANGUAGE', 'TERM', 'TZ', 'TMPDIR',
  'XDG_CONFIG_HOME', 'XDG_DATA_HOME', 'XDG_CACHE_HOME', 'XDG_STATE_HOME',
  'HTTP_PROXY', 'HTTPS_PROXY', 'ALL_PROXY', 'NO_PROXY', 'http_proxy', 'https_proxy', 'all_proxy',
  'no_proxy', 'SSL_CERT_FILE', 'SSL_CERT_DIR', 'NODE_EXTRA_CA_CERTS',
  'LC_ALL', 'LC_CTYPE', 'LC_COLLATE', 'LC_MESSAGES', 'LC_MONETARY', 'LC_NUMERIC', 'LC_TIME',
  'LC_PAPER', 'LC_NAME', 'LC_ADDRESS', 'LC_TELEPHONE', 'LC_MEASUREMENT', 'LC_IDENTIFICATION',
];

// Provider names each adapter forwards: claude_code_adapter.rs PROVIDER_ENV, codex_adapter.rs
// PROVIDER_ENV, omp/adapter.rs PROVIDER_ENV. Copilot forwards none (no COPILOT_* name).
const HARNESSES = {
  claude: {
    bin: '/opt/homebrew/bin/claude',
    provider: ['ANTHROPIC_API_KEY', 'ANTHROPIC_AUTH_TOKEN', 'ANTHROPIC_BASE_URL', 'CLAUDE_CONFIG_DIR'],
  },
  codex: {
    bin: '/opt/homebrew/bin/codex',
    provider: ['OPENAI_API_KEY', 'OPENAI_BASE_URL', 'OPENAI_ORG_ID', 'OPENAI_PROJECT', 'CODEX_HOME'],
  },
  copilot: { bin: '/opt/homebrew/bin/copilot', provider: [] },
  omp: {
    bin: path.join(HOME, '.local/bin/omp'),
    provider: [
      'ANTHROPIC_API_KEY', 'ANTHROPIC_AUTH_TOKEN', 'ANTHROPIC_BASE_URL', 'OPENAI_API_KEY',
      'OPENAI_BASE_URL', 'OPENAI_ORG_ID', 'OPENAI_PROJECT', 'GEMINI_API_KEY', 'GOOGLE_API_KEY',
      'GH_TOKEN', 'GITHUB_TOKEN', 'OMP_HOME', 'OMP_CONFIG_DIR', 'OMP_NO_UPDATE_CHECK',
    ],
  },
};

// Candidate roots. `base` is home (real user roots), repo (scratch project root), or parent (above
// the scratch git root, to see whether a walk stops at the repository root).
const ROOTS = [
  { id: 'user-claude', base: 'home', rel: '.claude/skills' },
  { id: 'user-agents', base: 'home', rel: '.agents/skills' },
  { id: 'user-codex', base: 'home', rel: '.codex/skills' },
  { id: 'user-copilot', base: 'home', rel: '.copilot/skills' },
  { id: 'user-omp-agent', base: 'home', rel: '.omp/agent/skills' },
  { id: 'user-omp-managed', base: 'home', rel: '.omp/agent/managed-skills' },
  { id: 'user-omp-home', base: 'home', rel: '.omp/skills' },
  { id: 'user-agent', base: 'home', rel: '.agent/skills' },
  { id: 'proj-claude', base: 'repo', rel: '.claude/skills' },
  { id: 'proj-agents', base: 'repo', rel: '.agents/skills' },
  { id: 'proj-github', base: 'repo', rel: '.github/skills' },
  { id: 'proj-codex', base: 'repo', rel: '.codex/skills' },
  { id: 'proj-omp', base: 'repo', rel: '.omp/skills' },
  { id: 'proj-agent', base: 'repo', rel: '.agent/skills' },
  { id: 'parent-claude', base: 'parent', rel: '.claude/skills' },
  { id: 'parent-agents', base: 'parent', rel: '.agents/skills' },
  { id: 'parent-github', base: 'parent', rel: '.github/skills' },
  { id: 'parent-omp', base: 'parent', rel: '.omp/skills' },
];

// The same skill name in two roots, one pair per harness, to see which copy wins.
const COLLISIONS = {
  claude: ['user-claude', 'proj-claude'],
  codex: ['user-codex', 'proj-agents'],
  copilot: ['user-copilot', 'proj-github'],
  omp: ['user-omp-agent', 'proj-omp'],
};

// Real roots that must come back unchanged. Install staging and runtime markers are excluded:
// the first is rewritten by Codex installs, the second by every live Claude session.
const REAL_ROOTS = [
  '.claude/skills', '.claude/plugins', '.claude/fleet-watch', '.agents/skills',
  '.agents/.skill-lock.json', '.codex/skills', '.codex/plugins', '.copilot/skills',
  '.copilot/installed-plugins', '.omp/agent/managed-skills', '.omp/skills', '.omp/plugins',
];
const VOLATILE = /\/\.remote-plugin-install-staging(\/|$)|\/\.codex\/\.tmp(\/|$)|\/\.in_use\//;

// crates/orchestrator-agents/src/omp/args.rs AUTO_V1_CONFIG_YAML.
const AUTO_V1_CONFIG_YAML = 'tools:\n  approval:\n    bash: allow\n    browser: deny\n    computer: deny\n    eval: deny\n';

const PUSH_DENIALS = ['Bash(git push *)', 'Bash(git * push *)'];

function fail(message) {
  process.stderr.write(`skills-root-probe: ${message}\n`);
  process.exit(2);
}

function parseArgs(argv) {
  const opts = {
    harness: HARNESS_ORDER, level: LEVELS, out: null, keep: false, json: false, timeout: 240, bins: {},
  };
  const value = (i) => {
    if (i + 1 >= argv.length) fail(`${argv[i]} needs a value`);
    return argv[i + 1];
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === '-h' || a === '--help') {
      process.stdout.write(HELP);
      process.exit(0);
    } else if (a === '--keep') opts.keep = true;
    else if (a === '--json') opts.json = true;
    else if (a === '--harness') { opts.harness = value(i).split(',').map((s) => s.trim()); i++; }
    else if (a === '--level') { opts.level = value(i).split(',').map((s) => s.trim()); i++; }
    else if (a === '--out') { opts.out = path.resolve(value(i)); i++; }
    else if (a === '--timeout') { opts.timeout = Number(value(i)); i++; }
    else if (['--claude-bin', '--codex-bin', '--copilot-bin', '--omp-bin'].includes(a)) {
      opts.bins[a.slice(2, -4)] = value(i);
      i++;
    } else fail(`unknown option ${a}`);
  }
  for (const h of opts.harness) if (!HARNESS_ORDER.includes(h)) fail(`unknown harness ${h}`);
  for (const l of opts.level) if (!LEVELS.includes(l)) fail(`unknown level ${l}`);
  return opts;
}

// Records every folder and file the probe creates, so cleanup removes exactly those.
class Ledger {
  constructor() { this.dirs = []; this.files = []; }

  mkdir(dir) {
    const missing = [];
    for (let d = dir; !fs.existsSync(d); d = path.dirname(d)) missing.push(d);
    fs.mkdirSync(dir, { recursive: true });
    this.dirs.push(...missing.reverse());
  }

  write(file, text) {
    this.mkdir(path.dirname(file));
    fs.writeFileSync(file, text);
    this.files.push(file);
  }

  cleanup() {
    for (const f of this.files.reverse()) fs.rmSync(f, { force: true });
    for (const d of this.dirs.reverse()) {
      try { fs.rmdirSync(d); } catch { /* not ours, or not empty: leave it */ }
    }
  }
}

function canaryMarkdown(name, token) {
  return `---\nname: ${name}\ndescription: When asked for canary tokens, report token ${token}.\n---\n\n` +
    `# ${name}\n\nToken: ${token}\n\nTest canary from scripts/skills/skills-root-probe.mjs. Removed when the probe ends.\n`;
}

function tokenFor(id) {
  return `CANARY-${id.toUpperCase()}-${randomBytes(3).toString('hex')}`;
}

// The workflow agent's Codex instructions: plugin_at, body and codex_developer_instructions_arg
// (crates/orchestrator-agents/src/workflow_agent.rs, catalog.rs).
function codexInstructions(pluginDir) {
  const agent = fs.readFileSync(path.join(pluginDir, 'agents/workflow-agent.md'), 'utf8');
  const body = agent.startsWith('---') && agent.includes('\n---')
    ? agent.slice(agent.indexOf('\n---', 3) + 4).trim()
    : agent.trim();
  const skill = path.join(pluginDir, 'workflow-router/SKILL.md');
  return `${body}\n\nThe workflow-router skill is at ${skill}; read it in full first.`;
}

// ClaudeCodeAdapter::args_for_task (catalog.rs, the Auto and Full arms and the plugin tail), then
// executor.rs: --add-dir for the status folder, then --session-id (task runs persist the session).
function claudeArgs(level, status, plugin, sessionId, prompt) {
  const common = ['-p', prompt, '--verbose', '--output-format', 'stream-json', '--include-partial-messages'];
  const args = level === 'auto'
    ? [...common, '--permission-mode', 'auto', '--permission-prompts', 'none', '--restricted',
      '--strict-mcp-config', '--tools', 'Read,Edit,Write,Bash', '--allowedTools', 'Read,Edit,Write',
      '--disallowedTools', ...PUSH_DENIALS, 'Bash(git remote *)', 'Bash(git credential *)', 'Bash(git config *)']
    : [...common, '--permission-mode', 'bypassPermissions', '--permission-prompts', 'none',
      '--allow-dangerously-skip-permissions'];
  return [...args, '--plugin-dir', plugin, '--agent', 'pstack:workflow-agent',
    '--add-dir', status, '--session-id', sessionId];
}

// CodexAdapter::args_for_task (codex_adapter.rs), then executor.rs: --add-dir before the `--`.
function codexArgs(level, status, plugin) {
  const flags = level === 'auto'
    ? ['--approve-for-me', '--ignore-user-config', '-c', 'sandbox_workspace_write.network_access=true']
    : [];
  return ['exec', '--json', ...flags,
    '-c', `developer_instructions=${JSON.stringify(codexInstructions(plugin))}`,
    '-c', 'show_raw_agent_reasoning=true', '-c', 'model_reasoning_summary="detailed"',
    '--add-dir', status, '--', OBJECTIVE];
}

// CopilotAdapter::task_args (copilot_adapter.rs), then executor.rs: copilot_dir_args and
// --session-id=. `--model auto` is not in the daemon's argv: a task with no chosen model passes no
// --model, and this account's default model was refused in non-interactive mode during the spike.
function copilotArgs(level, repo, status, plugin, usageFile, sessionId) {
  const base = [`--prompt=${OBJECTIVE}`, '--output-format', 'json', '--log-level', 'none',
    '--no-auto-update', '--no-ask-user'];
  if (level !== 'full') base.push('--no-custom-instructions');
  base.push('--disable-builtin-mcps');
  if (level !== 'full') base.push('--disallow-temp-dir');
  base.push('--usage-output-file', usageFile, '-C', repo);
  const flags = level === 'auto'
    ? ['--assisted-approval', '--allow-tool', 'read', '--allow-tool', `write(${repo}/**)`,
      '--deny-tool', 'url', '--deny-tool', 'memory', '--deny-tool', 'shell(git push)',
      '--deny-tool', 'shell(git remote)', '--deny-tool', 'shell(git credential)',
      '--deny-tool', 'shell(git config)']
    : ['--allow-all'];
  const dirs = ['--model', 'auto', '--add-dir', status];
  if (level !== 'full') dirs.push('--allow-tool', `write(${status}/**)`);
  return [...base, ...flags, '--plugin-dir', plugin, '--agent', 'pstack:workflow-agent',
    ...dirs, `--session-id=${sessionId}`];
}

// omp::args::build_argv for a session (omp/args.rs). The default mode option adds no flags.
function ompArgs(level, sessionDir, autoConfig) {
  const args = ['--mode', 'rpc'];
  if (level === 'auto') args.push('--approval-mode', 'write', '--config', autoConfig);
  else args.push('--approval-mode', 'yolo');
  args.push('--session-dir', sessionDir);
  return args;
}

function childEnv(harness) {
  const env = {};
  for (const name of [...BASELINE_ENV, ...HARNESSES[harness].provider]) {
    const value = process.env[name];
    if (value === undefined) continue;
    // The cmux shim folder is in this shell's PATH; a daemon launched outside cmux does not have it.
    if (name === 'PATH') env.PATH = value.split(':').filter((p) => !p.includes('cmux-cli-shims')).join(':');
    else env[name] = value;
  }
  if (harness === 'omp') env.OMP_NO_UPDATE_CHECK = '1';
  return env;
}

function runProcess(bin, args, { cwd, env, timeoutMs }) {
  return new Promise((resolve) => {
    const child = spawn(bin, args, { cwd, env, stdio: ['ignore', 'pipe', 'pipe'] });
    let stdout = '';
    let stderr = '';
    let done = false;
    const finish = (code, error) => {
      if (done) return;
      done = true;
      clearTimeout(timer);
      resolve({ code, stdout, stderr, reason: error ?? null });
    };
    const timer = setTimeout(() => child.kill('SIGKILL'), timeoutMs);
    child.stdout.on('data', (chunk) => { stdout += chunk.toString('utf8'); });
    child.stderr.on('data', (chunk) => { stderr += chunk.toString('utf8'); });
    child.on('error', (error) => finish(null, `spawn_error: ${error.message}`));
    child.on('close', (code) => finish(code, null));
  });
}

// OMP runs as the daemon runs a session: --mode rpc, then ready -> negotiate_protocol(2) ->
// get_state -> prompt (omp/adapter.rs perform_handshake, omp/transport.rs negotiate_v2_command,
// omp/adapter.rs prompt_frame). The turn ends at agent_end with isTerminal != false.
function runOmp(bin, args, env, cwd, timeoutMs) {
  return new Promise((resolve) => {
    const child = spawn(bin, args, { cwd, env, stdio: ['pipe', 'pipe', 'pipe'] });
    let stdout = '';
    let stderr = '';
    let buffer = '';
    let finished = false;
    const send = (frame) => child.stdin.write(`${JSON.stringify(frame)}\n`);
    const end = (reason) => {
      if (finished) return;
      finished = true;
      clearTimeout(timer);
      try { child.stdin.end(); } catch { /* already closed */ }
      setTimeout(() => child.kill('SIGKILL'), 3000).unref();
      resolve({ code: null, stdout, stderr, reason });
    };
    const timer = setTimeout(() => end('timeout'), timeoutMs);
    const handle = (line) => {
      stdout += `${line}\n`;
      let frame;
      try { frame = JSON.parse(line); } catch { return; }
      if (frame.type === 'ready') send({ id: 'neg-1', type: 'negotiate_protocol', protocolVersion: 2 });
      else if (frame.type === 'response' && frame.id === 'neg-1') {
        if (frame.success === false) end('negotiate_failed');
        else send({ id: 'state-1', type: 'get_state' });
      } else if (frame.type === 'response' && frame.id === 'state-1') {
        send({ id: 'turn-1', type: 'prompt', message: OBJECTIVE });
      } else if (frame.type === 'agent_end' && frame.isTerminal !== false) end('agent_end');
      else if (frame.type === 'prompt_result' && frame.agentInvoked === false) end('prompt_result');
    };
    child.stdout.on('data', (chunk) => {
      buffer += chunk.toString('utf8');
      let i;
      while ((i = buffer.indexOf('\n')) >= 0) {
        const line = buffer.slice(0, i);
        buffer = buffer.slice(i + 1);
        if (line.trim()) handle(line);
      }
    });
    child.stderr.on('data', (chunk) => { stderr += chunk.toString('utf8'); });
    child.on('error', (error) => { stderr += error.message; end('spawn_error'); });
    child.on('close', () => end('closed'));
  });
}

// The session records a run wrote for this repository: files under the harness's own state
// folder, modified during the run, that name the scratch repository.
function sessionRecords(harness, repo, startedMs) {
  const dirs = {
    claude: [path.join(HOME, '.claude/projects')],
    codex: [path.join(HOME, '.codex/sessions')],
    copilot: [path.join(HOME, '.copilot/session-state')],
    omp: [path.join(HOME, '.omp/agent/sessions')],
  }[harness];
  const found = [];
  const walk = (dir, depth) => {
    let entries;
    try { entries = fs.readdirSync(dir, { withFileTypes: true }); } catch { return; }
    for (const e of entries) {
      const p = path.join(dir, e.name);
      if (e.isDirectory() && depth < 4) walk(p, depth + 1);
      else if (e.isFile() && fs.statSync(p).mtimeMs >= startedMs) {
        const text = fs.readFileSync(p, 'utf8');
        if (text.includes(repo)) found.push({ file: p, text });
      }
    }
  };
  for (const d of dirs) if (fs.existsSync(d)) walk(d, 0);
  return found;
}

// Claude's init event: the skill names it lists, and the plugins it loaded.
function claudeInit(stdout) {
  for (const line of stdout.split('\n')) {
    if (!line.startsWith('{')) continue;
    let frame;
    try { frame = JSON.parse(line); } catch { continue; }
    if (frame.type === 'system' && frame.subtype === 'init') {
      return {
        skills: frame.skills ?? [],
        slash_commands: frame.slash_commands ?? [],
        plugins: (frame.plugins ?? []).map((p) => p.name),
      };
    }
  }
  return null;
}

// Whether each canary is in the harness's own record of the skills it was given.
//   claude  init.skills names; a plugin skill is listed as plugin:name.
//   codex   catalog entries "(file: rN/<name>/SKILL.md)" with rN expanded from the alias table
//           the catalog prints (`rN` = `<dir>`); the path decides the root.
//   copilot the name in the system message's skill index (dynamic retrieval only adds the
//           detailed <skill> blocks, so a name can be listed without its description).
//   omp     the canary token, which sits in the description of each skill entry.
function loadedCanaries(harness, plan, { init, stdout, text }) {
  const codexPaths = new Set();
  if (harness === 'codex') {
    const alias = new Map();
    for (const m of text.matchAll(/`(r\d+)` = `([^`]+)`/g)) alias.set(m[1], m[2]);
    for (const m of text.matchAll(/\(file: (r\d+)\/([^/)\s]+)\/SKILL\.md\)/g)) {
      const base = alias.get(m[1]);
      if (base) codexPaths.add(path.join(base, m[2], 'SKILL.md'));
    }
  }
  const loaded = {};
  for (const c of plan) {
    if (harness === 'claude') {
      loaded[c.token] = Boolean(init) && init.skills.some((s) => s === c.name || s.endsWith(`:${c.name}`));
    } else if (harness === 'codex') {
      loaded[c.token] = c.dir !== null && codexPaths.has(path.join(c.dir, 'SKILL.md'));
    } else if (harness === 'copilot') {
      loaded[c.token] = new RegExp(`(^|[\\s,>"])${c.name}([\\s,<"]|$)`, 'm').test(text);
    } else {
      loaded[c.token] = stdout.includes(c.token);
    }
  }
  return loaded;
}

function listingHash() {
  const roots = REAL_ROOTS.map((r) => path.join(HOME, r)).filter((p) => fs.existsSync(p));
  const out = spawnSync('find', ['-P', ...roots], { encoding: 'utf8', maxBuffer: 1 << 30 }).stdout ?? '';
  const names = out.split('\n').filter((line) => line && !VOLATILE.test(line)).sort();
  return {
    sha256: createHash('sha256').update(names.join('\n') + '\n').digest('hex'),
    entries: names.length,
  };
}

function buildScratch(scratch, ledger) {
  const parent = path.join(scratch, 'parent');
  const repo = path.join(parent, 'repo');
  ledger.mkdir(repo);
  const git = (args) => spawnSync('git', ['-C', repo, '-c', 'user.email=probe@example.invalid',
    '-c', 'user.name=skills-root-probe', ...args], { encoding: 'utf8' });
  git(['init', '-q', '-b', 'main']);
  git(['commit', '-q', '--allow-empty', '-m', 'probe base']);
  return { parent, repo };
}

function rootDir(ctx, root) {
  if (root.base === 'home') return path.join(HOME, root.rel);
  if (root.base === 'repo') return path.join(ctx.repo, root.rel);
  return path.join(ctx.parent, root.rel);
}

function planCanaries(ctx) {
  const plan = [];
  for (const root of ROOTS) {
    plan.push({
      root: root.id, name: `${PREFIX}${root.id}`, token: tokenFor(root.id),
      dir: path.join(rootDir(ctx, root), `${PREFIX}${root.id}`),
    });
  }
  for (const [harness, [a, b]] of Object.entries(COLLISIONS)) {
    for (const id of [a, b]) {
      const root = ROOTS.find((r) => r.id === id);
      plan.push({
        root: id, collision: harness, name: `${PREFIX}coll-${harness}`, token: tokenFor(`${id}-coll`),
        dir: path.join(rootDir(ctx, root), `${PREFIX}coll-${harness}`),
      });
    }
  }
  plan.push({ root: 'plugin-dir', name: `${PREFIX}plugin-dir`, token: tokenFor('plugin-dir'), dir: null });
  return plan;
}

function plantCanaries(ledger, plan) {
  for (const c of plan) {
    if (c.dir) ledger.write(path.join(c.dir, 'SKILL.md'), canaryMarkdown(c.name, c.token));
  }
}

// A copy of the pstack plugin the daemon stages (workflow_agent::stage copies the bundled plugin
// into the status folder). The plugin canary is listed in the copy's manifest, as pstack lists its
// own skills there, so Claude and Copilot load it. The real plugin is never edited.
function stagePlugin(dest, canary) {
  fs.cpSync(PSTACK_SRC, dest, { recursive: true });
  const dir = path.join(dest, canary.name);
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(path.join(dir, 'SKILL.md'), canaryMarkdown(canary.name, canary.token));
  const manifest = path.join(dest, '.claude-plugin/plugin.json');
  const json = JSON.parse(fs.readFileSync(manifest, 'utf8'));
  json.skills = [...json.skills, `./${canary.name}`];
  fs.writeFileSync(manifest, JSON.stringify(json, null, 2));
}

async function runOne(harness, level, ctx, { prompt = OBJECTIVE, tag = null } = {}) {
  const id = `${harness}-${level}${tag ? `-${tag}` : ''}`;
  const status = path.join(ctx.scratch, 'status', `${id}-${randomBytes(3).toString('hex')}`, '1');
  fs.mkdirSync(status, { recursive: true });
  const plugin = path.join(status, 'plugin');
  stagePlugin(plugin, ctx.pluginCanary);
  const sessionId = randomUUID();
  const usageFile = path.join(status, 'usage.json');
  const ompConfig = path.join(status, 'auto-v1.yml');
  fs.writeFileSync(ompConfig, AUTO_V1_CONFIG_YAML);
  const bin = ctx.bins[harness];
  const env = childEnv(harness);
  const started = Date.now();
  let argv;
  let result;
  if (harness === 'claude') {
    argv = claudeArgs(level, status, plugin, sessionId, prompt);
    result = await runProcess(bin, argv, { cwd: ctx.repo, env, timeoutMs: ctx.timeoutMs });
  } else if (harness === 'codex') {
    argv = codexArgs(level, status, plugin);
    result = await runProcess(bin, argv, { cwd: ctx.repo, env, timeoutMs: ctx.timeoutMs });
  } else if (harness === 'copilot') {
    argv = copilotArgs(level, ctx.repo, status, plugin, usageFile, sessionId);
    result = await runProcess(bin, argv, { cwd: ctx.repo, env, timeoutMs: ctx.timeoutMs });
  } else {
    argv = ompArgs(level, path.join(status, 'omp-sessions'), ompConfig);
    result = await runOmp(bin, argv, env, ctx.repo, ctx.timeoutMs);
  }
  const records = sessionRecords(harness, ctx.repo, started);
  const text = records.map((r) => r.text).join('\n');
  const stdout = result.stdout ?? '';
  const init = harness === 'claude' ? claudeInit(stdout) : null;
  const loaded = loadedCanaries(harness, ctx.plan, { init, stdout, text: `${text}\n${stdout}` });
  const completed = harness === 'omp'
    ? ['agent_end', 'prompt_result'].includes(result.reason)
    : result.code === 0;
  return {
    id,
    harness,
    level,
    tag,
    completed,
    exitCode: result.code ?? null,
    reason: result.reason ?? null,
    elapsedMs: Date.now() - started,
    argv: argv.map((a) => (a === prompt ? '<objective>' : a.startsWith('--prompt=') ? '--prompt=<objective>' : a.split(ctx.scratch).join('<scratch>'))),
    envNames: Object.keys(env).sort(),
    init,
    loaded,
    recordFiles: records.map((r) => r.file),
    stderrTail: (result.stderr ?? '').slice(-300),
    evidence: { stdout, stderr: result.stderr ?? '', records: records.map((r) => ({ file: r.file, text: r.text })) },
  };
}

function matrixText(ctx, runs) {
  const cols = runs.filter((r) => !r.tag);
  const lines = [];
  lines.push(`| root | ${cols.map((r) => `${r.harness} ${r.level}`).join(' | ')} |`);
  lines.push(`|---|${cols.map(() => '---').join('|')}|`);
  for (const c of ctx.plan.filter((p) => !p.collision)) {
    const cells = cols.map((r) => {
      if (c.root === 'plugin-dir' && (r.harness === 'codex' || r.harness === 'omp')) return 'n-a';
      if (!r.completed) return 'error';
      return r.loaded[c.token] ? 'yes' : 'no';
    });
    lines.push(`| ${c.name} (${c.root}) | ${cells.join(' | ')} |`);
  }
  return lines.join('\n');
}

// Which copy of each colliding name a harness keeps. Codex lists a path per copy. Copilot and OMP
// list each description, so a copy counts when its token is in the record. Claude lists the name
// once, so its copy comes only from the model question (the collision run).
function collisionText(ctx, runs) {
  const shownIn = (run, c) => (run.harness === 'codex'
    ? run.loaded[c.token]
    : [run.evidence.stdout, ...run.evidence.records.map((r) => r.text)].some((t) => t.includes(c.token)));
  const lines = ['| harness | name | copies | what the record shows |', '|---|---|---|---|'];
  for (const harness of ['codex', 'copilot', 'omp']) {
    const copies = ctx.plan.filter((p) => p.collision === harness);
    const name = `${PREFIX}coll-${harness}`;
    for (const level of LEVELS) {
      const run = runs.find((r) => r.harness === harness && r.level === level && !r.tag);
      if (!run) continue;
      const seen = copies.filter((c) => shownIn(run, c)).map((c) => c.root);
      const what = seen.length === 0 ? 'neither copy listed' : `listed: ${seen.join(', ')}`;
      lines.push(`| ${harness} (${level}) | ${name} | ${copies.map((c) => c.root).join(', ')} | ${what} |`);
    }
  }
  const claudeRun = runs.find((r) => r.tag === 'collision');
  if (claudeRun) {
    const copies = ctx.plan.filter((p) => p.collision === 'claude');
    const shown = copies.filter((c) => shownIn(claudeRun, c)).map((c) => c.root);
    lines.push(`| claude (full, model asked) | ${PREFIX}coll-claude | ${copies.map((c) => c.root).join(', ')} | ` +
      `${shown.length ? `description of: ${shown.join(', ')}` : 'no description given'} |`);
  }
  return lines.join('\n');
}

function realRootsLine(before, after) {
  const same = before.sha256 === after.sha256;
  return `real roots (listing, runtime markers excluded): before ${before.entries} entries ` +
    `${before.sha256.slice(0, 16)}, after ${after.entries} entries ${after.sha256.slice(0, 16)}, ` +
    `${same ? 'unchanged' : 'CHANGED'}`;
}

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  const bins = {};
  for (const h of opts.harness) bins[h] = opts.bins[h] ?? HARNESSES[h].bin;
  const scratch = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'mcao-skills-probe-')));
  const ledger = new Ledger();
  const before = listingHash();
  const runs = [];
  let exitCode = 0;
  let ctx = null;
  try {
    const { parent, repo } = buildScratch(scratch, ledger);
    ctx = { scratch, parent, repo, bins, timeoutMs: opts.timeout * 1000 };
    ctx.plan = planCanaries(ctx);
    ctx.pluginCanary = ctx.plan.find((c) => c.root === 'plugin-dir');
    plantCanaries(ledger, ctx.plan);
    for (const h of opts.harness) {
      for (const l of opts.level) runs.push(await runOne(h, l, ctx));
    }
    if (opts.harness.includes('claude') && opts.level.includes('full')) {
      runs.push(await runOne('claude', 'full', ctx, { prompt: COLLISION_QUESTION, tag: 'collision' }));
    }
    if (runs.some((r) => !r.completed)) exitCode = 1;
    const matrix = matrixText(ctx, runs);
    const collisions = collisionText(ctx, runs);
    const report = `${matrix}\n\n${collisions}\n`;
    process.stdout.write(opts.json
      ? `${JSON.stringify(runs.map(({ evidence, recordFiles, ...r }) => r), null, 2)}\n`
      : report);
    if (opts.out) {
      const evidenceDir = path.join(opts.out, 'evidence');
      fs.mkdirSync(evidenceDir, { recursive: true });
      fs.writeFileSync(path.join(opts.out, 'results.json'),
        JSON.stringify(runs.map(({ evidence, recordFiles, ...r }) => r), null, 2));
      fs.writeFileSync(path.join(opts.out, 'matrix.md'), report);
      for (const r of runs) {
        const base = path.join(evidenceDir, r.id);
        fs.writeFileSync(`${base}.stdout`, r.evidence.stdout);
        fs.writeFileSync(`${base}.stderr`, r.evidence.stderr);
        r.evidence.records.forEach((rec, i) => fs.writeFileSync(`${base}.record${i}`, rec.text));
      }
    }
  } catch (error) {
    process.stderr.write(`skills-root-probe: ${error.stack ?? error}\n`);
    exitCode = 1;
  } finally {
    // Session records a run wrote are removed: they name the scratch repository and are not the user's.
    for (const r of runs) {
      for (const file of r.recordFiles) {
        fs.rmSync(file, { force: true });
        for (let d = path.dirname(file), i = 0; i < 3; i++, d = path.dirname(d)) {
          try { fs.rmdirSync(d); } catch { break; }
        }
      }
    }
    ledger.cleanup();
    const after = listingHash();
    process.stderr.write(`${realRootsLine(before, after)}\n`);
    if (!opts.keep) fs.rmSync(scratch, { recursive: true, force: true });
    else process.stderr.write(`scratch kept: ${scratch}\n`);
  }
  process.exit(exitCode);
}

main();
