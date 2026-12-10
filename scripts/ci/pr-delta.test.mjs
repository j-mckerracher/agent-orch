import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { after, test } from "node:test";
import { fileURLToPath } from "node:url";
import {
  checkRun, deltaFilesFromGit, findLastGreenSha, groupsForDeltaFiles, shouldRunLintForDelta, shouldRunSecurityForDelta,
} from "./pr-delta.mjs";

const ALL = { engine: true, tauri: true, desktop: true, package: true, smoke: true };
const NONE = { engine: false, tauri: false, desktop: false, package: false, smoke: false };
const pick = (result) => Object.fromEntries(Object.keys(NONE).map((group) => [group, result[group]]));

const root = mkdtempSync(join(tmpdir(), "pr-delta-"));
after(() => rmSync(root, { recursive: true, force: true, maxRetries: 5 }));

const git = (cwd, ...args) =>
  execFileSync("git", ["-c", "user.name=ci", "-c", "user.email=ci@example.invalid", "-c", "commit.gpgsign=false", ...args], {
    cwd, encoding: "utf8",
  }).trim();

let repos = 0;
function newRepo() {
  const dir = join(root, `repo-${repos++}`);
  mkdirSync(dir);
  git(dir, "init", "-q");
  return dir;
}

// Writes the files, commits the whole working tree, and returns the new commit.
function commit(dir, files = {}) {
  for (const [path, body] of Object.entries(files)) {
    mkdirSync(dirname(join(dir, path)), { recursive: true });
    writeFileSync(join(dir, path), body);
  }
  git(dir, "add", "-A");
  git(dir, "commit", "-q", "--allow-empty", "-m", "change");
  return git(dir, "rev-parse", "HEAD");
}

// A pull request whose last green head is `green`. `prose` adds a Markdown file to it; `code` changes a crate file
// from `green` instead.
function pullRequest() {
  const dir = newRepo();
  const base = commit(dir, { "crates/a.rs": "1" });
  const green = commit(dir, { "docs/a.md": "1" });
  const prose = commit(dir, { "docs/b.md": "1" });
  git(dir, "checkout", "-q", green);
  const code = commit(dir, { "crates/a.rs": "2" });
  return { dir, base, green, prose, code };
}

const FUTURE = "2999-01-01T00:00:00Z";
const PAST = "1970-01-01T00:00:00Z";
const run = (head_sha, extra = {}) => ({
  id: 101, head_sha, conclusion: "success", created_at: FUTURE, pull_requests: [{ number: 7 }], ...extra,
});
const passed = (name, step) => ({ name, conclusion: "success", steps: [{ name: step, conclusion: "success" }] });
const lintJob = passed("lint / Lint repository", "Super-linter");
const macosSecurity = passed("security / security gate (macos-15)", "Scan pull request change set and full repository");
const windowsSecurity = passed("security / security gate (windows-2025)", "Scan pull request change set and full repository");
const runsResponse = (...workflow_runs) => runsWithJobs([lintJob, macosSecurity, windowsSecurity], ...workflow_runs);
const runsWithJobs = (jobs, ...workflow_runs) =>
  async (url) => ({
    ok: true,
    json: async () => (url.includes("/jobs?") ? { jobs } : { workflow_runs }),
  });

test("the delta lists the paths that differ from the last green commit, deleted ones included", () => {
  const dir = newRepo();
  const green = commit(dir, { "crates/a.rs": "1", "old.txt": "1" });
  rmSync(join(dir, "old.txt"));
  const head = commit(dir, { "apps/desktop/src/x.tsx": "1", "crates/a.rs": "2" });
  assert.deepEqual(deltaFilesFromGit(green, head, dir), ["apps/desktop/src/x.tsx", "crates/a.rs", "old.txt"]);
});

test("the same commit has an empty delta", () => {
  const dir = newRepo();
  const head = commit(dir, { "a.txt": "1" });
  assert.deepEqual(deltaFilesFromGit(head, head, dir), []);
});

test("a last green commit the head does not descend from, or a commit git does not know, has no delta", () => {
  const dir = newRepo();
  const base = commit(dir, { "a.txt": "1" });
  const green = commit(dir, { "b.txt": "1" });
  git(dir, "checkout", "-q", "-b", "rewritten", base);
  const head = commit(dir, { "c.txt": "1" });
  assert.equal(deltaFilesFromGit(green, head, dir), null, "a rewritten branch");
  assert.equal(deltaFilesFromGit("0".repeat(40), head, dir), null, "an unknown commit");
  assert.equal(deltaFilesFromGit("--output=refused.txt", head, dir), null, "an option, not a commit name");
});

const lookup = ({ dir, base, head, fetchImpl, allowSameSha = false }) =>
  findLastGreenSha({
    workflow: "ci.yml", repo: "o/r", branch: "feature", prNumber: "7", headSha: head, baseSha: base, allowSameSha,
    token: "t", cwd: dir, fetchImpl,
  });

