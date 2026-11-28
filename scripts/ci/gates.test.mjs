import assert from "node:assert/strict";
import { test } from "node:test";
import { CLIPPY_BASELINE, clippyBaselinePattern, gatesFor } from "./gates.mjs";

test("no gate pins a test count", () => {
  for (const platform of ["win32", "darwin"]) {
    for (const gate of gatesFor(platform)) {
      for (const key of ["passed", "ignored", "runningSequence", "filteredOut"]) assert.equal(gate[key], undefined, `${platform} ${gate.name} ${key}`);
    }
  }
});

test("the Windows-only p12 gate needs both binaries and takes its paths from the harness", () => {
  const win = gatesFor("win32");
  const p12 = win.find((g) => g.name === "p12-windows-checks");
  assert.equal(p12.mode, "p12");
  assert.deepEqual(p12.needs, ["daemon-build", "cli-build"]);
  for (const placeholder of ["{target}", "{testTmp}", "{evidence}"]) assert.ok(p12.args.includes(placeholder) || p12.args.some((a) => a.includes(placeholder)), placeholder);
  assert.ok(win.findIndex((g) => g.name === "cli-build") < win.indexOf(p12));
  assert.equal(win[0].name, "node-self-tests");
  assert.equal(gatesFor("darwin")[0].name, "node-self-tests");
  assert.ok(!gatesFor("darwin").some((g) => g.name === "p12-windows-checks" || g.name === "cli-build"));
});

test("the clippy baseline pattern matches only the listed lines, under either separator", () => {
  const re = new RegExp(clippyBaselinePattern(CLIPPY_BASELINE), "i");
  for (const line of CLIPPY_BASELINE.lines) {
    assert.ok(re.test(`crates/orchestrator-runtime/src/supervisor.rs:${line}:9`));
    assert.ok(re.test(`crates\\orchestrator-runtime\\src\\supervisor.rs:${line}:9`));
  }
  assert.ok(!re.test("crates/orchestrator-runtime/src/supervisor.rs:402:9"));
  assert.ok(!re.test("crates/orchestrator-runtime/src/supervisorXrs:401:9"));
  const moved = new RegExp(clippyBaselinePattern({ file: "a/b.rs", lines: [7, 80] }));
  assert.ok(moved.test("a/b.rs:80:1") && !moved.test("a/b.rs:401:1"));
});
