// Stages the pinned OMP harness binary (github.com/can1357/oh-my-pi, MIT) as a Tauri bundle resource
// (`src-tauri/resources/omp/`), or into `--dest DIR` for CI and tests.
//
// Staged as a resource (not externalBin) so Tauri does not re-sign it and strip its upstream JIT
// entitlements (`allow-jit`, `allow-unsigned-executable-memory`, `disable-library-validation`).
// Fails closed on any SHA-256, signature, entitlement, or `--version` mismatch.
import { spawnSync } from "node:child_process";
import { chmodSync, copyFileSync, mkdirSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { ensureArchive, hostPlatform, runtimeEntry, sha256OfFile } from "../src-tauri/sidecars/codeburn/lib.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const desktop = resolve(here, "..");
const sidecarDir = join(desktop, "src-tauri", "sidecars", "omp");
const pinPath = join(sidecarDir, "omp-pin.json");
const win = process.platform === "win32";
const exe = win ? ".exe" : "";

const fail = (message) => {
  throw new Error(`prepare-omp-sidecar: ${message}`);
};

function verifyOmpSignature(binary, entry) {
  if (process.platform === "darwin") {
    const verify = spawnSync("codesign", ["--verify", "--strict", "--verbose=2", binary], { encoding: "utf8" });
    if (verify.status !== 0) fail(`codesign --verify --strict failed for ${binary}: ${verify.stderr.trim()}`);
    const details = spawnSync("codesign", ["-dvv", binary], { encoding: "utf8" });
    const stderr = `${details.stderr}`;
    if (!stderr.includes(`TeamIdentifier=${entry.signerTeamId}`)) {
      fail(`bundled omp TeamIdentifier is not ${entry.signerTeamId}`);
    }
    if (!stderr.includes(`Authority=${entry.signerSubject}`)) {
      fail(`bundled omp is not signed by "${entry.signerSubject}"`);
    }
    const ent = spawnSync("codesign", ["-d", "--entitlements", ":-", binary], { encoding: "utf8" });
    for (const key of [
      "com.apple.security.cs.allow-jit",
      "com.apple.security.cs.allow-unsigned-executable-memory",
      "com.apple.security.cs.disable-library-validation",
    ]) {
      const re = new RegExp(`${key.replaceAll(".", "\\.")}</key>\\s*<true/>`);
      if (!re.test(ent.stdout)) {
        fail(`bundled omp missing required entitlement ${key}`);
      }
    }
    return `codesign verified; team ${entry.signerTeamId}; JIT entitlements present`;
  }
  if (win) {
    // Clear PSModulePath so Windows PowerShell does not load an incompatible PowerShell 7 security module.
    const psEnv = { ...process.env, MCAO_OMP: binary };
    delete psEnv.PSModulePath;
    const script =
      "$s = Get-AuthenticodeSignature -LiteralPath $env:MCAO_OMP; " +
      "[pscustomobject]@{ Status = [string]$s.Status; Subject = [string]$s.SignerCertificate.Subject } | ConvertTo-Json -Compress";
    const result = spawnSync("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command", script], {
      encoding: "utf8",
      env: psEnv,
    });
    if (result.status !== 0) fail(`Get-AuthenticodeSignature failed: ${result.stderr.trim()}`);
    const { Status, Subject } = JSON.parse(result.stdout);
    if (entry.signerSubject) {
      if (Status !== "Valid") {
        fail(`bundled omp.exe Authenticode status is ${Status}, expected Valid`);
      }
      if (!Subject.includes(entry.signerSubject)) {
        fail(`bundled omp.exe signed by "${Subject}", expected "${entry.signerSubject}"`);
      }
    } else if (Status !== "Valid" && Status !== "NotSigned") {
      fail(`bundled omp.exe Authenticode status is ${Status}`);
    }
    return `Authenticode ${Status}${Subject ? `; signer ${Subject}` : ""}`;
  }
  fail(`no signature check for ${process.platform}`);
}

const destFlag = process.argv.indexOf("--dest");
const destDir =
  destFlag === -1
    ? join(desktop, "src-tauri", "resources", "omp")
    : resolve(process.argv[destFlag + 1] ?? fail("--dest needs a directory"));

const platform = hostPlatform();
if (!platform) fail(`no pinned omp for ${process.platform}-${process.arch}; packaging supports darwin-arm64 and win-x64`);
const pin = JSON.parse(readFileSync(pinPath, "utf8"));
const entry = runtimeEntry(pin, platform);

const rawBinary = await ensureArchive(pin, platform, join(tmpdir(), "mcao-omp-archives"));
const actualSha = sha256OfFile(rawBinary);
if (actualSha !== entry.binarySha256) {
  fail(`downloaded ${entry.archive} sha256 ${actualSha} != pinned ${entry.binarySha256}`);
}

mkdirSync(destDir, { recursive: true });
const staged = join(destDir, `omp${exe}`);
copyFileSync(rawBinary, staged);
if (!win) chmodSync(staged, 0o755);

let sigSummary;
try {
  sigSummary = verifyOmpSignature(staged, entry);
} catch (error) {
  rmSync(staged, { force: true });
  throw error;
}

// Minimal environment so release signing/notarization secrets never reach the version probe.
const probeEnv = { OMP_NO_UPDATE_CHECK: "1" };
for (const key of win ? ["SystemRoot", "TEMP", "TMP", "USERPROFILE", "LOCALAPPDATA", "PATH"] : ["PATH", "HOME", "TMPDIR"]) {
  if (process.env[key]) probeEnv[key] = process.env[key];
}
const version = spawnSync(staged, ["--version"], {
  encoding: "utf8",
  env: probeEnv,
});
const reported = (version.stdout || "").trim();
if (version.status !== 0 || !reported.includes(pin.version)) {
  rmSync(staged, { force: true });
  fail(`staged omp reports "${reported || version.stderr.trim()}", expected ${pin.version}`);
}

const noticesDir = join(destDir, "NOTICES");
mkdirSync(noticesDir, { recursive: true });
copyFileSync(join(sidecarDir, pin.licenseFile), join(noticesDir, "LICENSE"));

console.log(`staged ${staged}`);
console.log(`  omp ${pin.version} ${platform}: sha256 ${entry.binarySha256}`);
console.log(`  ${sigSummary}`);
