#!/usr/bin/env node
// Acceptance checks for the Skills inventory and install. The design, the observation matrix and
// the reason for each check are in docs/design/skills-inventory.md. Run with --help for usage.

import { spawn, spawnSync } from 'node:child_process';
import { createHash, randomBytes, randomUUID } from 'node:crypto';
import fs from 'node:fs';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';

const HOME = os.homedir();
const SKILL_FILE = 'SKILL.md';
// Pinned, so verdicts do not move when the default branch of agentskills changes.
const SKILLS_REF =
  'git+https://github.com/agentskills/agentskills@83021e2be457a9b6679148719c1f6074f0ad975e#subdirectory=skills-ref';
const PROTOCOL_VERSION = 1;
const MAX_BODY = 16 * 1024 * 1024;
const SOCKET_PATH_LIMIT = 103;
const RPC_TIMEOUT_MS = 60_000;
const STAGE_TIMEOUT_MS = 300_000;
const READY_TIMEOUT_MS = 30_000;
const STOP_TIMEOUT_MS = 15_000;
const POLL_MS = 2_000;
const DEFAULT_TIMEOUT_S = 600;
const TRANSCRIPT_SLACK_MS = 5_000;
const TRANSCRIPT_MAX_DEPTH = 6;
const SETTLED = new Set(['Succeeded', 'VerificationFailed', 'Failed', 'Cancelled']);
const SIGNALS = ['SIGINT', 'SIGTERM', 'SIGHUP'];

const ROOT_PATHS = {
  agents: path.join(HOME, '.agents', 'skills'),
  claude: path.join(HOME, '.claude', 'skills'),
};
// The observation matrix, docs/design/skills-inventory.md: whether each harness loads a canary
// placed in each target root, per level. Auto and Full are the only levels observed.
const EXPECTED_LOADED = {
  'claude-code': { auto: { agents: false, claude: false }, full: { agents: false, claude: true } },
  codex: { auto: { agents: true }, full: { agents: true } },
  'github-copilot': { auto: { agents: true }, full: { agents: true } },
};
// Where each harness writes the session record of a run.
const SESSION_DIRS = {
  'claude-code': ['.claude', 'projects'],
  codex: ['.codex', 'sessions'],
  'github-copilot': ['.copilot', 'session-state'],
};
// These move the session record and the skill folder, so the matrix does not apply under them.
const HOME_OVERRIDES = {
  'claude-code': 'CLAUDE_CONFIG_DIR',
  codex: 'CODEX_HOME',
  'github-copilot': 'COPILOT_HOME',
};
// The daemon passes --model only when a model is chosen, and the default Copilot model was refused
// in -p mode during the probe (design, Disagreements 5). The probe passes auto for the same reason.
const MODEL_SELECTION = { 'github-copilot': { model: 'auto' } };
// Files a root holds while harnesses run. They are not part of an install.
const VOLATILE = /(^|\/)(\.in_use|\.remote-plugin-install-staging)(\/|$)/;

const WHY = {
  hidden: 'hidden entry: find lists it, the daemon skips hidden entries',
  nested: 'nested SKILL.md: find lists it below the top level, the daemon reads top-level folders only',
  symlink: 'symlinked entry: the daemon follows it, find does not follow symlinks',
  noSkillMd: 'folder with errors: the daemon lists it, and it has no SKILL.md at its top',
};

const CANARY_DESCRIPTION =
  'Acceptance canary for the MCAO skills inventory. Load it by name when asked, then report the Token line from its body.';

const TOP_HELP = `Usage:
  node scripts/skills/skills-acceptance.mjs <command> [options]
  node scripts/skills/skills-acceptance.mjs <command> --help
  node scripts/skills/skills-acceptance.mjs --help

Acceptance checks for the Skills inventory and install (docs/design/skills-inventory.md).

Commands:
  counts     Compare each root's count with find <root> -name SKILL.md. Fails on unexplained differences.
  parity     Compare each skill's no-errors verdict with skills-ref at 83021e2. Fails on any mismatch.
  roundtrip  Install and uninstall fixtures in a temporary home. The root must be byte-identical after.
  canary     Install a canary skill for one harness, run one real task, search its session record,
             uninstall, and check the real roots are byte-identical to before.

Exit codes: 0 every check passed; 1 a check failed; 2 bad usage or a missing prerequisite.
`;

const COMMAND_HELP = {
  counts: `Usage: skills-acceptance.mjs counts --data-dir DIR

Calls skills.list on the daemon that answers on DIR. It needs no approver secret. For every root,
runs find <root> -name SKILL.md without -L, and compares the result with the root's skill_count.
Each difference is explained by category: a symlinked entry that find does not follow, a nested
SKILL.md below the top level, a hidden entry, or a folder with errors and no SKILL.md at its top.
Exits 1 only when a difference has no category, or when the daemon's counts disagree with its list.
`,
  parity: `Usage: skills-acceptance.mjs parity --data-dir DIR

Calls skills.list on the daemon that answers on DIR. It runs skills-ref validate (commit 83021e2,
through uvx) on every skill folder in one Python process, and compares skills-ref's verdict with the
daemon's verdict, which is valid when the entry has no errors. Exits 1 on any mismatch.
Needs uvx on PATH and network access to fetch the pinned skills-ref.
`,
  roundtrip: `Usage: skills-acceptance.mjs roundtrip --daemon-bin PATH

Starts PATH on a temporary data directory and a temporary HOME whose ~/.agents/skills holds one
existing skill. Stages and installs a folder fixture and a git fixture pinned to a commit, checks
the audit history, uninstalls both, and compares the root before and after. Exits 1 unless the two
snapshots are identical. Removes everything it created. Uses no real agent.
`,
  canary: `Usage: skills-acceptance.mjs canary --daemon-bin PATH --agent AGENT --level LEVEL [--timeout SECONDS] [--keep-transcripts]

Uses the real HOME, so the worker signs in as it does in the app. AGENT is claude-code, codex or
github-copilot. LEVEL is auto or full.

Installs one canary skill into each root the matrix uses for AGENT (~/.agents/skills, plus
~/.claude/skills for claude-code). Registers a scratch git repository and submits one report task
that asks the worker to load the canary and reply with its token. Waits for the task to end, then
searches the harness session record (~/.claude/projects, ~/.codex/sessions or
~/.copilot/session-state) for each token. Compares each root with the observation matrix, uninstalls,
and checks that the real roots are byte-identical to before.

Costs one real agent run. Refuses to run when CLAUDE_CONFIG_DIR (claude-code), CODEX_HOME (codex) or
COPILOT_HOME (github-copilot) is set. --timeout defaults to ${DEFAULT_TIMEOUT_S}. --keep-transcripts
leaves the session records the run wrote; by default they are removed.
`,
};

