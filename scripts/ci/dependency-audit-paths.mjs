import { changedFilesFromGit } from "./windows-jobs.mjs";

const auditFiles = new Set([
  "Cargo.toml",
  "Cargo.lock",
  "deny.toml",
  ".cargo/audit.toml",
  "apps/desktop/src-tauri/Cargo.toml",
  "apps/desktop/src-tauri/Cargo.lock",
  "apps/desktop/package.json",
  "apps/desktop/package-lock.json",
  "apps/desktop/scripts/prepare-codeburn-sidecar.mjs",
  "scripts/smoke/usage-reader.smoke.mjs",
  "docs/third-party/codeburn.md",
  "apps/desktop/scripts/prepare-treehouse-sidecar.mjs",
  "docs/third-party/treehouse.md",
  "apps/desktop/scripts/prepare-omp-sidecar.mjs",
  "docs/third-party/omp.md",
  ".github/workflows/audit.yml",
]);
const auditDirectories = [
  "apps/desktop/src-tauri/sidecars/codeburn/",
  "crates/orchestrator-local-usage/",
  "apps/desktop/src-tauri/sidecars/treehouse/",
  "apps/desktop/src-tauri/sidecars/omp/",
];

// Match GitHub's pull_request path filter: diff the PR head against its merge base.
const files = changedFilesFromGit(process.cwd(), "HEAD^1...HEAD^2", null);
console.log(files === null || files.some((file) =>
  auditFiles.has(file) || auditDirectories.some((directory) => file.startsWith(directory)),
));
