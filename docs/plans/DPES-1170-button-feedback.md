# DPES-1170: pending, success and failure feedback for every desktop button

Status: plan for captain approval. This document changes no code in `apps/desktop`.
Jira: DPES-1170 (To Do at the time of writing). Reconciled against origin/main `510bcb96` on 2026-12-07.

## 1. Summary

The shared feedback pattern is on main and in use. What remains is adoption. The inventory finds 78 partial controls, one control with no feedback, and 113 full controls that need a regression row.

The plan keeps the existing mechanism. It adds one keyed variant for list rows, fixes three gaps the inventory exposed, and splits the work into 11 small pull requests. Seven can start now. Three wait for open pull requests that own the same files, and S8 comes last.

## 2. Reconciliation with main

- `apps/desktop/src/ui/action.tsx` exports `useAction`, `ActionStatus` and `Outcome`. `ui/lastingAction.ts` exports `useLastingAction`. `Button` takes a `pending` prop (`ui/theme/primitives.tsx`), and `primitives.css` draws the pending state.
- `docs/contributing.md` has the section "Give every button feedback".
- `ui/views/settings/SettingsPages.feedback.test.tsx` is the only table-driven guard. It has four rows, all on the Notifications page: Save reminder interval, Disable notifications, Acknowledge reminders, and Defer reminders 60 minutes. It does not cover Enable notifications or the Retry for a failed status load.
- 46 commits on main carry DPES-1170. Pull request <https://github.com/mc-innersource/motif-mcao/pull/287> merged on 2026-11-21 with the first pass. Jira still says To Do.
- The Notifications work in the Jira text is done in code. The Rust side returns specific messages (`apps/desktop/src-tauri/src/notifications.rs`: "Reminder interval must be 5-1440 minutes or off.", "Unable to save notification settings."). Save reminder interval shows pending, "Already set to ..." for an unchanged value, a saved message, and a failure with Retry.
- The paths named in the Jira text exist: `apps/desktop/src/ui` and `apps/desktop/src/review`.
- `apps/desktop` has no i18n layer. Strings are English and sit in the components. See question Q4.
- `docs/plans/` did not exist. This plan is its first file. `docs/README.md` lists design records, so this plan gets one line there.

## 3. Inventory

### 3.1 Method

Six read-only passes read every non-test `.ts` and `.tsx` file under `apps/desktop/src` and classified each control that acts or can act: buttons, link buttons, menu items, checkboxes, radios and selects. Each control got one level:

- **full**: the handler runs through `useAction` or `useLastingAction` (or a named equivalent), the control shows pending, and success and failure both show beside it.
- **partial**: at least one of pending, a specific success, or a specific failure is missing. Or the result shows far from the control. Or a failure has no way to recover.
- **none**: the outcome never reaches the person.
- **no feedback needed**: navigation, disclosure, dialog close, draft edit, or a local change that is visible at once. `docs/contributing.md` exempts these.
- **flagged**: looks local, but awaits a daemon read or write. Listed in 3.3.

The passes read code only. Nothing ran in a browser. The author spot-checked the Notifications save path, the Review queue result strip, the chat Send button, the pending CSS, the guard table rows, the `pageSave` save path, and the composer sync that swallows errors. Entries marked UNVERIFIED depend on a helper body that no pass read.

### 3.2 Counts

| View | Controls | Full | Partial | None | No feedback needed | Flagged |
|---|---:|---:|---:|---:|---:|---:|
| Settings | 86 | 33 | 9 | 0 | 43 | 1 |
| Workstreams (includes Knowledge) | 80 | 18 | 14 | 0 | 48 | 0 |
| Review | 42 | 10 | 12 | 0 | 20 | 0 |
| Workspace, chat, activity | 79 | 17 | 17 | 1 | 40 | 4 |
| Tasks, agents, cloud | 78 | 20 | 16 | 0 | 42 | 0 |
| Shell, projects, MCP, skills, global | 92 | 15 | 10 | 0 | 66 | 1 |
| **Total** | **457** | **113** | **78** | **1** | **259** | **6** |

Twelve rows repeat a shared component already listed under another host: the chat composer (six rows), the CLI permission card (five rows), and the chat image retry (one row). Feedback differs by host, so each host keeps its row. The unique control count is 445.