class UsageError extends Error {}
class Failure extends Error {}

const say = (line) => process.stdout.write(`${line}\n`);
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const expect = (condition, message) => {
  if (!condition) throw new Failure(message);
};

// ---------- options ----------

const COMMANDS = new Set(['counts', 'parity', 'roundtrip', 'canary']);
const VALUE_FLAGS = {
  '--data-dir': 'dataDir',
  '--daemon-bin': 'daemonBin',
  '--agent': 'agent',
  '--level': 'level',
  '--timeout': 'timeout',
};
const COMMAND_FLAGS = {
  counts: ['--data-dir'],
  parity: ['--data-dir'],
  roundtrip: ['--daemon-bin'],
  canary: ['--daemon-bin', '--agent', '--level', '--timeout', '--keep-transcripts'],
};
const REQUIRED = {
  counts: ['dataDir'],
  parity: ['dataDir'],
  roundtrip: ['daemonBin'],
  canary: ['daemonBin', 'agent', 'level'],
};
const FLAG_NAME = { dataDir: '--data-dir', daemonBin: '--daemon-bin', agent: '--agent', level: '--level' };

function parseArgs(argv) {
  const [command, ...rest] = argv;
  if (command === undefined || command === '--help' || command === '-h') return { help: true };
  if (!COMMANDS.has(command)) throw new UsageError(`unknown command "${command}"`);
  const opts = { command, help: false, keepTranscripts: false };
  for (let i = 0; i < rest.length; i++) {
    const flag = rest[i];
    if (flag === '--help' || flag === '-h') return { command, help: true };
    if (!COMMAND_FLAGS[command].includes(flag)) throw new UsageError(`${command} does not take ${flag}`);
    if (flag === '--keep-transcripts') {
      opts.keepTranscripts = true;
      continue;
    }
    if (i + 1 >= rest.length) throw new UsageError(`${flag} needs a value`);
    opts[VALUE_FLAGS[flag]] = rest[++i];
  }
  for (const key of REQUIRED[command]) {
    if (opts[key] === undefined) throw new UsageError(`${command} needs ${FLAG_NAME[key]}`);
  }
  if (command === 'canary') validateCanaryOptions(opts);
  return opts;
}

function validateCanaryOptions(opts) {
  if (!EXPECTED_LOADED[opts.agent]) {
    throw new UsageError(`--agent must be one of ${Object.keys(EXPECTED_LOADED).join(', ')}`);
  }
  if (!['auto', 'full'].includes(opts.level)) throw new UsageError('--level must be auto or full');
  const seconds = Number(opts.timeout ?? DEFAULT_TIMEOUT_S);
  if (!Number.isInteger(seconds) || seconds < 30 || seconds > 3600) {
    throw new UsageError('--timeout must be a whole number of seconds from 30 to 3600');
  }
  opts.timeoutS = seconds;
}

// ---------- paths and files ----------

function expandHome(file) {
  return file === '~' || file.startsWith('~/') ? path.join(HOME, file.slice(1)) : file;
}

function lstatOrNull(file) {
  try {
    return fs.lstatSync(file);
  } catch {
    return null;
  }
}

function isExecutableFile(file) {
  try {
    fs.accessSync(file, fs.constants.X_OK);
    return fs.statSync(file).isFile();
  } catch {
    return false;
  }
}

function requireExecutable(file, flag) {
  const resolved = path.resolve(expandHome(file));
  if (!isExecutableFile(resolved)) throw new UsageError(`${flag} ${file} is not an executable file`);
  return resolved;
}

function makeTempRoot(prefix) {
  // Under /tmp, not the macOS temporary folder: a daemon socket path must fit in 104 bytes.
  return fs.realpathSync(fs.mkdtempSync(path.join('/tmp', prefix)));
}

function writeFiles(dir, files) {
  for (const [relative, { text, mode = 0o644 }] of Object.entries(files)) {
    const file = path.join(dir, relative);
    fs.mkdirSync(path.dirname(file), { recursive: true });
    fs.writeFileSync(file, text, { mode });
  }
}

function skillFiles(name, description, body, extra = {}) {
  return {
    [SKILL_FILE]: { text: `---\nname: ${name}\ndescription: ${description}\n---\n\n# ${name}\n\n${body}\n` },
    ...extra,
  };
}

// The skill folder for a SKILL.md file, or the folder itself when the daemon names a folder.
function folderOf(file) {
  const resolved = path.resolve(file);
  return path.basename(resolved) === SKILL_FILE ? path.dirname(resolved) : resolved;
}

