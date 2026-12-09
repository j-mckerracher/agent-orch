import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, renameSync, rmSync, statfsSync, writeFileSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

export const CHECKS = [
  "secrets",
  "markdown",
  "pr-metadata",
  "migrations",
  "action-kinds",
  "cargo-check",
  "desktop-tsc",
];
export const MIGRATIONS_DIR = "crates/orchestrator-store/migrations";
export const ACTION_SRC = "crates/orchestrator-core/src/orchestrator_action.rs";
export const MD_LINT_VERSION = "0.49.1";
export const GITLEAKS_VERSION = "8.30.1";
export const MIN_FREE_BYTES = 30 * 1024 * 1024 * 1024;

export const SYNTHETIC_BODY =
  "<!-- ai-pr-review:work-items:start -->\n" +
  "primary:\n" +
  "  provider: jira\n" +
  "  id: DPES-0\n" +
  "  url: https://example.invalid\n" +
  "<!-- ai-pr-review:work-items:end -->";

const VALIDATOR_SCRIPTS = [
  "pr-helpers.js",
  "validate-body.js",
  "validate-branch.js",
  "validate-commits.js",
  "validate-title.js",
];
const VALIDATOR_CACHE_FILES = ["package.json", ...VALIDATOR_SCRIPTS];
const WORKFLOW_PIN_RE =
  /mc-innersource\/mc-ci-reusable-workflows\/\.github\/workflows\/pr-validate\.yml@([0-9a-f]{40})/i;
const ACTION_PIN_RE =
  /mc-ci-reusable-workflows\/\.github\/actions\/pr-validate@([0-9a-f]{40})/i;
const MIGRATION_FILE_RE = /^(\d{4})_.+\.sql$/;
const USAGE =
  "Usage: node scripts/ci/pre-push.mjs [--base REF] [--title TEXT] [--body-file PATH] [--skip CHECK]...\n" +
  `Checks: ${CHECKS.join(", ")}`;

export class UsageError extends Error {}

const pass = () => ({ status: "PASS" });
const fail = (messages) => ({
  status: "FAIL",
  messages: Array.isArray(messages) ? messages : [messages],
});

const normPath = (p) => p.replace(/\\/g, "/");

export const lastLines = (text, count = 20) => {
  if (!text) return [];
  const lines = String(text)
    .split(/\r?\n/)
    .map((l) => l.trimEnd())
    .filter((l) => l.length > 0);
  return lines.slice(-count);
};

// On Windows npm and npx are .cmd shims, which only cmd.exe runs, and cmd.exe re-parses the arguments: a file
// name such as "a&b.md" would start a second command. Run the npm CLI entry point through node instead.
// shortcut: assumes npm sits beside node.exe, as in standard Windows installs; resolve npm's prefix if a layout differs.
const npmCliEntry = (cmd) => join(dirname(process.execPath), "node_modules", "npm", "bin", `${cmd}-cli.js`);

export const defaultRun = (cmd, args = [], opts = {}) => {
  const viaNode = process.platform === "win32" && /^np[mx]$/.test(cmd);
  const entry = viaNode ? npmCliEntry(cmd) : null;
  if (entry !== null && !existsSync(entry)) {
    return { exit: 1, stdout: "", stderr: "", output: `${entry} not found`, notFound: true, error: null };
  }
  const res = spawnSync(viaNode ? process.execPath : cmd, viaNode ? [entry, ...args] : args, {
    cwd: opts.cwd,
    env: opts.env ?? process.env,
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
  });
  const notFound = res.error?.code === "ENOENT";
  const stdout = res.stdout ?? "";
  const stderr = res.stderr ?? "";
  const output =
    stdout && stderr
      ? `${stdout}${stdout.endsWith("\n") ? "" : "\n"}${stderr}`
      : stdout || stderr;
  const exit = res.error ? (res.status ?? 1) : (res.status ?? 1);
  return { exit, stdout, stderr, output, notFound, error: res.error ?? null };
};

