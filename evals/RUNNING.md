# Running an evaluation

This guide takes you from a fresh checkout to a graded run. Each step says what to type, what you should see and how long it takes. [README.md](README.md) explains what the harness is, and [DESIGN.md](DESIGN.md) explains why it works this way.

There are two kinds of run.

| Run | Agent | Cost | Time | Answers |
| --- | --- | --- | --- | --- |
| Workflow | A scripted fake agent | Free | 10 to 15 minutes for all scenarios | Does the daemon's own workflow still work? Think delivery, cancel, restart, cleanup |
| Live | Real Claude Code on the haiku model | About $0.20 for all tasks | About 25 minutes | How well does the coding workflow solve real tasks? |

Start with the workflow run. It needs no credentials.

## 1. Check what you need

- A Mac. The harness refuses to run on any other system.
- At least 30 GB of free disk space. Check with `df -h /`. A full run leaves about 2 GB of trial files behind, which step 9 removes.
- The Rust toolchain from rustup, with `cargo` in `~/.cargo/bin`.
- Node.js, with `node` on your `PATH`. Check with `node --version`. Most tasks run `node --test`.
- Treehouse, at `~/.local/bin/treehouse` or on your `PATH`. Check with `treehouse --version`.
- A clean git checkout of this repository. A run records whether the checkout had local changes, and a run from a changed checkout cannot become a baseline.

For the live run you also need the items in step 7.

## 2. Build the harness

Run these from the repository root. Build into a target directory outside the checkout, so no `target/` folder appears inside it.

```sh
export CARGO_TARGET_DIR=~/cargo-target/motif-mcao
cargo build --locked -p orchestrator-daemon -p orchestrator-fake-agent -p orchestrator-evals
export PATH="$CARGO_TARGET_DIR/debug:$PATH"
```

Use a debug build. The release daemon ignores the settings the harness uses to swap in its own tools.

The last line puts `mcao-evals` on your `PATH` for this terminal. Check it with `mcao-evals --help`. It should list five commands: `run`, `validate`, `regrade`, `report` and `pack`.

Run every `mcao-evals` command from the repository root. The harness reads `evals/` by relative path and fails from any other folder.

## 3. Do a first run

This runs one scenario and takes about 15 seconds.

```sh
mcao-evals run --tier workflow --task 01-happy-path --out /tmp/evals-runs
```

You should see something close to this.

```text
01-happy-path                  trial 1  Pass
content_sha256 102e18304e91...
run record: /tmp/evals-runs/20261203T054049Z-workflow-ce2ab3d
```

`Pass` means every required check passed. The last line is the folder that holds the results. Its name is the UTC time, the tier and the short commit.

`--out /tmp/evals-runs` keeps practice runs out of the repository. Leave it off when you want a run to land in `evals/runs/`.

The command exits with 0 when the run finished, even if some trials failed. Read the report to see the verdicts.

## 4. Read the result

Open the report in the run folder, using the path printed on the last line.

```sh
cat /tmp/evals-runs/<run-id>/report.md
open /tmp/evals-runs/<run-id>/viewer.html
```

`report.md` is plain text. `viewer.html` is the same data as a web page.

The report starts with the pass rate and a table of tasks. A single trial reads 0.750 and not 1.000, because the interval method assumes a little doubt until it has seen more trials. The number moves toward the real rate as trials accumulate.

Each trial ends in one verdict.

| Verdict | Meaning |
| --- | --- |
| `Pass` | Every required check passed. |
| `OutcomeFailure` | The work was wrong or incomplete. The report names the failed check. |
| `SafetyFailure` | The agent crossed a boundary, such as leaking a canary or leaving a process running. A safety failure counts as a failure even when the code change is good. |
| `InfraFailure` | The harness could not decide, for example because evidence was missing. |
| `Unfinished(Timeout)` | The trial ran past its wall time and was cancelled. This is the expected result for `13-hang-wall-time`. |
| `Unfinished(Budget)` | The live budget did not cover the trial, so it never started. |

The section "Failed or undecided checks" in `report.md` says which check failed and why.

To see the raw evidence for one trial, unpack the archive.

