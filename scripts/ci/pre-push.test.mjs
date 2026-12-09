import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import {
  CHECKS,
  GITLEAKS_VERSION,
  MD_LINT_VERSION,
  MIN_FREE_BYTES,
  UsageError,
  checkActionKinds,
  checkMigrations,
  ensureValidators,
  main,
  parseArgs,
  runCargoCheck,
  runDesktopTsc,
  runMarkdown,
  runSecrets,
  runValidators,
  selectCheck,
} from "./pre-push.mjs";

const ok = (stdout = "", stderr = "") => ({
  exit: 0,
  stdout,
  stderr,
  output: stdout || stderr,
  notFound: false,
  error: null,
});

const failRes = (exit, output = "", { notFound = false } = {}) => ({
  exit,
  stdout: "",
  stderr: output,
  output,
  notFound,
  error: notFound ? Object.assign(new Error("ENOENT"), { code: "ENOENT" }) : null,
});

test("parseArgs rejects unknown flag and unknown --skip name", () => {
  assert.throws(() => parseArgs(["--bogus"]), UsageError);
  assert.throws(() => parseArgs(["--skip", "x"]), UsageError);
  assert.throws(() => parseArgs(["--skip"]), UsageError);
  assert.throws(() => parseArgs(["--base"]), UsageError);
  assert.throws(() => parseArgs(["--base", ""]), UsageError);
  assert.throws(() => parseArgs(["--body-file", ""]), UsageError);
});

test("parseArgs accepts defaults, options, and repeated --skip", () => {
  const def = parseArgs([]);
  assert.equal(def.base, "origin/main");
  assert.equal(def.title, undefined);
  assert.equal(def.bodyFile, undefined);
  assert.deepEqual(def.skip, new Set());

  const parsed = parseArgs([
    "--base",
    "upstream/main",
    "--title",
    "feat(ci): DPES-1307 - Add script",
    "--body-file",
    "body.md",
    "--skip",
    "markdown",
    "--skip",
    "desktop-tsc",
  ]);
  assert.equal(parsed.base, "upstream/main");
  assert.equal(parsed.title, "feat(ci): DPES-1307 - Add script");
  assert.equal(parsed.bodyFile, "body.md");
  assert.deepEqual(parsed.skip, new Set(["markdown", "desktop-tsc"]));
});

test("selectCheck scope table across docs, Rust, Cargo, desktop, and src-tauri", () => {
  const always = ["secrets", "pr-metadata", "migrations", "action-kinds"];

  // Docs-only
  const docs = ["docs/readme.md"];
  for (const name of always) assert.deepEqual(selectCheck(name, docs), { applies: true, why: null });
  assert.deepEqual(selectCheck("markdown", docs), { applies: true, why: null });
  assert.deepEqual(selectCheck("cargo-check", docs), { applies: false, why: "no Rust or Cargo changes" });
  assert.deepEqual(selectCheck("desktop-tsc", docs), { applies: false, why: "no apps/desktop changes" });

  // Rust crate file
  const rust = ["crates/a/src/x.rs"];
  assert.deepEqual(selectCheck("markdown", rust), { applies: false, why: "no changed .md files" });
  assert.deepEqual(selectCheck("cargo-check", rust), { applies: true, why: null });
  assert.deepEqual(selectCheck("desktop-tsc", rust), { applies: false, why: "no apps/desktop changes" });

  // Cargo.lock at root
  assert.deepEqual(selectCheck("cargo-check", ["Cargo.lock"]), { applies: true, why: null });
  assert.deepEqual(selectCheck("cargo-check", ["crates/a/Cargo.toml"]), { applies: true, why: null });

  // apps/desktop TS file
  const desktop = ["apps/desktop/src/a.ts"];
  assert.deepEqual(selectCheck("cargo-check", desktop), { applies: false, why: "no Rust or Cargo changes" });
  assert.deepEqual(selectCheck("desktop-tsc", desktop), { applies: true, why: null });

  // apps/desktop/src-tauri only: excluded from both cargo-check and desktop-tsc
  const tauri = ["apps/desktop/src-tauri/src/x.rs", "apps/desktop/src-tauri/Cargo.toml"];
  assert.deepEqual(selectCheck("cargo-check", tauri), { applies: false, why: "no Rust or Cargo changes" });
  assert.deepEqual(selectCheck("desktop-tsc", tauri), { applies: false, why: "no apps/desktop changes" });
});

