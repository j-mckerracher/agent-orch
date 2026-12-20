// Release packaging for one platform, parameterized by secrets.
//
//   node scripts/release/package.mjs <macos|windows> --out DIR
//
// Environment: CARGO_TARGET_DIR (required, absolute, outside the checkout), signing secrets named
// in signing.mjs, REQUIRE_SIGNING=true to fail instead of skipping when none are set (a `v*` tag
// build requires signing unless ALLOW_UNSIGNED_RELEASE=true), WINDOWS_TIMESTAMP_URL (optional,
// not secret). Runs the same `apps/desktop/scripts/package.mjs` as the CI gate's `npm run package:mac|win`,
// then collects the artifact, a SHA256SUMS file and release-info.json into --out.
// MCAO_UPDATES_ENABLED=true (a `v*` tag run only, see release.yml) also needs MCAO_UPDATER_PUBLIC_KEY,
// TAURI_SIGNING_PRIVATE_KEY and TAURI_SIGNING_PRIVATE_KEY_PASSWORD; it adds the updater payload and its
// signature to --out and an `updater` record to release-info.json. SHA256SUMS still lists the manual artifact only.
// MCAO_DEV_CLOUD_DEFAULTS=1 (an internal opt-in for the dev cloud stack) is refused on a tag build:
// a signed release must not embed the dev cloud defaults, so the check runs before anything spawns.
// Secrets are never logged. The Windows certificate and password are removed from this process's
// environment before anything is spawned and reach only the PowerShell step that imports the
// certificate; the build child gets the certificate thumbprint through the Tauri --config argument instead.
// The updater key and password are removed the same way and reattached to the build child alone, which
// hands them to the Tauri build and not to the sidecar staging scripts.
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  appendFileSync, copyFileSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync,
} from "node:fs";
import { basename, dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { buildChildEnv, devCloudDecision, resolveTargetDir, takeUpdaterSecrets, takeWindowsSecrets, tauriConfigOverride, updaterDecision } from "./env.mjs";
import { signingDecision } from "./signing.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const repo = resolve(here, "..", "..");
const desktop = join(repo, "apps", "desktop");
const win = process.platform === "win32";

const [platform, flag, outArg] = process.argv.slice(2);
if (!["macos", "windows"].includes(platform) || flag !== "--out" || !outArg) {
  console.error("usage: node scripts/release/package.mjs <macos|windows> --out DIR");
  process.exit(2);
}
if ((platform === "macos") !== (process.platform === "darwin") || (platform === "windows") !== win) {
  console.error(`::error::cannot package ${platform} on ${process.platform}`);
  process.exit(2);
}
let targetDir;
try {
  targetDir = resolveTargetDir(process.env.CARGO_TARGET_DIR);
} catch (error) {
  console.error(`::error::${error.message}`);
  process.exit(2);
}
const out = resolve(outArg);
if (existsSync(out)) {
  console.error(`::error::output directory exists, refusing to reuse it: ${out}`);
  process.exit(2);
}

const decision = signingDecision(platform, process.env);
if (decision.mode === "error") {
  console.error(`::error title=Signing configuration::${decision.message}`);
  process.exit(1);
}
console.log(`::${decision.mode === "signed" ? "notice" : "warning"} title=Signing ${platform}::${decision.message}`);

let updater;
try {
  updater = updaterDecision(process.env, "package");
} catch (error) {
  console.error(`::error title=Updater configuration::${error.message}`);
  process.exit(1);
}
const expectedArch = platform === "macos" ? "arm64" : "x64";
if (updater.enabled && process.arch !== expectedArch) {
  console.error(`::error::updater artifacts are built for ${platform} ${expectedArch} only, this host is ${process.arch}`);
  process.exit(1);
}

const run = (command, args, options = {}) => {
  const result = spawnSync(command, args, { stdio: "inherit", shell: win && /^np[mx]$/.test(command), ...options });
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error(`${command} ${args.join(" ")} exited ${result.status}`);
};
// `extraEnv` is the only place a secret may be passed, and only for the one call that needs it.
const powershell = (script, extraEnv) => {
  const result = spawnSync("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command", script], {
    encoding: "utf8", env: { ...childEnv, ...extraEnv },
  });
  if (result.status !== 0) throw new Error(`powershell failed: ${result.stderr.trim()}`);
  return result.stdout.trim();
};

