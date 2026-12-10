// Incremental CI for the follow-up pushes of a pull request. A `synchronize` event runs only the gates its own change
// reaches, measured from the newest successful run that verified the gate on the same pull request. The gate runs
// whenever the baseline is missing, the base moved, the head does not descend from the baseline, git cannot read the
// delta, or a path is unknown. The functions are tested in pr-delta.test.mjs. The CLI is what
// .github/workflows/security.yml and lint.yml call:
//
//   node scripts/ci/pr-delta.mjs check --workflow <file> --mode <security|lint> --event <name> [--action <type>]
//       [--head-sha <sha>] [--base-sha <sha>] [--pr <number>] [--branch <ref>] [--repo <owner/name>]
//       run=true|false and baseline=<sha|none> for $GITHUB_OUTPUT; the reason goes to stderr
import { execFileSync } from "node:child_process";
import { pathToFileURL } from "node:url";
import { surfaceOf } from "./assignment-profile.mjs";

const SHA = /^[0-9a-f]{40,64}$/;
const ALL = { engine: true, tauri: true, desktop: true, package: true, smoke: true };
const NONE = { engine: false, tauri: false, desktop: false, package: false, smoke: false };

// Harness fixtures and run records reach no Rust gate; they sit ahead of RUNS_EVERYTHING, whose fixture manifests
// (Cargo.toml, package.json) would otherwise run every gate.
const EVALS = /^evals\//;

// Paths that can change every gate: the harness and CI definitions, the toolchains, and the dependency manifests.
const RUNS_EVERYTHING = [
  /^(?:scripts|\.github|\.cargo)\//,
  /^deny\.toml$/,
  /(?:^|\/)(?:Cargo\.(?:toml|lock)|package(?:-lock)?\.json|rust-toolchain[^/]*)$/,
];