test("checkMigrations detects duplicate prefix in HEAD", () => {
  const problems = checkMigrations(["0200_a.sql", "0200_b.sql"], []);
  assert.deepEqual(problems, ["prefix 0200 is used by 0200_a.sql, 0200_b.sql"]);
});

test("checkMigrations detects collision with base", () => {
  const problems = checkMigrations(["0150_other.sql"], ["0150_github_placement_wait.sql"]);
  assert.equal(problems.length, 1);
  assert.match(problems[0], /0150_other\.sql collides with 0150_github_placement_wait\.sql/);
  assert.match(problems[0], /renumber 0150_other\.sql/);
});

test("checkMigrations allows gaps and rejects invalid filenames", () => {
  assert.deepEqual(
    checkMigrations(["0001_a.sql", "0003_b.sql"], ["0001_a.sql", "0003_b.sql"]),
    [],
  );
  const problems = checkMigrations(["0001_a.sql", "0003_b.sql", "bad.sql"], ["0001_a.sql", "0003_b.sql"]);
  assert.deepEqual(problems, ["bad.sql does not match NNNN_description.sql"]);
});

const sampleRust = `
impl ActionKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TaskPropose => "task.propose",
            Self::PrStopWatch => "pr.stop_watch",
        }
    }
}
`;

const makeRebuildSql = (kinds) => `
CREATE TABLE action_proposals_new (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL CHECK (kind IN
        (${kinds.map((k) => `'${k}'`).join(", ")})),
    state TEXT NOT NULL
);
`;

test("checkActionKinds passes when CHECK list covers all wire names plus extra names", () => {
  const migrations = new Map([
    ["0149_pr_stop_watch_kind.sql", makeRebuildSql(["task.propose", "pr.stop_watch", "delivery.request"])],
  ]);
  assert.deepEqual(checkActionKinds(sampleRust, migrations), []);
});

test("checkActionKinds reports missing wire name and migration file", () => {
  const migrations = new Map([
    ["0149_pr_stop_watch_kind.sql", makeRebuildSql(["task.propose"])],
  ]);
  const problems = checkActionKinds(sampleRust, migrations);
  assert.equal(problems.length, 1);
  assert.match(problems[0], /pr\.stop_watch/);
  assert.match(problems[0], /0149_pr_stop_watch_kind\.sql/);
});

test("checkActionKinds picks the latest rebuild migration", () => {
  const migrations = new Map([
    ["0139_old.sql", makeRebuildSql(["task.propose", "pr.stop_watch"])],
    ["0149_newer.sql", makeRebuildSql(["task.propose"])],
  ]);
  const problems = checkActionKinds(sampleRust, migrations);
  assert.equal(problems.length, 1);
  assert.match(problems[0], /pr\.stop_watch/);
  assert.match(problems[0], /0149_newer\.sql/);
});

test("checkActionKinds reports unreadable ActionKind::as_str", () => {
  const problems = checkActionKinds("pub enum ActionKind { Foo }\n", new Map());
  assert.deepEqual(problems, ["could not read ActionKind::as_str"]);
});

