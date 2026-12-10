// The Windows native gates, split into parallel jobs. Whether they run is decided by the assignment profile of the
// change (scripts/ci/assignment-profile.mjs). The functions are pure and tested in windows-jobs.test.mjs. The CLI is what
// .github/workflows/ci.yml calls:
//
//   node scripts/ci/windows-jobs.mjs select --event <github.event_name> [--action <event action> --head-sha <sha>
//       --base-sha <sha> --pr <number> --branch <head ref> --repo <owner/name>]
//       key=value lines for $GITHUB_OUTPUT (the groups, `full`, and `macos`: a JSON list of the macOS jobs to run);
//       the reason goes to stderr
//   node scripts/ci/windows-jobs.mjs gates <job-id>
//       the gate names one job runs, for run-gates --only
//   node scripts/ci/windows-jobs.mjs verdict
//       reads the needs context from NEEDS (JSON) and fails unless every job agrees with the selection
//   node scripts/ci/windows-jobs.mjs macos-gates <job-id>
//       the gate names one macOS job runs
//   node scripts/ci/windows-jobs.mjs macos-env <job-id>
//       the KEY=value environment one macOS job runs its gates with
//   node scripts/ci/windows-jobs.mjs macos-cache <job-id>
//       restore=true|false and save=true|false for $GITHUB_OUTPUT: whether the job restores and saves the macOS Cargo cache
//
// Only a pull request is classified by its changed files: a docs-only change runs no group, and any other change runs
// every group. A follow-up push (`synchronize`) runs the groups that its delta since the last green run reaches instead
// (scripts/ci/pr-delta.mjs). Every other event (the merge queue, a push to main, a manual run) runs every Windows gate.
// The harness job always runs. A job that is not selected is skipped, and the aggregator accepts a skipped job only when
// its group was not selected; a selected job must succeed.
//
// Most tests run after merge (DPES-1370). A pull request runs only the `pr` Windows jobs and `pr` macOS legs: the builds,
// lints and Windows-only checks, and the macOS-only gates. The other jobs run in the merge queue, on the push to main,
// nightly and on manual runs. A pull request with FULL_LABEL, the release pull request, and a pull request whose labels
// cannot be read run every selected job (`full`).
import { execFileSync } from "node:child_process";
import { appendFileSync } from "node:fs";
import { pathToFileURL } from "node:url";
import { classifyChangedPaths } from "./assignment-profile.mjs";
import { groupsForDeltaFiles, lastGreenDelta } from "./pr-delta.mjs";

// Each job runs its gates in gates.mjs order. A gate that needs another gate must share its job, or
// run-gates would run it without the prerequisite; windows-jobs.test.mjs checks that.
export const JOBS = [
  { id: "harness", group: "harness", gates: ["node-self-tests"], pr: true },
  {
    id: "engine-build",
    group: "engine",
    gates: [
      "daemon-build", "windows-transport-tests", "cli-build", "p12-windows-checks", "clippy-scoped", "evals-build",
    ],
    pr: true,
  },
  {
    id: "engine-daemon-tests",
    group: "engine",
    gates: ["daemon-tests"],
  },
  {
    id: "engine-tests-a",
    group: "engine",
    gates: ["ipc-tests", "daemon-lifecycle", "coordinator-review-tests", "runtime-command-line-tests"],
  },
  {
    id: "engine-store-tests",
    group: "engine",
    gates: ["store-tests"],
  },
  {
    id: "engine-tests-b",
    group: "engine",
    gates: [
      "git-lib-tests", "private-fs-tests", "lock-takeover-test", "diagnostics-tests",
      "cli-cleanup-safety-tests", "cli-command-line-tests",
    ],
  },
  {
    id: "tauri-build",
    group: "tauri",
    gates: ["desktop-npm-ci", "desktop-build", "tauri-build", "tauri-clippy-clean", "tauri-clippy"],
    pr: true,
  },
  { id: "tauri-tests", group: "tauri", gates: ["desktop-npm-ci", "desktop-build", "tauri-tests"] },
  { id: "desktop", group: "desktop", gates: ["desktop-npm-ci", "desktop-tsc", "desktop-build", "desktop-vitest"] },
  { id: "desktop-package", group: "package", gates: ["desktop-npm-ci", "desktop-package-win"] },
];

