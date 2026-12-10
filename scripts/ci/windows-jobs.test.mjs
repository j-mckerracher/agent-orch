import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { gatesFor } from "./gates.mjs";
import { FULL_LABEL, GROUPS, JOBS, MACOS_JOBS, USAGE_SMOKE, fullRun, groupOutputs, macosJobs, pullRequestLabels, selectGroups, windowsVerdict } from "./windows-jobs.mjs";

const ALL = { engine: true, tauri: true, desktop: true, package: true, smoke: true };
const NONE = { engine: false, tauri: false, desktop: false, package: false, smoke: false };
const pick = (result) => Object.fromEntries(GROUPS.map((g) => [g, result[g]]));
const select = (changedFiles) => pick(selectGroups({ eventName: "pull_request", changedFiles }));

test("an event other than a pull request runs every Windows gate", () => {
  for (const eventName of ["push", "workflow_dispatch", "workflow_call", "schedule", undefined]) {
    assert.deepEqual(pick(selectGroups({ eventName, changedFiles: [] })), ALL, String(eventName));
  }
});

test("a pull request that changes only documentation runs no group", () => {
  for (const files of [["docs/a.md"], ["README.md"], ["docs/a.md", "README.md", "docs/guide.md"]]) {
    assert.deepEqual(select(files), NONE, files.join(","));
  }
});

test("a code change runs every Windows gate, whatever its area", () => {
  for (const files of [
    ["apps/desktop/src/ui/shell/Panel.tsx"],
    ["apps/desktop/src-tauri/src/main.rs"],
    ["crates/orchestrator-git/src/lib.rs"],
    ["crates/orchestrator-local-usage/src/lib.rs"],
    ["docs/a.md", "crates/orchestrator-git/src/lib.rs"],
  ]) {
    assert.deepEqual(select(files), ALL, files.join(","));
  }
});

test("a harness, manifest, lockfile, toolchain or Node tooling change runs every gate", () => {
  const files = [
    "scripts/ci/gates.mjs",
    "scripts/release/package.mjs",
    ".github/workflows/ci.yml",
    "Cargo.toml",
    "Cargo.lock",
    "crates/orchestrator-git/Cargo.toml",
    "apps/desktop/src-tauri/Cargo.toml",
    "apps/desktop/src-tauri/Cargo.lock",
    "apps/desktop/package.json",
    "apps/desktop/package-lock.json",
    "rust-toolchain.toml",
    ".cargo/config.toml",
    "deny.toml",
  ];
  for (const file of files) assert.deepEqual(select([file]), ALL, file);
});

test("an input the policy cannot classify runs every gate, even beside documentation", () => {
  for (const files of [["assets/logo.png"], ["apps/desktop/README.md"], ["docs/a.md", "assets/logo.png"]]) {
    assert.deepEqual(select(files), ALL, files.join(","));
  }
});

test("an unreadable change set runs every gate", () => {
  assert.deepEqual(pick(selectGroups({ eventName: "pull_request", changedFiles: null })), ALL);
});

// A follow-up push selects the groups its own delta reaches. The full change set here has code in two areas.
const CODE_PR = ["apps/desktop/src/App.tsx", "crates/orchestrator-git/src/lib.rs"];
const followUp = (deltaFiles, changedFiles = CODE_PR, eventAction = "synchronize") =>
  pick(selectGroups({ eventName: "pull_request", changedFiles, eventAction, deltaFiles }));

test("a follow-up push runs only the groups its own delta reaches", () => {
  assert.deepEqual(followUp(["apps/desktop/src/App.tsx"]), { ...NONE, desktop: true }, "frontend only");
  assert.deepEqual(followUp(["crates/orchestrator-git/src/lib.rs"]), { ...NONE, engine: true, tauri: true, package: true }, "crates only");
  assert.deepEqual(followUp(["apps/desktop/src-tauri/src/main.rs"]), { ...NONE, tauri: true, package: true }, "Tauri host only");
  assert.deepEqual(followUp(["docs/cli.md"]), NONE, "prose only");
  assert.deepEqual(followUp([]), NONE, "nothing changed since the last green run");
});

test("a follow-up push runs every gate when its delta holds a global input or a path no table maps", () => {
  assert.deepEqual(followUp([".github/workflows/ci.yml"]), ALL, "global workflow");
  assert.deepEqual(followUp(["Cargo.lock"]), ALL, "lockfile");
  assert.deepEqual(followUp(["assets/logo.png"]), ALL, "unmapped path");
});