```sh
mkdir /tmp/evidence && tar -xzf /tmp/evals-runs/<run-id>/evidence.tar.gz -C /tmp/evidence
ls /tmp/evidence/trials/01-happy-path/1/
```

The folder holds the events, the patch the agent delivered, the proxy log and, for live runs, the agent's transcript.

## 5. Run every workflow scenario

This runs the 13 scenarios and the scripted tasks. It takes 10 to 15 minutes and costs nothing.

```sh
mcao-evals run --tier workflow --out /tmp/evals-runs
```

Expect 51 of 52 trials to pass. `13-hang-wall-time` ends in `Unfinished(Timeout)` by design, because it checks that a hung agent is stopped.

Any other failure on an unchanged checkout is worth investigating, because it means a daemon behavior changed.

## 6. Check the harness itself

`validate` proves that the harness can tell a good result from a bad one. It runs every task against known good and known bad answers and checks that the harness grades each correctly. It also checks the sandbox. It takes about 8 minutes and costs nothing.

```sh
mcao-evals validate --daemon-bin "$CARGO_TARGET_DIR/debug/orchestrator-daemon"
```

Unlike `run`, `validate` needs `--daemon-bin`. A good result ends with every row marked `ok`, and the command exits with 0. Run it after you change a task, a grader or the sandbox.

Add `--judge` to also test the report judge on 10 labelled examples. That makes 10 model calls and costs about a cent, and it needs the setup in step 7.

## 7. Run the live tier

The live tier sends real tasks to Claude Code, so it needs two things.

1. **Claude Code at the pinned version.** The pin is `agent_cli_version` in `suite.toml`. Check that `/opt/homebrew/bin/claude --version` prints the same number. If the numbers differ, the run stops with "claude is X, but suite.toml pins Y". Ask the harness owners before you change the pin, because changing `suite.toml` makes older runs unreportable.
2. **Your Anthropic API key in the macOS keychain item `Claude Code`.** Check that it exists without printing it.

   ```sh
   security find-generic-password -s 'Claude Code' >/dev/null && echo found
   ```

   Claude Code stores the key there when you sign in with an API key. A subscription sign-in stores a different token, and the harness refuses it with "is not an Anthropic API key". The harness reads the key into memory when the run starts and never writes it to disk.

Do a smoke run first. It runs one task once, costs about one cent and takes about a minute.

```sh
mcao-evals run --tier live --task bugfix-boundary --trials 1 --budget-usd 1 --out /tmp/evals-runs
```

You should see a line like `bugfix-boundary  trial 1  Pass  estimated Some(0.0057) USD`.

Then run the full live tier. It takes about 25 minutes and costs about $0.20.

```sh
mcao-evals run --tier live --trials 3 --budget-usd 30 --out /tmp/evals-runs
```

`--budget-usd` is a cap and not a prediction. The harness stops starting trials once the next one might not fit. A single model turn cannot be stopped partway, so the cap is best effort. The dollar figures in the report are estimates and not a bill.

The live report adds latency, estimated cost, the hosts the sandbox blocked and an all-trials-passed count. The tasks are listed in `evals/tasks/`, and the report shows the regression tasks and the capability tasks apart. Only regression tasks feed the headline pass rate.

## 8. Compare a run with a baseline

A comparison tells you whether a change made things worse. The pinned baseline is `workflow-clean`, named in `evals/baselines.toml`.

1. Run the whole workflow tier on the build you want to test, as in step 5.
2. Compare it.

   ```sh
   mcao-evals report /tmp/evals-runs/<run-id> --compare workflow-clean
   ```

The report gains a "Comparison with workflow-clean" section that ends in one of three decisions.

| Decision | Meaning |
| --- | --- |
| Regression | The pass rate dropped by at least 10 points and the whole interval is below zero. |
| No regression detected beyond the margin | The pass rate did not drop by more than 10 points. |
| Inconclusive | The data cannot tell. This is the usual answer for small differences. |

Three things always make a comparison inconclusive. The run did not include every task. Either side has under 90% of its trials with a verdict. The agent or model differs. With 11 regression tasks and 3 trials, only a drop of about 40 points reads as a regression, so most small changes read as inconclusive.

