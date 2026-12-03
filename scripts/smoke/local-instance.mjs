// Builds the desktop app and launches it on a throwaway data directory, so a build can be smoke tested
// without touching real data. `planSmoke` is pure (every fact about the machine is passed in) so it is
// tested on any host; `main` gathers the facts and runs the plan. macOS only: the app is started with `open`.
//
//   CARGO_TARGET_DIR="$HOME/cargo-target/motif-mcao" node scripts/smoke/local-instance.mjs [options]
import { spawnSync } from "node:child_process";
import { closeSync, existsSync, lstatSync, mkdirSync, openSync, readdirSync, realpathSync, rmSync, statfsSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { resolveTargetDir } from "../release/env.mjs";

// Only a directory holding this file, or an empty or missing one, is ever wiped.
export const MARKER = ".mcao-smoke";
// A release build plus its sidecars needs several GiB; the floor leaves room for the rest of the machine.
export const MIN_FREE_BYTES = 30 * 2 ** 30;
// The app keeps its notification history and window state under a folder named after its identifier, and the
// single-instance plugin hands a second launch to a running app with the same identifier. A smoke build
// therefore carries its own identifier: it never reads or rewrites the installed app's state, and it starts
// even while the installed app is open.
export const SMOKE_IDENTIFIER = "com.agent-orch.desktop.smoke";

export const USAGE = `usage: CARGO_TARGET_DIR=<absolute path> node scripts/smoke/local-instance.mjs [options]

  --no-build     launch the smoke build made last time instead of building again
  --keep-data    keep the instance's data from the last run instead of starting empty
  --data-dir D   run on directory D instead of <tmp>/mcao-smoke-data (write ./--x for a name starting with --)
  --dry-run      print the steps and run nothing`;

export function parseArgs(argv) {
  const args = { build: true, keepData: false, dryRun: false, dataDir: undefined };
  for (let i = 0; i < argv.length; i++) {
    const flag = argv[i];
    if (flag === "--no-build") args.build = false;
    else if (flag === "--keep-data") args.keepData = true;
    else if (flag === "--dry-run") args.dryRun = true;
    else if (flag === "--data-dir") {
      const value = argv[++i];
      if (!value || value.startsWith("--")) throw new Error(`--data-dir needs a directory, found ${value ?? "nothing"}\n${USAGE}`);
      args.dataDir = value;
    } else throw new Error(`unknown option '${flag}'\n${USAGE}`);
  }
  return args;
}

// The directories the app itself may use (apps/desktop/src-tauri/src/launch.rs): the override, and the default.
// A smoke instance must never run on either, because the app migrates a store it opens and migrations only go forward.
export const realDataDirs = (env, home) => {
  const fallback = path.join(home, ".local", "share", "agent-orch");
  return [...new Set([path.resolve(env.AGENT_ORCH_DATA_DIR || fallback), path.resolve(fallback)])];
};

const defaultFs = { exists: existsSync, realpath: realpathSync.native };

// The deepest part of `target` that exists, with the names below it that do not.
export function nearestExisting(target, fsApi = defaultFs, pathApi = path) {
  const tail = [];
  let head = pathApi.resolve(target);
  while (!fsApi.exists(head)) {
    const parent = pathApi.dirname(head);
    if (parent === head) break;
    tail.unshift(pathApi.basename(head));
    head = parent;
  }
  return { head, tail };
}

// The path as the filesystem sees it: symlinks and letter case resolved for the part that exists. Spelling alone
// (`path.resolve`) says nothing about whether two paths are the same directory.
export function resolveReal(target, fsApi = defaultFs, pathApi = path) {
  const { head, tail } = nearestExisting(target, fsApi, pathApi);
  return pathApi.join(fsApi.realpath(head), ...tail);
}

// Whether one directory is the other or lies inside it, in either direction.
export function overlaps(first, second, pathApi = path) {
  const inside = (parent, child) => {
    const relative = pathApi.relative(parent, child);
    return relative === "" || (relative.split(pathApi.sep)[0] !== ".." && !pathApi.isAbsolute(relative));
  };
  return inside(first, second) || inside(second, first);
}

export const canWipe = (dirState) => ["absent", "empty", "smoke"].includes(dirState);

// `pgrep` exits 0 when it finds a match and 1 when it finds none. Anything else, or a failure to run, says nothing
// about whether an instance is up, so it must not read as "none".
export function interpretPgrep({ status, error }) {
  if (error) throw error;
  if (status === 0) return true;
  if (status === 1) return false;
  throw new Error(`pgrep failed (exit ${status}); cannot tell whether an instance is running`);
}

const run = (label, command, argv, cwd, env = {}) => ({ kind: "run", label, command, args: argv, cwd, env });

// The daemon listens on <data-dir>/ipc/daemon.sock. sun_path holds 108 bytes on Linux and 104 on macOS and the BSDs,
// one of them the NUL terminator. A longer path makes the daemon fail with a generic error, so it is refused before any step runs.
// Only the length is reported: the path can name the user's folders.
export function checkSocketPath(dataDir, platform) {
  const limit = platform === "linux" ? 107 : 103;
  const bytes = Buffer.byteLength(path.join(dataDir, "ipc", "daemon.sock"));
  if (bytes > limit) {
    throw new Error(`daemon socket path is ${bytes} bytes; this platform allows at most ${limit}. Use a shorter data directory.`);
  }
}

export function planSmoke(args, facts) {
  if (facts.platform !== "darwin") throw new Error("the smoke instance runs on macOS only: the app is launched with `open`");
  const targetDir = resolveTargetDir(facts.env.CARGO_TARGET_DIR);
  const { dataDir } = facts;
  const clash = facts.protectedDirs.find((dir) => overlaps(dir, dataDir));
  if (clash) throw new Error(`refusing ${dataDir}: it is, or holds, your real data directory ${clash}`);
  checkSocketPath(dataDir, facts.platform);
  if (facts.running) throw new Error(`an instance is already running on ${dataDir}; quit it first`);
  if (!args.keepData && !canWipe(facts.dirState)) {
    throw new Error(`${dataDir} holds files that are not from a smoke instance; pick another --data-dir or use --keep-data`);
  }

  const app = path.join(targetDir, "release", "bundle", "macos", "MCAO.app");
  const desktop = path.join(facts.repo, "apps", "desktop");
  const steps = [];
  if (args.build) {
    if (facts.freeBytes < MIN_FREE_BYTES) {
      const gib = (facts.freeBytes / 2 ** 30).toFixed(1);
      throw new Error(`only ${gib} GiB free where the build goes; a build needs at least ${MIN_FREE_BYTES / 2 ** 30} GiB`);
    }
    if (!facts.hasNodeModules) steps.push(run("install the desktop dependencies", "npm", ["ci", "--no-audit", "--no-fund"], desktop));
    const identity = JSON.stringify({ identifier: SMOKE_IDENTIFIER });
    steps.push(
      run("build the app", facts.node, [path.join(desktop, "scripts", "package.mjs"), "app", "--config", identity], desktop, {
        CARGO_TARGET_DIR: targetDir,
      }),
    );
  } else if (!facts.appExists) {
    throw new Error(`no built app at ${app}; run without --no-build`);
  }

  // Before the data directory is touched, so an app that is not a smoke build costs nothing.
  steps.push({ kind: "identity", label: "check the app's identity", app, expected: SMOKE_IDENTIFIER });
  steps.push({
    kind: "prepare",
    label: args.keepData ? `use ${dataDir}` : `start ${dataDir} empty`,
    dir: dataDir,
    wipe: !args.keepData,
    marker: canWipe(facts.dirState),
  });
  steps.push(run("launch the app", "open", ["-n", app, "--env", `AGENT_ORCH_DATA_DIR=${dataDir}`]));
  return { dataDir, app, steps };
}

const escapeRegex = (text) => text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");

function isRunning(dir) {
  return interpretPgrep(spawnSync("pgrep", ["-f", `orchestrator-daemon --data-dir ${escapeRegex(dir)}( |$)`]));
}

function dirState(dir) {
  if (!existsSync(dir)) return "absent";
  if (!lstatSync(dir).isDirectory()) return "other";
  const entries = readdirSync(dir);
  if (entries.length === 0) return "empty";
  // lstat, so a marker that is a symlink to somewhere else does not vouch for the directory.
  return entries.includes(MARKER) && lstatSync(path.join(dir, MARKER)).isFile() ? "smoke" : "other";
}

function bundleIdentifier(app) {
  const result = spawnSync("/usr/libexec/PlistBuddy", ["-c", "Print :CFBundleIdentifier", path.join(app, "Contents", "Info.plist")], {
    encoding: "utf8",
  });
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error(`cannot read the identifier of ${app}`);
  return result.stdout.trim();
}

function execute(step) {
  console.log(`\n==> ${step.label}`);
  if (step.kind === "identity") {
    const found = bundleIdentifier(step.app);
    if (found !== step.expected) {
      throw new Error(`${step.app} is identified as '${found}', not '${step.expected}': it is not a smoke build; run without --no-build`);
    }
  } else if (step.kind === "prepare") {
    // Checked again here: the build between planning and now can take minutes.
    if (isRunning(step.dir)) throw new Error(`an instance started on ${step.dir} meanwhile; quit it first`);
    if (step.wipe && !canWipe(dirState(step.dir))) throw new Error(`${step.dir} changed meanwhile and now holds files that are not from a smoke instance`);
    if (step.wipe) rmSync(step.dir, { recursive: true, force: true });
    mkdirSync(step.dir, { recursive: true, mode: 0o700 });
    if (step.marker) {
      try {
        // O_EXCL: an existing marker, even a symlink, is left alone and never written through.
        closeSync(openSync(path.join(step.dir, MARKER), "wx"));
      } catch (error) {
        if (error.code !== "EEXIST") throw error;
      }
    }
  } else {
    const result = spawnSync(step.command, step.args, { cwd: step.cwd, env: { ...process.env, ...step.env }, stdio: "inherit" });
    if (result.error) throw result.error;
    if (result.status !== 0) throw new Error(`${step.label} failed (exit ${result.status})`);
  }
}

function gatherFacts(args) {
  const env = process.env;
  const home = os.homedir();
  const dataDir = resolveReal(args.dataDir ?? path.join(os.tmpdir(), "mcao-smoke-data"));
  // The disk the build writes to, which is not necessarily the one holding `/`.
  const targetDir = env.CARGO_TARGET_DIR && path.isAbsolute(env.CARGO_TARGET_DIR) ? env.CARGO_TARGET_DIR : null;
  const free = targetDir ? statfsSync(nearestExisting(targetDir).head) : null;
  return {
    platform: process.platform,
    env,
    repo: fileURLToPath(new URL("../..", import.meta.url)),
    node: process.execPath,
    hasNodeModules: existsSync(path.join(fileURLToPath(new URL("../..", import.meta.url)), "apps", "desktop", "node_modules")),
    appExists: targetDir !== null && existsSync(path.join(targetDir, "release", "bundle", "macos", "MCAO.app")),
    dataDir,
    protectedDirs: realDataDirs(env, home).map((dir) => resolveReal(dir)),
    dirState: dirState(dataDir),
    running: process.platform === "darwin" && isRunning(dataDir),
    freeBytes: free ? free.bavail * free.bsize : Infinity,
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