### 3.3 Partial, none and flagged controls

The per-view tables list every control that is partial, none, or flagged. A control with full feedback appears in 3.4.

**Settings** (9 partial, 1 flagged)

| Where | Control | Kind | What is missing |
|---|---|---|---|
| `DispatchDefaultsSection.tsx:427` | Clear {agent} choice | local, runs an action | Status line sits at the bottom of the section, far from the button |
| `WorkClassesSection.tsx:42` | Retry (load failed) | read | No pending on the button |
| `AutonomySection.tsx:150` | Let the orchestrator act on its own | write | Success text is only "Saved." |
| `CliPermissionsSection.tsx:336` | Revoke | destructive | Result sits under the list, not by the row; no Retry |
| `GrantsSection.tsx:533` | Revoke | destructive | Result sits under the list, not by the row; no Retry |
| `GrantsSection.tsx:543` | Delete (ended grant) | destructive | No confirm step; result sits under the list |
| `MachineLoadSection.tsx:171` | Retry (read failed) | read | Spinner only; a repeat failure shows the same alert |
| `NotificationsSection.tsx:324` | Retry (status load failed) | read | No pending on the button |
| `StorageSection.tsx:112` | Refresh figures | read | A read failure leaves a notice with no Retry, and the button disappears |
| `PreferencesSection.tsx:440` (flagged) | Scope pickers | read | Shows loading and a failure notice already. Needs a test, not a fix |

**Workstreams** (14 partial)

| Where | Control | Kind | What is missing |
|---|---|---|---|
| `KnowledgeSection.tsx:164` | View (inherited document) | read | No pending; failure is text only, no Retry |
| `KnowledgeSection.tsx:413` | Save document | write | Result at section bottom; no Retry |
| `KnowledgeSection.tsx:429` | View document | read | No pending; failure at section bottom |
| `KnowledgeSection.tsx:432` | Edit document | read | No pending; failure at section bottom |
| `KnowledgeSection.tsx:435` | Confirm document | write | Result far from the control; no Retry |
| `KnowledgeSection.tsx:443` | Remove document | destructive | Result far from the control; no Retry; not lasting |
| `KnowledgeSection.tsx:544` | Add document | write | Result at section bottom; no Retry |
| `KnowledgeSection.tsx:569` | Restore document | write | Result far from the control; no Retry |
| `KnowledgeSection.tsx:584` | Show older removed documents | read | No pending; a failure replaces the whole section |
| `Manage.tsx:459` | Unlink | write | No pending; status above the table, far from the row |
| `Manage.tsx:492` | Archive (task) | destructive | No pending; status above the table, far from the row |
| `Manage.tsx:688` | Retry (repository list) | read | No pending; fire-and-forget refresh |
| `Repositories.tsx:93` | Remove (repository) | destructive | No pending; status at panel bottom |
| `Repositories.tsx:115` | Add to declared repositories | write | No pending; status far from the row |

KnowledgeSection renders its own status block and does not use `ActionStatus`.

**Review** (12 partial)

| Where | Control | Kind | What is missing |
|---|---|---|---|
| `HoldControl.tsx:66` | Hold decision | write | Status at the top of the queue, not by the row (Q1) |
| `PullRequestCreateCard.tsx:372` | Try again | read | No pending; only "Loading the evidence." |
| `PullRequestCreateCard.tsx:399` | Check again | read | No pending; no success text |
| `PullRequestCreateCard.tsx:407` | Settle the earlier decision | write | No pending; no success text |
| `QueueRows.tsx:97` | Release | write | Result at queue top, and the row moves to another tab (Q1) |
| `QueueRows.tsx:225` | Declare repository | write | Pending and failure in the row; no success message |
| `QueueRows.tsx:380` | Send answer | write | Status at queue top (Q1) |
| `QueueRows.tsx:396` | Defer | write | Status at queue top (Q1) |
| `QueueRows.tsx:480` | Refresh (pull request) | read | Status at queue top (Q1) |
| `ReviewDecisionsView.tsx:235` | Check again | read | No pending; a failure is swallowed, and only the old notice remains |
| `ReviewScreen.tsx:120` | File path (diff list) | read | Pending and failure show in the diff pane; no Retry; nothing on the button |
| `ReviewScreen.tsx:355` | Show file diff | read | No pending on the button; no Retry |