// The macOS native gates, split into parallel legs. `daemon-tests` and `store-tests` run as sharded matrix legs
// (`env.DAEMON_TEST_SHARD` / `env.STORE_TEST_SHARD`). A job runs when any of its groups is selected, by the same rules
// as the Windows jobs. Fewer, longer legs cost less: each leg pays for its own runner start, checkout and build.
// `pr: true`: the leg runs a gate that no Windows job runs, so a pull request runs it without the MACOS_LABEL label.
// `cache`: "restore" (the default) restores the shared macOS Cargo cache, "save" also saves it from a push to main,
// "none" skips it (the leg builds no Rust).
export const MACOS_JOBS = [
  ...Array.from({ length: 7 }, (_, i) => ({
    id: `daemon-unit-${i + 1}`,
    groups: ["engine"],
    gates: ["daemon-tests"],
    env: { DAEMON_TEST_SHARD: `unit:${i + 1}/7` },
    ...(i === 0 && { cache: "save" }),
  })),
  { id: "daemon-conv", groups: ["engine"], gates: ["daemon-tests"], env: { DAEMON_TEST_SHARD: "conv:1/1" } },
  {
    id: "daemon-int",
    groups: ["engine"],
    gates: ["daemon-tests", "daemon-lifecycle", "coordinator-review-tests"],
    env: { DAEMON_TEST_SHARD: "other" },
  },
  ...Array.from({ length: 4 }, (_, i) => ({
    id: `store-${i + 1}`,
    groups: ["engine"],
    gates: ["store-tests"],
    env: { STORE_TEST_SHARD: `${i + 1}/4` },
  })),
  {
    id: "crates",
    groups: ["engine", "smoke"],
    gates: [
      "node-self-tests", "ipc-tests", "git-lib-tests", "cli-cleanup-safety-tests", "private-fs-tests",
      "lock-takeover-test", "diagnostics-tests", "runtime-command-line-tests", "cli-command-line-tests", "clippy-scoped",
    ],
  },
  { id: "workspace-1", groups: ["engine"], gates: ["workspace-tests"], env: { WORKSPACE_TEST_SHARD: "1/2" }, pr: true },
  { id: "workspace-2", groups: ["engine"], gates: ["workspace-tests"], env: { WORKSPACE_TEST_SHARD: "2/2" }, pr: true },
  {
    id: "desktop-ui",
    groups: ["desktop"],
    gates: ["desktop-npm-ci", "desktop-tsc", "desktop-build", "desktop-vitest", "desktop-geometry"],
    pr: true,
    cache: "none",
  },
  { id: "desktop-e2e", groups: ["desktop", "engine"], gates: ["daemon-build", "desktop-npm-ci", "desktop-e2e"], pr: true },
  {
    id: "tauri",
    groups: ["tauri"],
    gates: ["desktop-npm-ci", "desktop-build", "tauri-build", "tauri-tests", "tauri-clippy-clean", "tauri-clippy"],
  },
  { id: "desktop-package", groups: ["package"], gates: ["desktop-npm-ci", "desktop-package-mac"], pr: true },
];

// The label that makes a pull request run every selected job before it enters the merge queue.
export const FULL_LABEL = "ci:full";

// release.yml does not re-run ci.yml, because the release pull request's checks are the release gate; that pull
// request therefore always runs in full. release-please names its branch `release-please--branches--<base>`.
const RELEASE_BRANCH_PREFIX = "release-please--";

// Whether a run starts every selected job or only the `pr` ones.
export function fullRun({ eventName, labels, branch }) {
  if (eventName !== "pull_request") return { full: true, reason: "every selected job" };
  if (branch?.startsWith(RELEASE_BRANCH_PREFIX)) return { full: true, reason: "every selected job (release pull request)" };
  // A lost label must not drop coverage.
  if (labels === null) return { full: true, reason: "every selected job (the labels could not be read)" };
  if (labels.includes(FULL_LABEL)) return { full: true, reason: `every selected job (${FULL_LABEL})` };
  return {
    full: false,
    reason: `only the pull-request jobs; the rest run in the merge queue. Add ${FULL_LABEL} and re-run for every job`,
  };
}

export const GROUPS = ["engine", "tauri", "desktop", "package", "smoke"];

// The usage smoke step runs in the harness and macOS jobs when `smoke` is selected. Setting this to false turns it off.
export const USAGE_SMOKE = { enabled: true };

const ALL = { engine: true, tauri: true, desktop: true, package: true, smoke: true };
const NONE = { engine: false, tauri: false, desktop: false, package: false, smoke: false };

