// Keeps the omp scan record (docs/third-party/omp.md) true to the committed files:
// the pin, the upstream SHA256SUMS.txt, and the LICENSE hash. Run by audit.yml.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { parseShasums, repoRoot, sha256OfFile } from "../codeburn/lib.mjs";

const sidecarDir = dirname(fileURLToPath(import.meta.url));
const recordPath = join(repoRoot, "docs", "third-party", "omp.md");

function readRecord() {
  const text = readFileSync(recordPath, "utf8");
  const match = /<!-- scan-record:begin -->\s*```json\s*([\s\S]*?)```\s*<!-- scan-record:end -->/.exec(text);
  assert.ok(match, "docs/third-party/omp.md has a scan-record block");
  return JSON.parse(match[1]);
}

const record = readRecord();
const pin = JSON.parse(readFileSync(join(sidecarDir, "omp-pin.json"), "utf8"));

test("the pin, upstream SHA256SUMS.txt, LICENSE, and scan record agree on omp", () => {
  const checksums = join(sidecarDir, pin.checksums);
  assert.equal(sha256OfFile(checksums), pin.checksumsSha256, "SHA256SUMS.txt SHA-256 matches the pin");
  assert.equal(record.checksums_sha256, pin.checksumsSha256, "SHA256SUMS.txt SHA-256 matches the record");

  const license = join(sidecarDir, pin.licenseFile);
  assert.equal(sha256OfFile(license), pin.licenseSha256, "LICENSE SHA-256 matches the pin");

  const listed = parseShasums(readFileSync(checksums, "utf8"));
  assert.equal(listed.get(pin.licenseFile), pin.licenseSha256, "LICENSE hash matches upstream SHA256SUMS.txt");
  assert.equal(record.version, pin.version);

  for (const [platform, entry] of Object.entries(pin.platforms)) {
    assert.equal(listed.get(entry.archive), entry.archiveSha256, `${platform} asset hash matches upstream SHA256SUMS.txt`);
    assert.equal(record.platforms[platform]?.binary_sha256, entry.binarySha256, `${platform} binary hash recorded`);
  }
  assert.equal(record.trivy.scope, "mcao-checkout-only", "scan record explicitly declares trivy scan scope");
  assert.equal(typeof record.trivy.upstream_source_scanned, "boolean", "scan record declares whether upstream source was scanned");
  assert.equal(record.trivy.official_command_exit, 0, "trivy gate exited 0");
  assert.equal(record.trivy.results.HIGH, 0);
  assert.equal(record.trivy.results.CRITICAL, 0);
  assert.equal(record.trivy.results.secrets, 0);
  assert.equal(record.trivy.results.misconfigurations, 0);
});
