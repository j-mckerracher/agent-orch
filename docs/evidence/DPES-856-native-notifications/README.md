# DPES-856 native macOS run: decision notifications on current main

Source: `origin/main` at `ffc04b25`, which includes PR 1924 (merge `31ffc0d5`, 2026-12-03). Run on 2026-12-05 on macOS 26.7.3 (25G342), arm64, with a smoke build of MCAO 0.1.107 under the identifier `com.agent-orch.desktop.smoke`. Native phases ran 20:00–20:12 UTC.

## Results

**Outcome: partial.** The app's own state, the Dock badge, restart persistence and the decision lifecycle behave as designed. No macOS notification banner and no reminder could be produced on this Mac, so acceptance criteria 1 and 2 are not verified at the OS level. Criterion 3's local acknowledge path and the Settings controls were not run. Windows was not run (no host).

No banner was produced because the app sends nothing until macOS has answered for the app's identifier, and this identifier has never been answered. The answer needs a person at this Mac to click **Enable notifications** and then **Allow** (TC-ST-20B steps 1–2). Those steps were not clicked, and no System Settings, TCC or notification permission was changed.

### Passed (scripted)

| Check | Result | Log phase |
| --- | --- | --- |
| F2: off by default | With no settings file, the app wrote `enabled=false`, `reminder_interval_minutes=240` and `onboarding_answered=false` when the first decision arrived. The first-run question is still owed. | P1 |
| New decision while off | Recorded with its real journal request time, `new_notification_attempted=false`, and no notification recorded. | P1 |
| Dock badge follows the count, not the setting | `StatusLabel` read 1 with one pending decision while notifications were off (P1), and 2 with two pending while enabled but not yet answered by macOS (P3). It cleared to none at zero. | P1–P7 |
| Restart keeps settings and pending decisions | After a relaunch with `enabled=true, interval=5`, decision A kept its request time and its markers. | P2 |
| No alert without an OS answer (F1) | With `enabled=true`, neither decision was alerted or marked reminded at t0+330 s or t0+660 s. Nothing was recorded. | P3–P5 |
| Decided items leave the set | Rejecting A removed its marker and the badge dropped to 1. Rejecting B cleared the badge. | P6–P7 |
| Smoke tool refuses a long socket path | `--dry-run` with a 162-byte socket path: `error: daemon socket path is 162 bytes; this platform allows at most 103.` | `socket-path-probes.txt` |
| Daemon names the cause of a long socket path | A 114-byte socket path gave `daemon_failed` with the same length and limit, and exit 1. This closes the scout's F4. | `socket-path-probes.txt` |

### Not run, and why

| Item | Why | What is needed |
| --- | --- | --- |
| macOS authorization prompt (TC-ST-20B steps 1–2, TC-ST-20C) | Only a person can answer the OS prompt for an unanswered identifier | For TC-ST-20B (granted): a person clicks **Turn on notifications** and **Allow** on this Mac, then reruns the reminder phases. For TC-ST-20C (denied): on a fresh unanswered identifier, click **Turn on notifications** and choose **Don't Allow** and verify the denied state without running reminder delivery |
| Banner for a new approval (criterion 1) | Needs an OS permission of granted | As above |
| Reminders at the configured interval (criterion 2) | Needs an OS permission of granted. Only the state was observed, at a 5-minute interval | As above, plus a 5-minute observation window |
| Acknowledge reminders and Defer 60 minutes (criterion 3, local) | UI buttons. The logic is covered by unit tests, which run in CI and were not run here | A person in the app, following TC-ST-20 |
| Settings controls: interval select and custom field, save messages, Enable and Disable, Retry permission | No UI automation. Accessibility and Screen Recording permissions are not changed here | A person runs TC-ST-20 steps 1–8 |
| First-run dialog (TC-ST-20A) | UI only | A person |
| F1 permission text (for example "Permission: not asked yet") | Shown only in the Settings UI | A person. The underlying state is recorded above |
| Four-hour default cadence | A real run takes at least four hours. The default value 240 was observed | An overnight run |
| Screenshots | `screencapture` needs Screen Recording permission for the terminal, which is not changed here. A full-screen capture would also include unrelated windows, so none were taken or committed | A person takes a cropped capture of the MCAO window |
| Windows and Linux behavior, tray count | No Windows host | A run of TC-ST-20C and the tray count on Windows |

