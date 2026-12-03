// The native gates, as data. Windows mirrors the published Priority 11r3 runbook
// (docs/evidence/priority-11r3-windows-acceptance-efa5e8a-runbook.md on branch
// docs/priority-11r3-windows-acceptance-efa5e8a): same commands, same order, same derived counts.
// macOS runs the same commands, plus the two macOS-only gates the M5-05r3 owner measured: the rest of
// the workspace and the real-daemon e2e.
//
// No test count is pinned. A test gate passes with at least one passing test, no failure and every test in
// its name list (windows-test-names.json, macos-test-names.json) reporting ok, so adding a test edits
// nothing and removing or renaming a listed test does.
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { daemonExpectedForShard, parseShardSpec, storeExpectedForShard, testBelongsToShard } from "./cargo-shard.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const names = (file) => JSON.parse(readFileSync(join(here, file), "utf8"));

const UI = "apps/desktop";
const TAURI = "apps/desktop/src-tauri";
// The installer's file name carries the app version, which release-please bumps.
const APP_VERSION = JSON.parse(readFileSync(join(here, "..", "..", TAURI, "tauri.conf.json"), "utf8")).version;
const lifecyclePattern = "^lifecycle: PASS[ \\t]*\\r?$";

// The `single_match` warnings in orchestrator-runtime that clippy-scoped reports as known baseline. They are
// `#[cfg(windows)]` code, so only the Windows gate sees them. A change to supervisor.rs that moves them makes
// the gate report them as NEW (reported, not judged); update `lines` then.
export const CLIPPY_BASELINE = {
  file: "crates/orchestrator-runtime/src/supervisor.rs",
  lines: [441, 464],
};

// Matches a clippy location under either path separator.
export const clippyBaselinePattern = ({ file, lines } = CLIPPY_BASELINE) =>
  `${file.split("/").join("[\\\\/]").replaceAll(".", "\\.")}:(?:${lines.join("|")}):\\d+`;

export const UNPROVEN_ROWS = [
  "unproven-second-user: named-pipe denial to a second local user",
  "unproven-remote-client: rejection of a genuinely remote client",
  "unproven-slow-reader-64kib: a daemon write above the 64 KiB pipe buffer to a slow reader",
  "unproven-e2e-windows: the desktop e2e suite needs a Unix socket and is not run on Windows",
  "unproven-tauri-webview-click-path: webview and React click path through the approval flow",
  "unproven-gui-install-launch: installing the installer and launching the app",
  "unproven-gui-task-survives-close: a daemon-owned task surviving a window close (macOS) or Keep running on quit (Windows), then reopen",
  "unproven-gui-event-reconnect: event-stream reconnect at the saved cursor after reopen",
  "unproven-stale-token-relaunch-timing: stale-token relaunch timing on Windows",
  "unproven-daemon-idle-behaviour: 60 s idle exit and subscription keep-alive on the real app",
  "unproven-daemon-kill-and-sidecar-failure: daemon kill and sidecar start failure",
];

