# Orchestration resilience tests

The test contract follows the Vision in [STRATEGY.md](../../STRATEGY.md). The user sets the objective and bounds. Coordinators keep the objective in view and delegate the work. The scheduler decides when an admitted task can run. Worker text describes what a worker saw or did, while independent evidence determines verification and delivery. Protected merges and other actions outside the granted bounds still require human authority.

## Authoritative records and invariants

| Invariant | Authority and durable record | Interruption or limit |
|---|---|---|
| An automatic wake cannot override the latest task state. Old waits and failures remain history. | The task row and its sequence of durable transitions commit together. The wake observer compares transition generations, and the store checks the selected generation again before claiming a turn. | An event can be observed before or after recovery. A state change after claim is not covered by the claim guard. |
| An automatic route cannot add another unanswered request for the same recipient. A user-approved route and a route to another target are still valid. | The proposal and approval event record authority. The open request is a routed request without an answer report. The recipient check and route insert share the same write transaction. | A proposal or its snapshot can be stale by execution time. Replaying a committed proposal returns its recorded request before testing current admission. |
| Workstream findings go to the owning coordinator. Escalations and reports have their own authors. | The workstream link identifies the owner. The routed request names the recipient, and coordinator report records retain `author`, `verb`, request and task identifiers. Worker facts cite the exact transition where available. | The observer records the wake separately from the facts. One text slot can defer otherwise eligible report or worker text. |
| Parking to deliver a message is not a worker blocker. | The executor owns the process and records `ExecutionParked`. A genuine worker wait records `WorkerWaiting` with its attempt and session. | The old process must stop before it can be resumed. A worker claim for an obsolete attempt must not change the current one. |
| A report is data. The prompt marks cuts and identifies the task whose durable report can be read. | The worker's final report is sanitized and stored with its attempt, a size limit and a truncation flag. The relay applies a second size limit after redacting paths and escaping its delimiters. A successful relay and a completed user objective are different facts. | A receiving turn can ignore an important finding. Text beyond the durable capture cap is not available in the report. |
| Deferred handoffs survive a rolling cap. An unrelated scope can settle and start work while one report cannot settle. | The wake record owns eligibility and deferral. A claim and its ledger entry commit together. The ledger records starts and later usage receipts supply tokens. | One charge is kept if the process dies after claim. A settlement fault keeps history pending for retry. The token total is observed after turns, not reserved in advance. |
| Successful routing, execution, verification, delivery and release are different states. | The original brief and grant bound delegation. The task contract, attempt and candidate identify work performed, the verification record cites the candidate, and the PR and review records determine delivery. | A report-only task can finish without a diff. A code task cannot use that rule to pass verification. A PR creation receipt does not prove merge or release. |

Task admission moves `Created` to `Queued`. The scheduler moves a queued task to `Running` if dependencies, resources and authority allow it. The process owner can park or cancel a running process. The worker can report a wait, and an authorized message can resume a waiting attempt. The supervisor moves a candidate to `Verifying`; the bound policy and verification evidence determine success or verification failure. Execution failure and verification failure can enter the queue again through an authorized retry. Success and cancellation do not resume by automatic retry. An explicit user follow-up can start a new attempt.

Wake observation commits records and the event cursor together. A wake is pending, noticed or skipped when recorded. A claim moves pending records to running and writes their ledger entry. A running record may settle as handled, failed or skipped, or return to pending. A superseded pending record can become a notice without starting a turn. A report that could not be relayed stays readable even after its relay retries end.

## Coverage