## Decisions in this run

- The run used the repository's own `seed_review` example, unchanged, to seed two reviewable tasks into a throwaway store. The store and the leased worktrees were under a `/tmp` directory, not the lane pool.
- "Turn on" was simulated by writing the app's settings file in the shape a Settings toggle writes it: `enabled`, `onboarding_answered` and `enable_notice_owed`, mode 0600. This skips the click and the OS prompt, which is the only route to delivery. The run therefore covers state and badge effects only.
- No screenshots, for the reasons above. Logs use labels A and B instead of approval IDs, and contain no secrets.
- The smoke identifier's Application Support folder already held `.window-state.json` from 2026-12-01. It was left in place. The `decision-notifications.json` the run created was removed at cleanup.

## Defects

None exposed by the steps that ran.

Observations for the captain, not defects:

1. Without an OS answer the app records nothing: no attempts and no reminders. The earlier scout run, on `31d1c2f1` before PR 1924, recorded attempts, because the permission plugin reported granted. The F1 fix is working, but a new install alerts nobody until a person turns notifications on and allows them (the F2 option chosen by the captain). `docs/settings.md` "Permission" states this.
2. The enable notice stays owed until the OS answers (`enable_notice_owed` stayed true from P2 to P8). Decisions that arrive before the answer are counted in that single notice when it goes out (`docs/settings.md` "Reminders and the badge"). That delivery path was not exercised.
3. The scout's F4 is closed on `main`. The smoke tool and the daemon both reject an over-long socket path with the cause named. No action.

## Reconciliation against origin/main

- PR 1924 (merge `31ffc0d5`, 2026-12-03T17:12:06Z) is an ancestor of `origin/main`. The scout report on `31d1c2f1` predates it and is superseded for F1–F3.
- The board's verification names "a Tauri bridge test and a manual native macOS run". The bridge tests run in CI and were not run here. This record is the manual native run, and it is partial.
- Constants: `DEFAULT_INTERVAL_MINUTES = 240`, `MIN_INTERVAL_MINUTES = 5`, `MAX_INTERVAL_MINUTES = 1440` (`apps/desktop/src-tauri/src/notifications.rs:34-36`). `Settings::default()` has `enabled: false` (`:54-58`).
- Permission is read with `UNUserNotificationCenter` and does not prompt (`:764-796`). The prompt is reached only through a `request_permission` set by an Enable, Turn on or Retry command (`:497`, `:814-858`).
- Delivery needs a granted or unknown permission (`notification_allowed`, `:1728-1733`). No send and no reminder is recorded without one.
- Reminders: the first is due at `requested_at + interval`, then one per interval. The check runs every 30 s (`reminder_due`, `:1695-1705`; tick at `:1186-1191`).
- An announcement restarts the interval for a decision that was already due, so an enable notice is not followed at once by a duplicate reminder (`record_announced`, `:1868-1889`). Read from code only.
- The daemon's socket check is the `daemon socket path is {len} bytes` error in `crates/orchestrator-ipc/src/lib.rs:425`. The smoke tool's check is `checkSocketPath` in `scripts/smoke/local-instance.mjs`.

## Method

Times are UTC. The full driver log is in `native-run-log.txt`.