// The first matching rule gives the gates a path reaches. A sidecar reaches the engine as well as its directory.
const GATE_RULES = [
  {
    match: /^apps\/desktop\/src-tauri\/sidecars\/(?:treehouse|omp)\/|^apps\/desktop\/scripts\/prepare-(?:treehouse|omp)-sidecar\.mjs$/,
    gates: { engine: true, tauri: true, package: true },
  },
  { match: /^crates\//, gates: { engine: true, tauri: true, package: true } },
  { match: /^apps\/desktop\/src-tauri\//, gates: { tauri: true, package: true } },
  { match: /^apps\/desktop\/src\//, gates: { desktop: true } },
  { match: /^apps\/desktop\//, gates: { desktop: true, package: true } },
];

// Paths that also need the usage smoke step. `scripts/smoke/**` needs no entry: `scripts/` runs everything.
const SMOKE_RULE =
  /^crates\/orchestrator-local-usage\/|^apps\/desktop\/src-tauri\/sidecars\/codeburn\/|^apps\/desktop\/scripts\/prepare-codeburn-sidecar\.mjs$|^crates\/orchestrator-(?:daemon|agents|store)\/.*usage[^/]*$/;

// Lint's validators read Markdown, YAML, the workflows, and their linter configuration.
const LINT_INPUT = /^\.github\/|\.(?:md|ya?ml)$/i;

// The gates a delta reaches. Every path must be mapped, or every gate runs.
export function groupsForDeltaFiles(files) {
  if (!Array.isArray(files)) return { ...ALL, reason: "no verified baseline" };
  const picked = { ...NONE };
  for (const file of files) {
    if (EVALS.test(file)) continue;
    if (RUNS_EVERYTHING.some((re) => re.test(file))) return { ...ALL, reason: `${file} is a global input` };
    if (surfaceOf(file)?.kind === "ordinary_prose") continue;
    const rule = GATE_RULES.find(({ match }) => match.test(file));
    if (!rule) return { ...ALL, reason: `${file} is not mapped to a gate` };
    for (const group of Object.keys(NONE)) picked[group] ||= Boolean(rule.gates[group]);
    picked.smoke ||= SMOKE_RULE.test(file);
  }
  const reached = Object.keys(NONE).filter((group) => picked[group]);
  return { ...picked, reason: `the delta reaches ${reached.join(", ") || "no gate"}` };
}

// Security reads every file except ordinary prose, which Lint's gitleaks reads on the same delta.
export function shouldRunSecurityForDelta(files) {
  if (!Array.isArray(files)) return { run: true, reason: "no verified baseline" };
  if (files.length === 0) return { run: false, reason: "no file changed since the last green run" };
  if (files.every((file) => surfaceOf(file)?.kind === "ordinary_prose")) {
    return { run: false, reason: "only ordinary prose changed; Lint's gitleaks reads it" };
  }
  return { run: true, reason: "a code or configuration file changed since the last green run" };
}

export function shouldRunLintForDelta(files) {
  if (!Array.isArray(files)) return { run: true, reason: "no verified baseline" };
  if (files.length === 0) return { run: false, reason: "no file changed since the last green run" };
  return files.some((file) => LINT_INPUT.test(file))
    ? { run: true, reason: "a Markdown, YAML or workflow file changed since the last green run" }
    : { run: false, reason: "no Markdown, YAML or workflow file changed since the last green run" };
}

// The paths that differ between the last green commit and the head, or null when the head does not descend from the
// last green commit, a commit is unknown, or git fails.
export function deltaFilesFromGit(lastGreenSha, headSha, cwd = process.cwd()) {
  if (!SHA.test(lastGreenSha) || !SHA.test(headSha)) return null;
  try {
    execFileSync("git", ["merge-base", "--is-ancestor", lastGreenSha, headSha], { cwd, stdio: "ignore" });
    const out = execFileSync("git", ["diff", "-z", "--name-only", "--no-renames", lastGreenSha, headSha], {
      cwd, encoding: "utf8", maxBuffer: 64 * 1024 * 1024,
    });
    return out.split("\0").filter(Boolean);
  } catch {
    return null;
  }
}

async function runVerifiedJobs({ repo, runId, requiredJobs, headers, fetchImpl }) {
  if (!requiredJobs) return true;
  if (!runId) return false;
  const response = await fetchImpl(
    `https://api.github.com/repos/${repo}/actions/runs/${runId}/jobs?per_page=100`,
    { headers, signal: AbortSignal.timeout(15_000) },
  );
  if (!response.ok) return false;
  const { jobs } = await response.json();
  return Array.isArray(jobs) && requiredJobs.every(({ name, step }) => jobs.some((job) =>
    job.name === name && job.conclusion === "success" &&
    job.steps?.some((item) => item.name === step && item.conclusion === "success"),
  ));
}

// The head of the newest successful run of `workflow` on this pull request that can serve as a baseline, or null.
// GitHub reports a run's pull request live: it is empty once the pull request closes, and it names the base as it is
// now. So the base is compared by its commit time instead: a run is a baseline only if the base commit was committed
// before the run was created. A later base commit means the base moved, and every older run is stale too.
// shortcut: a base commit pushed with an older committer date, or a retarget to a branch with an older tip, is not seen
// as a move; upgrade when GitHub reports the base each run was created against.
export async function findLastGreenSha({
  workflow, repo, branch, prNumber, headSha, baseSha, allowSameSha = false, requiredJobs, token, cwd, fetchImpl = fetch,
}) {
  if (!SHA.test(baseSha)) return null;
  try {
    const headers = {
      Accept: "application/vnd.github+json",
      Authorization: `Bearer ${token}`,
      "X-GitHub-Api-Version": "2022-11-28",
    };
    const query = new URLSearchParams({ event: "pull_request", branch, status: "success", per_page: "20" });
    const response = await fetchImpl(`https://api.github.com/repos/${repo}/actions/workflows/${workflow}/runs?${query}`, {
      headers,
      signal: AbortSignal.timeout(15_000),
    });
    if (!response.ok) return null;
    const { workflow_runs: runs } = await response.json();
    const baseCommitted = Number(execFileSync("git", ["show", "-s", "--format=%ct", baseSha], { cwd, encoding: "utf8" })) * 1000;
    for (const run of runs) {
      if (run.conclusion !== "success") continue;
      if (!allowSameSha && run.head_sha === headSha) continue;
      if (!run.pull_requests?.some((pr) => pr.number === Number(prNumber))) continue;
      if (!SHA.test(run.head_sha)) continue;
      if (!(Date.parse(run.created_at) > baseCommitted)) return null;
      if (await runVerifiedJobs({ repo, runId: run.id, requiredJobs, headers, fetchImpl })) return run.head_sha;
    }
    return null;
  } catch {
    return null;
  }
}

// The baseline of a pull request (null when there is none) and the paths its delta to the head changes.
export async function lastGreenDelta(options) {
  const baseline = await findLastGreenSha(options);
  return { baseline, files: baseline === null ? null : deltaFilesFromGit(baseline, options.headSha, options.cwd) };
}

const MODES = { security: shouldRunSecurityForDelta, lint: shouldRunLintForDelta };
// A green CI run with skipped verification is not evidence. The Jobs API prefixes reusable jobs with their caller name.
const REQUIRED_JOBS = {
  lint: [{ name: "lint / Lint repository", step: "Super-linter" }],
  security: ["macos-15", "windows-2025"].map((os) => ({
    name: `security / security gate (${os})`,
    step: "Scan pull request change set and full repository",
  })),
};

// Lint must run again after a hotfix label change, even if this head already passed.
export async function checkRun({
  mode, workflow, event, action, repo, branch, prNumber, headSha, baseSha, token, cwd, fetchImpl,
}) {
  const decide = MODES[mode];
  if (!decide) throw new Error(`unknown mode '${mode}': use security or lint`);
  if (mode === "lint" && event === "pull_request" && ["labeled", "unlabeled"].includes(action)) {
    return { run: true, baseline: "none", reason: "hotfix label changed: Lint runs" };
  }
  if (event !== "pull_request" || !["synchronize", "labeled", "unlabeled"].includes(action)) {
    return { run: true, baseline: "none", reason: "not a follow-up push: the gate runs" };
  }
  const { baseline, files } = await lastGreenDelta({
    workflow, repo, branch, prNumber, headSha, baseSha,
    allowSameSha: action !== "synchronize",
    requiredJobs: REQUIRED_JOBS[mode],
    token, cwd, fetchImpl,
  });
  return { ...decide(files), baseline: baseline ?? "none" };
}

const flag = (argv, name) => {
  const i = argv.indexOf(name);
  return i === -1 ? undefined : argv[i + 1] || undefined;
};

async function cli(argv) {
  const [command, ...rest] = argv;
  if (command !== "check") {
    throw new Error("usage: pr-delta.mjs check --workflow <file> --mode <security|lint> --event <name> [--action <type>] ...");
  }
  const decision = await checkRun({
    mode: flag(rest, "--mode"),
    workflow: flag(rest, "--workflow"),
    event: flag(rest, "--event"),
    action: flag(rest, "--action"),
    headSha: flag(rest, "--head-sha"),
    baseSha: flag(rest, "--base-sha"),
    prNumber: flag(rest, "--pr"),
    branch: flag(rest, "--branch"),
    repo: flag(rest, "--repo"),
    token: process.env.GH_TOKEN ?? process.env.GITHUB_TOKEN,
  });
  process.stderr.write(`${decision.reason}\n`);
  process.stdout.write(`run=${decision.run}\nbaseline=${decision.baseline}\n`);
  return 0;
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
