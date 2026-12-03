import assert from "node:assert/strict";
import path from "node:path";
import { test } from "node:test";
import {
  MIN_FREE_BYTES,
  SMOKE_IDENTIFIER,
  checkSocketPath,
  interpretPgrep,
  nearestExisting,
  overlaps,
  parseArgs,
  planSmoke,
  realDataDirs,
  resolveReal,
} from "./local-instance.mjs";

const P = (p) => path.resolve(p);
const target = P("/cargo/target");
const home = P("/home/dev");
const realDefault = path.join(home, ".local", "share", "agent-orch");
const dataDir = P("/tmp/mcao-smoke-data");
const app = path.join(target, "release", "bundle", "macos", "MCAO.app");

// The socket path is the data directory plus "/ipc/daemon.sock", which is 16 bytes.
const dirWithSocketPath = (bytes) => `/${"d".repeat(bytes - "/ipc/daemon.sock".length - 1)}`;
const socketBytes = (dir) => Buffer.byteLength(path.join(dir, "ipc", "daemon.sock"));

const facts = (over = {}) => ({
  platform: "darwin",
  env: { CARGO_TARGET_DIR: target },
  repo: P("/repo"),
  node: "node",
  hasNodeModules: true,
  appExists: true,
  dataDir,
  protectedDirs: [realDefault],
  dirState: "absent",
  running: false,
  freeBytes: 2 * MIN_FREE_BYTES,
  ...over,
});
const plan = (flags = [], over = {}) => planSmoke(parseArgs(flags), facts(over));
const kinds = (flags, over) => plan(flags, over).steps.map((step) => step.kind);

test("a default run builds under the smoke identity, checks it, starts a fresh instance and launches it on that data", () => {
  const { steps } = plan();
  assert.deepEqual(kinds(), ["run", "identity", "prepare", "run"]);
  assert.equal(steps[0].env.CARGO_TARGET_DIR, target);
  assert.deepEqual(steps[0].args, [
    path.join(P("/repo"), "apps", "desktop", "scripts", "package.mjs"),
    "app",
    "--config",
    JSON.stringify({ identifier: SMOKE_IDENTIFIER }),
  ]);
  assert.deepEqual(steps[1], { kind: "identity", label: "check the app's identity", app, expected: SMOKE_IDENTIFIER });
  assert.deepEqual(steps[2], { kind: "prepare", label: `start ${dataDir} empty`, dir: dataDir, wipe: true, marker: true });
  assert.deepEqual([steps[3].command, steps[3].args], ["open", ["-n", app, "--env", `AGENT_ORCH_DATA_DIR=${dataDir}`]]);
});

test("the smoke identity differs from the installed app's, so notification state and single-instance handoff are not shared", () => {
  assert.notEqual(SMOKE_IDENTIFIER, "com.agent-orch.desktop");
});

test("the desktop dependencies are installed first only when they are missing", () => {
  assert.equal(plan([], { hasNodeModules: false }).steps[0].command, "npm");
  assert.notEqual(plan().steps[0].command, "npm");
});

test("no-build still checks the app's identity before touching the data directory, and says so when there is no app", () => {
  assert.deepEqual(kinds(["--no-build"]), ["identity", "prepare", "run"]);
  assert.throws(() => plan(["--no-build"], { appExists: false }), /no built app.*without --no-build/);
});

test("a build is refused when the disk it writes to is nearly full, and a launch of an existing build is not", () => {
  assert.throws(() => plan([], { freeBytes: MIN_FREE_BYTES - 1 }), /GiB free where the build goes/);
  assert.doesNotThrow(() => plan(["--no-build"], { freeBytes: 0 }));
});

test("the real data directory is refused, and so is any directory that holds it or lies inside it", () => {
  for (const unsafe of [realDefault, path.join(realDefault, "smoke"), path.dirname(realDefault), home]) {
    assert.throws(() => plan([], { dataDir: unsafe }), /is, or holds, your real data directory/, unsafe);
    assert.throws(() => plan(["--keep-data"], { dataDir: unsafe }), /real data directory/, unsafe);
  }
});

test("both the override and the default real directory are protected", () => {
  const override = P("/data/mine");
  const env = { CARGO_TARGET_DIR: target, AGENT_ORCH_DATA_DIR: override };
  assert.deepEqual(realDataDirs(env, home), [override, realDefault]);
  assert.deepEqual(realDataDirs({}, home), [realDefault]);
  assert.throws(() => plan([], { dataDir: override, protectedDirs: realDataDirs(env, home) }), /real data directory/);
  assert.throws(() => plan([], { dataDir: realDefault, protectedDirs: realDataDirs(env, home) }), /real data directory/);
});

test("a sibling whose name only starts like the real directory's is not mistaken for it", () => {
  assert.equal(overlaps(P("/data/real"), P("/data/real2")), false);
  assert.equal(overlaps(P("/data/real"), P("/data/real/x")), true);
  assert.equal(overlaps(P("/data/real/x"), P("/data/real")), true);
  assert.equal(overlaps(P("/data/real"), P("/data/real/..odd")), true);
  assert.doesNotThrow(() => plan([], { dataDir: `${realDefault}2` }));
});