export const parseArgs = (argv) => {
  const opts = {
    base: "origin/main",
    title: undefined,
    bodyFile: undefined,
    skip: new Set(),
  };
  const validChecks = new Set(CHECKS);

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    const nextVal = (flag) => {
      if (i + 1 >= argv.length) throw new UsageError(`missing value for ${flag}`);
      i += 1;
      return argv[i];
    };

    if (arg === "--base") {
      const val = nextVal("--base");
      if (!val) throw new UsageError("empty value for --base");
      opts.base = val;
    } else if (arg === "--title") {
      opts.title = nextVal("--title");
    } else if (arg === "--body-file") {
      const val = nextVal("--body-file");
      if (!val) throw new UsageError("empty value for --body-file");
      opts.bodyFile = val;
    } else if (arg === "--skip") {
      const check = nextVal("--skip");
      if (!validChecks.has(check)) {
        throw new UsageError(`unknown check for --skip: ${check}`);
      }
      opts.skip.add(check);
    } else {
      throw new UsageError(`unknown argument: ${arg}`);
    }
  }
  return opts;
};

export const selectCheck = (name, changed) => {
  const files = changed.map(normPath);
  if (
    name === "secrets" ||
    name === "pr-metadata" ||
    name === "migrations" ||
    name === "action-kinds"
  ) {
    return { applies: true, why: null };
  }
  if (name === "markdown") {
    return files.some((p) => p.endsWith(".md"))
      ? { applies: true, why: null }
      : { applies: false, why: "no changed .md files" };
  }
  if (name === "cargo-check") {
    const matches = files.some((p) => {
      if (p.startsWith("apps/desktop/src-tauri/")) return false;
      return (
        p.endsWith(".rs") ||
        p === "Cargo.toml" ||
        p.endsWith("/Cargo.toml") ||
        p === "Cargo.lock" ||
        p.endsWith("/Cargo.lock")
      );
    });
    return matches
      ? { applies: true, why: null }
      : { applies: false, why: "no Rust or Cargo changes" };
  }
  if (name === "desktop-tsc") {
    const matches = files.some(
      (p) => p.startsWith("apps/desktop/") && !p.startsWith("apps/desktop/src-tauri/"),
    );
    return matches
      ? { applies: true, why: null }
      : { applies: false, why: "no apps/desktop changes" };
  }
  throw new UsageError(`unknown check: ${name}`);
};

export const checkMigrations = (head, main, base = "origin/main") => {
  const problems = [];
  const headByPrefix = new Map();
  const mainSet = new Set(main);
  const mainByPrefix = new Map();

  for (const f of main) {
    const m = MIGRATION_FILE_RE.exec(f);
    if (!m) continue;
    const list = mainByPrefix.get(m[1]) ?? [];
    list.push(f);
    mainByPrefix.set(m[1], list);
  }

  for (const f of head) {
    const m = MIGRATION_FILE_RE.exec(f);
    if (!m) {
      problems.push(`${f} does not match NNNN_description.sql`);
      continue;
    }
    const list = headByPrefix.get(m[1]) ?? [];
    list.push(f);
    headByPrefix.set(m[1], list);
  }

  for (const [prefix, files] of headByPrefix.entries()) {
    if (files.length > 1) {
      problems.push(`prefix ${prefix} is used by ${files.join(", ")}`);
    }
  }

  for (const f of head) {
    if (mainSet.has(f)) continue;
    const m = MIGRATION_FILE_RE.exec(f);
    if (!m) continue;
    const baseFiles = mainByPrefix.get(m[1]) ?? [];
    for (const g of baseFiles) {
      if (g !== f) {
        problems.push(`${f} collides with ${g} on ${base}; renumber ${f}`);
      }
    }
  }

  return problems;
};

export const checkActionKinds = (actionSource, migrations) => {
  const lines = String(actionSource).split(/\r?\n/);
  const wire = [];
  let inAsStr = false;

  for (const line of lines) {
    if (!inAsStr) {
      if (line.includes("pub const fn as_str")) inAsStr = true;
      continue;
    }
    if (line === "    }") break;
    const m = /Self::\w+ => "([a-z_.]+)"/.exec(line);
    if (m) wire.push(m[1]);
  }

  if (wire.length === 0) return ["could not read ActionKind::as_str"];

  const entries =
    migrations instanceof Map ? [...migrations.entries()] : Object.entries(migrations);
  const rebuilds = entries
    .filter(([, text]) => String(text).includes("CREATE TABLE action_proposals_new"))
    .map(([name]) => name)
    .sort();

  if (rebuilds.length === 0) return ["no migration rebuilds action_proposals"];

  const latest = rebuilds[rebuilds.length - 1];
  const latestText = migrations instanceof Map ? migrations.get(latest) : migrations[latest];
  const m = /kind TEXT NOT NULL CHECK \(kind IN\s*\(([^)]*)\)/.exec(String(latestText));
  if (!m) return [`no kind CHECK list in ${latest}`];

  const allowed = new Set();
  for (const token of m[1].matchAll(/'([^']+)'/g)) {
    allowed.add(token[1]);
  }

  const missing = wire.filter((name) => !allowed.has(name));
  if (missing.length === 0) return [];
  return [
    `ActionKind ${missing.join(", ")} missing from the action_proposals CHECK in ${latest}; add a migration that rebuilds action_proposals (see 0149_pr_stop_watch_kind.sql)`,
  ];
};

