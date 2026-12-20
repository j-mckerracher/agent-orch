# ADR: Firstmate Backend Cutover — Locked Decisions 1A, 2A, 3A, 4A→4B, 5A, 6 and DPES-1220 Local Engine Retirement

## Metadata

- **Status:** Accepted
- **Date:** 2026-12-20
- **Decision owner:** motif-mcao project owner (author). The six verdicts below were locked by the owner in `mcao-master/master-backlog.md` § "Locked Gating Decisions" (dated 2026-12-19); this ADR records them as the authoritative in-repo decision record, per story `W0-01` (`7A-G0`).
- **Master ID:** `W0-01` · **Wave:** 0 (Release Hazards & Empirical Probes) · **Target category:** 7 — MCAO-Only Features & Retirement (`7A`)
- **Supersedes:**
  - `docs/design/firstmate-behavior-plan.md` (proposal: "firstmate-style agent direction in MCAO" — the in-process daemon-replaces-firstmate design)
  - `docs/design/orchestrator-actions.md` (DPES-1105 design: "The Global orchestrator must reach everything firstmate can do" — in-process parity goal)
  - The DPES-1220 **in-process local orchestration cutover** (local engine tests `cutover_01`..`cutover_09`, migrations `0103_workstream_coordinators.sql` and `0104_report_inventories.sql`, `docs/changelog.md:14970` ff.)
- **Out of scope here:** any Rust/TypeScript/SQL/shell code change; deleting or modifying any `cutover_*` test or `apps/desktop/e2e/firstmate-cutover.spec.ts` (they retire in Wave 6); settling the 5 provisional RPC families (`W6-11` / `7A-01`); editing `STRATEGY.md`.

## 1. The six locked decisions

These six verdicts are **locked**. Wave 1–6 engineering stories must conform to them.

### 1A — Real `firstmate` backend

Real `firstmate` repository owns local orchestration; MCAO's duplicate local engine and the DPES-1220 local cutover retire in Wave 6 (`W6-11`..`W6-21`). The Global-orchestrator-parity design in `orchestrator-actions.md` ("the daemon takes the place of firstmate's scripts", "The Global orchestrator must reach everything firstmate can do") is superseded: local orchestration is `firstmate`'s job, not the daemon's.

### 2A — Two small backends (Fork 1)

Slim native MCAO sidecar keeps Cloud Run, SIEM tamper-evident audit export, usage/cost ledger, and Jira `twg` on its existing socket/pipe; desktop connects to `firstmate` over a separate stdio adapter (inside WSL2 on Windows). **`ApproverSecret` never leaves the host and is never passed to `firstmate` or any PTY** (`W1-03` / `1A-3` enforces this in `bridge.rs`).

### 3A — Adapter first, React cleanup second (Fork 2)

Build the `firstmate` `DaemonConnector` first so existing MCAO panels stay live, then remove legacy UI bypasses (`ReviewClient`, direct `connection.api()` calls) incrementally in Wave 2.

### 4A → 4B ASAP — Peek & pop-out first, embedded PTY immediately after

Ship read-only `firstmate_peek` + OS terminal pop-out (`firstmate_attach`) in Wave 2, then the embedded `portable-pty` + `xterm.js` terminal immediately after in Wave 3.

### 5A — Local `workflow-router` now, Cloud parity parked

Enforce `workflow-router` on local `firstmate` ship lanes in Wave 4 via gitignored `config/brief-include.md` and structural fences; keep the existing Cloud Run DoD for v1 and park Cloud `workflow-router` parity (`5D`, `6D`) in Phase 2.

### 6 — Build-time bundled `firstmate` + writable `$FM_HOME` sync (`W1-20` / `W1-21`)

`firstmate` remains a separate git repository (zero vendored copies or tracked edits inside `firstmate`). At build/package time, `motif-mcao`'s packaging pipeline (`apps/desktop/scripts/prepare-firstmate-bundle.mjs` + `tauri.bundle.conf.json`, `W1-20`) fetches/archives a pinned `firstmate` commit (stripping `tests/` and `.git/`) with a SHA-256 manifest and embeds it as a read-only Tauri resource inside compiled macOS `.app` and Windows `.msi` installers. At runtime, `firstmate_provision.rs` (`W1-21`) extracts/syncs the bundled payload into a writable per-user `$FM_HOME` (`~/Library/Application Support/motif-mcao/firstmate/` on macOS; WSL2 Linux filesystem `~/.local/share/mcao/firstmate/` streamed via `wsl.exe` `tar` over stdin on Windows — never run from `/mnt/c/`), atomically replacing managed runtime dirs (`bin/`, `.agents/`, `.claude/`, `.omp/`, `.pi/`, `docs/`) via `.mcao-firstmate-manifest.json` while preserving user-owned dirs (`state/`, `data/`, `config/`, `projects/`, `.tools/`). MCAO's app updater (`updates.rs`) owns `firstmate` upgrades for bundled installs (no end-user `git pull` / `/updatefirstmate`); developers may set `MCAO_FM_HOME_OVERRIDE` to target a live git checkout where git clean-tree checks still apply.