const fakeFs = (existing, links = {}) => ({ exists: (p) => existing.map(P).includes(p), realpath: (p) => P(links[p] ?? p) });

test("a symlink or letter-case alias of the real directory resolves to it, so it is refused whatever its spelling", () => {
  const real = P("/Users/dev/.local/share/agent-orch");
  const existing = ["/", "/Users", "/Users/dev", "/Users/dev/.local/share", "/Users/dev/.local/share/agent-orch", "/tmp/alias", "/USERS"];
  const fs = fakeFs(existing, { [P("/tmp/alias")]: real, [P("/USERS")]: P("/Users") });
  assert.equal(resolveReal(P("/tmp/alias"), fs), real);
  assert.equal(resolveReal(P("/USERS/dev/.local/share/agent-orch"), fs), P("/USERS/dev/.local/share/agent-orch").replace("USERS", "Users"));
  const alias = resolveReal(P("/tmp/alias/smoke"), fs);
  assert.equal(alias, path.join(real, "smoke"));
  assert.throws(() => plan([], { dataDir: alias, protectedDirs: [real] }), /real data directory/);
});

test("the part of a path that does not exist yet is kept after the resolved part", () => {
  const fs = fakeFs(["/", "/a", "/a/b"], { [P("/a/b")]: P("/real/b") });
  assert.deepEqual(nearestExisting(P("/a/b/c/d"), fs), { head: P("/a/b"), tail: ["c", "d"] });
  assert.equal(resolveReal(P("/a/b/c/d"), fs), path.join(P("/real/b"), "c", "d"));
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

test("a pgrep that cannot run, or fails, is never read as no instance running", () => {
  assert.equal(interpretPgrep({ status: 0 }), true);
  assert.equal(interpretPgrep({ status: 1 }), false);
  assert.throws(() => interpretPgrep({ status: 2 }), /cannot tell whether an instance is running/);
  assert.throws(() => interpretPgrep({ status: null }), /cannot tell/);
  assert.throws(() => interpretPgrep({ status: null, error: new Error("spawn pgrep ENOENT") }), /ENOENT/);
});

test("the build target directory must be given as an absolute path", () => {
  assert.throws(() => plan([], { env: {} }), /CARGO_TARGET_DIR must be set to an absolute path/);
  assert.throws(() => plan([], { env: { CARGO_TARGET_DIR: "target" } }), /absolute path/);
});

test("other platforms are refused because the app is launched with open", () => {
  for (const platform of ["win32", "linux"]) assert.throws(() => plan([], { platform }), /macOS only/, platform);
});

test("options are read, and an unknown option names the usage", () => {
  assert.deepEqual(parseArgs(["--no-build", "--keep-data", "--dry-run", "--data-dir", "/x"]), {
    build: false,
    keepData: true,
    dryRun: true,
    dataDir: "/x",
  });
  assert.throws(() => parseArgs(["--bogus"]), /unknown option '--bogus'[\s\S]*usage:/);
});

test("a data directory option takes the next word only when it is a directory, so it cannot swallow another option", () => {
  assert.throws(() => parseArgs(["--data-dir"]), /needs a directory, found nothing/);
  assert.throws(() => parseArgs(["--data-dir", "--dry-run"]), /needs a directory, found --dry-run/);
  assert.equal(parseArgs(["--data-dir", "./--odd"]).dataDir, "./--odd");
});

test("the daemon socket path is refused one byte over the platform limit and accepted at it", () => {
  assert.equal(socketBytes(dirWithSocketPath(103)), 103);
  assert.doesNotThrow(() => checkSocketPath(dirWithSocketPath(103), "darwin"));
  assert.throws(
    () => checkSocketPath(dirWithSocketPath(104), "darwin"),
    /daemon socket path is 104 bytes; this platform allows at most 103\. Use a shorter data directory\./,
  );
  assert.doesNotThrow(() => checkSocketPath(dirWithSocketPath(107), "linux"));
  assert.throws(() => checkSocketPath(dirWithSocketPath(108), "linux"), /is 108 bytes; this platform allows at most 107\./);
});

test("the socket path is counted in bytes, so accented letters can push it over at fewer characters", () => {
  // 61 characters, 104 bytes: each é takes two bytes.
  const dir = `/${"é".repeat(43)}d`;
  assert.equal(socketBytes(dir), 104);
  assert.throws(() => checkSocketPath(dir, "darwin"), /is 104 bytes/);
});

test("a data directory whose socket path is over the limit is refused when the plan is made, with or without a build", () => {
  assert.throws(() => plan([], { dataDir: dirWithSocketPath(104) }), /daemon socket path is 104 bytes; this platform allows at most 103/);
  assert.throws(() => plan(["--no-build", "--keep-data"], { dataDir: dirWithSocketPath(104) }), /daemon socket path is 104 bytes/);
  assert.doesNotThrow(() => plan([], { dataDir: dirWithSocketPath(103) }));
});