test("a follow-up push without a verified baseline or a readable change set runs every gate", () => {
  assert.deepEqual(followUp(undefined), ALL, "no baseline");
  assert.deepEqual(followUp(null), ALL, "unreadable delta");
  assert.deepEqual(followUp(["docs/cli.md"], null), ALL, "unreadable change set");
});

test("only a follow-up push narrows: a new or reopened pull request runs every gate", () => {
  assert.deepEqual(followUp(["docs/cli.md"], CODE_PR, "opened"), ALL);
  assert.deepEqual(followUp(["docs/cli.md"], CODE_PR, "reopened"), ALL);
});

test("a pull request that is docs-only overall runs no group, whatever its delta", () => {
  assert.deepEqual(followUp(["crates/orchestrator-git/src/lib.rs"], ["docs/cli.md"]), NONE);
});

test("a docs-only baseline forces a full run when a follow-up push adds code", () => {
  const picked = pick(selectGroups({
    eventName: "pull_request",
    changedFiles: ["docs/cli.md", "apps/desktop/src/App.tsx"],
    eventAction: "synchronize",
    deltaFiles: ["apps/desktop/src/App.tsx"],
    baselineChangedFiles: ["docs/cli.md"],
  }));
  assert.deepEqual(picked, ALL);
});

test("the select command writes the group outputs for a push", () => {
  const cli = fileURLToPath(new URL("./windows-jobs.mjs", import.meta.url));
  const out = execFileSync(process.execPath, [cli, "select", "--event", "push"], {
    encoding: "utf8", stdio: ["ignore", "pipe", "ignore"],
  });
  const expected = groupOutputs(selectGroups({ eventName: "push" }));
  for (const group of GROUPS) assert.match(out, new RegExp(`^${group}=${expected[group]}$`, "m"), group);
  assert.match(out, /^full=true$/m, "a push runs every job");
  assert.ok(out.includes(`macos=${JSON.stringify(MACOS_JOBS.map((j) => j.id))}\n`));
});

// Every Windows gate must run in some job, no job may name a gate that is not a Windows gate, and a gate's
// prerequisite (`needs` in gates.mjs) must run in the same job as the gate.
test("the jobs cover every Windows gate once, each with its prerequisites", () => {
  const windowsGates = gatesFor("win32");
  const names = windowsGates.map((g) => g.name);
  const placed = JOBS.flatMap((job) => job.gates);
  for (const name of names) assert.ok(placed.includes(name), `${name} runs in no job`);
  for (const name of placed) assert.ok(names.includes(name), `${name} is not a Windows gate`);
  assert.equal(new Set(JOBS.map((j) => j.id)).size, JOBS.length, "job ids are not unique");
  for (const job of JOBS) {
    assert.equal(new Set(job.gates).size, job.gates.length, `${job.id} lists a gate twice`);
    assert.ok(job.group === "harness" || GROUPS.includes(job.group), `${job.id} has an unknown group`);
    for (const gate of windowsGates.filter((g) => job.gates.includes(g.name))) {
      for (const need of gate.needs ?? []) {
        if (names.includes(need)) assert.ok(job.gates.includes(need), `${job.id}: ${gate.name} needs ${need}`);
      }
    }
  }
});

// The same for macOS: a gate in no leg would never run, and `run-gates --only` would not notice.
test("the macOS jobs cover every macOS gate once, each with its prerequisites", () => {
  const macGates = gatesFor("darwin");
  const names = macGates.map((g) => g.name);
  const placed = MACOS_JOBS.flatMap((job) => job.gates);
  for (const name of names) assert.equal(placed.filter((n) => n === name).length >= 1, true, `${name} runs in no macOS job`);
  for (const name of placed) assert.ok(names.includes(name), `${name} is not a macOS gate`);
  assert.equal(new Set(MACOS_JOBS.map((j) => j.id)).size, MACOS_JOBS.length, "macOS job ids are not unique");
  for (const job of MACOS_JOBS) {
    assert.equal(new Set(job.gates).size, job.gates.length, `${job.id} lists a gate twice`);
    for (const gate of macGates.filter((g) => job.gates.includes(g.name))) {
      for (const need of gate.needs ?? []) assert.ok(job.gates.includes(need), `${job.id}: ${gate.name} needs ${need}`);
    }
  }
  for (const group of GROUPS) assert.ok(MACOS_JOBS.some((j) => j.groups.includes(group)), `no macOS job runs for ${group}`);
  for (const job of MACOS_JOBS) for (const g of job.groups) assert.ok(GROUPS.includes(g), `${job.id} has an unknown group ${g}`);
  const yml = readFileSync(new URL("../../.github/workflows/ci.yml", import.meta.url), "utf8");
  assert.match(yml, /macos: \$\{\{ steps\.select\.outputs\.macos \}\}/, "changes lacks the macos output");
  assert.match(yml, /^        job: \$\{\{ fromJSON\(needs\.changes\.outputs\.macos\) \}\}$/m, "the macOS matrix does not read the selection");
});

