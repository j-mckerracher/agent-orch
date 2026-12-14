import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

const readWorkflow = (name) =>
  readFileSync(new URL(`../../.github/workflows/${name}.yml`, import.meta.url), "utf8");

test("pull request CI and metadata checks run without deployment approval", () => {
  for (const name of ["ci", "pr-metadata"]) {
    const workflow = readWorkflow(name);
    assert.match(workflow, /^  pull_request:/m, name);
    assert.doesNotMatch(workflow, /^\s+environment:/m, name);
  }
});

test("PR checks and native suites run on different events", () => {
  const workflow = readWorkflow("ci");
  const jobs = new Map(
    [...workflow.matchAll(/^  ([\w-]+):\n((?:^ {4}.*\n|^\n)*)/gm)]
      .map(([, id, body]) => [id, body]),
  );

  for (const id of ["aec-contract", "audit", "catalog", "lint", "policy", "pr-validate", "security"]) {
    assert.match(jobs.get(id), /github\.event_name == 'pull_request'/, id);
  }
  for (const id of ["harness", "engine-build", "engine-daemon-tests", "engine-store-tests",
    "engine-tests-a", "engine-tests-b", "tauri-build", "tauri-tests", "desktop",
    "desktop-package", "macos", "macos-verdict"]) {
    assert.match(jobs.get(id), /github\.event_name != 'pull_request'/, id);
  }

  const windowsVerdict = jobs.get("gates-windows");
  assert.match(windowsVerdict, /^    if: always\(\)$/m);
  assert.match(windowsVerdict, /Require successful change selection\n        if: needs\.changes\.result != 'success'\n        run: exit 1/);
  for (const step of ["Check out", "Verdict over the Windows jobs"]) {
    assert.ok(windowsVerdict.includes(
      `- name: ${step}\n        if: github.event_name != 'pull_request' && needs.changes.result == 'success'`,
    ), step);
  }
});