**Workspace, chat and activity** (17 partial, 1 none, 4 flagged)

| Where | Control | Kind | What is missing |
|---|---|---|---|
| `WorkspaceView.tsx:1025` | Cancel reply | destructive | Result in the status line below the composer |
| `WorkspaceView.tsx:1096` | Retry (feedback line) | write | Retry has no pending of its own |
| `WorkspaceView.tsx:1159` | Retry (conversation unavailable) | read | Pending is the whole body swapping to "Loading conversation…" |
| `ActionCard.tsx:211` | Declare repository | write | Success goes to the status line at `WorkspaceView.tsx:425` |
| `CliPermissionCard.tsx` | Allow & Retry | write | No success text; the card vanishes; a continuation failure lands in the far status line |
| `CliPermissionCard.tsx` | Allow | write | No success text; the card vanishes |
| `ConversationActions.tsx:165` | Clear history permanently | destructive | Result and Retry in the far status line |
| `ProviderSignInCheck.tsx:72` | Refresh | read | No success message |
| `QuestionCard.tsx:96` | Option buttons | write | Failure shows in the `ActionStatus` at `WorkspaceView.tsx:1089`, away from the card |
| `QuestionCard.tsx:128` | Send (custom answer) | write | Same far status |
| `QuestionCard.tsx:159` | Defer | write | Same far status |
| `ReturnBrief.tsx:109` | Retry (acknowledge failed) | write | Retry has no pending |
| `chat/ChatComposer.tsx` | Enter in message box | write | Same result as Send |
| `chat/ChatComposer.tsx:468` | File input | read | No pending beside the control; success is a chip |
| `chat/ChatComposer.tsx:428` | Stop | destructive | Pending on the button; result and Retry in the far status line |
| `chat/ChatComposer.tsx:440` | Steer | write | Disabled only, no pending; result far away |
| `chat/ChatComposer.tsx` | Send | write | Pending is a "…" glyph; success is a generic notice; failure has no Retry, though the draft is kept |
| `views/workspace/ModeDropdown.tsx:77` | Mode radios | write | None. The composer sync that carries the change is at `WorkspaceView.tsx:587` and uses `.catch(() => undefined)`, so a failed change is invisible |
| `views/workspace/ModelPicker.tsx:559, 586, 641, 677` (flagged) | Harness, provider, model and effort selects | write | Each also runs the validate call, whose verdict shows. The same composer sync swallows errors |

**Tasks, agents and cloud** (16 partial)

| Where | Control | Kind | What is missing |
|---|---|---|---|
| `TaskDetail.tsx:52` | Preview retry (fixture only) | write | No pending and no failure; the receipt appears far below |
| `TaskDetail.tsx:79` | Simulate launch (fixture only) | write | Same |
| `TaskDetail.tsx:82` | Simulate cancel (fixture only) | destructive | Same |
| `TaskDetail.tsx:449` | Load more session events | read | Disabled only, no spinner; the error shows in the region |
| `TaskReply.tsx:303` (composer) | Send answer | write | No sent notice; "…" glyph |
| `TaskReply.tsx:303` (composer) | Steer | write | No pending on the button; a failure has no Retry |
| `TaskReply.tsx:344` | Retry previous message | write | Disabled during send; no spinner |
| `TaskReply.tsx:353` | Retry (refused answer) | write | No pending and no disabled state |
| `CliPermissionCard.tsx` (hosted by `TaskConversation.tsx:173`) | Allow & Retry, Allow | write | No success text; the card vanishes |
| `views/agents/common.tsx:92` | Retry (tasks load) | read | UNVERIFIED: pending only if `refreshAll` resets the status |
| `views/agents/SteerPanel.tsx:156` | Send steer | write | No spinner; no Retry, "by design" (see D7) |
| `views/agents/SteerPanel.tsx:158` | Detach | write | No spinner; success is only a UI change |
| `views/agents/SteerPanel.tsx:172` | Attach to steer | write | No spinner; no success change; no Retry |
| `views/agents/TaskDetail.tsx:338` | Retry (execution feed) | read | UNVERIFIED: pending only if `loadTimeline` sets loading |
| `views/cloud/CloudRunDetail.tsx:97` | Confirm cancel | destructive | Destructive but not lasting; the success clears after 6 seconds |