const fetchGithubBase64File = (run, repoPath, ref) => {
  const r = run("gh", [
    "api",
    `repos/mc-innersource/mc-ci-reusable-workflows/contents/${repoPath}?ref=${ref}`,
    "--jq",
    ".content",
  ]);
  if (r.notFound) {
    throw new Error("gh is not installed; install and authenticate gh to run pr-metadata");
  }
  if (r.exit !== 0) {
    const detail = lastLines(r.output, 5).join(" | ");
    throw new Error(`gh api failed for ${repoPath}@${ref}${detail ? `: ${detail}` : ""}`);
  }
  return Buffer.from(r.stdout.replace(/\s+/g, ""), "base64").toString("utf8");
};

export const ensureValidators = ({
  run = defaultRun,
  readWorkflow = () => readFileSync(".github/workflows/pr-validate.yml", "utf8"),
  cacheRoot = join(homedir(), ".cache", "motif-mcao-pr-validate"),
  pid = process.pid,
} = {}) => {
  const workflow = readWorkflow();
  const rMatch = WORKFLOW_PIN_RE.exec(workflow);
  if (!rMatch) throw new Error("reusable workflow pin not found");
  const workflowSha = rMatch[1];

  // Cache the workflow-SHA -> action-SHA mapping alongside the action directory so a warm cache makes zero gh calls.
  const pinFile = join(cacheRoot, `workflow-${workflowSha}.sha`);
  let actionSha = null;
  if (existsSync(pinFile)) {
    const cached = readFileSync(pinFile, "utf8").trim();
    if (/^[0-9a-f]{40}$/i.test(cached)) actionSha = cached;
  }

  if (!actionSha) {
    const reusableText = fetchGithubBase64File(
      run,
      ".github/workflows/pr-validate.yml",
      workflowSha,
    );
    const aMatch = ACTION_PIN_RE.exec(reusableText);
    if (!aMatch) throw new Error("action pin not found");
    actionSha = aMatch[1];
  }

  const dir = join(cacheRoot, actionSha);
  const cacheComplete = VALIDATOR_CACHE_FILES.every((f) => existsSync(join(dir, f)));
  if (cacheComplete) {
    if (!existsSync(pinFile)) {
      mkdirSync(cacheRoot, { recursive: true });
      writeFileSync(pinFile, `${actionSha}\n`, "utf8");
    }
    return dir;
  }

  mkdirSync(cacheRoot, { recursive: true });
  const tmp = `${dir}.tmp-${pid}`;
  rmSync(tmp, { recursive: true, force: true });
  mkdirSync(tmp, { recursive: true });

  try {
    for (const file of VALIDATOR_SCRIPTS) {
      const content = fetchGithubBase64File(
        run,
        `.github/actions/pr-validate/scripts/${file}`,
        actionSha,
      );
      writeFileSync(join(tmp, file), content, "utf8");
    }
    writeFileSync(join(tmp, "package.json"), '{"type":"module"}\n', "utf8");
    rmSync(dir, { recursive: true, force: true });
    renameSync(tmp, dir);
    writeFileSync(pinFile, `${actionSha}\n`, "utf8");
    return dir;
  } catch (err) {
    rmSync(tmp, { recursive: true, force: true });
    throw err;
  }
};