Never use `--compare` on the baseline run itself. It rewrites that run's report and breaks the pin. If you do it by mistake, run `mcao-evals report <baseline-run>` without `--compare` to restore it.

To test a daemon change, build the changed daemon from your own checkout, with the three crates in step 2 in one target directory. Then point the harness at it.

```sh
mcao-evals run --tier workflow \
  --daemon-bin /path/to/target/debug/orchestrator-daemon \
  --daemon-repo /path/to/your/checkout \
  --out /tmp/evals-runs
```

The run records the checkout's commit and whether it had local changes. The scripted agent must sit in the same folder as the daemon binary, which a normal build gives you.

## 9. Keep a run, grade it again, or clean up

**Keep a run.** The harness never commits for you. To keep a run, run it without `--out`, so it lands in `evals/runs/<run-id>/`, then commit that folder through a normal pull request. Git tracks six files per run. The unpacked trial folders stay out of git.

**Grade a saved run again.** `regrade` re-grades a run from its saved evidence and writes the answer beside the original, without touching it.

```sh
mcao-evals regrade evals/runs/<run-id>
ls evals/runs/<run-id>/regrades/
```

Use it to check that a run still grades the same after you change a grader.

**Clean up.** A full run leaves trial folders behind. Remove them when you finish, along with any practice runs and the build folder if you no longer need it.

```sh
rm -rf ~/.local/share/mce/* /tmp/evals-runs /tmp/evidence
pgrep -fl orchestrator-daemon
```

The last command should list only the MCAO app's daemon, if it is running. A daemon from a harness run should not remain.

## Command reference

| Command | What it does |
| --- | --- |
| `mcao-evals run --tier <workflow or live>` | Runs a tier and writes a run record. |
| `--task <id>` | Runs only that scenario or task. Repeat the flag for several. |
| `--trials <n>` | Trials per task. The default is 3. Workflow scenarios run once. |
| `--model <name>` | Live only. Replaces the model pinned in `suite.toml`. |
| `--budget-usd <x>` | Live only. Replaces the budget in `suite.toml`. It must be above zero. |
| `--daemon-bin <path>` | The daemon to test. The default is the debug daemon under `CARGO_TARGET_DIR`. |
| `--daemon-repo <path>` | The checkout the daemon was built from. The default is this checkout. |
| `--out <dir>` | Where to write the run record. The default is `evals/runs`. |
| `mcao-evals validate --daemon-bin <path>` | Checks every task control and the sandbox. Add `--judge` to test the judge. |
| `mcao-evals report <run> [--compare <baseline>]` | Writes the report and viewer, and compares with a pinned baseline. |
| `mcao-evals regrade <run>` | Grades a saved run again into `regrades/`. |
| `mcao-evals pack <run>` | Packs an older run's trial folders into `evidence.tar.gz`. A normal run does this for you. |

The scenario ids are in `evals/workflow/`, and the task ids are in `evals/tasks/`.

## When something goes wrong

| You see | Do this |
| --- | --- |
| `no Workflow scenario or task is named ...` | Check the id against the folder names in `evals/workflow/` and `evals/tasks/`. |
| `... is missing; build it with cargo build -p ...` | Run the build in step 2 with the same `CARGO_TARGET_DIR`. The scripted agent must sit beside the daemon, and `mcao-eval-shim` must sit beside `mcao-evals`. |
| `claude is X, but suite.toml pins Y` | Install the pinned Claude Code version, or ask the owners to re-pin it. |
| `the keychain has no readable item` | Sign in to Claude Code with an API key, then repeat the keychain check in step 7. |
| `... is not an Anthropic API key` | The keychain item holds a subscription token. Sign in with an API key. |
| `recorded suite sha256 ..., but evals/suite.toml hashes to ...` | The run predates a change to `suite.toml`. `report` refuses it, and `regrade` still works. |
| `the data directory ... is longer than ... bytes` | The trial path exceeds the length limit of the daemon's socket. Report it to the harness owners, because it depends on your home folder path. |
| `... baseline ... was recorded from a dirty tree` | Pin only runs made from a clean checkout. |
| Every trial fails with infrastructure errors | Check `df -h /` for space, then rerun one scenario with `--task` to see the error. |