## 2. Disposition of the nine DPES-1220 cutover steps

All nine numbered cutover steps ship today in `motif-mcao` and remain green until their retirement story lands; this table is the authoritative map from each step to its retirement wave and `firstmate` replacement.

| Step | Test anchor (verified in this repo) | Capability | Disposition | `firstmate` replacement |
|---|---|---|---|---|
| `cutover_01` | `crates/orchestrator-daemon/src/api_coordinator_tests.rs:662` | Workstream coordinators | Retire in `W6-17` (`7A-10`, `7D-11a`) | `firstmate` workstream coordinators (native) |
| `cutover_02` | `crates/orchestrator-daemon/src/mcp_server_tests.rs:2100` | Scoped conversation reads | Retire in `W6-18` (`7A-12`, `7D-11b`) | `firstmate` scoped reads via `firstmate_peek` |
| `cutover_03` | `crates/orchestrator-daemon/src/api_decisions_tests.rs:374` | Orders pause on conflicts | Retire in `W6-19` (`7A-14`, `7D-10c`) | `firstmate` captain holds (`W2-12`) |
| `cutover_04` | `crates/orchestrator-daemon/src/api_memory_tests.rs:590` | User directives | Export & freeze in `W6-13` (`7D-07`), retire in `W6-15` (`7D-11c`) | User directives live in `firstmate` homes |
| `cutover_05` | `crates/orchestrator-daemon/src/wake_tests.rs:5496` | Drift recovery | Retire in `W6-16` (`7A-09`, `7D-10a`) | `firstmate` `fm-watch.sh` owns drift recovery |
| `cutover_06` | `crates/orchestrator-daemon/src/api_authority_tests.rs:818` | Durable goal | Retire with the local engine (`W6-16`/`W6-17`) | `firstmate` durable goal records |
| `cutover_07` | `crates/orchestrator-daemon/src/api_cli_grants_tests.rs:190` | CLI access per role | Move worker merge refusal to `firstmate` (`W6-13` / `7D-06`), retire CLI grants in `W6-15` (`7A-04`, `7D-11c`) | `firstmate` worker merge refusal |
| `cutover_08` | `crates/orchestrator-daemon/src/api_landing_merge_tests.rs:2022` | Local PR review & CI loop | Retire in `W6-19` (`7A-15`, `7A-16`) | `firstmate` owns the local PR/CI loop |
| `cutover_09` | `crates/orchestrator-daemon/src/api_decisions_tests.rs:607`, `crates/orchestrator-daemon/src/api_reports.rs:143-144` | Decision & report inventory | Retire in `W6-17` / `W6-19` (`7A-11`, `7A-14`) | `firstmate` scout-report & hold snapshots (`W1-07`, `W2-20`) |

Supporting artifacts that retire with the steps: migrations `crates/orchestrator-store/migrations/0103_workstream_coordinators.sql` and `crates/orchestrator-store/migrations/0104_report_inventories.sql` (with `cutover_01` and `cutover_09` respectively), and the DPES-1220 changelog entries at `docs/changelog.md:14970` and following.

## 3. E2E and `STRATEGY.md` handoff

- `apps/desktop/e2e/firstmate-cutover.spec.ts:59` ("Orchestrator rules") is scheduled for removal/rewrite when `W6-12` (`7A-04`) hides the Orchestrator page. Until then the spec stays green, unchanged.
- `STRATEGY.md` (line 5 carries `<!-- vision: author-approved 2026-11-27 -->`) is **not** edited by this ADR. Wording edits — the single-harness clause (line 64), the terminal multiplexer exclusion (line 65), and the daily token cap clause (line 58) — are deferred to `W6-10` (`7C-6`), after code lands and with explicit author approval.

## 4. Terminology: backend cutover vs UI data-layer cutover

Two distinct "cutover" efforts share a word; this ADR governs only the first.

- **Backend cutover (this ADR):** retiring the DPES-1220 in-process local orchestration engine in favor of the real `firstmate` backend, per decisions 1A–6 above.
- **UI data-layer cutover (`category-1`):** migrating React views onto `SurfaceSources` in Wave 2. Purely a frontend data-plumbing effort; it neither retires nor blocks the backend cutover.

## Governance handoff

`STRATEGY.md` reconciliation is owned by `W6-10` (`7C-6`): author-approved wording updates land there only after the Wave 6 code retires the corresponding local-engine behavior. This ADR is the governance gate that unblocks `W1-01`, `W1-20`, `W1-21`, `W6-05`, `W6-08`, and `W6-11`.