1. Build. In `apps/desktop`: `npm ci --no-audit --no-fund`, then `CARGO_TARGET_DIR=$HOME/cargo-target/motif-mcao node scripts/package.mjs app --config '{"identifier":"com.agent-orch.desktop.smoke"}'`. Exit 0 in 248 s. The app is 415.70 MiB, identifier `com.agent-orch.desktop.smoke`, version 0.1.107. These are the same steps the smoke script plans. The script's launch step was not used, so the app could be started under the driver's control.
2. Seed. `cargo build --release -p orchestrator-daemon --example seed_review` (exit 0, 52 s). Then, against a stopped daemon and with the bundled treehouse set as `AGENT_ORCH_TREEHOUSE_PROGRAM`: `seed_review <data> <data>/review-repo <data>/worktrees dpes856-task-a` and the same for `dpes856-task-b`. Both exited 0.
3. Run. The driver started the bundled `orchestrator-daemon --data-dir <data> --approver-stdin`, with a per-run approver secret held in memory only. It opened the app with `open -n MCAO.app --env AGENT_ORCH_DATA_DIR=<data>`. It made two requests over IPC, `review.request_approval` and `approvals.resolve`, with the approver secret. It read `decision-notifications.json` and `lsappinfo info -only StatusLabel`. It signalled only the app and daemon it started. Wall time 725 s, exit 0.
4. Probes. The smoke tool's `--dry-run` with a long data directory, and the daemon run directly with a 114-byte socket path. Outputs are in `socket-path-probes.txt`.

No Enable, Turn on or Retry command was sent, so the app never asked macOS for permission. Nothing was clicked.

## Cleanup

Removed after the run: the built smoke app and its release artifacts in the shared target (`release/bundle`, `release/MCAO`, `release/orchestrator-daemon`, the `seed_review` example binary), the throwaway data directory, the run's `decision-notifications.json` under the smoke identifier, and the worktree's ignored build outputs. The shared dependency cache was kept.

## Reproduce

Follow steps 1–3 above. The driver is not committed because it holds an approver secret in memory. Its phase list and timings are in `native-run-log.txt`, which is enough to rebuild it.

## Acceptance re-verification

Re-checked on `origin/main` `9c8366c6` against the code and the tests. The native gaps stay open. Criteria are from Jira DPES-856.

| Criterion | Verdict | Evidence |
| --- | --- | --- |
| A new approval triggers a notification | Met by the decision logic. The OS banner is not proven here. | `notifications.rs` tests `delivery_requires_known_state_enabled_setting_and_a_granted_or_unreported_permission` and `first_launch_baseline_is_silent_and_a_reconnect_announces_what_appeared_while_disconnected`. Delivery needs notifications turned on (captain call F2) and an OS grant (F1). |
| An old pending decision re-notifies at the configured interval | Met by the schedule. The OS reminder is not proven here. | `reminder_fires_at_four_hours_then_every_four_hours_from_the_real_request_time`, `a_configured_interval_sets_each_reminder_and_a_change_applies_to_the_next_one` (new), and `decisions_waiting_on_a_dependency_are_excluded_from_reminders`. |
| Acknowledged or decided items stop reminders | Met. | `acknowledge_and_defer_are_local_and_leave_the_decision_pending`, `acknowledged_pending_decision_is_not_counted_notified_or_reminded`, `a_decision_that_is_decided_leaves_the_pending_list_and_is_never_reminded` (new), and `NotificationsSection.test.tsx` for the invoke payloads. |

Findings from the re-check:

1. Fixed. The notifier kept every answer in a per-connection buffer capped at 4096 entries until the first pending list was read. The daemon replays the whole journal before it answers that read. A journal with more than 4096 terminally answered approvals therefore failed each connection with "Acknowledgement backlog exceeded its safe limit." and reconnected in a loop. Now terminal answers (`approval.approved`, `approval.rejected`, `approval.superseded`) are kept only after the list reply while `review.changes_requested` (which leaves the approval `Requested` in `approvals.list`) is still kept before the reply, and replay progress refreshes the snapshot deadline (`answer_must_be_kept` and `Outstanding::refresh_deadline_for_replay`, tested by `only_an_answer_received_after_the_pending_list_reply_is_kept_for_reconciliation`). This was reproduced by reading `crates/orchestrator-ipc/src/session.rs` and the run loop, not by a local test run.
2. Not changed, by design. A decision raised while the app is closed is recorded silently at launch. Its first notice is its first reminder, one interval after its request. The age threshold and the repeat interval are one setting. At the default both are 4 hours (decision 72334).
3. Not changed. When the daemon reports no queue state, reminders pause until it does. The app and the daemon come from the same tree, which defines the queue capability.