The historical record is [PR #2274](https://github.com/mc-innersource/motif-mcao/pull/2274) and [DPES-1428](https://mccdh.atlassian.net/browse/DPES-1428). The record establishes truncation, missing worker evidence, unnecessary routing, false waits and attribution errors. The incident turn trace was not available. The replay uses synthetic reports and a reconstructed order. Reader source qualification, release approval, deployed image identity and a later authorized run are separate gates.

| Family | Executable cases | What remains unproven |
|---|---|---|
| A. Event order | `incident_replay_superseded_blocker_never_spends_a_wake` varies observation before and after resolution. `generated_transitions_match_the_reference` combines wait, resume, cancel, verify, observe, deliver and restart. | Events from every kind of earlier attempt, ownership change, and a model action that becomes obsolete after the turn starts. |
| B. Routing and ownership | `concurrent_approved_wake_routes_cannot_both_commit` uses two independent SQLite handles and a barrier. Coordinator recovery and user approval tests cover replay and the authority exception. The incident report replay compares the actual prompt and checks nested ownership. | Semantic duplicates after a request has been answered, request timeout policy, and concurrent ownership changes. |
| C. Worker lifecycle | `a_message_to_a_running_worker_resumes_it_without_reporting_it_blocked` exercises a real scripted worker process. The generated test checks waits and resumption against current task state. | Live interruption, disconnection, cancellation and reconnection races across all adapters and native platforms. |
| D. Evidence | `incident_replay_report_survives_hourly_pause_and_restart` checks a near-limit finding, omitted-tail marker, path redaction and quoted provenance in the actual model input. Store and report tests check UTF-8 boundaries and delimiter escaping. | All field limits in combination, loss through multiple summaries, contradictory evidence and missing supporting artifacts. |
| E. Budget and recovery | The report replay combines nesting, a cap, a stale wait and restart. `a_committed_report_survives_wake_write_faults_restart_and_turn_timeout` uses two SQLite write faults, a scripted model timeout and recovery. `failed_recovery_of_a_claim_without_a_turn_is_retried_on_tick` tests a claim without a turn. `a_report_settlement_failure_does_not_starve_an_unrelated_coordinator` tests one failing scope alongside a ready scope. | Full crash-boundary coverage, simultaneous budget use across scopes, exact preflight token limits and fairness under a large persistent backlog. |
| F. Completion | `successful_report_and_requested_pull_request_do_not_complete_the_objective` checks that a successful investigation with no verification and an unstarted PR-delivery task leave both acceptance gates pending. `a_worker_that_opened_its_pull_request_waits_for_it_and_a_resumed_run_that_ends_waits_again` now links the running task to a two-gate objective and checks that its PR claim and waiting state do not satisfy verification or merge. `landing_poller_with_no_pull_request_yet_stores_nothing_and_tries_again`, candidate verification tests, and delivery acceptance tests cover the adjacent PR-discovery, candidate and approval boundaries. | No full live run follows a user objective through multiple coordinators, independent verification, PR creation, a human-authorized merge and release. In particular, unattended completion up to the human-controlled merge boundary remains unproven. |

Cases combine related boundaries instead of enumerating all permutations. The generated model covers one task and the number of wake claims for its current wait. It does not call production transition or wake classification functions. On a mismatch, the runner prints the seed, original length and an operation list minimized by deletion. The extended tests add longer sequences and a two-workstream backlog over repeated budget windows and restarts. They do not constitute a pairwise covering array.

## Run the tests

Use the repository's Rust toolchain. Put `CARGO_TARGET_DIR` outside the worktree. The non-ignored tests run in the existing daemon test jobs. The commands below run the stages separately.

```sh
cargo test --locked -p orchestrator-daemon --bin orchestrator-daemon incident_replay
cargo test --locked -p orchestrator-daemon --bin orchestrator-daemon api::wake::tests
cargo test --locked -p orchestrator-daemon --bin orchestrator-daemon api::coordinator_tests
cargo test --locked -p orchestrator-daemon --bin orchestrator-daemon 'api::wake::tests::model::extended_' -- --ignored --nocapture
cargo test --locked -p orchestrator-store --test wake_migrations
```

Replace the `incident_replay` filter with a test name from the matrix to reproduce an individual result. The native executor cases also need `AGENT_ORCH_TREEHOUSE_PROGRAM` set to the absolute path of the test Treehouse binary. The injected-fault cases use real SQLite transactions and test-only triggers in temporary stores. They do not use a provider or modify an active daemon.

Run the completion-boundary cases with:

```sh
cargo test --locked -p orchestrator-daemon --bin orchestrator-daemon successful_report_and_requested_pull_request_do_not_complete_the_objective
AGENT_ORCH_TREEHOUSE_PROGRAM=/absolute/path/to/treehouse \
  cargo test --locked -p orchestrator-daemon --bin orchestrator-daemon \
  a_worker_that_opened_its_pull_request_waits_for_it_and_a_resumed_run_that_ends_waits_again
```

### Live test

`live_nested_report_preserves_the_verified_boundary` launches a real daemon, one read-only worker and a nested coordinator. It runs in a temporary directory, does not create a repository or a PR, and disables cloud dispatch, MCP and automatic action execution. The worker receives a synthetic evidence file. The coordinator receives the report in a normal wake. The test checks the pending approval label, durable report, budgets and route count.

```sh
MCAO_LIVE_AGENT=codex \
MCAO_LIVE_CODEX_HOME=/absolute/path/to/authorized-codex-profile \
AGENT_ORCH_CONVERSATION_PINS=codex@0.177.0 \
cargo test --locked -p orchestrator-daemon --test conversation_runtime \
  live_nested_report_preserves_the_verified_boundary -- --ignored --nocapture
```

For Copilot, set `MCAO_LIVE_AGENT=copilot`, pin the installed version, and supply authorized credentials in the environment. The test does not copy or print the credentials. Use only a profile approved for synthetic tests. The test has one worker attempt, caps the coordinator to one wake per scope, sets a 45 second conversation timeout and observes for at most 150 seconds after daemon startup. The test harness stops the daemon and deletes the temporary state. Keep a sanitized trial record with the adapter, selection, outcome, sequence and recorded usage. Do not retry a refused provider request until its prerequisite changes.

| Trial | Setup and sequence | Outcome |
|---|---|---|
| 1 | macOS, Codex CLI 0.177.0, default model. The daemon admitted the synthetic reader; the task did not reach provider launch. | Inconclusive. The fixture had pinned a Git checkout instead of an in-place assignment. No report or coordinator relay. |
| 2 | macOS, Codex CLI 0.177.0, default model. The corrected fixture launched the read-only worker. The provider rejected its turn because the workspace spend cap was reached. | Inconclusive. One worker process started, but it did not produce a report. No coordinator relay and no successful usage measurement. |
| 3 | macOS, Copilot CLI 1.0.128, default model and different synthetic wording. The daemon admitted the task; the adapter did not find the installed executable. | Inconclusive. No successful worker turn or coordinator relay. |
| 4 | Same Copilot scenario with an explicit executable path. The durable worker state became `Failed` before a report was written. | Inconclusive. The captured diagnostic did not establish the provider failure reason. No coordinator relay. |

Trial totals: zero passed, zero established an orchestration failure and four were inconclusive for model behavior. No live evidence supports the delayed blocker, near-limit text, interruption or budget contention scenarios. The deterministic replays are not substitutes for those trials.

### Local runs

On macOS, 24 selected replay, recovery, coordinator and generated cases passed. Three native executor cases initially stopped at a missing Treehouse environment setting. All three passed when rerun with the installed Treehouse binary. The five turn-link tests and six wake migration tests passed. The broad wake run passed 157 cases and failed one replay with the finding placed beyond the intended relay limit. The corrected replay passed in the selected run.

The two extended macOS tests passed. They ran 56 longer seeded sequences and relayed 24 reports across two workstreams over 12 hourly windows, with one restart per window. Each report reached a turn once. The independent stream continued to receive one turn per window while the backlog drained.

The completion-boundary additions passed on macOS: the objective/report regression, the scripted worker PR-wait integration test, the existing objective/evidence flow, the independent candidate-check test, and all 17 landing-poller tests. The candidate-check test first stopped because `AGENT_ORCH_TREEHOUSE_PROGRAM` was unset; it passed when rerun with the installed Treehouse binary. Workspace-wide `cargo fmt --check` reports pre-existing formatting differences, including `crates/orchestrator-agents/src/omp/adapter.rs` and unrelated lines in `executor_tests.rs`; those unrelated changes were not retained.

The Linux container passed seven selected cases, including both incident replays, generated sequences, injected faults and the route race. It did not run the native lifecycle tests. No Windows host or branch CI run executed these changes.

## Confirmed defects

| Severity | Trigger and impact | Root cause, correction and regression |
|---|---|---|
| High | A worker leaves a blocker, then leaves the wait before a wake starts. The old blocker consumes capacity and distracts the coordinator. | Observation treated the historical transition as current. Check the latest durable generation at observation and at claim. `incident_replay_superseded_blocker_never_spends_a_wake` failed before the change. |
| High | A new report arrives after the scope spends its hourly cap. No turn relays it even after capacity returns. | Cap handling skipped a distinct handoff permanently. Defer the handoff in SQLite without charging a new turn. `incident_replay_report_survives_hourly_pause_and_restart` failed before the change. |
| High | Two approved automatic actions concurrently route to the same coordinator. Both create unanswered requests. | The existing admission check preceded the write transaction. Read the approval actor and check open requests in the route insert transaction. The concurrent route regression failed before the change. |
| High | A completed report cannot commit its relay mark. A ready report in a different scope never starts. | A per-batch settlement error aborted the entire wake pass. Keep the affected record and emit a diagnostic without stopping other batches. `a_report_settlement_failure_does_not_starve_an_unrelated_coordinator` failed before the change. |

The changes let a person run more agents without supervising each handoff, and keep evidence available without changing who may approve or deliver work. They do not establish that MCAO can finish an arbitrary user objective without supervision. In particular, report arrival is not independent verification, and the trial does not attempt deployment.
