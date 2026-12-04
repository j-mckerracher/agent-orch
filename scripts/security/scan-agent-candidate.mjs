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

const materializeCandidate = (repo, workDir, bundlePath, base) => {
  const tip = /^([a-f0-9]{40}) (refs\/heads\/[^\s]+|HEAD)$/.exec(git(repo, ["bundle", "list-heads", bundlePath]));
  if (!tip) throw new GateError("Expected one candidate ref in the bundle");
  const [, sha, ref] = tip;
  git(repo, ["fetch", "--no-tags", "--no-write-fetch-head", bundlePath, ref]);
  if (git(repo, ["rev-list", "--parents", "-n", "1", sha]) !== `${sha} ${base}`) {
    throw new GateError("Expected one candidate commit directly on the dispatched main revision");
  }

  // Use a separate index so candidate files never replace the trusted publishing checkout.
  const directory = mkdtempSync(join(workDir, "candidate-"));
  const path = join(directory, "checkout");
  const env = { ...process.env, GIT_INDEX_FILE: join(directory, "index") };
  mkdirSync(path);
  git(repo, ["read-tree", sha], env);
  git(repo, ["checkout-index", "--all", `--prefix=${path}${sep}`], env);
  return { directory, path, sha };
};

export const materializeCandidates = (repo, workDir, artifactDir, base) => {
  if (git(repo, ["rev-parse", "HEAD"]) !== base) {
    throw new GateError("Expected the publishing checkout at the dispatched main revision");
  }
  const artifacts = readdirSync(artifactDir, { withFileTypes: true }).filter((entry) => entry.name.startsWith("aw-"));
  const bundles = artifacts.filter((entry) => entry.name.endsWith(".bundle"));
  const patches = artifacts.filter((entry) => entry.name.endsWith(".patch"));
  const patchNames = new Set(patches.filter((entry) => entry.isFile()).map((entry) => entry.name));
  // The publisher derives both names from the same branch and can otherwise fall back to a patch.
  if (bundles.length === 0 || bundles.length !== patches.length ||
      bundles.some((bundle) => !bundle.isFile() || !patchNames.has(bundle.name.replace(/\.bundle$/, ".patch")))) {
    throw new GateError("Expected a matching bundle and patch for every candidate");
  }
  return bundles.map((bundle) => materializeCandidate(repo, workDir, join(artifactDir, bundle.name), base));
};

async function main() {
  const workDir = mkdtempSync(join(process.env.RUNNER_TEMP, "daemon-scan-"));
  try {
    const candidates = materializeCandidates(process.cwd(), workDir, "/tmp/gh-aw", process.env.GITHUB_SHA);
    const { binary } = await install("trivy", workDir);
    const { cacheDir } = prefetchTrivyData(binary, workDir);
    for (const candidate of candidates) {
      const report = join(candidate.directory, "trivy.json");
      const run = await runTool(binary, trivyArgs(cacheDir, report), candidate.path, 1_200_000, candidate.directory, "trivy");
      if (scanTrivy(run, report).status !== "PASS") {
        throw new GateError(`Trivy reported findings in candidate ${candidate.sha}`);
      }
    }
    for (const { sha } of candidates) {
      appendFileSync(process.env.GITHUB_STEP_SUMMARY, `Trivy passed for candidate ${sha}.\n`);
    }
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