**Shell, projects, MCP, skills and global** (10 partial, 1 flagged)

| Where | Control | Kind | What is missing |
|---|---|---|---|
| `ui/shell/ActivityPanel.tsx:191` | Confirm stop | destructive | Result at panel top, away from the row; no Retry |
| `ui/shell/DispatchControls.tsx:337` | Pause new dispatch / Resume dispatch | write | Result hidden while the Stop menu is open; no Retry |
| `ui/shell/NotificationsOnboarding.tsx:122` | Not now | write | No pending; the dialog closes first; a failure shows only if reopened |
| `ui/shell/NotificationsOnboarding.tsx:124` | Turn on notifications | write | The failure card offers Close only; retry lives in Settings |
| `ui/views/mcp/AddMcpServerDialog.tsx:134` | Save server | write | Generic failure text; no Retry; success only on the page behind |
| `ui/views/mcp/AddMcpServerDialog.tsx:142` | Enter in the form | write | Same as Save server |
| `ui/views/mcp/McpServerControls.tsx:180` | Enabled switch | write | No spinner; generic failure; no Retry; result below the list |
| `ui/views/mcp/McpServerControls.tsx:189` | Remove MCP server | destructive | No confirm step; generic failure; no Retry; result below the list |
| `ui/views/skills/AddSkill.tsx:315` | Cancel (review) | write | No pending; no success text |
| `ui/WorkItemIntake.tsx:49` | Read work item | read | Disabled only; no pending beside the button |
| `ui/shell/Search.tsx:271` (flagged) | Search query | read | Shows "Searching…". Needs a test, not a fix |

### 3.4 Full controls (regression rows)

Each control below already shows pending, success and failure beside it. Slices S2 through S7 give each one a regression row in its view's feedback test (section 6); slice S8 covers layout stability with the Playwright bounding-box spec.

**Settings** (33)

- `pageSave.tsx:118` Save changes; `pageSave.tsx:102` Enter in a field saves the page
- `DispatchDefaultsSection.tsx:433` Refresh models; `:437` Clear defaults
- `WorkClassesSection.tsx:163` Save work classes
- `HarnessCheck.tsx:81` Test harness
- `AutonomySection.tsx:150` Propose tasks that end in a pull request; Read-only task tools in chat; Run pull-request tasks without asking; Run full-permission tasks without asking; Automatically create GitHub pull requests. `:195` Default worker permission. `:234` How orchestrators handle worker questions
- `CliPermissionsSection.tsx:197` Save permission
- `GrantsSection.tsx:374` Create standing approval; `:494` Save unattended merge approval; `:582` Delete (delete dialog)
- `NotificationsSection.tsx:293` Enable notifications and Retry permission; `:303` Disable notifications; `:386` Save reminder interval; `:403` Acknowledge reminders; `:406` Defer reminders 60 minutes
- `PreferencesSection.tsx:230` Save entry; `:253` Keep; `:271` Remove; `:343` Add; `:377` Restore
- `RepositoriesSection.tsx:165` Register repository; `:218` Delete (dialog); `:245` Remove N repositories
- `StorageSection.tsx:184` Save storage settings; `:198` Confirm and save; `:298` Clean up now

**Workstreams** (18)

- `Manage.tsx:148` Apply to gate; `:190` Revise objective; `:277` Add objective; `:323` Resume workstream; `:328` Suspend workstream; `:333` Prioritize; `:356` Confirm archive; `:436` Link task (line approximate); `:531` Refresh; `:543` Confirm archive of finished tasks; `:625` Create workstream
- `PlanEditing.tsx:283` Queue task; `:345` Split into N tasks; `:399` Combine into one task; `:419` Confirm remove; `:450` Reassign task; `:565` Apply policy
- `Repositories.tsx:145` Add repository

**Review** (10)

- `PullRequestCreateCard.tsx:381` Approve pull request; `:390` Deny
- `QueueRows.tsx:198` Approve; `:211` Reject
- `ReviewQueue.tsx:248` Refresh
- `review/ReviewScreen.tsx:158` Refresh; `:200` Reject; `:210` Accept; `:263` Request delivery
- `review/ChangeRequestPanel.tsx:88` Submit

