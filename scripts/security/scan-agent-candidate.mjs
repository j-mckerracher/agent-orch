import { spawnSync } from "node:child_process";
import { appendFileSync, mkdirSync, mkdtempSync, readdirSync, rmSync } from "node:fs";
import { join, resolve, sep } from "node:path";
import { pathToFileURL } from "node:url";
import { GateError, install, prefetchTrivyData, runTool, scanTrivy, trivyArgs } from "./gate.mjs";

const git = (repo, args, env = process.env) => {
  const result = spawnSync("git", args, { cwd: repo, env, encoding: "utf8", timeout: 60_000 });
  if (result.error || result.status !== 0) throw new GateError(`Git ${args[0]} failed while preparing the candidate`);
  return result.stdout.trim();
};

export const materializeCandidate = (repo, workDir, artifactDir, base) => {
  const artifacts = readdirSync(artifactDir, { withFileTypes: true }).filter((entry) => entry.name.startsWith("aw-"));
  const bundles = artifacts.filter((entry) => entry.name.endsWith(".bundle"));
  const patches = artifacts.filter((entry) => entry.name.endsWith(".patch"));
  const [bundle] = bundles;
  const [patch] = patches;
  // The publisher derives both names from the same branch and can otherwise fall back to a patch.
  if (bundles.length !== 1 || patches.length !== 1 || !bundle.isFile() || !patch.isFile() ||
      patch.name !== bundle.name.replace(/\.bundle$/, ".patch")) {
    throw new GateError("Expected one matching bundle and patch");
  }
  const bundlePath = join(artifactDir, bundle.name);
  const tip = /^([a-f0-9]{40}) (refs\/heads\/[^\s]+|HEAD)$/.exec(git(repo, ["bundle", "list-heads", bundlePath]));
  if (!tip) throw new GateError("Expected one candidate ref in the bundle");
  const [, sha, ref] = tip;
  git(repo, ["fetch", "--no-tags", "--no-write-fetch-head", bundlePath, ref]);
  if (git(repo, ["rev-parse", "HEAD"]) !== base ||
      git(repo, ["rev-list", "--parents", "-n", "1", sha]) !== `${sha} ${base}`) {
    throw new GateError("Expected one candidate commit directly on the dispatched main revision");
  }

  // Use a separate index so candidate files never replace the trusted publishing checkout.
  const path = join(workDir, "candidate");
  const env = { ...process.env, GIT_INDEX_FILE: join(workDir, "candidate.index") };
  mkdirSync(path);
  git(repo, ["read-tree", sha], env);
  git(repo, ["checkout-index", "--all", `--prefix=${path}${sep}`], env);
  return { path, sha };
};

async function main() {
  const workDir = mkdtempSync(join(process.env.RUNNER_TEMP, "daemon-scan-"));
  try {
    const candidate = materializeCandidate(process.cwd(), workDir, "/tmp/gh-aw", process.env.GITHUB_SHA);
    const { binary } = await install("trivy", workDir);
    const { cacheDir } = prefetchTrivyData(binary, workDir);
    const report = join(workDir, "trivy.json");
    const run = await runTool(binary, trivyArgs(cacheDir, report), candidate.path, 1_200_000, workDir, "trivy");
    if (scanTrivy(run, report).status !== "PASS") {
      throw new GateError("Trivy reported findings in the candidate");
    }
    appendFileSync(process.env.GITHUB_STEP_SUMMARY, `Trivy passed for candidate ${candidate.sha}.\n`);
  } finally {
    rmSync(workDir, { recursive: true, force: true, maxRetries: 5 });
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  main().catch((error) => {
    const reason = error instanceof GateError ? error.message : "Candidate scan could not complete";
    console.error(`::error::${reason}. Publication blocked.`);
    process.exitCode = 1;
  });
}