test("the macOS jobs follow the selected groups", () => {
  const allMacIds = MACOS_JOBS.map((j) => j.id);
  const legs = (files, eventName = "pull_request") => macosJobs(groupOutputs(selectGroups({ eventName, changedFiles: files }), true));
  assert.deepEqual(legs([], "push"), allMacIds, "every event but a pull request runs them all");
  assert.deepEqual(legs(["docs/cli.md"]), [], "docs only");
  assert.deepEqual(legs(["apps/desktop/src/App.tsx"]), allMacIds, "a UI change");
  assert.deepEqual(legs(["apps/desktop/src-tauri/src/lib.rs"]), allMacIds, "a Tauri host change");
  assert.deepEqual(legs(["crates/orchestrator-daemon/src/main.rs"]), allMacIds, "an engine crate");
  assert.deepEqual(legs(["scripts/ci/gates.mjs"]), allMacIds, "the harness");
  assert.deepEqual(legs(["apps/desktop/src-tauri/sidecars/codeburn/x.mjs"]), allMacIds, "a pinned sidecar");
});

// Without the label a pull request skips the macOS legs that only repeat Windows gates. A gate that no Windows job
// runs must still run in one of the legs it keeps, or a pull request would merge it untested.
test("a pull request without the label keeps every macOS gate that no Windows job runs", () => {
  const windowsGates = new Set(JOBS.flatMap((j) => j.gates));
  const outputs = groupOutputs(selectGroups({ eventName: "pull_request", changedFiles: ["crates/orchestrator-daemon/src/main.rs"] }), true);
  const kept = macosJobs(outputs, false);
  const keptGates = new Set(MACOS_JOBS.filter((j) => kept.includes(j.id)).flatMap((j) => j.gates));
  for (const gate of MACOS_JOBS.flatMap((j) => j.gates)) {
    if (!windowsGates.has(gate)) assert.ok(keptGates.has(gate), `${gate} runs in no Windows job and no pull-request macOS leg`);
  }
  assert.ok(kept.length < macosJobs(outputs, true).length, "the label adds no leg");
  assert.deepEqual(macosJobs(groupOutputs(selectGroups({ eventName: "pull_request", changedFiles: ["docs/cli.md"] }), true), false), []);
});

test("unreadable labels are null, so the select command runs every macOS leg", async () => {
  const reply = (ok, body) => async () => ({ ok, json: async () => body });
  assert.deepEqual(await pullRequestLabels({ repo: "o/r", prNumber: "1", fetchImpl: reply(true, [{ name: FULL_LABEL }]) }), [FULL_LABEL]);
  assert.equal(await pullRequestLabels({ repo: "o/r", prNumber: "1", fetchImpl: reply(false, {}) }), null);
  assert.equal(await pullRequestLabels({ repo: "o/r", prNumber: "1", fetchImpl: async () => { throw new Error("offline"); } }), null);
});

test("a pull request runs only the pull-request jobs unless it is labeled, the release pull request, or unreadable", () => {
  const pr = (labels, branch = "feat/DPES-1_x") => fullRun({ eventName: "pull_request", labels, branch }).full;
  assert.equal(fullRun({ eventName: "push", labels: null }).full, true, "a push to main runs every job");
  assert.equal(fullRun({ eventName: "schedule", labels: null }).full, true, "the nightly run runs every job");
  assert.equal(fullRun({ eventName: "merge_group", labels: null }).full, true, "the merge queue runs every job");
  const group = (changedFiles) => pick(selectGroups({ eventName: "merge_group", changedFiles }));
  assert.deepEqual(group(["docs/cli.md"]), NONE, "a docs-only merge group runs only the harness");
  assert.deepEqual(group(["crates/orchestrator-daemon/src/main.rs"]), ALL);
  assert.deepEqual(group(null), ALL, "a merge group whose changes cannot be read runs every group");
  assert.equal(pr([]), false);
  assert.equal(pr(["something-else"]), false);
  assert.equal(pr([FULL_LABEL]), true);
  assert.equal(pr(null), true, "unreadable labels must not drop coverage");
  assert.equal(pr([], "release-please--branches--main"), true, "the release pull request is the release gate");
});