**Workspace, chat and activity** (17)

- `CopyButton` uses: `WorkspaceView.tsx:1146`, `:1266`, `:1293`; `WakeNotice.tsx:37`, `:73`; `ThinkingBlock.tsx:36`; `PullRequestLinks.tsx:20`
- `ActionCard.tsx:190` Approve; `:200` Reject
- `CopilotSignInCheck.tsx:108` Check Copilot sign-in
- `ModelPicker.tsx:535`, `:547`, `:615` Retry
- `MonitoringChip.tsx:104` Monitoring mode items
- `ProviderSignInCheck.tsx:84` Sign in
- `ReturnBrief.tsx:122` Dismiss
- `chat/ChatImages.tsx:218` Retry image

**Tasks, agents and cloud** (20)

- `TaskDetail.tsx:150` Retry (task load); `:270` Retry; `:274` Cancel; `:280` Actions menu: Retry; `:282` Actions menu: Archive; `:329` Confirm discard
- `TaskReply.tsx:303` Send or queue message; Stop or interrupt turn
- `TaskQueueStatus.tsx:54` Refresh queue status
- `TaskConversation.tsx:60`, `:98`, `:257` Copy; `:115` Retry attached image
- `views/agents/TaskActions.tsx:57` Cancel attempt; `:70` Force start; `:84` Reassign
- `views/agents/TaskDetail.tsx:373` Load more events
- `views/cloud/CloudSubmitForm.tsx:59` Submit run
- `views/cloud/CloudRunDetail.tsx:71` Refresh status; `:74` Read log, load more log, check for new lines

**Shell, projects, MCP, skills and global** (15)

- `ui/shell/DispatchControls.tsx:414` Confirm stop
- `ui/shell/LocalToolsUsage.tsx:127` Opt-in checkbox; `:145` Refresh now
- `ui/views/skills/AddSkill.tsx:226` Review; `:318` Install
- `ui/views/skills/InstalledSkills.tsx:125` Uninstall (dialog)
- `ui/views/skills/SkillsView.tsx:65` Retry
- `ui/theme/primitives.tsx:221` Copy message
- `ui/ProjectList.tsx:73` Register
- `ui/ProjectDefaultsSection.tsx:272` Save repository defaults (see Q2)
- `ui/NewTaskDialog.tsx:115` Create task
- `ui/ConnectionStrip.tsx:122` Refresh or reconnect
- `ui/DesktopUpdates.tsx:177` Install and restart; `:191` Check for updates
- `ui/widgets.tsx:85` Retry (LoadableRegion)

## 4. The shared mechanism

### 4.1 Keep

`useAction`, `ActionStatus`, `Button pending` and `Outcome` stay as they are. Twenty-two files already call them, and the guard test depends on them. A second mechanism would fork the pattern. `ui/lastingAction.ts` stays as a thin wrapper (D2).

The mechanism already has the properties the Jira text asks for. Pending keeps the width: `.ui-btn[aria-busy="true"]` hides the label with `color: transparent` and draws the spinner over it, so the control does not move. The status region is always mounted, so a result is announced. A success clears after 6 seconds, and a failure stays with Retry until the next run or `clear()`.

### 4.2 Add one keyed variant

Rows in a list need their own result, and rows can run in parallel. Today a row has no state of its own, so the result lands at the top or bottom of the list. The inventory has about ten such controls: Grants revoke and delete, CLI permission revoke, Repositories remove, Manage unlink and archive, Knowledge rows, Mcp server toggle and remove, and Preferences rows.

Add `useKeyedActions<K>()` next to `useAction` in `ui/action.tsx`. It returns the same surface per key, so `ActionStatus` works without change. When a row leaves the list on success (a revoked grant moves to "ended"), the list owner holds the result by id. That is the existing pattern in Review.

### 4.3 Fix three gaps the inventory exposed