export const runValidators = async ({
  dir,
  branch,
  commits,
  title,
  bodyFile,
  readFile = (p) => readFileSync(p, "utf8"),
  loadValidator = (name) => import(pathToFileURL(join(dir, `validate-${name}.js`)).href),
}) => {
  const body = bodyFile !== undefined ? readFile(bodyFile) : SYNTHETIC_BODY;
  const failures = [];
  let currentName = "";

  const core = {
    setFailed: (msg) => {
      failures.push(`${currentName}: ${msg}`);
    },
    error() {},
    info() {},
    warning() {},
  };
  const context = {
    payload: {
      pull_request: {
        title: title ?? "",
        body,
        labels: [],
        user: { type: "User" },
        head: { ref: branch },
        number: 0,
      },
    },
    repo: { owner: "mc-innersource", repo: "motif-mcao" },
  };
  const github = {
    paginate: async () => commits,
    rest: { pulls: { listCommits: {} } },
  };

  const names = ["branch", "commits"];
  if (title !== undefined) names.push("title");
  if (bodyFile !== undefined) names.push("body");

  for (const name of names) {
    currentName = name;
    try {
      const mod = await loadValidator(name);
      await mod.validate({ context, core, github });
    } catch (err) {
      failures.push(`${name}: ${err instanceof Error ? err.message : String(err)}`);
    }
  }

  return failures.length === 0 ? pass() : fail(failures);
};

export const runSecrets = (
  base,
  {
    run = defaultRun,
    homeDir = homedir(),
    makeTempDir = () => mkdtempSync(join(tmpdir(), "motif-mcao-pre-push-")),
    removeDir = (p) => rmSync(p, { recursive: true, force: true, maxRetries: 5 }),
    log = console.log,
  } = {},
) => {
  const failures = [];
  const v = run("gitleaks", ["version"]);
  if (v.notFound) {
    return fail("gitleaks is not installed; install it and rerun");
  }
  const seenVersion = v.stdout.trim();
  if (seenVersion !== GITLEAKS_VERSION) {
    log(`WARN gitleaks ${seenVersion} differs from CI's ${GITLEAKS_VERSION}`);
  }

  const r = run("gitleaks", [
    "git",
    "--config",
    ".github/linters/.gitleaks.toml",
    "--log-opts",
    `${base}..HEAD`,
    "--redact",
    "--no-banner",
    "--exit-code",
    "1",
    ".",
  ]);
  if (r.exit !== 0) {
    const tail = lastLines(r.output).join(" | ");
    failures.push(`gitleaks exit ${r.exit}${tail ? `: ${tail}` : ""}`);
  }

  // shortcut: reinstalls the scanners and the Trivy DB on every run; a reused cache goes stale (the gate refuses
  // Trivy data older than 24 h) or keeps an old pin. Add a freshness check before reuse if pushes get slow.
  const scanners = join(homeDir, ".cache", "motif-mcao-pre-push", "scanners");
  const inst = run("node", ["scripts/security/gate.mjs", "install", "--dest", scanners]);
  if (inst.exit !== 0) {
    const tail = lastLines(inst.output).join(" | ");
    return fail([...failures, `could not install scanners${tail ? `: ${tail}` : ""}`]);
  }

  const baseRev = run("git", ["rev-parse", base]);
  const headRev = run("git", ["rev-parse", "HEAD"]);
  if (baseRev.exit !== 0 || headRev.exit !== 0) {
    return fail([...failures, "could not resolve git revisions for security gate"]);
  }
  const baseSha = baseRev.stdout.trim();
  const headSha = headRev.stdout.trim();

  // The gate refuses a dirty tree, and a development checkout always holds ignored dependencies or build output,
  // so the scan runs on a disposable clone of the committed HEAD.
  const clone = makeTempDir();
  try {
    const cloned = run("git", ["clone", "--local", "--no-checkout", "--quiet", ".", clone]);
    const checkedOut = cloned.exit === 0 ? run("git", ["-C", clone, "checkout", "--quiet", "--detach", headSha]) : cloned;
    if (checkedOut.exit !== 0) {
      const tail = lastLines(checkedOut.output).join(" | ");
      failures.push(`could not check out HEAD for the security gate${tail ? `: ${tail}` : ""}`);
    } else {
      const evidence = makeTempDir();
      const g = run("node", [
        "scripts/security/gate.mjs",
        "scan",
        "--repo",
        clone,
        "--base",
        baseSha,
        "--head",
        headSha,
        "--scanners",
        scanners,
        "--evidence-dir",
        evidence,
      ]);
      if (g.exit !== 0) {
        const tail = lastLines(g.output).join(" | ");
        const report = join(evidence, "security-gate-report.json");
        failures.push(`security gate exit ${g.exit}${tail ? `: ${tail}` : ""}; report kept at ${report}`);
      } else {
        removeDir(evidence);
      }
    }
  } finally {
    removeDir(clone);
  }

  return failures.length === 0 ? pass() : fail(failures);
};