// ---------- the root snapshot ----------

// Every entry under root with its type, mode and content digest. Symlinks are compared by target.
function snapshotTree(root) {
  const entries = new Map();
  const walk = (dir, prefix) => {
    for (const name of fs.readdirSync(dir).sort()) {
      const relative = prefix ? `${prefix}/${name}` : name;
      if (VOLATILE.test(relative)) continue;
      const file = path.join(dir, name);
      const stat = fs.lstatSync(file);
      const mode = (stat.mode & 0o7777).toString(8);
      if (stat.isSymbolicLink()) entries.set(relative, `link ${fs.readlinkSync(file)}`);
      else if (stat.isDirectory()) {
        entries.set(relative, `dir ${mode}`);
        walk(file, relative);
      } else if (stat.isFile()) {
        entries.set(relative, `file ${mode} ${sha256(fs.readFileSync(file))}`);
      } else entries.set(relative, `other ${stat.mode}`);
    }
  };
  const stat = lstatOrNull(root);
  if (stat?.isDirectory()) walk(root, '');
  else if (stat?.isSymbolicLink()) entries.set('.', `link ${fs.readlinkSync(root)}`);
  return entries;
}

function diffSnapshots(before, after) {
  const changes = [];
  for (const [file, value] of before) {
    if (!after.has(file)) changes.push(`removed ${file}`);
    else if (after.get(file) !== value) changes.push(`changed ${file}`);
  }
  for (const file of after.keys()) if (!before.has(file)) changes.push(`added ${file}`);
  return changes.sort();
}

function digestOf(snapshot) {
  const lines = [...snapshot].sort(([a], [b]) => (a < b ? -1 : 1)).map(([file, value]) => `${file}\t${value}`);
  return sha256(lines.join('\n')).slice(0, 16);
}

function sha256(data) {
  return createHash('sha256').update(data).digest('hex');
}

function sameTree(a, b) {
  return diffSnapshots(snapshotTree(a), snapshotTree(b)).length === 0;
}

// ---------- counts ----------

// find <root> -name SKILL.md, without -L, as the design's count defines it.
function findSkillFiles(dir) {
  const result = spawnSync('find', [dir, '-name', SKILL_FILE, '-print0'], {
    encoding: 'utf8',
    maxBuffer: 1 << 30,
  });
  if (result.error) throw result.error;
  return result.stdout.split('\0').filter(Boolean);
}

// Whether a folder or one of its ancestors below root is a symlink, which find does not follow.
function crossesSymlink(rootDir, folder) {
  const links = [rootDir];
  let current = rootDir;
  for (const part of path.relative(rootDir, folder).split(path.sep).filter(Boolean)) {
    current = path.join(current, part);
    links.push(current);
  }
  return links.some((link) => lstatOrNull(link)?.isSymbolicLink());
}

function findOnlyCategory(rootDir, folder) {
  const parts = path.relative(rootDir, folder).split(path.sep);
  if (parts.some((part) => part.startsWith('.'))) return WHY.hidden;
  if (parts.length >= 2) return WHY.nested;
  return null;
}

function daemonOnlyCategory(rootDir, folder, entry) {
  if (crossesSymlink(rootDir, folder)) return WHY.symlink;
  const hasErrors = (entry.errors ?? []).length > 0;
  if (hasErrors && !fs.existsSync(path.join(folder, SKILL_FILE))) return WHY.noSkillMd;
  return null;
}

// Classifies the differences between find's SKILL.md files and the daemon's entries for one root.
function classifyRoot(root, foundFiles, entries) {
  const rootDir = path.resolve(root.path);
  const found = new Set(foundFiles.map(folderOf));
  const listed = new Set(entries.map((entry) => folderOf(entry.path)));
  const explained = new Map();
  const unexplained = [];
  const explain = (category, folder) => explained.set(category, [...(explained.get(category) ?? []), folder]);
  for (const folder of found) {
    if (listed.has(folder)) continue;
    const category = findOnlyCategory(rootDir, folder);
    if (category) explain(category, folder);
    else unexplained.push(`find lists ${path.join(folder, SKILL_FILE)} and the daemon does not`);
  }
  for (const entry of entries) {
    const folder = folderOf(entry.path);
    if (found.has(folder)) continue;
    const category = daemonOnlyCategory(rootDir, folder, entry);
    if (category) explain(category, folder);
    else unexplained.push(`the daemon lists ${folder} and find does not`);
  }
  if (entries.length !== root.skill_count) {
    unexplained.push(`skill_count ${root.skill_count} differs from its ${entries.length} listed entries`);
  }
  const withErrors = entries.filter((entry) => (entry.errors ?? []).length > 0).length;
  if (withErrors !== root.error_count) {
    unexplained.push(`error_count ${root.error_count} differs from its ${withErrors} entries with errors`);
  }
  return { find: foundFiles.length, daemon: root.skill_count, errors: root.error_count, explained, unexplained };
}

function countsRow(root, result) {
  const explainedTotal = [...result.explained.values()].reduce((sum, list) => sum + list.length, 0);
  return [root.id, root.path, result.find, result.daemon, result.errors, explainedTotal, result.unexplained.length];
}

function printTable(header, rows) {
  const widths = header.map((title, column) =>
    Math.max(title.length, ...rows.map((row) => String(row[column]).length)),
  );
  const line = (cells) => cells.map((cell, column) => String(cell).padEnd(widths[column])).join('  ');
  say(line(header));
  for (const row of rows) say(line(row));
}