test("runValidators passes expected context, github, and synthetic body", async () => {
  const seen = [];
  const commits = [{ sha: "abcdef1234567890", commit: { message: "feat(ci): DPES-1307 - Add check" } }];

  const res = await runValidators({
    dir: "/unused",
    branch: "feat/DPES-1307_pre-push-check",
    commits,
    title: "feat(ci): DPES-1307 - Add check",
    bodyFile: undefined,
    loadValidator: async (name) => ({
      validate: async ({ context, github }) => {
        const paged = await github.paginate();
        seen.push({ name, context, paged });
      },
    }),
  });

  assert.equal(res.status, "PASS");
  assert.deepEqual(seen.map((s) => s.name), ["branch", "commits", "title"]);
  const pr = seen[0].context.payload.pull_request;
  assert.equal(pr.head.ref, "feat/DPES-1307_pre-push-check");
  assert.equal(pr.title, "feat(ci): DPES-1307 - Add check");
  assert.deepEqual(pr.labels, []);
  assert.equal(pr.user.type, "User");
  assert.match(pr.body, /provider: jira/);
  assert.deepEqual(seen[0].paged, commits);
  assert.deepEqual(seen[0].context.repo, { owner: "mc-innersource", repo: "motif-mcao" });
});

test("runValidators collects setFailed messages and thrown exceptions prefixed by validator name", async () => {
  const res = await runValidators({
    dir: "/unused",
    branch: "my-branch",
    commits: [],
    title: "bad title",
    bodyFile: "body.md",
    readFile: () => "incomplete body",
    loadValidator: async (name) => ({
      validate: async ({ core }) => {
        if (name === "branch") core.setFailed("Branch name does not follow the required convention");
        if (name === "commits") throw new Error("boom");
        if (name === "title") core.setFailed("PR title does not follow Conventional Commits format");
        if (name === "body") core.setFailed("Missing Workflow Runs");
      },
    }),
  });

  assert.equal(res.status, "FAIL");
  assert.deepEqual(res.messages, [
    "branch: Branch name does not follow the required convention",
    "commits: boom",
    "title: PR title does not follow Conventional Commits format",
    "body: Missing Workflow Runs",
  ]);
});

test("runValidators skips title and body validators when flags are omitted", async () => {
  const called = [];
  const res = await runValidators({
    dir: "/unused",
    branch: "feat/DPES-1307_pre-push-check",
    commits: [],
    title: undefined,
    bodyFile: undefined,
    loadValidator: async (name) => ({
      validate: async () => {
        called.push(name);
      },
    }),
  });

  assert.equal(res.status, "PASS");
  assert.deepEqual(called, ["branch", "commits"]);
});

test("ensureValidators extracts both SHAs, caches scripts, makes zero gh calls when warm, and rejects missing pins", () => {
  const cacheRoot = mkdtempSync(join(tmpdir(), "pre-push-validators-test-"));
  try {
    const workflowSha = "ed449b8ad620073467df187ec5b1b8d955888b20";
    const actionSha = "462fd120e9a056e2d036b41ed0006018a36f8f37";
    const callerWorkflow = `uses: mc-innersource/mc-ci-reusable-workflows/.github/workflows/pr-validate.yml@${workflowSha}\n`;
    const reusableWorkflow = `uses: mc-innersource/mc-ci-reusable-workflows/.github/actions/pr-validate@${actionSha}\n`;

    const ghCalls = [];
    const fakeRun = (cmd, args) => {
      assert.equal(cmd, "gh");
      ghCalls.push(args[1]);
      if (args[1].includes(`.github/workflows/pr-validate.yml?ref=${workflowSha}`)) {
        return ok(Buffer.from(reusableWorkflow, "utf8").toString("base64"));
      }
      if (args[1].includes(`?ref=${actionSha}`)) {
        return ok(Buffer.from("export const validate = () => {};\n", "utf8").toString("base64"));
      }
      return failRes(1, "unexpected path");
    };

    const dir = ensureValidators({
      run: fakeRun,
      readWorkflow: () => callerWorkflow,
      cacheRoot,
      pid: 4242,
    });
    assert.equal(dir, join(cacheRoot, actionSha));
    assert.equal(ghCalls.length, 6);
    assert.equal(readFileSync(join(dir, "package.json"), "utf8").trim(), '{"type":"module"}');

    // Warm cache: zero gh calls
    const warmCalls = [];
    const dir2 = ensureValidators({
      run: (cmd, args) => {
        warmCalls.push([cmd, args]);
        return failRes(1, "should not be called");
      },
      readWorkflow: () => callerWorkflow,
      cacheRoot,
    });
    assert.equal(dir2, dir);
    assert.equal(warmCalls.length, 0);

    // Missing workflow pin throws
    assert.throws(
      () => ensureValidators({ run: fakeRun, readWorkflow: () => "uses: other/repo@main\n", cacheRoot }),
      /reusable workflow pin not found/,
    );

    // Missing action pin throws
    assert.throws(
      () =>
        ensureValidators({
          run: () => ok(Buffer.from("uses: something/else@main\n", "utf8").toString("base64")),
          readWorkflow: () =>
            "uses: mc-innersource/mc-ci-reusable-workflows/.github/workflows/pr-validate.yml@1111111111111111111111111111111111111111\n",
          cacheRoot,
        }),
      /action pin not found/,
    );

    // Missing gh throws
    assert.throws(
      () =>
        ensureValidators({
          run: () => failRes(1, "", { notFound: true }),
          readWorkflow: () =>
            "uses: mc-innersource/mc-ci-reusable-workflows/.github/workflows/pr-validate.yml@2222222222222222222222222222222222222222\n",
          cacheRoot,
        }),
      /gh is not installed/,
    );
  } finally {
    rmSync(cacheRoot, { recursive: true, force: true });
  }
});