export const runMarkdown = (
  changed,
  { run = defaultRun, exists = existsSync } = {},
) => {
  const files = changed.map(normPath).filter((p) => p.endsWith(".md") && exists(p));
  if (files.length === 0) return pass();
  const r = run("npx", [
    "--yes",
    `markdownlint-cli@${MD_LINT_VERSION}`,
    "--config",
    ".github/linters/.markdown-lint.yml",
    ...files,
  ]);
  if (r.notFound) return fail("npx is not installed");
  if (r.exit === 0) return pass();
  const lines = lastLines(r.output, 200);
  return fail(lines.length > 0 ? lines : [`markdownlint failed with exit ${r.exit}`]);
};

const parseGitLogCommits = (raw) => {
  if (!raw) return [];
  return raw
    .split("\x1e")
    .map((entry) => entry.trim())
    .filter(Boolean)
    .map((entry) => {
      const sep = entry.indexOf("\x1f");
      if (sep === -1) return null;
      return {
        sha: entry.slice(0, sep).trim(),
        commit: { message: entry.slice(sep + 1).trimEnd() },
      };
    })
    .filter(Boolean);
};

export const runPrMetadata = async (
  opts,
  base,
  {
    run = defaultRun,
    ensure = () => ensureValidators({ run }),
    readFile = (p) => readFileSync(p, "utf8"),
    loadValidator,
  } = {},
) => {
  const dir = ensure();
  const branchRes = run("git", ["rev-parse", "--abbrev-ref", "HEAD"]);
  if (branchRes.exit !== 0) return fail("could not determine current branch");
  const branch = branchRes.stdout.trim();

  const logRes = run("git", ["log", `${base}..HEAD`, "--format=%H%x1f%B%x1e"]);
  if (logRes.exit !== 0) return fail(`could not read git log for ${base}..HEAD`);
  const commits = parseGitLogCommits(logRes.stdout);

  return runValidators({
    dir,
    branch,
    commits,
    title: opts.title,
    bodyFile: opts.bodyFile,
    readFile,
    loadValidator,
  });
};

const listSqlInTree = (run, ref) => {
  const r = run("git", ["ls-tree", "--name-only", `${ref}:${MIGRATIONS_DIR}`]);
  if (r.exit !== 0) {
    throw new Error(`could not list ${MIGRATIONS_DIR} at ${ref}`);
  }
  return r.stdout
    .split(/\r?\n/)
    .map((l) => basename(l.trim()))
    .filter((f) => f.endsWith(".sql"));
};

export const runMigrations = (base, { run = defaultRun } = {}) => {
  const head = listSqlInTree(run, "HEAD");
  const main = listSqlInTree(run, base);
  const problems = checkMigrations(head, main, base);
  return problems.length === 0 ? pass() : fail(problems);
};

export const runActionKinds = ({ run = defaultRun } = {}) => {
  const srcRes = run("git", ["show", `HEAD:${ACTION_SRC}`]);
  if (srcRes.exit !== 0) return fail(`could not read HEAD:${ACTION_SRC}`);
  const sqlFiles = listSqlInTree(run, "HEAD");
  const migrations = new Map();
  for (const name of sqlFiles) {
    const r = run("git", ["show", `HEAD:${MIGRATIONS_DIR}/${name}`]);
    if (r.exit !== 0) return fail(`could not read HEAD:${MIGRATIONS_DIR}/${name}`);
    migrations.set(name, r.stdout);
  }
  const problems = checkActionKinds(srcRes.stdout, migrations);
  return problems.length === 0 ? pass() : fail(problems);
};

export const getFreeBytes = (targetPath) => {
  const s = statfsSync(targetPath);
  return Number(s.bavail) * Number(s.bsize);
};

export const runCargoCheck = ({
  run = defaultRun,
  homeDir = homedir(),
  env = process.env,
  freeBytes = () => getFreeBytes(homeDir),
} = {}) => {
  const free = freeBytes();
  if (free < MIN_FREE_BYTES) {
    return fail("under 30 GiB free; free disk space before building");
  }
  const cargoEnv = {
    ...env,
    CARGO_TARGET_DIR: env.CARGO_TARGET_DIR || join(homeDir, "cargo-target", "motif-mcao"),
  };
  const r = run("cargo", ["check", "--locked", "--workspace", "--tests"], { env: cargoEnv });
  if (r.notFound) return fail("cargo is not installed");
  if (r.exit === 0) return pass();
  const tail = lastLines(r.output);
  return fail(tail.length > 0 ? tail : [`cargo check failed with exit ${r.exit}`]);
};