// The queue's group is classified from git between its base and head, in the checkout the `changes` job makes.
test("the select command classifies a merge group by its base..head diff", () => {
  const cli = fileURLToPath(new URL("./windows-jobs.mjs", import.meta.url));
  const repo = mkdtempSync(join(tmpdir(), "merge-group-"));
  const git = (...args) => execFileSync("git", ["-c", "user.name=t", "-c", "user.email=t@t", ...args], { cwd: repo, encoding: "utf8" }).trim();
  const commit = (file) => {
    mkdirSync(dirname(join(repo, file)), { recursive: true });
    writeFileSync(join(repo, file), file);
    git("add", file);
    git("commit", "-q", "-m", file);
    return git("rev-parse", "HEAD");
  };
  try {
    git("init", "-q");
    const base = commit("README.md");
    const docs = commit("docs/cli.md");
    const code = commit("crates/orchestrator-daemon/src/main.rs");
    const select = (head) => execFileSync(process.execPath, [cli, "select", "--event", "merge_group", "--base-sha", base, "--head-sha", head], {
      cwd: repo, encoding: "utf8", stdio: ["ignore", "pipe", "ignore"],
    });
    assert.match(select(docs), /^engine=false$/m, "docs only");
    assert.match(select(docs), /^macos=\[\]$/m);
    assert.match(select(code), /^engine=true$/m, "a code change in the group");
  } finally {
    rmSync(repo, { recursive: true, force: true });
  }
});

// A green pull-request-only run is the baseline of the next push. Adding the label and pushing a docs fix must still
// run every job for the code the earlier pushes changed, not only for the docs delta.
test("a full run covers the whole change set, not the latest delta", () => {
  const changedFiles = ["crates/orchestrator-daemon/src/main.rs", "docs/cli.md"];
  const run = (full) => pick(selectGroups({
    eventName: "pull_request", changedFiles, eventAction: "synchronize", deltaFiles: ["docs/cli.md"], full,
  }));
  assert.equal(run(false).engine, false, "the docs delta alone selects no engine group");
  assert.deepEqual(run(true), ALL);
  assert.ok(macosJobs(groupOutputs(run(true), true), true).includes("daemon-unit-1"));
});

test("the workflow has a job for each table entry and an aggregator that waits for all of them", () => {
  const yml = readFileSync(new URL("../../.github/workflows/ci.yml", import.meta.url), "utf8");
  for (const job of JOBS) {
    assert.match(yml, new RegExp(`^  ${job.id}:$`, "m"), `ci.yml has no job ${job.id}`);
    if (job.group !== "harness") {
      // A job that runs only in full runs carries the `full` condition; a pull-request job does not.
      const gate = new RegExp(
        `^  ${job.id}:\\n(?:    .*\\n)*?    if: needs\\.changes\\.outputs\\.${job.group} == 'true'( && needs\\.changes\\.outputs\\.full == 'true')?\\n`,
        "m",
      );
      const found = gate.exec(yml);
      assert.ok(found, `no if for ${job.id}`);
      assert.equal(Boolean(found[1]), !job.pr, `${job.id}: the full condition must match pr: ${Boolean(job.pr)}`);
    }
  }
  for (const [, id] of yml.matchAll(/windows-jobs\.mjs gates ([\w-]+)/g)) {
    assert.ok(JOBS.some((j) => j.id === id), `ci.yml asks for unknown job ${id}`);
  }
  for (const group of GROUPS) {
    assert.match(yml, new RegExp(`${group}: \\$\\{\\{ steps\\.select\\.outputs\\.${group} \\}\\}`), `changes lacks ${group}`);
  }
  const waits = /^  gates-windows:[\s\S]*?^    needs: \[([^\]]*)\]/m.exec(yml);
  assert.ok(waits, "ci.yml has no gates-windows aggregator with a needs list");
  const needed = waits[1].split(",").map((s) => s.trim());
  for (const job of [...JOBS.map((j) => j.id), "changes"]) assert.ok(needed.includes(job), `aggregator skips ${job}`);
  const step = /      - name: Usage reader smoke test\n        if: (?:matrix\.job == 'crates' && )?needs\.changes\.outputs\.smoke == 'true'\n        run: \|\n          node --test --test-reporter=tap "scripts\/smoke\/\*\.smoke\.mjs" \| tee "\$RUNNER_TEMP\/usage-smoke\.tap"\n          node apps\/desktop\/src-tauri\/sidecars\/codeburn\/require-tap-totals\.mjs "\$RUNNER_TEMP\/usage-smoke\.tap" 4\n/g;
  assert.equal([...yml.matchAll(step)].length, 2, "the smoke step must be in exactly the harness job and the macOS crates leg");
  assert.match(yml, /^  harness:\n(?:    .*\n)*?    needs: changes\n    if: always\(\)\n/m, "harness must run even if changes failed");
  // The macOS legs need the selection; a failed selection fails `gates (macos)` instead.
  assert.match(yml, /^  macos-verdict:\n(?:    .*\n)*?    needs: \[changes, macos\]\n    if: always\(\)\n/m, "gates (macos) must judge changes and macos");
  assert.match(yml, /^          test "\$CHANGES" = success$/m, "gates (macos) must fail when the selection failed");
  assert.match(yml, /smoke: \$\{\{ steps\.select\.outputs\.smoke \}\}/);
  assert.match(yml, /full: \$\{\{ steps\.select\.outputs\.full \}\}/, "changes lacks full");
  // The switch's value is not pinned here: turning the step on or off must change the one line in windows-jobs.mjs and nothing else.
  assert.equal(typeof USAGE_SMOKE.enabled, "boolean");
  assert.equal(groupOutputs(selectGroups({ eventName: "push" })).smoke, USAGE_SMOKE.enabled, "smoke follows the switch");
  assert.equal(groupOutputs(selectGroups({ eventName: "push" }), false).smoke, false, "smoke is off while disabled");
  assert.equal(groupOutputs(selectGroups({ eventName: "push" }), true).smoke, true, "smoke is on once enabled");
});