test("the newest successful run of the pull request is the baseline", async () => {
  const { dir, base, green, code } = pullRequest();
  const found = await lookup({
    dir, base, head: code,
    fetchImpl: runsResponse(
      run(code),
      run(base, { conclusion: "failure" }),
      run(base, { pull_requests: [{ number: 8 }] }),
      run(green),
    ),
  });
  assert.equal(found, green);
});

test("a run is no baseline once its base commit was committed after it was created", async () => {
  const { dir, base, green, code } = pullRequest();
  const fetchImpl = runsResponse(run(green, { created_at: PAST }));
  assert.equal(await lookup({ dir, base, head: code, fetchImpl }), null);
});

test("a run the pull request is not linked to, or a failed lookup, is no baseline", async () => {
  const { dir, base, green, code } = pullRequest();
  const head = code;
  assert.equal(await lookup({ dir, base, head, fetchImpl: runsResponse(run(green, { pull_requests: [] })) }), null, "a fork or closed pull request");
  assert.equal(await lookup({ dir, base, head, fetchImpl: async () => ({ ok: false }) }), null, "an HTTP error");
  assert.equal(await lookup({ dir, base, head, fetchImpl: async () => { throw new Error("offline"); } }), null, "no network");
});

test("the head itself is a baseline only for a label change", async () => {
  const { dir, base, code } = pullRequest();
  assert.equal(await lookup({ dir, base, head: code, fetchImpl: runsResponse(run(code)) }), null);
  assert.equal(await lookup({ dir, base, head: code, fetchImpl: runsResponse(run(code)), allowSameSha: true }), code);
});

test("a delta of code or of prose reaches the gates it touches, and a crate reaches its engine, Tauri and package gates", () => {
  assert.deepEqual(pick(groupsForDeltaFiles(["apps/desktop/src/ui/App.tsx"])), { ...NONE, desktop: true }, "frontend only");
  assert.deepEqual(
    pick(groupsForDeltaFiles(["crates/orchestrator-git/src/lib.rs"])),
    { ...NONE, engine: true, tauri: true, package: true },
    "crates only",
  );
  assert.deepEqual(pick(groupsForDeltaFiles(["apps/desktop/src-tauri/src/main.rs"])), { ...NONE, tauri: true, package: true }, "Tauri host only");
  assert.deepEqual(
    pick(groupsForDeltaFiles(["crates/orchestrator-local-usage/src/lib.rs"])),
    { ...NONE, engine: true, tauri: true, package: true, smoke: true },
    "the usage crate also reaches the smoke step",
  );
  assert.deepEqual(
    pick(groupsForDeltaFiles(["apps/desktop/src-tauri/sidecars/treehouse/manifest.json"])),
    { ...NONE, engine: true, tauri: true, package: true },
    "the treehouse sidecar",
  );
});

test("a delta of ordinary prose, or an empty delta, reaches no gate", () => {
  assert.deepEqual(pick(groupsForDeltaFiles(["docs/cli.md", "README.md"])), NONE);
  assert.deepEqual(pick(groupsForDeltaFiles([])), NONE);
});

test("a global input or an unmapped path runs every gate, even beside prose", () => {
  for (const file of [".github/workflows/ci.yml", "scripts/ci/gates.mjs", "Cargo.lock", "apps/desktop/package.json", "deny.toml", "assets/logo.png"]) {
    assert.deepEqual(pick(groupsForDeltaFiles([file])), ALL, file);
  }
  assert.deepEqual(pick(groupsForDeltaFiles(["docs/cli.md", "assets/logo.png"])), ALL, "beside prose");
  assert.deepEqual(pick(groupsForDeltaFiles(null)), ALL, "no verified baseline");
});

test("an evals path reaches no gate, even beside a fixture manifest that would otherwise run every gate", () => {
  const result = groupsForDeltaFiles(["evals/tasks/x/task.toml", "evals/tasks/x/repo/package.json"]);
  assert.deepEqual(pick(result), NONE);
  assert.doesNotMatch(result.reason, /global input/);
});

test("an evals path beside a crate reaches the crate's gates and not the desktop gate", () => {
  assert.deepEqual(
    pick(groupsForDeltaFiles(["evals/tasks/x/repo/package.json", "crates/orchestrator-evals/src/lib.rs"])),
    { ...NONE, engine: true, tauri: true, package: true },
  );
});

test("an evals path beside a harness file still runs every gate, as a global input", () => {
  const result = groupsForDeltaFiles(["evals/tasks/x/task.toml", "scripts/ci/x.mjs"]);
  assert.deepEqual(pick(result), ALL);
  assert.equal(result.reason, "scripts/ci/x.mjs is a global input");
});