export function gatesFor(platform) {
  const win = platform === "win32";
  if (!win && platform !== "darwin") throw new Error(`unsupported platform ${platform}`);
  const exe = win ? ".exe" : "";
  const counts = win ? names("windows-test-names.json").windows : names("macos-test-names.json").macos;

  const gates = [
    {
      // The harness's own tests, inside the run so that their exit code and counts are evidence. The glob is
      // expanded by `node --test` itself (Node 22 or later), so it is the same on every shell. `isolated` points
      // TEMP at the test temp directory, which keeps their scratch files out of the checkout.
      name: "node-self-tests", mode: "node-tests", cwd: ".", exe: "node", isolated: true, timeout: 600,
      args: ["--test", "scripts/**/*.test.mjs"],
    },
    {
      // The examples too: the desktop e2e runs `examples/seed_review` and `examples/fake_agent` next to the daemon binary.
      name: "daemon-build", mode: "build", cwd: ".", exe: "cargo",
      args: ["build", "--locked", "-p", "orchestrator-daemon", "--bins", "--examples"],
      crates: ["orchestrator-ipc", "orchestrator-store", "orchestrator-engine", "orchestrator-daemon"],
      artifacts: [{ target: `debug/orchestrator-daemon${exe}`, record: "daemon-binary.txt" }],
    },
    {
      name: "ipc-tests", mode: "test", cwd: ".", exe: "cargo", isolated: true, timeout: 1800,
      args: ["test", "--locked", "-p", "orchestrator-ipc"],
      expect: counts.ipc,
    },
    (() => {
      const daemonShard = process.env.DAEMON_TEST_SHARD;
      if (!daemonShard) {
        return {
          name: "daemon-tests", mode: "test", cwd: ".", exe: "cargo", isolated: true, timeout: 1800,
          args: ["test", "--locked", "-p", "orchestrator-daemon"],
          expect: counts.daemon, pattern: lifecyclePattern,
        };
      }
      const [kind, spec] = daemonShard.split(":");
      if (kind === "unit") {
        parseShardSpec(spec);
        return {
          name: "daemon-tests", mode: "test", cwd: ".", exe: "node", isolated: true, timeout: 1800,
          args: ["scripts/ci/cargo-shard.mjs", "--pkg", "orchestrator-daemon", "--kind", "unit", "--target", "orchestrator-daemon", "--shard", spec],
          expect: daemonExpectedForShard(counts.daemon, "unit", spec),
        };
      }
      if (kind === "conv") {
        parseShardSpec(spec);
        return {
          name: "daemon-tests", mode: "test", cwd: ".", exe: "node", isolated: true, timeout: 1800,
          args: ["scripts/ci/cargo-shard.mjs", "--pkg", "orchestrator-daemon", "--kind", "test", "--target", "conversation_runtime", "--shard", spec],
          expect: daemonExpectedForShard(counts.daemon, "conv", spec),
        };
      }
      if (kind === "other") {
        return {
          name: "daemon-tests", mode: "test", cwd: ".", exe: "node", isolated: true, timeout: 1800,
          args: ["scripts/ci/cargo-shard.mjs", "--pkg", "orchestrator-daemon", "--kind", "other-tests", "--exclude", "conversation_runtime"],
          expect: daemonExpectedForShard(counts.daemon, "other"), pattern: lifecyclePattern,
        };
      }
      throw new Error(`unsupported DAEMON_TEST_SHARD '${daemonShard}'`);
    })(),
    {
      name: "daemon-lifecycle", mode: "lifecycle", cwd: ".", exe: "cargo", isolated: true, timeout: 1800,
      args: ["test", "--locked", "-p", "orchestrator-daemon", "--test", "lifecycle", "--", "--nocapture"],
    },
    {
      name: "coordinator-review-tests", mode: "test", cwd: ".", exe: "cargo", isolated: true, timeout: 600,
      args: ["test", "--locked", "-p", "orchestrator-daemon", "--test", "coordinator_review"],
      expect: counts["coordinator-review"],
    },
  ];

  // Per-crate suites the Priority 12r2 runbook ran by hand or never ran; the filters name tests, not test binaries.
  const suite = (name, args, list, timeout = 1800) => ({
    name, mode: "test", cwd: ".", exe: "cargo", isolated: true, timeout, args: ["test", "--locked", ...args],
    expect: counts[list],
  });
  gates.push(
    suite("git-lib-tests", ["-p", "orchestrator-git", "--lib"], "git-lib"),
    suite("cli-cleanup-safety-tests", ["-p", "orchestrator-cli", "--test", "cleanup_safety"], "cli-cleanup-safety"),
    suite("private-fs-tests", ["-p", "orchestrator-private-fs"], "private-fs", 600),
    // M6-01 and M6-03: the whole store crate, the one store test that checks the lock file's owner-only
    // protection when it is created and when a stale lock is taken over (also run alone, so it cannot hide
    // in the crate total), and the diagnostics crate.
    (() => {
      const storeShard = process.env.STORE_TEST_SHARD;
      if (!storeShard) return suite("store-tests", ["-p", "orchestrator-store"], "store");
      const { index, total } = parseShardSpec(storeShard);
      const shardArgs = index === 1
        ? ["scripts/ci/cargo-shard.mjs", "--pkg", "orchestrator-store", "--kind", "store-lib"]
        : ["scripts/ci/cargo-shard.mjs", "--pkg", "orchestrator-store", "--kind", "store-int", "--shard", `${index - 1}/${total - 1}`];
      return {
        name: "store-tests", mode: "test", cwd: ".", exe: "node", isolated: true, timeout: 1800,
        args: shardArgs,
        expect: storeExpectedForShard(counts.store, index, total),
      };
    })(),
    suite(
      "lock-takeover-test",
      ["-p", "orchestrator-private-fs", "--lib", "the_lock_file_is_owner_only_when_created_and_when_taken_over"],
      "lock-takeover", 600,
    ),
    suite("diagnostics-tests", ["-p", "orchestrator-diagnostics"], "diagnostics"),
    suite("runtime-command-line-tests", ["-p", "orchestrator-runtime", "--lib", "command_line"], "runtime-command-line", 600),
    suite(
      "cli-command-line-tests",
      ["-p", "orchestrator-cli", "--lib", "--", "os_command_line_limit", "65000_character_objective"],
      "cli-command-line", 600,
    ),
  );

  if (win) {
    gates.push(
      {
        name: "windows-transport-tests", mode: "test", cwd: ".", exe: "cargo", isolated: true, timeout: 1800,
        args: ["test", "--locked", "-p", "orchestrator-ipc", "windows_transport"],
        expect: counts["windows-transport"],
      },
      {
        // The binary p12-windows-checks needs. Cached output is legitimate here (the test gates may have built
        // the library), so the shape is the `Finished` line and the artifact, not a `Compiling` line.
        name: "cli-build", mode: "exit", cwd: ".", exe: "cargo", timeout: 1800, needs: ["daemon-build"],
        args: ["build", "--locked", "-p", "orchestrator-cli"], pattern: "^\\s*Finished\\b",
        artifacts: [{ target: "debug/orchestrator-cli.exe", record: "cli-binary.txt" }],
      },
      {
        // The Priority 12 by-hand checks (data-directory ACLs, command-line refusal). Placeholders in args are
        // expanded by run-gates.mjs. The verdict line is parsed by parse.mjs#checkP12; any verdict but PASS fails.
        name: "p12-windows-checks", mode: "p12", cwd: ".", exe: "pwsh.exe", timeout: 900, needs: ["daemon-build", "cli-build"],
        args: [
          "-NoProfile", "-File", "scripts\\ci\\p12-windows-checks.ps1",
          "-TargetDir", "{target}", "-RunRoot", "{testTmp}\\p12", "-EvidenceDir", "{evidence}",
        ],
      },
      {
        // Compiles the eval harness and its tests on Windows, since the macOS workspace shards run them.
        name: "evals-build", mode: "exit", cwd: ".", exe: "cargo", timeout: 1800,
        args: ["build", "--locked", "-p", "orchestrator-evals", "--all-targets"],
      },
    );
  }

  gates.push(
    {
      // The `single_match` warnings in orchestrator-runtime (CLIPPY_BASELINE) are the known baseline; any other
      // diagnostic is reported in the summary and does not change the verdict.
      name: "clippy-scoped", mode: "lint", cwd: ".", exe: "cargo",
      args: ["clippy", "--locked", "-p", "orchestrator-ipc", "-p", "orchestrator-daemon", "--all-targets"],
      crates: ["orchestrator-ipc", "orchestrator-daemon"],
      baseline: clippyBaselinePattern(CLIPPY_BASELINE),
    },
  );

  if (!win) {
    const workspaceShard = process.env.WORKSPACE_TEST_SHARD;
    const workspaceArgs = workspaceShard === "1/2"
      ? ["test", "--locked", "-p", "orchestrator-core", "-p", "orchestrator-agents", "-p", "orchestrator-git", "-p", "orchestrator-private-fs", "-p", "orchestrator-runtime", "-p", "orchestrator-diagnostics", "-p", "orchestrator-fake-agent", "-p", "orchestrator-evals"]
      : workspaceShard === "2/2"
        ? ["test", "--locked", "-p", "orchestrator-engine", "-p", "orchestrator-host-metrics", "-p", "orchestrator-local-usage", "-p", "orchestrator-cli", "-p", "orchestrator-cloud"]
        : [
            "test", "--locked", "--workspace",
            "--exclude", "orchestrator-daemon", "--exclude", "orchestrator-store", "--exclude", "orchestrator-ipc",
          ];
    gates.push({
      name: "workspace-tests", mode: "test", cwd: ".", exe: "cargo", isolated: true, timeout: 3600,
      // The crates that daemon-tests, store-tests and ipc-tests run whole are excluded, so no test runs twice.
      args: workspaceArgs,
    });
  }

  gates.push(
    { name: "desktop-npm-ci", mode: "exit", cwd: UI, exe: "npm", args: ["ci"], timeout: 1200 },
    { name: "desktop-tsc", mode: "exit", cwd: UI, exe: "npx", args: ["tsc", "-b"], timeout: 900, needs: ["desktop-npm-ci"] },
    {
      name: "desktop-build", mode: "exit", cwd: UI, exe: "npm", args: ["run", "build"], timeout: 900,
      pattern: "\\bbuilt in \\d", needs: ["desktop-npm-ci"],
    },
    {
      name: "desktop-vitest", mode: "vitest", cwd: UI, exe: "npx", args: ["vitest", "run", ...(process.env.VITEST_SHARD ? ["--shard", process.env.VITEST_SHARD] : [])], timeout: 1200,
      needs: ["desktop-npm-ci"],
    },
  );

  if (!win) {
    gates.push({
      // Real daemon over a Unix socket: not runnable on Windows (see UNPROVEN_ROWS).
      name: "desktop-e2e", mode: "vitest", cwd: UI, exe: "npm", args: ["run", "test:e2e"], timeout: 1800,
      needs: ["desktop-npm-ci", "daemon-build"],
      env: { ORCH_DAEMON_BIN: { target: "debug/orchestrator-daemon" } },
    });
    // Browser geometry (apps/desktop/e2e/geometry.spec.ts) in the installed Chrome; macOS only, like the e2e above.
    gates.push({
      name: "desktop-geometry", mode: "exit", cwd: UI, exe: "npx", args: ["playwright", "test"], timeout: 1200,
      needs: ["desktop-npm-ci"],
    });
  }

  gates.push(
    {
      name: "tauri-build", mode: "build", cwd: TAURI, exe: "cargo", args: ["build", "--locked"], timeout: 3600,
      crates: ["agent-orch-desktop"], needs: ["desktop-build"],
      artifacts: [{ target: `debug/MCAO${exe}`, record: "tauri-binary.txt" }],
    },
    (() => {
      const tauriShard = process.env.TAURI_TEST_SHARD;
      if (!tauriShard) {
        return {
          name: "tauri-tests", mode: "test", cwd: TAURI, exe: "cargo", isolated: true, timeout: 3600,
          args: ["test", "--locked"], needs: ["desktop-build"],
          expect: counts.tauri,
        };
      }
      const { index, total } = parseShardSpec(tauriShard);
      return {
        name: "tauri-tests", mode: "test", cwd: TAURI, exe: "node", isolated: true, timeout: 3600,
        args: ["../../../scripts/ci/cargo-shard.mjs", "--pkg", "agent-orch-desktop", "--kind", "pkg", "--shard", tauriShard],
        needs: ["desktop-build"],
        expect: counts.tauri.filter((name) => testBelongsToShard(name, index, total)),
      };
    })(),
    { name: "tauri-clippy-clean", mode: "exit", cwd: TAURI, exe: "cargo", args: ["clean", "-p", "agent-orch-desktop"], timeout: 900 },
    {
      name: "tauri-clippy", mode: "lint", cwd: TAURI, exe: "cargo", timeout: 3600, needs: ["desktop-build"],
      args: ["clippy", "--locked", "--all-targets", "--verbose"],
      crateNames: ["agent_orch_desktop_lib", "MCAO"],
    },
  );

  gates.push(
    win
      ? {
          name: "desktop-package-win", mode: "exit", cwd: UI, exe: "npm", args: ["run", "package:win"], timeout: 3600,
          needs: ["desktop-npm-ci"],
          artifacts: [{ target: `release/bundle/nsis/MCAO_${APP_VERSION}_x64-setup.exe`, record: "installer.txt" }],
        }
      : {
          name: "desktop-package-mac", mode: "exit", cwd: UI, exe: "npm", args: ["run", "package:mac"], timeout: 3600,
          needs: ["desktop-npm-ci"],
          artifacts: [
            { target: "release/bundle/macos/MCAO.app/Contents/MacOS/MCAO", record: "app-binary.txt" },
            { target: "release/bundle/macos/MCAO.app/Contents/MacOS/orchestrator-daemon", record: "app-sidecar.txt" },
          ],
        },
  );
  return gates;
}