async function runCounts(dataDir) {
  const { roots, skills } = await rpc(dataDir, 'skills.list');
  const results = roots.map((root) => ({
    root,
    result: classifyRoot(
      root,
      findSkillFiles(root.path),
      skills.filter((entry) => entry.root_id === root.id),
    ),
  }));
  printTable(
    ['root', 'path', 'find', 'daemon', 'errors', 'explained', 'unexplained'],
    results.map(({ root, result }) => countsRow(root, result)),
  );
  for (const { root, result } of results) {
    for (const [category, folders] of result.explained) {
      say(`${root.path}: ${folders.length} x ${category}`);
      for (const folder of folders.slice(0, 3)) say(`    e.g. ${folder}`);
    }
  }
  const unexplained = results.flatMap(({ root, result }) =>
    result.unexplained.map((message) => `${root.path}: ${message}`),
  );
  for (const message of unexplained) say(`UNEXPLAINED ${message}`);
  expect(unexplained.length === 0, `${unexplained.length} difference(s) have no category`);
  say(`counts: ${results.length} roots, every difference explained`);
}

// ---------- parity ----------

const SKILLS_REF_CODE = [
  'import json, sys',
  'from pathlib import Path',
  'from skills_ref.validator import validate',
  'verdicts = []',
  'for folder in json.load(sys.stdin):',
  '    try:',
  '        errors = validate(Path(folder))',
  '    except Exception as error:',
  '        errors = [f"{type(error).__name__}: {error}"]',
  '    verdicts.append({"path": folder, "errors": errors})',
  'json.dump(verdicts, sys.stdout)',
].join('\n');

// One Python process validates every folder, so the interpreter starts and the pinned package resolves once.
function skillsRefVerdicts(folders) {
  const result = spawnSync('uvx', ['--from', SKILLS_REF, 'python', '-c', SKILLS_REF_CODE], {
    input: JSON.stringify(folders),
    encoding: 'utf8',
    maxBuffer: 1 << 30,
    timeout: STAGE_TIMEOUT_MS,
  });
  if (result.error?.code === 'ENOENT') throw new UsageError('uvx is not on PATH; install uv to run parity');
  if (result.error) throw result.error;
  expect(result.status === 0, `skills-ref batch failed: ${result.stderr.trim().split('\n').slice(-3).join(' | ')}`);
  const verdicts = JSON.parse(result.stdout);
  expect(verdicts.length === folders.length, 'skills-ref returned a different number of verdicts');
  return verdicts.map((verdict) => verdict.errors);
}

async function runParity(dataDir) {
  const { skills } = await rpc(dataDir, 'skills.list');
  const refErrors = skillsRefVerdicts(skills.map((entry) => folderOf(entry.path)));
  const mismatches = [];
  let valid = 0;
  skills.forEach((entry, index) => {
    const refValid = refErrors[index].length === 0;
    const daemonErrors = entry.errors ?? [];
    if (refValid) valid += 1;
    if (refValid === (daemonErrors.length === 0)) return;
    const daemonSaid = daemonErrors.length === 0 ? 'no errors' : daemonErrors.map((error) => error.code).join(', ');
    const refSaid = refValid ? 'valid' : refErrors[index].join('; ');
    mismatches.push(`${folderOf(entry.path)}: daemon ${daemonSaid}; skills-ref ${refSaid}`);
  });
  for (const mismatch of mismatches) say(`MISMATCH ${mismatch}`);
  say(
    `parity: ${skills.length} skill entries; skills-ref valid ${valid}, invalid ${skills.length - valid}; ` +
      `${mismatches.length} mismatch(es)`,
  );
  expect(mismatches.length === 0, `${mismatches.length} verdict mismatch(es) with skills-ref`);
}

// ---------- IPC ----------

function readToken(dataDir) {
  try {
    return fs.readFileSync(path.join(dataDir, 'daemon.token'), 'utf8').trim();
  } catch {
    throw new Failure(`no daemon token in ${dataDir}; a daemon must be running on that data directory`);
  }
}

function socketFile(dataDir) {
  const file = path.join(dataDir, 'ipc', 'daemon.sock');
  expect(
    Buffer.byteLength(file) <= SOCKET_PATH_LIMIT,
    `the socket path is ${Buffer.byteLength(file)} bytes; use a shorter data directory`,
  );
  return file;
}

// A method runs on a session that asks for the capability it belongs to. The daemon grants health
// to every session, so shutdown and health need no more.
function capabilityFor(method) {
  if (method.startsWith('skills.')) return 'skills';
  if (method.startsWith('projects.')) return 'projects';
  if (method.startsWith('tasks.')) return 'tasks';
  return 'health';
}

function encodeFrame(message) {
  const body = Buffer.from(JSON.stringify(message), 'utf8');
  const header = Buffer.alloc(6);
  header.writeUInt16BE(PROTOCOL_VERSION, 0);
  header.writeUInt32BE(body.length, 2);
  return Buffer.concat([header, body]);
}

async function* decodeFrames(socket) {
  let pending = Buffer.alloc(0);
  for await (const chunk of socket) {
    pending = Buffer.concat([pending, chunk]);
    while (pending.length >= 6) {
      const length = pending.readUInt32BE(2);
      if (pending.length < 6 + length) break;
      const body = pending.subarray(6, 6 + length);
      pending = pending.subarray(6 + length);
      yield JSON.parse(body.toString('utf8'));
    }
  }
  throw new Failure('the daemon closed the connection');
}

function connect(file) {
  return new Promise((resolve, reject) => {
    const socket = net.createConnection(file);
    socket.once('connect', () => resolve(socket));
    socket.once('error', reject);
  });
}

