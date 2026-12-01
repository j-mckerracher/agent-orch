import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, test } from "node:test";
import { ensureArchive } from "../../apps/desktop/src-tauri/sidecars/codeburn/lib.mjs";

const root = mkdtempSync(join(tmpdir(), "ensure-archive-"));
after(() => rmSync(root, { recursive: true, force: true, maxRetries: 5 }));

const payload = Buffer.from("pinned-archive-bytes");
const runtime = {
  distBase: "https://example.invalid/releases/",
  platforms: {
    "darwin-arm64": {
      archive: "tool.tar.gz",
      archiveSha256: createHash("sha256").update(payload).digest("hex"),
    },
  },
};

test("ensureArchive retries transient HTTP 618 and succeeds when a later attempt returns 200", async () => {
  const dir = mkdtempSync(join(root, "retry-"));
  let calls = 0;
  const fetchImpl = async () => {
    calls += 1;
    if (calls < 3) return { ok: false, status: 618 };
    return { ok: true, status: 200, arrayBuffer: async () => payload };
  };
  const saved = await ensureArchive(runtime, "darwin-arm64", dir, { fetchImpl, attempts: 4, baseDelayMs: 1 });
  assert.equal(calls, 3);
  assert.deepEqual(readFileSync(saved), payload);
});

test("ensureArchive fails fast on non-retryable 404 and checksum mismatch", async () => {
  const dir = mkdtempSync(join(root, "failfast-"));
  let calls = 0;
  await assert.rejects(
    ensureArchive(runtime, "darwin-arm64", dir, {
      fetchImpl: async () => {
        calls += 1;
        return { ok: false, status: 404 };
      },
      attempts: 4,
      baseDelayMs: 1,
    }),
    /HTTP 404/,
  );
  assert.equal(calls, 1);

  calls = 0;
  await assert.rejects(
    ensureArchive(runtime, "darwin-arm64", dir, {
      fetchImpl: async () => {
        calls += 1;
        return { ok: true, status: 200, arrayBuffer: async () => Buffer.from("corrupt") };
      },
      attempts: 4,
      baseDelayMs: 1,
    }),
    /has SHA-256/,
  );
  assert.equal(calls, 1);
});