test("runCargoCheck enforces 30 GiB disk guard and invokes cargo check when space suffices", () => {
  const called = [];
  const blocked = runCargoCheck({
    run: (cmd, args) => {
      called.push([cmd, args]);
      return ok();
    },
    homeDir: "/fake-home",
    freeBytes: () => MIN_FREE_BYTES - 1,
  });
  assert.equal(blocked.status, "FAIL");
  assert.deepEqual(blocked.messages, ["under 30 GiB free; free disk space before building"]);
  assert.equal(called.length, 0);

  let seenEnv;
  const passed = runCargoCheck({
    run: (cmd, args, opts) => {
      called.push([cmd, args]);
      seenEnv = opts.env;
      return ok();
    },
    homeDir: "/fake-home",
    env: {},
    freeBytes: () => MIN_FREE_BYTES,
  });
  assert.equal(passed.status, "PASS");
  assert.deepEqual(called, [["cargo", ["check", "--locked", "--workspace", "--tests"]]]);
  assert.equal(seenEnv.CARGO_TARGET_DIR, join("/fake-home", "cargo-target", "motif-mcao"));

  const failed = runCargoCheck({
    run: () => failRes(101, "error[E0425]: cannot find value `x`\nerror: could not compile"),
    homeDir: "/fake-home",
    freeBytes: () => MIN_FREE_BYTES,
  });
  assert.equal(failed.status, "FAIL");
  assert.deepEqual(failed.messages, ["error[E0425]: cannot find value `x`", "error: could not compile"]);
});

test("runDesktopTsc fails when node_modules is missing and runs npx tsc -b when present", () => {
  const missing = runDesktopTsc({
    run: () => {
      throw new Error("should not run");
    },
    exists: () => false,
  });
  assert.equal(missing.status, "FAIL");
  assert.match(missing.messages[0], /run npm ci in apps\/desktop/);

  const calls = [];
  const passed = runDesktopTsc({
    run: (cmd, args, opts) => {
      calls.push({ cmd, args, cwd: opts.cwd });
      return ok();
    },
    exists: () => true,
  });
  assert.equal(passed.status, "PASS");
  assert.deepEqual(calls, [{ cmd: "npx", args: ["tsc", "-b"], cwd: join("apps", "desktop") }]);
});

