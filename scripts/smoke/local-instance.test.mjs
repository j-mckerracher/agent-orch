import assert from "node:assert/strict";
import path from "node:path";
import { test } from "node:test";
import { MIN_FREE_BYTES, parseArgs, planSmoke, realDataDir } from "./local-instance.mjs";

const target = path.resolve("/cargo/target");
const home = path.resolve("/home/dev");
const tmp = path.resolve("/tmp");
const defaultDir = path.join(tmp, "mcao-smoke-data");
const app = path.join(target, "release", "bundle", "macos", "MCAO.app");

const facts = (over = {}) => ({
  platform: "darwin",
  env: { CARGO_TARGET_DIR: target },
  home,
  tmp,
  repo: path.resolve("/repo"),
  node: "node",
  hasNodeModules: true,
  appExists: true,
  dirState: "absent",
  running: false,
  freeBytes: 2 * MIN_FREE_BYTES,
  ...over,
});
const plan = (flags = [], over = {}) => planSmoke(parseArgs(flags), facts(over));

test("a default run builds with the shared target directory, starts a fresh instance and launches it on that data", () => {
  const { steps, dataDir } = plan();
  assert.equal(dataDir, defaultDir);
  assert.deepEqual(steps.map((step) => step.kind), ["run", "prepare", "run"]);
  assert.equal(steps[0].env.CARGO_TARGET_DIR, target);
  assert.deepEqual(steps[0].args, [path.join(path.resolve("/repo"), "apps", "desktop", "scripts", "package.mjs"), "app"]);
  assert.deepEqual(steps[1], { kind: "prepare", label: `start ${defaultDir} empty`, dir: defaultDir, wipe: true, marker: true });
  assert.deepEqual([steps[2].command, steps[2].args], ["open", ["-n", app, "--env", `AGENT_ORCH_DATA_DIR=${defaultDir}`]]);
});

test("the desktop dependencies are installed first only when they are missing", () => {
  assert.equal(plan([], { hasNodeModules: false }).steps[0].command, "npm");
  assert.notEqual(plan().steps[0].command, "npm");
});

test("no-build launches the last build and says so when there is none", () => {
  assert.deepEqual(plan(["--no-build"]).steps.map((step) => step.kind), ["prepare", "run"]);
  assert.throws(() => plan(["--no-build"], { appExists: false }), /no built app.*without --no-build/);
});

test("a build is refused when the disk is nearly full, and a launch of an existing build is not", () => {
  assert.throws(() => plan([], { freeBytes: MIN_FREE_BYTES - 1 }), /GiB free/);
  assert.doesNotThrow(() => plan(["--no-build"], { freeBytes: 0 }));
});

test("the real data directory is refused, by default location and by override, however it is named", () => {
  const defaultReal = path.join(home, ".local", "share", "agent-orch");
  assert.throws(() => plan(["--data-dir", defaultReal]), /real data directory/);
  assert.throws(() => plan(["--data-dir", `${defaultReal}${path.sep}.`]), /real data directory/);
  const overridden = path.resolve("/data/mine");
  const env = { CARGO_TARGET_DIR: target, AGENT_ORCH_DATA_DIR: overridden };
  assert.throws(() => plan(["--data-dir", overridden], { env }), /real data directory/);
  assert.throws(() => plan(["--data-dir", defaultReal], { env }), /real data directory/);
});

test("the real data directory follows the app's override, then its default", () => {
  assert.equal(realDataDir({ AGENT_ORCH_DATA_DIR: "/x/y" }, home), path.resolve("/x/y"));
  assert.equal(realDataDir({ AGENT_ORCH_DATA_DIR: "" }, home), path.join(home, ".local", "share", "agent-orch"));
});

test("only a missing, empty or marked directory is wiped, and a foreign one is refused", () => {
  for (const dirState of ["absent", "empty", "smoke"]) {
    assert.equal(plan([], { dirState }).steps.find((step) => step.kind === "prepare").wipe, true, dirState);
  }
  assert.throws(() => plan([], { dirState: "other" }), /not from a smoke instance/);
});

test("keep-data uses a foreign directory as it is, without wiping it or marking it as disposable", () => {
  const prepare = plan(["--keep-data"], { dirState: "other" }).steps.find((step) => step.kind === "prepare");
  assert.deepEqual([prepare.wipe, prepare.marker], [false, false]);
  const fresh = plan(["--keep-data"], { dirState: "absent" }).steps.find((step) => step.kind === "prepare");
  assert.deepEqual([fresh.wipe, fresh.marker], [false, true]);
});

test("an instance that is still running on the directory blocks the run", () => {
  assert.throws(() => plan([], { running: true }), /already running.*quit it first/);
});

test("the build target directory must be given as an absolute path", () => {
  assert.throws(() => plan([], { env: {} }), /CARGO_TARGET_DIR must be set to an absolute path/);
  assert.throws(() => plan([], { env: { CARGO_TARGET_DIR: "target" } }), /absolute path/);
});

test("other platforms are refused because the app is launched with open", () => {
  for (const platform of ["win32", "linux"]) assert.throws(() => plan([], { platform }), /macOS only/, platform);
});

test("options are read, an unknown option names the usage, and a data directory needs a value", () => {
  assert.deepEqual(parseArgs(["--no-build", "--keep-data", "--dry-run", "--data-dir", "/x"]), {
    build: false,
    keepData: true,
    dryRun: true,
    dataDir: "/x",
  });
  assert.throws(() => parseArgs(["--bogus"]), /unknown option '--bogus'[\s\S]*usage:/);
  assert.throws(() => parseArgs(["--data-dir"]), /needs a directory/);
});