// A pull request or merge-queue group whose changes the assignment-profile policy classifies as docs-only selects no
// group. Any other change, and any change the policy cannot classify, selects every group. A follow-up push with a known
// delta selects only the groups that delta reaches, when the change set itself is classified; every other pull request
// selects every group. A full run never narrows to the delta: the last green run may have been a pull-request-only run,
// so a label added after it must still cover what the earlier pushes changed.
export function selectGroups({ eventName, changedFiles, eventAction, deltaFiles, baselineChangedFiles, full = false }) {
  if (eventName !== "pull_request" && eventName !== "merge_group") {
    return { ...ALL, reason: `${eventName || "this event"} runs every Windows gate` };
  }
  const { profile, reason } = classifyChangedPaths(changedFiles);
  if (profile === "docs-only") return { ...NONE, reason };
  const baselineWasDocsOnly = Array.isArray(baselineChangedFiles)
    && classifyChangedPaths(baselineChangedFiles).profile === "docs-only";
  if (!full && profile !== null && eventAction === "synchronize" && Array.isArray(deltaFiles) && !baselineWasDocsOnly) {
    const delta = groupsForDeltaFiles(deltaFiles);
    return { ...delta, reason: `incremental synchronize: ${delta.reason}` };
  }
  return { ...ALL, reason: baselineWasDocsOnly ? "baseline was docs-only; running every Windows gate" : reason };
}

// The outputs the `changes` job reports: a group is true only when it is selected and something will run for it.
export function groupOutputs(picked, smokeEnabled = USAGE_SMOKE.enabled) {
  return Object.fromEntries(GROUPS.map((group) => [group, group === "smoke" ? picked.smoke && smokeEnabled : picked[group]]));
}

// The macOS jobs that the group outputs select, in table order. With `full` false, only the `pr` legs.
export const macosJobs = (outputs, full = true) =>
  MACOS_JOBS.filter((job) => job.groups.some((g) => outputs[g]) && (full || job.pr)).map((job) => job.id);

const macosJob = (id) => {
  const job = MACOS_JOBS.find((j) => j.id === id);
  if (!job) throw new Error(`unknown macOS job '${id}'`);
  return job;
};

// The names of a pull request's labels, read live so that a re-run sees a label added after the push.
// Null when they cannot be read.
export async function pullRequestLabels({ repo, prNumber, token, fetchImpl = fetch }) {
  if (!repo || !prNumber) return null;
  try {
    const response = await fetchImpl(`https://api.github.com/repos/${repo}/issues/${prNumber}/labels?per_page=100`, {
      headers: {
        Accept: "application/vnd.github+json",
        Authorization: `Bearer ${token}`,
        "X-GitHub-Api-Version": "2022-11-28",
      },
      signal: AbortSignal.timeout(15_000),
    });
    if (!response.ok) return null;
    return (await response.json()).map((label) => label.name);
  } catch {
    return null;
  }
}

// The verdict over the needs context of the `gates (windows)` aggregator.
export function windowsVerdict(needs) {
  const outputs = needs.changes?.outputs ?? {};
  const changesResult = needs.changes?.result ?? "missing";
  const rows = [{ job: "changes", group: "-", selected: true, result: changesResult, pass: changesResult === "success" }];
  for (const job of JOBS) {
    const selected = job.group === "harness"
      || (outputs[job.group] === "true" && (job.pr === true || outputs.full === "true"));
    const result = needs[job.id]?.result ?? "missing";
    const pass = selected ? result === "success" : result === "skipped" || result === "success";
    rows.push({ job: job.id, group: job.group, selected, result, pass });
  }
  return { ok: rows.every((row) => row.pass), rows };
}

// The files a pull request changes against its base. GitHub's merge commit has the base as its first
// parent. Null when the change set cannot be read: not a merge commit, or git fails.
export function changedFilesFromGit(cwd = process.cwd(), baseRef = "HEAD^1", headRef = "HEAD") {
  if (baseRef === "HEAD^1" && headRef === "HEAD") {
    try {
      execFileSync("git", ["rev-parse", "--verify", "--quiet", "HEAD^2"], { cwd, stdio: "ignore" });
    } catch {
      return null;
    }
  }
  try {
    const args = headRef === null
      ? ["diff", "-z", "--name-only", "--no-renames", baseRef]
      : ["diff", "-z", "--name-only", "--no-renames", baseRef, headRef];
    const out = execFileSync("git", args, {
      cwd, encoding: "utf8", maxBuffer: 64 * 1024 * 1024,
    });
    return out.split("\0").filter(Boolean);
  } catch {
    return null;
  }
}