export const runDesktopTsc = ({
  run = defaultRun,
  exists = existsSync,
  desktopDir = join("apps", "desktop"),
} = {}) => {
  if (!exists(join(desktopDir, "node_modules"))) {
    return fail(
      "apps/desktop/node_modules missing; run npm ci in apps/desktop or pass --skip desktop-tsc",
    );
  }
  const r = run("npx", ["tsc", "-b"], { cwd: desktopDir });
  if (r.notFound) return fail("npx is not installed");
  if (r.exit === 0) return pass();
  const tail = lastLines(r.output);
  return fail(tail.length > 0 ? tail : [`tsc failed with exit ${r.exit}`]);
};

export const main = async (
  argv,
  {
    run = defaultRun,
    log = console.log,
    errorLog = console.error,
    runners,
  } = {},
) => {
  let opts;
  try {
    opts = parseArgs(argv);
  } catch (err) {
    if (err instanceof UsageError) {
      errorLog(err.message);
      errorLog(USAGE);
      return 2;
    }
    throw err;
  }

  const fetchRes = run("git", ["fetch", "origin", "main", "--quiet"]);
  if (fetchRes.exit !== 0) {
    log(`WARN fetch failed; using local ${opts.base}`);
  }

  const refRes = run("git", ["rev-parse", "--verify", "--quiet", `${opts.base}^{commit}`]);
  if (refRes.exit !== 0) {
    log(`FAIL all: base ref ${opts.base} not found`);
    return 1;
  }

  const diffRes = run("git", ["diff", "--name-only", "-z", "--no-renames", `${opts.base}...HEAD`]);
  if (diffRes.exit !== 0) {
    log(`FAIL all: git diff failed for ${opts.base}...HEAD`);
    return 1;
  }
  // NUL-delimited, so Git does not quote non-ASCII names. Deletions and both sides of a rename count, so a
  // removed Rust or TypeScript file still triggers its compile check.
  const changed = diffRes.stdout.split("\0").filter(Boolean);

  const checkRunners = {
    secrets: () => runSecrets(opts.base, { run, log }),
    markdown: () => runMarkdown(changed, { run }),
    "pr-metadata": () => runPrMetadata(opts, opts.base, { run }),
    migrations: () => runMigrations(opts.base, { run }),
    "action-kinds": () => runActionKinds({ run }),
    "cargo-check": () => runCargoCheck({ run }),
    "desktop-tsc": () => runDesktopTsc({ run }),
    ...runners,
  };

  const results = [];
  for (const name of CHECKS) {
    if (opts.skip.has(name)) {
      results.push({ name, status: "SKIP", why: "skipped by --skip" });
      continue;
    }
    const { applies, why } = selectCheck(name, changed);
    if (!applies) {
      results.push({ name, status: "SKIP", why });
      continue;
    }
    try {
      const res = await checkRunners[name]({ opts, changed });
      results.push({ name, ...res });
    } catch (err) {
      results.push({
        name,
        status: "FAIL",
        messages: [err instanceof Error ? err.message : String(err)],
      });
    }
  }

  let passed = 0;
  let failed = 0;
  let skipped = 0;

  for (const r of results) {
    if (r.status === "PASS") {
      passed += 1;
      log(`PASS ${r.name}`);
    } else if (r.status === "SKIP") {
      skipped += 1;
      log(`SKIP ${r.name}: ${r.why}`);
    } else {
      failed += 1;
      const msgs = r.messages?.length ? r.messages : ["failed"];
      for (const msg of msgs) {
        for (const line of String(msg).split(/\r?\n/)) {
          log(`FAIL ${r.name}: ${line}`);
        }
      }
    }
  }

  log(`pre-push: ${passed} passed, ${failed} failed, ${skipped} skipped`);
  return failed > 0 ? 1 : 0;
};

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  main(process.argv.slice(2)).then(
    (code) => {
      process.exitCode = code;
    },
    (err) => {
      console.error(err instanceof Error ? err.message : String(err));
      process.exitCode = 1;
    },
  );
}