// From here on nothing this process spawns inherits the Windows certificate or password.
let windowsSecrets = platform === "windows" ? takeWindowsSecrets(process.env) : {};
const updaterSecrets = takeUpdaterSecrets(process.env);
const childEnv = { ...buildChildEnv(platform, process.env, decision), CARGO_TARGET_DIR: targetDir };

const version = JSON.parse(readFileSync(join(desktop, "src-tauri", "tauri.conf.json"), "utf8")).version;
if (process.env.GITHUB_REF_TYPE === "tag" && process.env.GITHUB_REF_NAME !== `v${version}`) {
  console.error(`::error::tag ${process.env.GITHUB_REF_NAME} does not match app version v${version}`);
  process.exit(1);
}
// A tag build must never embed the development cloud defaults; check before any child process starts.
try {
  devCloudDecision(process.env, process.env.GITHUB_REF_TYPE);
} catch (error) {
  console.error(`::error::${error.message}`);
  process.exit(1);
}
const sha256 = (file) => createHash("sha256").update(readFileSync(file)).digest("hex");
mkdirSync(out, { recursive: true });
const label = decision.sign ? "signed" : "unsigned";
const artifacts = [];
let certThumbprint = null;
let updaterRecord = null;
// Copies a Tauri output beside the manual artifact and returns its name and digest.
const stage = (source, name) => {
  if (!existsSync(source)) throw new Error(`updater output missing: ${source}`);
  const target = join(out, name);
  copyFileSync(source, target);
  return { file: name, sha256: sha256(target) };
};
const stageSignature = (source, payload) => stage(`${source}.sig`, `${payload.file}.sig`);

