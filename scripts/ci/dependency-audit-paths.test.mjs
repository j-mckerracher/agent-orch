import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

const cli = fileURLToPath(new URL("./dependency-audit-paths.mjs", import.meta.url));

function selectAudit(t, files, { sameChangeOnBase = false } = {}) {
  const cwd = mkdtempSync(join(tmpdir(), "dependency-audit-"));
  t.after(() => rmSync(cwd, { recursive: true, force: true }));
  const git = (...args) => execFileSync("git", ["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false", ...args], {
    cwd, encoding: "utf8", input: "fixture\n",
  }).trim();

  git("init", "-q");
  const fork = git("commit-tree", git("write-tree"));
  if (files === null) {
    git("update-ref", "HEAD", fork);
  } else {
    for (const file of files) {
      const path = join(cwd, file);
      mkdirSync(dirname(path), { recursive: true });
      writeFileSync(path, file);
    }
    git("add", "--all");
    const tree = git("write-tree");
    const head = git("commit-tree", tree, "-p", fork);
    const base = sameChangeOnBase ? git("commit-tree", tree, "-p", fork, "-m", "base change") : fork;
    git("update-ref", "HEAD", git("commit-tree", tree, "-p", base, "-p", head));
  }
  return execFileSync(process.execPath, [cli], { cwd, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] });
}

test("audits a changed desktop lockfile", (t) => {
  assert.equal(selectAudit(t, ["apps/desktop/src-tauri/Cargo.lock"]), "true\n");
});

test("audits a pull request's lockfile change even if the base independently made the same change", (t) => {
  assert.equal(selectAudit(t, ["Cargo.lock"], { sameChangeOnBase: true }), "true\n");
});

test("audits a nested sidecar file", (t) => {
  assert.equal(selectAudit(t, ["apps/desktop/src-tauri/sidecars/codeburn/bundler/package-lock.json"]), "true\n");
});

test("skips audits when only unrelated paths change", (t) => {
  assert.equal(selectAudit(t, ["README.md", "Cargo.lock.bak", "apps/desktop/src-tauri/sidecars/codeburn-extra/config.json"]), "false\n");
});

test("audits when the pull request diff is unavailable", (t) => {
  assert.equal(selectAudit(t, null), "true\n");
});