// One connection per call, as the daemon expects. The approver secret, when given, is proved in
// the handshake, and the daemon's welcome must say it was accepted. The secret is never printed.
async function rpc(dataDir, method, params = {}, { approver = null } = {}) {
  const token = readToken(dataDir);
  const socket = await connect(socketFile(dataDir)).catch((error) => {
    throw new Failure(`no daemon answers on ${dataDir} (${error.code ?? error.message})`);
  });
  const timeoutMs = method === 'skills.stage' ? STAGE_TIMEOUT_MS : RPC_TIMEOUT_MS;
  socket.setTimeout(timeoutMs, () => socket.destroy(new Failure(`${method}: no reply within ${timeoutMs / 1000}s`)));
  const frames = decodeFrames(socket);
  try {
    const handshake = { token, versions: [PROTOCOL_VERSION], capabilities: [capabilityFor(method)], max_body: MAX_BODY };
    if (approver) handshake.approver = approver;
    socket.write(encodeFrame({ jsonrpc: '2.0', id: 1, method: 'handshake', params: handshake }));
    const welcome = (await frames.next()).value;
    if (welcome.error) {
      throw new Failure(`the daemon refused the handshake: ${welcome.error.message} (code ${welcome.error.code})`);
    }
    if (approver) expect(welcome.result?.approver === true, `the daemon did not accept the approver secret for ${method}`);
    socket.write(encodeFrame({ jsonrpc: '2.0', id: 2, method, params }));
    const reply = (await frames.next()).value;
    if (reply.error) throw new Failure(`${method} failed: ${reply.error.message} (code ${reply.error.code})`);
    return reply.result;
  } finally {
    socket.destroy();
  }
}

// ---------- daemon lifecycle ----------

const hasExited = (child) => child.exitCode !== null || child.signalCode !== null;

function waitForExit(child, ms) {
  if (hasExited(child)) return Promise.resolve(true);
  return new Promise((resolve) => {
    const onExit = () => {
      clearTimeout(timer);
      resolve(true);
    };
    const timer = setTimeout(() => {
      child.removeListener('exit', onExit);
      resolve(false);
    }, ms);
    child.once('exit', onExit);
  });
}

function signalGroup(child, signal) {
  try {
    process.kill(-child.pid, signal);
  } catch {
    // The group is already gone.
  }
}

// Starts a daemon the way the desktop host does: --approver-stdin, and the secret written to stdin.
// The secret is generated here, so only this script holds it.
async function startDaemon({ daemonBin, dataDir, env, logPath, scope }) {
  const approver = randomBytes(32).toString('hex');
  const log = fs.openSync(logPath, 'a', 0o600);
  const child = spawn(daemonBin, ['--data-dir', dataDir, '--approver-stdin'], {
    env,
    detached: true,
    stdio: ['pipe', log, log],
  });
  fs.closeSync(log);
  let startError = null;
  child.once('error', (error) => {
    startError = error;
  });
  child.stdin.on('error', () => {});
  child.stdin.end(`${approver}\n`);
  scope.add(() => stopDaemon(child, dataDir));
  const deadline = Date.now() + READY_TIMEOUT_MS;
  for (;;) {
    if (startError) throw new Failure(`cannot start ${daemonBin}: ${startError.message}`);
    if (hasExited(child)) throw new Failure(`the daemon exited before it answered; see ${logPath}`);
    if (fs.existsSync(path.join(dataDir, 'daemon.token')) && fs.existsSync(socketFile(dataDir))) {
      try {
        await rpc(dataDir, 'health');
        return approver;
      } catch {
        // The socket exists before the daemon answers, so keep polling.
      }
    }
    expect(Date.now() < deadline, `the daemon did not answer within ${READY_TIMEOUT_MS / 1000}s; see ${logPath}`);
    await sleep(250);
  }
}

async function stopDaemon(child, dataDir) {
  if (child.pid === undefined || hasExited(child)) return;
  await rpc(dataDir, 'shutdown').catch(() => {});
  if (await waitForExit(child, STOP_TIMEOUT_MS)) return;
  signalGroup(child, 'SIGTERM');
  if (await waitForExit(child, 5_000)) return;
  signalGroup(child, 'SIGKILL');
  await waitForExit(child, 5_000);
}

function daemonEnv(extra) {
  const env = { ...process.env, ...extra };
  // The daemon's own launcher removes this marker too, so a daemon started from an agent does not
  // match that agent's process cleanup.
  delete env.MCAO_RUN;
  return env;
}

function printLogTail(logPath) {
  try {
    const lines = fs.readFileSync(logPath, 'utf8').trimEnd().split('\n');
    say(`daemon output (last 20 lines of ${logPath}):`);
    for (const line of lines.slice(-20)) say(`  ${line}`);
  } catch {
    // No log was written.
  }
}

// ---------- cleanup on every exit path ----------

// Runs registered actions last-in first-out, once. A signal, an uncaught error and the normal end
// all reach the same drain, so a second caller waits for the first.
class CleanupScope {
  constructor() {
    this.actions = [];
    this.drained = null;
  }

  add(action) {
    this.actions.push(action);
  }

  run() {
    this.drained ??= (async () => {
      while (this.actions.length > 0) {
        const action = this.actions.pop();
        try {
          await action();
        } catch (error) {
          process.stderr.write(`cleanup: ${error.message}\n`);
        }
      }
    })();
    return this.drained;
  }
}

function watchForExit(scope) {
  for (const signal of SIGNALS) {
    process.once(signal, () => {
      scope.run().finally(() => process.exit(128 + os.constants.signals[signal]));
    });
  }
  process.once('uncaughtException', (error) => {
    process.stderr.write(`skills-acceptance: ${error.stack ?? error}\n`);
    scope.run().finally(() => process.exit(1));
  });
}