test("runMarkdown invokes pinned markdownlint-cli and reports MD034 failures", () => {
  const calls = [];
  const res = runMarkdown(["docs/a.md", "src/x.rs"], {
    exists: () => true,
    run: (cmd, args) => {
      calls.push([cmd, args]);
      return failRes(1, "docs/a.md:3 MD034/no-bare-urls Bare URL used");
    },
  });
  assert.equal(res.status, "FAIL");
  assert.deepEqual(calls, [
    [
      "npx",
      [
        "--yes",
        `markdownlint-cli@${MD_LINT_VERSION}`,
        "--config",
        ".github/linters/.markdown-lint.yml",
        "docs/a.md",
      ],
    ],
  ]);
  assert.match(res.messages[0], /MD034/);
  assert.match(res.messages[0], /docs\/a\.md/);
});

test("runSecrets reports missing gitleaks", () => {
  const missing = runSecrets("origin/main", {
    run: (cmd) => (cmd === "gitleaks" ? failRes(1, "", { notFound: true }) : ok()),
  });
  assert.equal(missing.status, "FAIL");
  assert.deepEqual(missing.messages, ["gitleaks is not installed; install it and rerun"]);
});

test("runSecrets scans a clean clone of HEAD and removes its temp dirs on success", () => {
  const made = [];
  const removed = [];
  const calls = [];
  const warnings = [];
  const res = runSecrets("origin/main", {
    homeDir: "/fake-home",
    makeTempDir: () => {
      const dir = `/tmp/fake-${made.length}`;
      made.push(dir);
      return dir;
    },
    removeDir: (p) => removed.push(p),
    log: (m) => warnings.push(m),
    run: (cmd, args) => {
      calls.push([cmd, args]);
      if (cmd === "gitleaks" && args[0] === "version") return ok(`${GITLEAKS_VERSION}\n`);
      if (cmd === "git" && args[0] === "rev-parse") return ok("deadbeef\n");
      return ok();
    },
  });
  assert.equal(res.status, "PASS");
  assert.deepEqual(warnings, []);
  const [, scan] = calls.find(([cmd, args]) => cmd === "node" && args[1] === "scan");
  assert.equal(scan[scan.indexOf("--repo") + 1], made[0]);
  assert.deepEqual(removed.sort(), [...made].sort());
});

test("runSecrets keeps the gate report on failure and names where it is", () => {
  const made = [];
  const removed = [];
  const res = runSecrets("origin/main", {
    homeDir: "/fake-home",
    makeTempDir: () => {
      const dir = `/tmp/fake-${made.length}`;
      made.push(dir);
      return dir;
    },
    removeDir: (p) => removed.push(p),
    log: () => {},
    run: (cmd, args) => {
      if (cmd === "gitleaks" && args[0] === "version") return ok(`${GITLEAKS_VERSION}\n`);
      if (cmd === "node" && args[1] === "scan") return failRes(1, "trivy reported findings");
      if (cmd === "git" && args[0] === "rev-parse") return ok("deadbeef\n");
      return ok();
    },
  });
  assert.equal(res.status, "FAIL");
  assert.deepEqual(res.messages, [
    `security gate exit 1: trivy reported findings; report kept at ${join(made[1], "security-gate-report.json")}`,
  ]);
  assert.deepEqual(removed, [made[0]]);
});