const needsFor = ({ selected = {}, results = {}, changes = "success", full = true }) => {
  const outputs = Object.fromEntries(GROUPS.map((g) => [g, selected[g] ? "true" : "false"]));
  outputs.full = String(full);
  const needs = { changes: { result: changes, outputs } };
  for (const job of JOBS) {
    const isSelected = job.group === "harness" || (selected[job.group] === true && (job.pr === true || full));
    needs[job.id] = { result: results[job.id] ?? (isSelected ? "success" : "skipped") };
  }
  return needs;
};

test("a pull-request-only run accepts the skipped full-run jobs and still requires the pull-request jobs", () => {
  assert.equal(windowsVerdict(needsFor({ selected: ALL, full: false })).ok, true);
  assert.equal(windowsVerdict(needsFor({ selected: ALL, full: false, results: { "engine-build": "skipped" } })).ok, false);
  assert.equal(windowsVerdict(needsFor({ selected: ALL, full: true, results: { "engine-daemon-tests": "skipped" } })).ok, false);
  assert.equal(windowsVerdict(needsFor({ selected: ALL, full: false, results: { "engine-daemon-tests": "failure" } })).ok, false);
});

test("the verdict passes when every selected job succeeded and every other job was skipped", () => {
  assert.equal(windowsVerdict(needsFor({ selected: ALL })).ok, true);
  assert.equal(windowsVerdict(needsFor({ selected: {} })).ok, true, "docs-only: only the harness ran");
  assert.equal(windowsVerdict(needsFor({ selected: { desktop: true, package: true } })).ok, true);
});

test("a selected job that fails, is canceled or is skipped fails the verdict", () => {
  for (const result of ["failure", "cancelled", "skipped"]) {
    const verdict = windowsVerdict(needsFor({ selected: { engine: true }, results: { "engine-build": result } }));
    assert.equal(verdict.ok, false, result);
    assert.equal(verdict.rows.find((r) => r.job === "engine-build").pass, false, result);
  }
});

test("an unselected job that ran and succeeded is accepted; one that failed is not", () => {
  assert.equal(windowsVerdict(needsFor({ results: { "tauri-tests": "success" } })).ok, true);
  assert.equal(windowsVerdict(needsFor({ results: { "tauri-tests": "failure" } })).ok, false);
});

test("the harness always runs, so a failed harness fails the verdict even with nothing selected", () => {
  assert.equal(windowsVerdict(needsFor({ selected: {}, results: { harness: "failure" } })).ok, false);
  assert.equal(windowsVerdict(needsFor({ selected: {}, results: { harness: "skipped" } })).ok, false);
});

test("a failed change selection or a missing job fails the verdict", () => {
  assert.equal(windowsVerdict(needsFor({ selected: ALL, changes: "failure" })).ok, false);
  const needs = needsFor({ selected: ALL });
  delete needs["desktop-package"];
  assert.equal(windowsVerdict(needs).ok, false);
});