1. **`pageSave.tsx` has no catch.** `save()` runs each section save inside `try`/`finally`. A section that throws reaches the form as an unhandled rejection, not as a failure message. Convert the throw into a failed `Outcome`.
2. **Save failures have no Retry.** `SaveBar` and `pageSave` show a failure but no Retry. The draft is kept, so Retry can re-run the same save. See Q2.
3. **Composer sync swallows errors.** `WorkspaceView.tsx:587` ends the composer sync with `.catch(() => undefined)`. A failed mode, model or permission change is invisible. Surface it through the card's status.

Also, Retry buttons that re-run a read should use `pending` (7 controls, listed in 3.3).

### 4.4 Layout and announcements

- The control never moves. Pending keeps the label width, as in 4.1.
- A result can push content below it down by one line, because the status sits beside the control in the same row. Accept that (D9). Slice S8 measures the control's box before, during, and after a result, so a change to the control fails the test.
- The pending text sits inside `role="status"`, so it is announced. Failures use `role="alert"`.
- Copy stays English and inline (D3).

### 4.5 Proof, pseudo-code only

```text
// ui/action.tsx (S1): same rules as useAction, one state per key
function useKeyedActions<K>():
  state: Map<K, ActionState>          // pending | done(outcome) per key
  run(key, text, fn)                  // one run per key; min pending time; success clears; failure stays
  retry(key)                          // re-runs that key's last fn
  actionFor(key) -> Action            // { state, pending, run, retry, clear } for <ActionStatus/>

// Manage.tsx row (S4)
unlink = keyed.actionFor(task.id)
<Button pending={unlink.pending} onClick={() => keyed.run(task.id, "Unlinking…", () => unlinkTask(task.id))}>Unlink</Button>
<ActionStatus action={unlink} />      // beside the row, not above the table

// Guard test (S4), one row per control
hold the call          -> button has aria-busy="true" and the pending text is in role="status"
resolve with success   -> the specific success text is in the same row
reject                 -> role="alert" in the same row, with a Retry button; Retry calls fn again
```

## 5. Slices

Each slice is one pull request. "Owned by" names the open pull request that edits the same file. Its owner must merge first, or the slice waits.

| Slice | Scope | Partial rows closed | Owned by an open pull request | Start |
|---|---|---:|---|---|
| S1 Mechanism | `ui/action.tsx` keyed variant; `ui/action.test.tsx` | 0 (enables S2, S4, S6a) | None | Now |
| S2 Settings | `pageSave.tsx`, `SaveBar.tsx`, the Settings sections in 3.3, `SettingsPages.feedback.test.tsx` | 9 (plus the Save Retry rows under Q2) | None. PR 2068 adds `CloudOverflowSection.tsx` and edits `settingsPages.tsx`; S2 touches neither | Now, after S1 for the per-row Grants and CLI permission controls |
| S3 Review | `ui/views/review/*`, `review/ReviewScreen.tsx` | 12 (5 fall away under Q1) | None | Now |
| S4 Workstreams | `views/workstreams/KnowledgeSection.tsx`, `Manage.tsx`, `Repositories.tsx` | 14 | None | Now, after S1 |
| S5a Agents, cloud, task reply | `views/agents/*`, `views/cloud/*`, `ui/TaskReply.tsx`, `ui/TaskConversation.tsx` | 10 | None | Now |
| S5b Task page | `ui/TaskDetail.tsx` | 4 | PR 2068 edits `TaskDetail.tsx` | After PR 2068 |
| S6a Workspace cards | `views/workspace/CliPermissionCard.tsx`, `ConversationActions.tsx`, `ProviderSignInCheck.tsx`, `ReturnBrief.tsx` | 7 (5 in Workspace, 2 hosted in Tasks) | None | Now |
| S6b Composer and workspace | `chat/ChatComposer.tsx`, `views/workspace/WorkspaceView.tsx`, `ActionCard.tsx`, `QuestionCard.tsx`, the composer sync behind `ModeDropdown.tsx` | 12 partial and 1 none | PR 2066 edits `ChatComposer.tsx` and `WorkspaceView.tsx` | After PR 2066 |
| S7a Shell and MCP | `ui/shell/DispatchControls.tsx`, `NotificationsOnboarding.tsx`, `ui/WorkItemIntake.tsx`, `views/mcp/*`, `views/skills/AddSkill.tsx` | 9 | None | Now |
| S7b Shell and projects | `ui/shell/ActivityPanel.tsx`, `ui/ProjectDefaultsSection.tsx` | 1 (plus 1 under Q2) | PR 2068 edits both | After PR 2068 |
| S8 Guard, layout, docs | New layout spec under `apps/desktop/e2e`; `docs/contributing.md`; this plan's status | 0 | PR 2065 edits `e2e/geometry.spec.ts`, so S8 uses a new file | Last |

