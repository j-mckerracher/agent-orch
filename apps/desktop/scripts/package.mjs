// Stages the daemon sidecar and the codeburn resources, then runs `tauri build` for one bundle type.
// Usage (from apps/desktop): node scripts/package.mjs <app|nsis> [--config <JSON>]
// The optional JSON is merged over src-tauri/tauri.bundle.conf.json by the Tauri CLI (scripts/release/package.mjs
// passes the Windows signing fields and the updater switch this way). The updater signing key and password, when
// present, are handed to the Tauri build only, never to the sidecar staging scripts.
// MCAO_DEV_CLOUD_DEFAULTS=1 adds `--features dev-cloud-defaults` so the daemon launch injects the
// development cloud stack; only the exact value 1 enables it, and scripts/release/package.mjs
// refuses it for tag builds.
//
// Tauri's `--ci` flag reads the CI environment variable and accepts only
// `true` or `false`; many CI systems and harnesses set `CI=1`, which aborts
// the build with "invalid value '1' for '--ci'". The variable is normalized
// here so packaging does not depend on how the caller set it.
import { spawnSync } from "node:child_process";
import { createRequire } from "node:module";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const bundles = new Set(["app", "nsis"]);
const [bundle, ...rest] = process.argv.slice(2);
if (!bundles.has(bundle) || ![0, 2].includes(rest.length) || (rest.length === 2 && (rest[0] !== "--config" || !rest[1]))) {
  console.error(`usage: node scripts/package.mjs <${[...bundles].join("|")}> [--config <JSON>]`);
  process.exit(2);
}
const config = rest.length === 2 ? ["--config", rest[1]] : [];
// Explicit opt-in only: the exact value 1 enables the development cloud defaults.
const devCloud = process.env.MCAO_DEV_CLOUD_DEFAULTS === "1" ? ["--features", "dev-cloud-defaults"] : [];

const here = dirname(fileURLToPath(import.meta.url));
const desktop = join(here, "..");

const normalizeCi = (env) => {
  const next = { ...env };
  const value = next.CI?.trim().toLowerCase();
  if (value === "1" || value === "true") next.CI = "true";
  else if (value === "0" || value === "false") next.CI = "false";
  else delete next.CI;
  return next;
};

const updaterSecrets = {};
for (const name of ["TAURI_SIGNING_PRIVATE_KEY", "TAURI_SIGNING_PRIVATE_KEY_PASSWORD"]) {
  if (process.env[name] !== undefined) updaterSecrets[name] = process.env[name];
  delete process.env[name];
}

const run = (command, args, extraEnv) => {
  const result = spawnSync(command, args, {
    cwd: desktop,
    stdio: "inherit",
    env: { ...normalizeCi(process.env), ...extraEnv },
  });
  if (result.error) throw result.error;
  if (result.status !== 0) process.exit(result.status ?? 1);
};

const tauri = createRequire(import.meta.url).resolve("@tauri-apps/cli/tauri.js");
run(process.execPath, [join(here, "prepare-daemon-sidecar.mjs")]);
// The pinned codeburn reader and its Node.js runtime, staged as bundle resources (DPES-1105).
run(process.execPath, [join(here, "prepare-codeburn-sidecar.mjs")]);
// The pinned treehouse worktree tool, bundled beside the daemon as an externalBin (DPES-1044).
run(process.execPath, [join(here, "prepare-treehouse-sidecar.mjs")]);
// The pinned OMP agent harness, staged as a bundle resource to keep upstream JIT entitlements (DPES-1234).
run(process.execPath, [join(here, "prepare-omp-sidecar.mjs")]);
run(process.execPath, [
  tauri,
  "build",
  "--config",
  "src-tauri/tauri.bundle.conf.json",
  ...config,
  ...devCloud,
  "--bundles",
  bundle,
], updaterSecrets);