test("Security skips only a delta of ordinary prose, and Lint runs only for Markdown, YAML or a workflow", () => {
  assert.equal(shouldRunSecurityForDelta(["docs/cli.md"]).run, false);
  assert.equal(shouldRunSecurityForDelta(["crates/a.rs"]).run, true);
  assert.equal(shouldRunSecurityForDelta([]).run, false);
  assert.equal(shouldRunSecurityForDelta(null).run, true);
  assert.equal(shouldRunLintForDelta(["crates/a.rs"]).run, false);
  assert.equal(shouldRunLintForDelta(["crates/a.rs", "docs/cli.md"]).run, true);
  assert.equal(shouldRunLintForDelta(["config/x.yml"]).run, true);
  assert.equal(shouldRunLintForDelta([".github/linters/.markdown-lint.yml"]).run, true);
  assert.equal(shouldRunLintForDelta([]).run, false);
  assert.equal(shouldRunLintForDelta(null).run, true);
});

const gate = (mode, fx, { action = "synchronize", headSha, fetchImpl }) =>
  checkRun({
    mode, workflow: "ci.yml", event: "pull_request", action, repo: "o/r", branch: "feature", prNumber: "7",
    headSha, baseSha: fx.base, token: "t", cwd: fx.dir, fetchImpl,
  });

test("a follow-up push runs Security only for code and Lint only for Markdown", async () => {
  const fx = pullRequest();
  const fetchImpl = runsResponse(run(fx.green));
  const ran = async (mode, headSha) => (await gate(mode, fx, { headSha, fetchImpl })).run;
  assert.equal(await ran("security", fx.prose), false, "prose: no Security");
  assert.equal(await ran("security", fx.code), true, "code: Security");
  assert.equal(await ran("lint", fx.prose), true, "Markdown: Lint");
  assert.equal(await ran("lint", fx.code), false, "code: no Lint");
});

test("Lint needs a successful Super-linter step before it can skip a follow-up push", async () => {
  const fx = pullRequest();
  const onCodeDelta = (jobs) => gate("lint", fx, {
    headSha: fx.code, fetchImpl: runsWithJobs(jobs, run(fx.green)),
  });
  assert.equal((await onCodeDelta([lintJob])).run, false);
  assert.equal((await onCodeDelta([{ ...lintJob, conclusion: "skipped" }])).run, true);
  assert.equal((await onCodeDelta([{ ...lintJob, steps: [{ name: "Super-linter", conclusion: "skipped" }] }])).run, true);
  assert.equal((await onCodeDelta([{ ...lintJob, name: "Lint repository" }])).run, true);
  assert.equal((await onCodeDelta([macosSecurity, windowsSecurity])).run, true);
});

test("Lint runs on hotfix label changes even if Super-linter already passed on this head", async () => {
  const fx = pullRequest();
  const fetchImpl = runsResponse(run(fx.green));
  for (const action of ["labeled", "unlabeled"]) {
    const result = await gate("lint", fx, { action, headSha: fx.green, fetchImpl });
    assert.equal(result.run, true, action);
  }
});

test("Security requires scan evidence from both nested platform jobs", async () => {
  const fx = pullRequest();
  const onProseDelta = (jobs) => gate("security", fx, {
    headSha: fx.prose, fetchImpl: runsWithJobs(jobs, run(fx.green)),
  });
  assert.equal((await onProseDelta([macosSecurity, windowsSecurity])).run, false);
  assert.equal((await onProseDelta([macosSecurity])).run, true);
  assert.equal((await onProseDelta([lintJob])).run, true);
  assert.equal((await onProseDelta([macosSecurity, { ...windowsSecurity, steps: [] }])).run, true);
});

test("a new or reopened pull request, or one with no baseline, runs the gate", async () => {
  const fx = pullRequest();
  let lookups = 0;
  const fetchImpl = async () => {
    lookups += 1;
    return { ok: true, json: async () => ({ workflow_runs: [run(fx.green)] }) };
  };
  for (const action of ["opened", "reopened"]) {
    assert.equal((await gate("lint", fx, { action, headSha: fx.prose, fetchImpl })).run, true, action);
  }
  assert.equal(lookups, 0, "a new pull request looks up no baseline");
  assert.equal((await gate("security", fx, { headSha: fx.prose, fetchImpl: runsResponse() })).run, true, "no baseline");
});

test("the check command prints the decision in the form $GITHUB_OUTPUT takes", () => {
  const cli = fileURLToPath(new URL("./pr-delta.mjs", import.meta.url));
  const out = execFileSync(process.execPath, [cli, "check", "--workflow", "ci.yml", "--mode", "lint", "--event", "workflow_dispatch"], {
    encoding: "utf8", stdio: ["ignore", "pipe", "ignore"],
  });
  assert.equal(out, "run=true\nbaseline=none\n");
});