const summaryTable = (verdict) => [
  `## Windows gates: ${verdict.ok ? "PASS" : "FAIL"}`,
  "",
  "| Job | Group | Selected | Result | Verdict |",
  "|---|---|---|---|---|",
  ...verdict.rows.map((r) => `| ${r.job} | ${r.group} | ${r.selected} | ${r.result} | ${r.pass ? "ok" : "FAIL"} |`),
  "",
].join("\n");

const optionValue = (argv, name) => {
  const i = argv.indexOf(name);
  if (i === -1 || !argv[i + 1]) throw new Error(`${name} needs a value`);
  return argv[i + 1];
};

// A flag's value, or undefined when the flag is absent or empty (a push has no action, pull request or head).
const optionalValue = (argv, name) => {
  const i = argv.indexOf(name);
  return i === -1 ? undefined : argv[i + 1] || undefined;
};

async function cli(argv) {
  const [command, ...rest] = argv;
  if (command === "select") {
    const eventName = optionValue(rest, "--event");
    const eventAction = optionalValue(rest, "--action");
    const pullRequest = eventName === "pull_request";
    const baseSha = optionalValue(rest, "--base-sha");
    const branch = optionalValue(rest, "--branch");
    const labels = pullRequest ? await pullRequestLabels({
      repo: optionalValue(rest, "--repo"),
      prNumber: optionalValue(rest, "--pr"),
      token: process.env.GH_TOKEN ?? process.env.GITHUB_TOKEN,
    }) : null;
    const run = fullRun({ eventName, labels, branch });
    const delta = pullRequest && eventAction === "synchronize" && !run.full
      ? await lastGreenDelta({
        workflow: "ci.yml",
        repo: optionalValue(rest, "--repo"),
        branch,
        prNumber: optionalValue(rest, "--pr"),
        headSha: optionalValue(rest, "--head-sha"),
        baseSha,
        token: process.env.GH_TOKEN ?? process.env.GITHUB_TOKEN,
      })
      : { baseline: null, files: undefined };
    const baselineChangedFiles = delta.baseline && baseSha
      ? changedFilesFromGit(process.cwd(), `${baseSha}...${delta.baseline}`, null)
      : undefined;
    const picked = selectGroups({
      eventName,
      // A merge-queue group is the queue's base plus the queued pull requests: its changes are base..head.
      changedFiles: pullRequest
        ? changedFilesFromGit()
        : eventName === "merge_group" ? changedFilesFromGit(process.cwd(), baseSha, optionalValue(rest, "--head-sha")) : null,
      eventAction,
      deltaFiles: delta.files,
      baselineChangedFiles,
      full: run.full,
    });
    process.stderr.write(`${picked.reason}\njobs: ${run.reason}\n`);
    const outputs = groupOutputs(picked);
    for (const group of GROUPS) process.stdout.write(`${group}=${outputs[group]}\n`);
    process.stdout.write(`full=${run.full}\n`);
    process.stdout.write(`macos=${JSON.stringify(macosJobs(outputs, run.full))}\n`);
    return 0;
  }
  if (command === "gates") {
    const job = JOBS.find((j) => j.id === rest[0]);
    if (!job) throw new Error(`unknown Windows job '${rest[0]}'`);
    process.stdout.write(`${job.gates.join(",")}\n`);
    return 0;
  }
  if (command === "macos-gates") {
    process.stdout.write(`${macosJob(rest[0]).gates.join(",")}\n`);
    return 0;
  }
  if (command === "macos-env") {
    for (const [k, v] of Object.entries(macosJob(rest[0]).env ?? {})) process.stdout.write(`${k}=${v}\n`);
    return 0;
  }
  if (command === "macos-cache") {
    const cache = macosJob(rest[0]).cache ?? "restore";
    process.stdout.write(`restore=${cache !== "none"}\nsave=${cache === "save"}\n`);
    return 0;
  }
  if (command === "verdict") {
    const verdict = windowsVerdict(JSON.parse(process.env.NEEDS ?? "{}"));
    const table = summaryTable(verdict);
    process.stdout.write(table);
    if (process.env.GITHUB_STEP_SUMMARY) appendFileSync(process.env.GITHUB_STEP_SUMMARY, table);
    return verdict.ok ? 0 : 1;
  }
  throw new Error("usage: windows-jobs.mjs select --event <name> | gates <job-id> | verdict | macos-gates <job-id> | macos-env <job-id> | macos-cache <job-id>");
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? "").href) {
  (async () => {
    try {
      process.exitCode = await cli(process.argv.slice(2));
    } catch (error) {
      process.stderr.write(`${error.message}\n`);
      process.exitCode = 2;
    }
  })();
}
