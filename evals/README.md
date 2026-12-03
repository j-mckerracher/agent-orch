# MCAO eval harness

The harness runs the real `orchestrator-daemon` over its IPC on fixed coding tasks. It grades the evidence the controller saved, reports pass rates with uncertainty, and counts a safety failure as a failure even when the code change passes. The design and every decision behind it are in [DESIGN.md](DESIGN.md). What has been demonstrated, and how, is in [ACCEPTANCE.md](ACCEPTANCE.md).

To run an evaluation, follow the step-by-step guide in [RUNNING.md](RUNNING.md). This file is the overview and the reference.

## Tiers

| Tier | Agent | Cost | Use it to |
| --- | --- | --- | --- |
| `workflow` | Scripted fake agent (`orchestrator-fake-agent`) | Free | Check the daemon's own workflow: delivery, cancel, restart, cleanup and recovery |
| `live` | Real Claude Code with the pinned haiku model | A few cents per trial | Compare how well the coding workflow solves the tasks |

Both tiers run only on macOS, because the sandbox is a Seatbelt profile and the survivor scan reads macOS process tables. Other platforms compile the crate and refuse `run`.

## Prerequisites

- A debug build of the daemon, the fake agent and the harness. Build them into a target directory outside the checkout:

  ```sh
  CARGO_TARGET_DIR=~/cargo-target/motif-mcao cargo build --locked \
    -p orchestrator-daemon -p orchestrator-fake-agent -p orchestrator-evals
  ```

- For the live tier only, Claude Code at `/opt/homebrew/bin/claude` at the version pinned in `suite.toml`, and your Claude API key in the macOS keychain item `Claude Code`. Claude Code stores the key there when you sign in with an API key. A subscription sign-in stores an OAuth token instead, and the live tier does not support that.

## Commands

Run every command from the repository root, with the same `CARGO_TARGET_DIR`.

| Command | What it does |
| --- | --- |
| `mcao-evals validate --daemon-bin <daemon>` | Checks every task's controls, the qualification patches, the stats vectors and the sandbox boundary probes. It spends nothing. Unlike `run`, it needs `--daemon-bin`, such as `$CARGO_TARGET_DIR/debug/orchestrator-daemon` |
| `mcao-evals validate --daemon-bin <daemon> --judge` | Also runs the ten judge calibration items. It spends about one cent |
| `mcao-evals run --tier workflow` | Runs the 13 workflow scenarios and the scripted task trials |
| `mcao-evals run --tier live` | Runs 10 live tasks with 3 trials each, within the budget in `suite.toml` |
| `mcao-evals report <run> --compare <baseline>` | Compares a run with a baseline pinned in `baselines.toml` |
| `mcao-evals regrade <run>` | Grades a recorded run again from its committed files and writes the result beside the original |

Add `--task <id>` to run one task, `--trials <n>` to change the trial count, and `--budget-usd <x>` to change the live budget. `--daemon-bin` and `--daemon-repo` point the harness at another daemon build, such as a qualification mutant.

## Run records

Each run writes `evals/runs/<run-id>/`. Git tracks six files per run: `run.json`, `results.jsonl`, `summary.json`, `report.md`, `evidence.tar.gz` and `MANIFEST.sha256`. `results.jsonl` holds every verdict and check result in plain text. `evidence.tar.gz` holds the per-trial evidence, and `regrade` reads it, so a fresh clone can re-check any run. The harness never commits or pushes. Commit a run you want to keep through a normal PR.

A run from a checkout with local changes records that fact and cannot become a baseline.

## Reading results

- The primary number is the macro pass rate over the regression tasks, with a 95% interval. Capability tasks are reported for information only. A run with no regression task has no primary number, so its report omits it.
- A comparison reads "regression", "no regression detected beyond the margin" or "inconclusive". With 11 tasks and 3 trials, only a drop of about 40 points reads as a regression, so most small changes read as inconclusive. A comparison covers the whole regression list, so a task the candidate did not run makes the result inconclusive. A task whose files changed between the two runs makes the comparison refuse.
- Dollar figures are estimates. The CLI's reported cost is used when it reports one, and otherwise a price table. Neither is a bill.
- The live budget is best effort. The harness stops starting trials once the next one might not fit. A single Claude turn cannot be stopped at the per-trial cap, because Claude Code reports usage only when the turn ends, so the trial's wall timeout is the real bound. Every money value must be finite, and budgets and caps must be above zero.

## What the sandbox does not protect

- In the live tier the agent's environment holds your Claude API key, so the agent can read it. The proxy allows only `api.anthropic.com`, but a request to that host can still carry the key. After each trial the harness overwrites any copy of the key left in the trial's files.
- The live profile denies reads under your home folder, except the trial's own files and the Rust toolchain. Files outside your home folder that macOS lets any process read stay readable.
- The live profile allows connections to this Mac's own addresses, because Seatbelt's `localhost` rule also admits the LAN address. A service listening on this Mac is reachable from a live trial.
- The agent can read the daemon's token and store inside its own trial.
- On this macOS version the daemon's cleanup sweep cannot see the environment of platform binaries, so a detached `/bin/sh` child can outlive its task (DESIGN section 5, discrepancy h).