The partial count sums to 78. The Review queue-level strip and the Save Retry are open decisions (Q1, Q2), so the counts may move.

Open pull requests that touch desktop UI, from the `gh pr list` check on 2026-12-07: 2068 (overflow), 2066 (model Enter), 2072 (new task dialog), 2071 (shell CSS), 2070 (tests), and 2065 (geometry spec). None touches `views/review`, `views/workstreams`, `views/agents`, `views/cloud`, `views/mcp`, `views/skills`, or `action.tsx`.

## 6. Test plan per slice

Each test fails if the feedback it checks is removed. Tests run in CI. This plan does not run them.

- **S1** (`ui/action.test.tsx`): two keys run in parallel and each shows its own pending and result. A failure in one key leaves the other alone. Retry re-runs only its key. `clear(key)` clears only that key. A shared state fails the second and fourth cases. Dropping the failure conversion fails the third.
- **S2** (`SettingsPages.feedback.test.tsx`): add rows for Enable notifications, the status-load Retry, and each full Settings row. Each row holds the call and expects `aria-busy` and pending text, then expects a success text, then a rejection with `role="alert"` and Retry. Removing `ActionStatus` from a section fails its rows. Removing `pending` fails the held-call assertion. A new `pageSave` test rejects one section save and expects an alert and no unhandled rejection. Vitest reports unhandled rejections as errors, so removing the catch fails the run. A Save Retry test re-runs the save with the same draft.
- **S3** (`ReviewQueue.test.tsx`, `PullRequestCreateCard.test.tsx`, `ReviewDecisionsView.test.tsx`, `ReviewScreen.test.tsx`): each read button shows pending while held. `ReviewDecisionsView` Check again shows an alert on failure. Today the failure is swallowed, so that test fails before the fix. The row result for Declare repository is checked with `within(row).getByRole("status")`. Moving the status out of the row fails it.
- **S4** (`KnowledgeSection.test.tsx`, `WorkstreamsView.test.tsx`, `Repositories.test.tsx`): every Knowledge action asserts pending, a success text, and an alert with Retry, all inside the document row. Removing the section's own status block fails them. Manage unlink and archive assert their status inside the row. Moving it above the table fails them.
- **S5a** (`SteerPanel.test.tsx`, `TaskConversation.answer.test.tsx`, `CloudRunDetail` test): Send steer, Detach and Attach assert pending and a success text. Send steer also gets a Retry. The task reply answer asserts a sent notice, and Steer asserts pending. The cloud Confirm cancel result is still visible after `CLEAR_MS`. Switching it to `useAction` fails that test.
- **S5b** (`TaskDetail.test.tsx`): Load more session events asserts a spinner while held. If D6 changes, the fixture simulate buttons assert pending and a receipt beside them.
- **S6a** (`CliPermissionCard` tests, `ConversationActions.test.tsx`, `ProviderSignInCheck.test.tsx`, `ReturnBrief.test.tsx`): on Allow, the card shows a success line before it hides. Removing that line fails the test. Clear history keeps its result beside the menu after the dialog closes. Refresh shows a success line. Retry shows pending.
- **S6b** (`ChatComposer.test.tsx`, `WorkspaceView.test.tsx`, `QuestionCard.test.tsx`): Send holds "Sending…" with `aria-busy`. A rejection shows an alert with Retry, and Retry resends the draft. A failed mode change shows an alert. Removing the new alert fails that test. The question card's failure appears inside the card.
- **S7a** (`DispatchControls.test.tsx`, `NotificationsOnboarding.test.tsx`, `AddMcpServerDialog.test.tsx`, `McpServerControls.test.tsx`, `WorkItemIntake.test.tsx`, `AddSkill.test.tsx`): pause shows pending and its result beside the pause control while the Stop menu is open. Not now shows pending, and a failure shows without reopening. Save server shows Retry on failure. The MCP switch shows pending and its result beside the row. Read work item shows pending.
- **S7b** (`ActivityPanel.test.tsx`, `ProjectDetailDefaults.test.tsx`): Confirm stop shows its result beside the row with Retry. Save repository defaults shows Retry when Q2 is accepted.
- **S8** (new Playwright spec under `apps/desktop/e2e`): the bounding box of each checked control is the same before pending, during pending, and after a result. Removing the width preservation in `primitives.css` fails it.

