// Builds the desktop app and launches it on a throwaway data directory, so a build can be smoke tested
// without touching real data. `planSmoke` is pure (every fact about the machine is passed in) so it is
// tested on any host; `main` gathers the facts and runs the plan. macOS only: the app is started with `open`.
//
//   CARGO_TARGET_DIR="$HOME/cargo-target/motif-mcao" node scripts/smoke/local-instance.mjs [options]
import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, readdirSync, rmSync, statfsSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { resolveTargetDir } from "../release/env.mjs";

// Only a directory holding this file, or an empty or missing one, is ever wiped.
export const MARKER = ".mcao-smoke";
// A release build plus its sidecars needs several GiB; the floor leaves room for the rest of the machine.
export const MIN_FREE_BYTES = 30 * 2 ** 30;

export const USAGE = `usage: CARGO_TARGET_DIR=<absolute path> node scripts/smoke/local-instance.mjs [options]

  --no-build     launch the app built last time instead of building again
  --keep-data    keep the instance's data from the last run instead of starting empty
  --data-dir D   run on directory D instead of <tmp>/mcao-smoke-data
  --dry-run      print the steps and run nothing`;

export function parseArgs(argv) {
  const args = { build: true, keepData: false, dryRun: false, dataDir: undefined };
  for (let i = 0; i < argv.length; i++) {
    const flag = argv[i];
    if (flag === "--no-build") args.build = false;
    else if (flag === "--keep-data") args.keepData = true;
    else if (flag === "--dry-run") args.dryRun = true;
    else if (flag === "--data-dir") {
      args.dataDir = argv[++i];
      if (!args.dataDir) throw new Error("--data-dir needs a directory");
    } else throw new Error(`unknown option '${flag}'\n${USAGE}`);
  }
  return args;
}

// The directory the app itself uses (apps/desktop/src-tauri/src/launch.rs): the override, else the default.
// A smoke instance must never run on it, because the app migrates a store it opens and migrations only go forward.
export const realDataDir = (env, home) =>
  path.resolve(env.AGENT_ORCH_DATA_DIR || path.join(home, ".local", "share", "agent-orch"));

export const resolveDataDir = (args, tmp) => path.resolve(args.dataDir ?? path.join(tmp, "mcao-smoke-data"));

const WIPEABLE = ["absent", "empty", "smoke"];

const run = (label, command, argv, cwd, env = {}) => ({ kind: "run", label, command, args: argv, cwd, env });

export function planSmoke(args, facts) {
  if (facts.platform !== "darwin") throw new Error("the smoke instance runs on macOS only: the app is launched with `open`");
  const targetDir = resolveTargetDir(facts.env.CARGO_TARGET_DIR);
  const dataDir = resolveDataDir(args, facts.tmp);
  const real = realDataDir(facts.env, facts.home);
  if ([real, realDataDir({}, facts.home)].includes(dataDir)) throw new Error(`refusing ${dataDir}: it is your real data directory`);
  if (facts.running) throw new Error(`an instance is already running on ${dataDir}; quit it first`);
  if (!args.keepData && !WIPEABLE.includes(facts.dirState)) {
    throw new Error(`${dataDir} holds files that are not from a smoke instance; pick another --data-dir or use --keep-data`);
  }

  const app = path.join(targetDir, "release", "bundle", "macos", "MCAO.app");
  const desktop = path.join(facts.repo, "apps", "desktop");
  const steps = [];
  if (args.build) {
    if (facts.freeBytes < MIN_FREE_BYTES) {
      const gib = (facts.freeBytes / 2 ** 30).toFixed(1);
      throw new Error(`only ${gib} GiB free; a build needs at least ${MIN_FREE_BYTES / 2 ** 30} GiB`);
    }
    if (!facts.hasNodeModules) steps.push(run("install the desktop dependencies", "npm", ["ci", "--no-audit", "--no-fund"], desktop));
    steps.push(run("build the app", facts.node, [path.join(desktop, "scripts", "package.mjs"), "app"], desktop, { CARGO_TARGET_DIR: targetDir }));
  } else if (!facts.appExists) {
    throw new Error(`no built app at ${app}; run without --no-build`);
  }

  steps.push({
    kind: "prepare",
    label: args.keepData ? `use ${dataDir}` : `start ${dataDir} empty`,
    dir: dataDir,
    wipe: !args.keepData,
    marker: WIPEABLE.includes(facts.dirState),
  });
  steps.push(run("launch the app", "open", ["-n", app, "--env", `AGENT_ORCH_DATA_DIR=${dataDir}`]));
  return { dataDir, app, steps };
}

function execute(step) {
  console.log(`\n==> ${step.label}`);
  if (step.kind === "prepare") {
    if (step.wipe) rmSync(step.dir, { recursive: true, force: true });
    mkdirSync(step.dir, { recursive: true, mode: 0o700 });
    if (step.marker) writeFileSync(path.join(step.dir, MARKER), "");
    return;
  }
  const result = spawnSync(step.command, step.args, { cwd: step.cwd, env: { ...process.env, ...step.env }, stdio: "inherit" });
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error(`${step.label} failed (exit ${result.status})`);
}

function dirState(dir) {
  if (!existsSync(dir)) return "absent";
  const entries = readdirSync(dir);
  if (entries.length === 0) return "empty";
  return entries.includes(MARKER) ? "smoke" : "other";
}

const escapeRegex = (text) => text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");

function gatherFacts(args) {
  const env = process.env;
  const home = os.homedir();
  const tmp = os.tmpdir();
  const dataDir = resolveDataDir(args, tmp);
  const free = statfsSync("/");
  const repo = fileURLToPath(new URL("../..", import.meta.url));
  return {
    platform: process.platform,
    env,
    home,
    tmp,
    repo,
    node: process.execPath,
    hasNodeModules: existsSync(path.join(repo, "apps", "desktop", "node_modules")),
    appExists: Boolean(env.CARGO_TARGET_DIR) && existsSync(path.join(env.CARGO_TARGET_DIR, "release", "bundle", "macos", "MCAO.app")),
    dirState: dirState(dataDir),
    running: spawnSync("pgrep", ["-f", `orchestrator-daemon --data-dir ${escapeRegex(dataDir)}( |$)`]).status === 0,
    freeBytes: free.bavail * free.bsize,
  };
}

function main(argv) {
  if (argv.includes("--help") || argv.includes("-h")) return console.log(USAGE);
  const args = parseArgs(argv);
  const plan = planSmoke(args, gatherFacts(args));
  if (args.dryRun) {
    for (const step of plan.steps) {
      console.log(`${step.label}${step.kind === "run" ? `: ${[step.command, ...step.args].join(" ")}` : ""}`);
    }
    return;
  }
  plan.steps.forEach(execute);
  console.log(`\nThe app is starting on ${plan.dataDir} (log: ${path.join(plan.dataDir, "daemon.log")}).`);
  console.log("Quit it from its own window. Running this again replaces the instance's data.");
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  try {
    main(process.argv.slice(2));
  } catch (error) {
    console.error(`error: ${error.message}`);
    process.exit(1);
  }
}