// ---------- shared install helpers ----------

function installRootId(roots, dir) {
  const root = roots.find((candidate) => candidate.install_target && path.resolve(candidate.path) === dir);
  expect(root, `the daemon does not list ${dir} as an install target`);
  return root.id;
}

// The design's blocking rule: every error blocks an install except unexpected_fields.
async function stageAndInstall(dataDir, approver, source, rootId) {
  const staged = await rpc(dataDir, 'skills.stage', { source, targets: [rootId] }, { approver });
  const blocking = staged.errors.filter((error) => error.code !== 'unexpected_fields');
  expect(blocking.length === 0, `${staged.name} is refused: ${blocking.map((error) => error.code).join(', ')}`);
  const reply = await rpc(
    dataDir,
    'skills.install',
    { stage_id: staged.stage_id, overwrite: false, idempotency_key: randomUUID() },
    { approver },
  );
  expect(reply.installed.length === 1, `${staged.name} did not install exactly one copy`);
  return { staged, row: reply.installed[0] };
}

function git(cwd, args) {
  const result = spawnSync(
    'git',
    [
      '-c', 'user.name=skills-acceptance',
      '-c', 'user.email=skills-acceptance@example.invalid',
      '-c', 'commit.gpgsign=false',
      '-c', 'core.hooksPath=/dev/null',
      ...args,
    ],
    { cwd, encoding: 'utf8' },
  );
  expect(result.status === 0, `git ${args[0]} failed: ${result.stderr.trim()}`);
  return result.stdout.trim();
}

// A repository whose one commit holds the files that `populate` writes. Returns the commit SHA.
function makeRepo(dir, populate) {
  fs.mkdirSync(dir, { recursive: true });
  git(dir, ['init', '-q', '-b', 'main']);
  populate(dir);
  git(dir, ['add', '-A']);
  git(dir, ['commit', '-q', '-m', 'Add fixture']);
  return git(dir, ['rev-parse', 'HEAD']);
}

// ---------- roundtrip ----------

async function runRoundtrip(opts) {
  const daemonBin = requireExecutable(opts.daemonBin, '--daemon-bin');
  const work = makeTempRoot('mcao-sk-rt-');
  const scope = new CleanupScope();
  scope.add(() => fs.rmSync(work, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 }));
  watchForExit(scope);
  const home = path.join(work, 'home');
  const dataDir = path.join(work, 'data');
  const logPath = path.join(work, 'daemon.log');
  const rootDir = path.join(home, '.agents', 'skills');
  try {
    writeFiles(
      path.join(rootDir, 'existing-skill'),
      skillFiles('existing-skill', 'Skill the roundtrip must leave alone.', 'Existing body.', {
        'scripts/run.sh': { text: '#!/bin/sh\necho existing\n', mode: 0o755 },
      }),
    );
    const folderSource = path.join(work, 'src', 'fixture-folder-skill');
    writeFiles(
      folderSource,
      skillFiles('fixture-folder-skill', 'Fixture for the skills roundtrip. Installed and removed by the check.', 'Fixture body.', {
        'scripts/hello.sh': { text: '#!/bin/sh\necho hello\n', mode: 0o755 },
      }),
    );
    const repo = path.join(work, 'repo');
    const gitSubpath = 'skills/fixture-git-skill';
    const sha = makeRepo(repo, (dir) =>
      writeFiles(
        path.join(dir, gitSubpath),
        skillFiles('fixture-git-skill', 'Fixture pinned to a commit. Installed and removed by the check.', 'Fixture body.'),
      ),
    );
    const before = snapshotTree(rootDir);
    say(`roundtrip: root ${rootDir} digest ${digestOf(before)} before`);

    const approver = await startDaemon({ daemonBin, dataDir, env: daemonEnv({ HOME: home }), logPath, scope });
    const roots = (await rpc(dataDir, 'skills.list')).roots;
    const rootId = installRootId(roots, rootDir);

    const folder = await stageAndInstall(dataDir, approver, { kind: 'folder', path: folderSource }, rootId);
    expect(folder.staged.name === 'fixture-folder-skill', `the folder fixture is named ${folder.staged.name}`);
    expect(sameTree(folder.row.path, folderSource), 'the installed folder differs from the staged source');

    const gitSkill = await stageAndInstall(
      dataDir,
      approver,
      { kind: 'git', url: `file://${repo}`, subpath: gitSubpath },
      rootId,
    );
    expect(gitSkill.staged.commit === sha, `the git install resolved ${gitSkill.staged.commit}, not ${sha}`);
    expect(sameTree(gitSkill.row.path, path.join(repo, gitSubpath)), 'the installed git folder differs from the commit');

    const history = (await rpc(dataDir, 'skills.list')).history;
    expect(
      history.some((row) => row.name === 'fixture-folder-skill' && /^install/i.test(row.event)),
      'the audit history has no install row for the folder fixture',
    );
    expect(
      history.some((row) => row.name === 'fixture-git-skill' && /^install/i.test(row.event) && row.commit === sha),
      'the audit history has no install row with the pinned commit',
    );
    say(`roundtrip: install rows recorded, git commit ${sha}`);

    for (const [name, row] of [
      ['fixture-folder-skill', folder.row],
      ['fixture-git-skill', gitSkill.row],
    ]) {
      const reply = await rpc(
        dataDir,
        'skills.uninstall',
        { root_id: rootId, name, idempotency_key: randomUUID() },
        { approver },
      );
      expect(reply.removed.path === row.path, `uninstall of ${name} removed ${reply.removed.path}`);
    }
    const afterHistory = (await rpc(dataDir, 'skills.list')).history;
    expect(
      afterHistory.filter((row) => /^uninstall/i.test(row.event)).length >= 2,
      'the audit history has no uninstall rows for both fixtures',
    );

    const after = snapshotTree(rootDir);
    const changes = diffSnapshots(before, after);
    expect(changes.length === 0, `the root changed after install and uninstall:\n  ${changes.join('\n  ')}`);
    say(`roundtrip: root digest ${digestOf(after)} after uninstall, identical to before`);
    say('roundtrip: PASS');
    return 0;
  } catch (error) {
    printLogTail(logPath);
    throw error;
  } finally {
    await scope.run();
  }
}

