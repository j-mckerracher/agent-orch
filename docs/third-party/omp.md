# omp: pinned bundled agent harness

Scan record and packaging rules for **OMP** (`can1357/oh-my-pi`, MIT), the single external coding-agent harness bundled with MCAO (DPES-1234).

## What ships

| Part | Source | Pinned by |
| --- | --- | --- |
| `omp` (macOS) or `omp.exe` (Windows), upstream `v19.4.0` binary, unmodified | GitHub release `v19.4.0` of `can1357/oh-my-pi` | `sidecars/omp/omp-pin.json` (`binarySha256`, signer team ID `VTLHGQC72S`) |
| `SHA256SUMS.txt` | Upstream release checksum file, committed as published | `omp-pin.json` `checksumsSha256`, this record |
| `LICENSE` | Upstream MIT license, copied into `omp/NOTICES/LICENSE` | `omp-pin.json` `licenseSha256` |

Staged path: `Contents/Resources/omp/omp` in the macOS `.app` bundle and `omp/omp.exe` in the Windows install folder. Staged as a Tauri bundle resource rather than `externalBin` so Tauri does not re-sign the binary and strip its upstream JIT entitlements (`com.apple.security.cs.allow-jit`, `com.apple.security.cs.allow-unsigned-executable-memory`, `com.apple.security.cs.disable-library-validation`).

Trust policy: macOS `darwin-arm64` is verified by SHA-256, Developer ID signature (`VTLHGQC72S`), and required JIT entitlements. Windows `win-x64` upstream release assets are not Authenticode-signed, so staging verifies the pinned SHA-256 and fails closed on any tampered/invalid Authenticode status (requiring `Valid` + pinned signer only when `signerSubject` is set in `omp-pin.json`).

## Scan record

<!-- scan-record:begin -->
```json
{
  "package": "omp",
  "version": "19.4.0",
  "source": "https://github.com/can1357/oh-my-pi",
  "tag": "v19.4.0",
  "license": "MIT",
  "checksums": "apps/desktop/src-tauri/sidecars/omp/SHA256SUMS.txt",
  "checksums_sha256": "c5bd434a9143a7459aca110e4437c857f52400e38a66712ecb38cc98c8f878b6",
  "platforms": {
    "darwin-arm64": {
      "binary_sha256": "67b2cce774bd353c4d402a6ea1710ca3050603feeec60c2ac54ad453514bea62",
      "signer_team_id": "VTLHGQC72S"
    },
    "win-x64": {
      "binary_sha256": "844fab3ddbb4666d7a4b69d778f4bc7f268267102738ee2030561561815ac23f"
    }
  },
  "trivy": {
    "version": "0.76.2",
    "scope": "mcao-checkout-only",
    "upstream_source_scanned": false,
    "scanned_at": "2026-11-30T15:30:00Z",
    "official_command_exit": 0,
    "results": {
      "HIGH": 0,
      "CRITICAL": 0,
      "secrets": 0,
      "misconfigurations": 0
    }
  }
}
```
<!-- scan-record:end -->

## Upgrade procedure

1. Download `SHA256SUMS.txt` and `LICENSE` from the target `can1357/oh-my-pi` release tag into `apps/desktop/src-tauri/sidecars/omp/`.
2. Update `apps/desktop/src-tauri/sidecars/omp/omp-pin.json` with the new version, tag, `checksumsSha256`, `licenseSha256`, and per-platform `archiveSha256` / `binarySha256`.
3. Update the `scan-record` JSON block above after running `trivy fs --scanners vuln,secret,misconfig --severity HIGH,CRITICAL --exit-code 1 .` (note: this scans the MCAO checkout only; upstream OMP source/dependency scanning is tracked separately as `upstream_source_scanned`).
4. Verify with `node --test apps/desktop/src-tauri/sidecars/omp/omp-sidecar.test.mjs` and `node apps/desktop/scripts/prepare-omp-sidecar.mjs --dest <empty dir>`.
