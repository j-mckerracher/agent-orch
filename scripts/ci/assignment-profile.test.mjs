import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { classifyChangedPaths, surfaceOf } from "./assignment-profile.mjs";

const { cases } = JSON.parse(
  readFileSync(new URL("../../docs/fixtures/assignment-profile-cases-v1.json", import.meta.url), "utf8"),
);
const accepted = cases.filter((c) => c.expected_schema_valid).map((c) => ({ id: c.id, record: c.decision }));
const recordedSurfaces = (record) => [...record.expected_surfaces, ...record.actual_change_coverage.changed_surfaces];

test("every accepted decision fixture classifies each recorded path to the recorded surface kind", () => {
  for (const { id, record } of accepted) {
    for (const { path, kind } of recordedSurfaces(record)) assert.equal(surfaceOf(path)?.kind, kind, `${id}: ${path}`);
  }
});

test("a decided fixture is docs-only exactly when its recorded paths classify as docs-only", () => {
  for (const { id, record } of accepted.filter(({ record }) => record.decision.status !== "unresolved")) {
    const profile = classifyChangedPaths(recordedSurfaces(record).map((s) => s.path)).profile;
    assert.equal(profile === "docs-only", record.decision.profile === "docs-only", id);
  }
});

test("a change set the policy cannot classify is unresolved and never docs-only", () => {
  for (const paths of [
    [],
    null,
    ["assets/logo.png"],
    ["docs/cli.md", "assets/logo.png"],
    ["apps/desktop/README.md"],
    ["docs\\cli.md"],
    ["/docs/cli.md"],
    ["C:/docs/cli.md"],
    ["docs/../cli.md"],
  ]) {
    const result = classifyChangedPaths(paths);
    assert.deepEqual([result.status, result.profile], ["unresolved", null], JSON.stringify(paths));
  }
});

test("prose-only change sets are docs-only, and any other surface lifts them above docs-only", () => {
  assert.equal(classifyChangedPaths(["docs/cli.md", "README.md", "docs/Policy notes/überblick.md"]).profile, "docs-only");
  assert.equal(classifyChangedPaths(["docs/cli.md", "crates/orchestrator-git/src/lib.rs"]).profile, "standard");
  assert.equal(classifyChangedPaths(["docs/release-ci.md"]).profile, "standard");
});

test("workflow, dependency, policy and authorization changes are high-risk", () => {
  for (const path of [".github/workflows/ci.yml", "apps/desktop/package-lock.json", "scripts/ci/assignment-profile.mjs", "src/auth.rs"]) {
    assert.equal(classifyChangedPaths([path]).profile, "high-risk", path);
  }
});

test("evals content classifies as code, is never docs-only, and a secret name there is high-risk", () => {
  for (const path of ["evals/DESIGN.md", "evals/tasks/x/repo/src/lib.rs"]) {
    const result = classifyChangedPaths([path]);
    assert.deepEqual([result.status, result.profile], ["classified", "standard"], path);
  }
  const leak = classifyChangedPaths(["evals/tasks/x/secret-leak.patch"]);
  assert.deepEqual([leak.profile, leak.codes], ["high-risk", ["SECURITY_SENSITIVE_CHANGE"]]);
  assert.notEqual(classifyChangedPaths(["evals/DESIGN.md", "docs/a.md"]).profile, "docs-only");
});

test("the parity corpus is what this script classifies, the contract the Rust mirror is checked against", () => {
  const corpus = JSON.parse(
    readFileSync(new URL("../../docs/fixtures/assignment-change-corpus-v1.json", import.meta.url), "utf8"),
  );
  for (const { path, kind, codes } of corpus.paths) {
    const surface = surfaceOf(path);
    assert.equal(surface?.kind ?? null, kind, path);
    assert.deepEqual(surface ? [...surface.codes].sort() : [], codes, path);
  }
  for (const { paths, status, profile, codes, unknown } of corpus.sets) {
    const result = classifyChangedPaths(paths);
    assert.deepEqual([result.status, result.profile], [status, profile], JSON.stringify(paths));
    assert.deepEqual([...result.codes].sort(), codes, JSON.stringify(paths));
    assert.deepEqual(result.unknown, unknown, JSON.stringify(paths));
  }
});