try {
  if (platform === "windows" && decision.sign) {
    const pfx = join(targetDir, "release-signing.pfx");
    mkdirSync(targetDir, { recursive: true });
    writeFileSync(pfx, Buffer.from(windowsSecrets.WINDOWS_CERTIFICATE, "base64"), { mode: 0o600 });
    try {
      certThumbprint = powershell(
        "$pw = ConvertTo-SecureString $env:WINDOWS_CERTIFICATE_PASSWORD -AsPlainText -Force; " +
          "(Import-PfxCertificate -FilePath $env:PFX_PATH -CertStoreLocation Cert:\\CurrentUser\\My -Password $pw).Thumbprint",
        { PFX_PATH: pfx, WINDOWS_CERTIFICATE_PASSWORD: windowsSecrets.WINDOWS_CERTIFICATE_PASSWORD },
      );
    } finally {
      rmSync(pfx, { force: true, maxRetries: 10, retryDelay: 200 });
      windowsSecrets = {};
    }
    if (!/^[0-9A-Fa-f]{40}$/.test(certThumbprint)) throw new Error("certificate import did not return a thumbprint");
  }

  const config = tauriConfigOverride({
    windows: certThumbprint && {
      certificateThumbprint: certThumbprint,
      digestAlgorithm: "sha256",
      timestampUrl: process.env.WINDOWS_TIMESTAMP_URL || "http://timestamp.digicert.com",
    },
    updaterPublicKey: updater.publicKey,
  });
  // Node runs the script directly, not through npm: on Windows npm needs a shell, which would mangle the JSON.
  run(process.execPath, [join(desktop, "scripts", "package.mjs"), platform === "macos" ? "app" : "nsis", ...(config ? ["--config", config] : [])], {
    cwd: desktop, env: { ...childEnv, ...(updater.enabled && updaterSecrets) },
  });

  if (platform === "macos") {
    const app = join(targetDir, "release", "bundle", "macos", "MCAO.app");
    if (!existsSync(app)) throw new Error(`bundle missing: ${app}`);
    // The daemon finds the pinned usage reader here (crates/orchestrator-local-usage ReaderLocations).
    for (const file of ["node", join("pkg", "dist", "main.js"), join("pkg", "dist", "parse-worker.js")]) {
      const path = join(app, "Contents", "Resources", "codeburn", file);
      if (!existsSync(path)) throw new Error(`usage reader missing from the app bundle: ${path}`);
    }
    // The daemon runs treehouse from beside itself (DPES-1044). The Windows copy is checked by install-smoke.
    const treehouse = join(app, "Contents", "MacOS", "treehouse");
    if (!existsSync(treehouse)) throw new Error(`treehouse missing from the app bundle: ${treehouse}`);
    // The bundled OMP harness is staged as a resource to preserve its upstream signature and JIT entitlements (DPES-1234).
    const omp = join(app, "Contents", "Resources", "omp", "omp");
    if (!existsSync(omp)) throw new Error(`omp missing from the app bundle: ${omp}`);
    const ompPin = JSON.parse(readFileSync(join(desktop, "src-tauri", "sidecars", "omp", "omp-pin.json"), "utf8"));
    if (decision.sign) {
      const expectedOmpSha = ompPin.platforms["darwin-arm64"]?.binarySha256;
      if (expectedOmpSha && sha256(omp) !== expectedOmpSha) {
        throw new Error(`bundled omp was modified during packaging (expected sha256 ${expectedOmpSha}); upstream signature and JIT entitlements must stay intact`);
      }
      run("codesign", ["--verify", "--deep", "--strict", "--verbose=2", app]);
      if (decision.notarize) {
        run("xcrun", ["stapler", "validate", app]);
        run("spctl", ["--assess", "--type", "execute", "--verbose=2", app]);
      }
    } else {
      // The linker signs only the main binary, ad hoc. The sidecars and resources Tauri adds afterwards leave
      // that seal inconsistent, and a quarantined download then shows "MCAO is damaged" instead of the
      // Open Anyway prompt. A deep ad hoc re-sign makes the bundle valid, so the documented install steps work.
      run("codesign", ["--force", "--deep", "--sign", "-", app]);
      run("codesign", ["--verify", "--deep", "--strict", "--verbose=2", app]);
    }
    const zip = join(out, `MCAO-${version}-macos-${process.arch}-${label}.zip`);
    run("ditto", ["-c", "-k", "--keepParent", app, zip]);
    artifacts.push(zip);
    if (updater.enabled) {
      const archive = join(targetDir, "release", "bundle", "macos", "MCAO.app.tar.gz");
      const payload = stage(archive, `MCAO-${version}-macos-${process.arch}-${label}.app.tar.gz`);
      updaterRecord = { platformKey: "darwin-aarch64", payload, signature: stageSignature(archive, payload) };
    }
  } else {
    const installer = join(targetDir, "release", "bundle", "nsis", `MCAO_${version}_x64-setup.exe`);
    if (!existsSync(installer)) throw new Error(`installer missing: ${installer}`);
    if (decision.sign) {
      const status = powershell("(Get-AuthenticodeSignature -LiteralPath $env:ARTIFACT).Status", { ARTIFACT: installer });
      if (status !== "Valid") throw new Error(`installer Authenticode status is ${status}, expected Valid`);
    }
    const copy = join(out, `MCAO-${version}-windows-x64-${label}-setup.exe`);
    copyFileSync(installer, copy);
    artifacts.push(copy);
    if (updater.enabled) {
      // Tauri signs the installer itself, so the manual installer is the update payload.
      const payload = { file: basename(copy), sha256: sha256(copy) };
      updaterRecord = { platformKey: "windows-x86_64", payload, signature: stageSignature(installer, payload) };
    }
  }
} finally {
  if (certThumbprint && /^[0-9A-Fa-f]{40}$/.test(certThumbprint)) {
    powershell("Remove-Item -LiteralPath (Join-Path Cert:\\CurrentUser\\My $env:THUMB) -ErrorAction SilentlyContinue", { THUMB: certThumbprint });
  }
}

const git = spawnSync("git", ["rev-parse", "HEAD"], { cwd: repo, encoding: "utf8" });
const info = {
  version, platform, signed: decision.sign, notarized: decision.notarize,
  commit: process.env.GITHUB_SHA || git.stdout.trim(),
  artifacts: artifacts.map((a) => ({ file: a.slice(out.length + 1), sha256: sha256(a) })),
  ...(updaterRecord && { updater: updaterRecord }),
};
writeFileSync(join(out, "release-info.json"), `${JSON.stringify(info, null, 2)}\n`);
writeFileSync(join(out, "SHA256SUMS"), info.artifacts.map((a) => `${a.sha256}  ${a.file}`).join("\n") + "\n");
if (process.env.GITHUB_OUTPUT) appendFileSync(process.env.GITHUB_OUTPUT, `signed=${decision.sign}\nnotarized=${decision.notarize}\n`);
if (process.env.GITHUB_STEP_SUMMARY) {
  appendFileSync(process.env.GITHUB_STEP_SUMMARY,
    `### Release build: ${platform}\n\n- ${decision.message}\n${info.artifacts.map((a) => `- \`${a.file}\` sha256 \`${a.sha256}\``).join("\n")}\n`);
}
console.log(JSON.stringify(info, null, 2));