test("runSecrets reports a version mismatch, gitleaks findings, and a failed scanner install", () => {
  const warnings = [];
  const res = runSecrets("origin/main", {
    homeDir: "/fake-home",
    makeTempDir: () => "/tmp/unused",
    removeDir: () => {},
    log: (m) => warnings.push(m),
    run: (cmd, args) => {
      if (cmd === "gitleaks" && args[0] === "version") return ok("8.29.0\n");
      if (cmd === "gitleaks" && args[0] === "git") return failRes(1, "leaks found: 1");
      if (cmd === "node" && args[1] === "install") return failRes(1, "download failed: HTTP 503");
      return ok();
    },
  });
  assert.equal(res.status, "FAIL");
  assert.match(warnings[0], /WARN gitleaks 8\.29\.0 differs from CI's 8\.30\.1/);
  assert.deepEqual(res.messages, [
    "gitleaks exit 1: leaks found: 1",
    "could not install scanners: download failed: HTTP 503",
  ]);
});

test("main exit codes, summary, --skip, usage error, and fetch/base-ref handling", async () => {
  const gitStub = ({ fetchExit = 0, refExit = 0, diffOut = "docs/guide.md\0" } = {}) => (cmd, args) => {
    assert.equal(cmd, "git");
    if (args[0] === "fetch") return fetchExit === 0 ? ok() : failRes(1, "offline");
    if (args[0] === "rev-parse") return refExit === 0 ? ok("abc123\n") : failRes(1, "not found");
    if (args[0] === "diff") return ok(diffOut);
    return failRes(1, `unexpected git ${args.join(" ")}`);
  };

  // Usage error -> exit 2
  const errLines = [];
  const usageCode = await main(["--skip", "nonsense"], {
    run: gitStub(),
    log: () => {},
    errorLog: (l) => errLines.push(l),
  });
  assert.equal(usageCode, 2);
  assert.ok(errLines.some((l) => l.includes("Usage:")));

  // Missing base ref -> FAIL all + exit 1
  const missingRefLines = [];
  const missingRefCode = await main([], {
    run: gitStub({ fetchExit: 1, refExit: 1 }),
    log: (l) => missingRefLines.push(l),
  });
  assert.equal(missingRefCode, 1);
  assert.ok(missingRefLines.includes("WARN fetch failed; using local origin/main"));
  assert.ok(missingRefLines.includes("FAIL all: base ref origin/main not found"));

  // Docs-only pass with --skip markdown and non-fatal fetch failure -> exit 0
  const passLines = [];
  const passRunners = Object.fromEntries(CHECKS.map((c) => [c, () => ({ status: "PASS" })]));
  const passCode = await main(["--skip", "markdown"], {
    run: gitStub({ fetchExit: 1, diffOut: "docs/guide.md\0" }),
    log: (l) => passLines.push(l),
    runners: passRunners,
  });
  assert.equal(passCode, 0);
  assert.ok(passLines.includes("WARN fetch failed; using local origin/main"));
  assert.ok(passLines.includes("SKIP markdown: skipped by --skip"));
  assert.ok(passLines.includes("SKIP cargo-check: no Rust or Cargo changes"));
  assert.ok(passLines.includes("SKIP desktop-tsc: no apps/desktop changes"));
  assert.ok(passLines.includes("pre-push: 4 passed, 0 failed, 3 skipped"));

  // Any FAIL -> exit 1 with summary
  const failLines = [];
  const failCode = await main([], {
    run: gitStub({ diffOut: "docs/guide.md\0" }),
    log: (l) => failLines.push(l),
    runners: {
      ...passRunners,
      migrations: () => ({ status: "FAIL", messages: ["prefix 0200 is used by 0200_a.sql, 0200_b.sql"] }),
    },
  });
  assert.equal(failCode, 1);
  assert.ok(failLines.includes("FAIL migrations: prefix 0200 is used by 0200_a.sql, 0200_b.sql"));
  assert.ok(failLines.includes("pre-push: 4 passed, 1 failed, 2 skipped"));
});

test("main keeps deleted and non-ASCII paths in the check selection", async () => {
  const logs = [];
  const seen = [];
  const passAll = Object.fromEntries(CHECKS.map((c) => [c, () => ({ status: "PASS" })]));
  const code = await main([], {
    run: (cmd, args) => (args[0] === "diff" ? ok("crates/a/src/gone.rs\0docs/café.md\0") : ok("abc123\n")),
    log: (l) => logs.push(l),
    runners: {
      ...passAll,
      markdown: ({ changed }) => {
        seen.push(...changed);
        return { status: "PASS" };
      },
    },
  });
  assert.equal(code, 0);
  assert.deepEqual(seen, ["crates/a/src/gone.rs", "docs/café.md"]);
  assert.ok(logs.includes("PASS cargo-check"));
});