// ---------- canary ----------

function resolveTreehouse() {
  const fromEnv = process.env.AGENT_ORCH_TREEHOUSE_PROGRAM;
  if (fromEnv) {
    if (!isExecutableFile(fromEnv)) throw new UsageError(`AGENT_ORCH_TREEHOUSE_PROGRAM ${fromEnv} is not executable`);
    return path.resolve(fromEnv);
  }
  const candidates = [
    path.join(HOME, '.local', 'bin', 'treehouse'),
    ...(process.env.PATH ?? '').split(path.delimiter).map((dir) => path.join(dir, 'treehouse')),
  ];
  const found = candidates.find(isExecutableFile);
  if (!found) throw new UsageError('treehouse is not found; set AGENT_ORCH_TREEHOUSE_PROGRAM');
  return path.resolve(found);
}

function canaryObjective(name) {
  return (
    `Use the skill named ${name}. Load it through your skill mechanism, then reply with only the Token line ` +
    `from its body. If no skill named ${name} is available to you, reply with only NONE. Do not search the ` +
    'filesystem, do not read any other file, and do not change any file.'
  );
}

function canaryContract(projectId, agent, level, name) {
  return {
    project_id: projectId,
    objective: canaryObjective(name),
    kind: 'Investigate',
    agent,
    dependencies: [],
    verification: 'None',
    delivery: 'ReportOnly',
    autonomy: 'WorkspaceWrites',
    max_retries: 0,
    max_repairs: 0,
    permission: level,
    profile: 'small',
    execution_target: 'local',
    ...(MODEL_SELECTION[agent] ? { model_selection: MODEL_SELECTION[agent] } : {}),
  };
}

// Polls until the task settles. A task that waits for input cannot be answered here, so it is cancelled.
async function waitForTask(dataDir, taskId, timeoutS) {
  const deadline = Date.now() + timeoutS * 1000;
  for (;;) {
    const { state } = await rpc(dataDir, 'tasks.get', { task_id: taskId });
    if (SETTLED.has(state)) return state;
    if (state === 'Waiting' || Date.now() >= deadline) {
      await rpc(dataDir, 'tasks.cancel', { task_id: taskId, idempotency_key: randomUUID() }).catch(() => {});
      return state === 'Waiting' ? 'Waiting' : 'Timeout';
    }
    await sleep(POLL_MS);
  }
}

// Session records under the real home, written since the run started, whose text holds the canary's name.
// The objective carries the name, so only this run's records match.
function findSessionRecords(agent, name, sinceMs) {
  const found = [];
  const walk = (dir, depth) => {
    let entries;
    try {
      entries = fs.readdirSync(dir, { withFileTypes: true });
    } catch {
      return;
    }
    for (const entry of entries) {
      const file = path.join(dir, entry.name);
      if (entry.isDirectory() && depth < TRANSCRIPT_MAX_DEPTH) walk(file, depth + 1);
      else if (entry.isFile() && fs.statSync(file).mtimeMs >= sinceMs) {
        const text = fs.readFileSync(file, 'utf8');
        if (text.includes(name)) found.push({ file, text });
      }
    }
  };
  walk(path.join(HOME, ...SESSION_DIRS[agent]), 0);
  return found;
}

function removeIfEmpty(dir) {
  if (fs.existsSync(dir) && fs.readdirSync(dir).length === 0) fs.rmdirSync(dir);
}

// Removes one session record and the folders it leaves empty, never the session root itself.
function removeTranscript(file, sessionRoot) {
  fs.rmSync(file, { force: true });
  for (let dir = path.dirname(file); dir.startsWith(sessionRoot + path.sep); dir = path.dirname(dir)) {
    try {
      fs.rmdirSync(dir);
    } catch {
      break;
    }
  }
}

// Uninstalls through the daemon. When the daemon cannot, the copy is removed directly, but only if
// it still holds this run's token, so a copy the person installed is never touched.
async function uninstallCanary(dataDir, approver, target, name) {
  try {
    await rpc(
      dataDir,
      'skills.uninstall',
      { root_id: target.rootId, name, idempotency_key: randomUUID() },
      { approver },
    );
  } catch (error) {
    const file = path.join(target.installedPath, SKILL_FILE);
    const ours = fs.existsSync(file) && fs.readFileSync(file, 'utf8').includes(target.token);
    if (!ours) throw error;
    fs.rmSync(target.installedPath, { recursive: true, force: true });
    say(`uninstall ${target.label}: the daemon refused (${error.message}); removed this run's copy directly`);
  }
}