## 7. Decisions recorded

- **D1.** Keep `useAction`, `ActionStatus`, `Button pending` and `Outcome`. Add only the keyed variant. A second mechanism would fork the pattern.
- **D2.** Keep `useLastingAction` as a wrapper. Folding it into `action.tsx` changes about 15 imports for no behavior change.
- **D3.** Keep copy in English and inline. No i18n layer exists. Adding one is a separate item (Q4).
- **D4.** Keep the timings: pending lasts at least 400 ms, a success clears after 6 seconds, and a failure stays until replaced. Destructive results use the lasting variant. Do not add a toast. A toast moves the result away from the control.
- **D5.** A failure offers Retry. Where a retry would repeat a finished step (for example, a bulk remove that already removed some rows), the message says what finished and Retry runs only the rest.
- **D6.** Fixture-only controls (`TaskDetail.tsx:52, 79, 82`) stay out of scope. They exist only in fixture mode, and their receipt is their feedback. Q6 lets the captain overrule this.
- **D7.** Send steer gets Retry. The draft stays in place, so a retry is safe. The "by design" exception is removed.
- **D8.** No lint rule. A rule that flags every `<Button` without `pending` would also flag navigation and dialog close. Per-view guard tables cover the real controls.
- **D9.** A result may push content below it down by one line. The control itself never moves. Slice S8 checks the control's box.

## 8. Open questions for the captain

- **Q1. Review queue result strip.** The queue shows holds, questions and pull-request results in one strip above the tabs, on purpose: "a result stays on screen when the row it came from moves to another tab" (`ReviewQueue.tsx`). The contract says "beside the control". Recommendation: accept the queue-level strip for queue-wide results and keep per-row results where the row stays put. Accepting it turns five Review rows full (`HoldControl.tsx:66`, `QueueRows.tsx:97, 380, 396, 480`).
- **Q2. Retry on a failed save.** `SaveBar`, `pageSave` and the Save buttons on Settings and project defaults show a failure but no Retry. Recommendation: add Retry, which re-runs the same save with the draft kept. This moves seven full rows to partial and adds them to S2 and S7b.
- **Q3. Confirm steps for destructive actions.** Four destructive actions have no confirm step: ended-grant Delete (`GrantsSection.tsx:543`), MCP server Remove (`McpServerControls.tsx:189`), Knowledge Remove (`KnowledgeSection.tsx:443`, not lasting), and Preferences Remove (restorable). The Jira text makes confirm gates a follow-up. Recommendation: file a follow-up item and add no dialogs here.
- **Q4. Localization.** No i18n layer exists, and the Jira text asks for localized strings. Recommendation: keep English inline (D3) and treat localization as its own item if the company wants it. The change would touch every control in 3.3 and 3.4, so decide before S2 starts.
- **Q5. Jira scope.** DPES-1170 says To Do, but PR 287 merged and 46 commits carry the key. Recommendation: re-scope the item to S1 through S8, and keep it open until S8 merges.
- **Q6. Fixture-only controls.** Recommendation: leave out of scope (D6). The captain can add them to S5b.

## 9. Out of scope

- Confirm dialogs for destructive actions (Q3).
- Localization (Q4).
- A toast system (D4).
- Rust changes. The Notifications Rust side already returns specific errors. `apps/desktop/src-tauri/src/notifications.rs` is also edited by an open pull request, so no slice touches it.
- Changes to the audit chain or the daemon. The feedback is entirely in `apps/desktop`.

## 10. How this plan was checked

The inventory came from six read-only passes over the source. The author spot-checked the claims that drive the slices (section 3.1). A reviewer should spot-check at least one row per view before approving. A row marked UNVERIFIED has not been checked against its helper.