async function runCanary(opts) {
  const { agent, level } = opts;
  const override = HOME_OVERRIDES[agent];
  if (process.env[override]) {
    throw new UsageError(`${override} is set; the matrix was observed with the default home. Unset it to run this canary`);
  }
  const daemonBin = requireExecutable(opts.daemonBin, '--daemon-bin');
  const treehouse = resolveTreehouse();
  const loadedWord = (loaded) => (loaded ? 'loaded' : 'not loaded');
  const targets = Object.keys(EXPECTED_LOADED[agent][level]).map((label) => ({
    label,
    dir: ROOT_PATHS[label],
    before: null,
    rootId: null,
    token: `CANARY-${label.toUpperCase()}-${randomBytes(4).toString('hex')}`,
    installedPath: null,
  }));
  const name = `mcao-canary-${randomBytes(3).toString('hex')}`;
  const work = makeTempRoot('mcao-sk-canary-');
  const scope = new CleanupScope();
  scope.add(() => fs.rmSync(work, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 }));
  watchForExit(scope);
  const logPath = path.join(work, 'daemon.log');
  const dataDir = path.join(work, 'data');
  const sessionRoot = path.join(HOME, ...SESSION_DIRS[agent]);
  const problems = [];
  for (const target of targets) {
    target.before = snapshotTree(target.dir);
    // A root and its parent that this run creates are removed again once they are empty.
    for (const dir of [path.dirname(target.dir), target.dir]) {
      if (lstatOrNull(dir) === null) scope.add(() => removeIfEmpty(dir));
    }
  }
  try {
    say(`canary: ${agent} at ${level}; daemon ${daemonBin}`);
    const repo = path.join(work, 'repo');
    makeRepo(repo, (dir) => writeFiles(dir, { 'README.md': { text: '# canary scratch repository\n' } }));
    const approver = await startDaemon({
      daemonBin,
      dataDir,
      env: daemonEnv({ AGENT_ORCH_TREEHOUSE_PROGRAM: treehouse }),
      logPath,
      scope,
    });
    const roots = (await rpc(dataDir, 'skills.list')).roots;
    const projectId = (await rpc(dataDir, 'projects.register', { path: repo })).id;
    for (const target of targets) {
      target.rootId = installRootId(roots, target.dir);
      const source = path.join(work, `source-${target.label}`, name);
      writeFiles(source, skillFiles(name, CANARY_DESCRIPTION, `Test canary.\n\nToken: ${target.token}`));
      const { row } = await stageAndInstall(dataDir, approver, { kind: 'folder', path: source }, target.rootId);
      target.installedPath = row.path;
      scope.add(() => uninstallCanary(dataDir, approver, target, name));
      say(`install ${target.label}: ${row.path}`);
    }
    const submittedAt = Date.now();
    const submitParams = { idempotency_key: randomUUID(), contract: canaryContract(projectId, agent, level, name) };
    // A fresh daemon refuses a model selection with Conflict until its agent catalog is read.
    let reply;
    for (let attempt = 1; ; attempt += 1) {
      try {
        reply = await rpc(dataDir, 'tasks.submit', submitParams);
        break;
      } catch (error) {
        if (attempt >= 30 || !String(error.message).includes('-32011')) throw error;
        await new Promise((resolve) => setTimeout(resolve, 2000));
      }
    }
    const taskId = reply.contract?.id ?? reply.id;
    const taskState = await waitForTask(dataDir, taskId, opts.timeoutS);
    say(`task ${taskId}: ${taskState}`);
    if (taskState !== 'Succeeded') problems.push(`the task ended ${taskState}; the session record is not conclusive`);
    const sessions = findSessionRecords(agent, name, submittedAt - TRANSCRIPT_SLACK_MS);
    for (const session of sessions) {
      if (!opts.keepTranscripts) scope.add(() => removeTranscript(session.file, sessionRoot));
    }
    for (const target of targets) {
      const wanted = EXPECTED_LOADED[agent][level][target.label];
      const files = sessions.filter((session) => session.text.includes(target.token)).map((session) => session.file);
      const observed = files.length > 0;
      const where = observed ? files.join(', ') : 'no session record holds the token';
      const verdict = wanted === observed ? 'ok' : 'MISMATCH';
      say(`${target.dir}: expected ${loadedWord(wanted)}, observed ${loadedWord(observed)}: ${verdict} (${where})`);
      if (wanted !== observed) problems.push(`${target.dir} is ${loadedWord(observed)}, the matrix says ${loadedWord(wanted)}`);
    }
  } catch (error) {
    printLogTail(logPath);
    throw error;
  } finally {
    await scope.run();
  }
  for (const target of targets) {
    const changes = diffSnapshots(target.before, snapshotTree(target.dir));
    say(`${target.dir}: ${changes.length === 0 ? 'byte-identical to before the run' : 'CHANGED'}`);
    if (changes.length > 0) problems.push(`${target.dir} changed:\n  ${changes.join('\n  ')}`);
  }
  expect(problems.length === 0, problems.join('\n'));
  say('canary: PASS');
  return 0;
}

// ---------- entry ----------

async function run(argv) {
  const opts = parseArgs(argv);
  if (opts.help) {
    process.stdout.write(opts.command ? COMMAND_HELP[opts.command] : TOP_HELP);
    return 0;
  }
  if (opts.command === 'counts' || opts.command === 'parity') {
    const dataDir = path.resolve(expandHome(opts.dataDir));
    if (opts.command === 'counts') await runCounts(dataDir);
    else await runParity(dataDir);
    return 0;
  }
  if (opts.command === 'roundtrip') return runRoundtrip(opts);
  return runCanary(opts);
}

run(process.argv.slice(2)).then(
  (code) => process.exit(code),
  (error) => {
    if (error instanceof UsageError) {
      process.stderr.write(`skills-acceptance: ${error.message}\nRun with --help for usage.\n`);
      process.exit(2);
    }
    process.stderr.write(`skills-acceptance: FAIL: ${error.message}\n`);
    process.exit(1);
  },
);
