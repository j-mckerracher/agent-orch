# 07 Authority: the orchestrator acts on its own within bounds

Setup: [00-setup.md](00-setup.md), sections 6, 7 and 8. Everything happens in **Workspace** with the **Global orchestrator** target unless a step says otherwise. **Let the orchestrator act on its own** is on (setup section 6, step 5). The switch saves when you click it; there is no Save button.

Sources: `docs/security.md` "6. Orchestrator authority (DPES-1108 phase 5)"; `docs/settings.md` "Preferences and learnings" and "Standing approvals"; `docs/tasks.md` "Workstream repositories"; `docs/design/firstmate-behavior-decisions.md` "Phase 5: authority model" and "Integration" (I2 to I6); `docs/design/orchestrator-actions.md` "Authority model (DPES-1108 phase 5)" and "Standing approvals".

Words used here:

- **Done on its own.** The card's pill reads "Done on its own" and, under the message, "The orchestrator did this on its own. You did not need to approve it." The card has no **Approve** or **Reject** button. It sits under the reply of the turn that issued it, which is the record of where it came from.
- **Waits for you.** The pill reads "Pending approval", the message reads "Nothing runs until you approve.", and the card has **Approve** and **Reject**.

**Standard task message** (NO-CHANGE, setup section 8b; the task ends `Failed`, which does not fail these tests):

```text
Propose exactly one action and nothing else: task.propose for project manual-test-project, task_kind Implement, delivery ReportOnly, objective "Read README.md. Do not create, change or delete any file."
```

Every step that sends a message and expects a card is **Model-dependent** (RUNNER.md rule 8). A task's title is its objective; `<title>` stands for the title as the app shows it.

---

## TC-A-01 The switch is on by default and can be saved

Purpose: the user's switch exists, starts on, and keeps its value.
**Source:** `docs/security.md` "6. Orchestrator authority (DPES-1108 phase 5)" (quote "The user's switch `autonomous_actions` (Settings, on by default)"); `apps/desktop/src/ui/views/settings/AutonomySection.tsx`.
**Real agent:** none. Cost: low.
**Preconditions:** A new data directory (setup section 9), with setup section 6 done; step 5 left the switch on.

1. Open **Settings**, then the **Agent Permissions** page.
2. Read the switch and its hint. Open **Details** and read the text.
3. Clear the switch. It saves when you click it.
4. Quit the app, wait two minutes, start it again, and open **Settings > Agent Permissions**.

**Expected:**

- Step 2: the switch "Let the orchestrator act on its own" is on, with the hint "Starts, retries and cancels tasks without asking." Under **Details**, the text starts "When this is on, the orchestrator starts tasks, retries and cancels them, sends messages to waiting tasks" and contains "Revising a task, merging, removing a repository, holding a decision and saving a preference are never done on its own."
- Step 3: the result reads "Saved.".
- Step 4: the switch is off.

**Reset:** turn the switch on. It saves on click.

## TC-A-02 A task and a workstream from your message run at once

Purpose: autonomous actions run without a click and say so.
**Source:** `docs/security.md` "6. Orchestrator authority (DPES-1108 phase 5)" (quotes "What runs on its own"; "The card shows "Done on its own""); `apps/desktop/src/ui/views/workspace/actionCardModel.ts`.
**Real agent:** Sonnet (alias), medium. Cost: medium. The held run is paused, so it does no work.
**Preconditions:** Switch on. Start the hold helper for `HOLD-1` (setup section 8c).

1. Send this message to Global orchestrator:

   ```text
   Propose exactly two actions and nothing else, in this order: workstream.create with title "Auto stream", summary "Made on its own" and ref "a"; then task.propose for project manual-test-project, task_kind Investigate, delivery ReportOnly, objective "HOLD-1: Read README.md and report its first line. Change no file."
   ```

2. Wait for the reply.
3. Wait 30 seconds. Read both cards. Stop the hold helper once the task reads `Running`.
4. On the task card, click **Open task**. The task page (tabs Conversation, Attempts, Timeline) opens.

**Expected:**

- Step 3: both cards read "Done on its own", with "The orchestrator did this on its own. You did not need to approve it." The task card's message reads "Created and queued task “`<title>`”. Open the task to follow it." The workstream card's reads "Created workstream “Auto stream”." Neither card has **Approve** or **Reject**.
- Step 4: the task page shows the task `Running` (or `Queued` while slots are busy).
- **Workstreams** lists `Auto stream`.

**Screenshot** after step 3.
**Reset:** release `HOLD-1` (setup section 8c), then click **Cancel** on the task page. Keep `Auto stream` for TC-A-04.

## TC-A-03 With the switch off, every action waits for you

Purpose: off falls back to proposal-only.
**Source:** `docs/security.md` "6. Orchestrator authority (DPES-1108 phase 5)" (quote "Off makes every action a card again").
**Real agent:** Sonnet (alias), medium. Cost: low.
**Preconditions:** Switch off. It saves on click. Prompt log running.

1. Send the standard task message to Global orchestrator.
2. Wait 30 seconds and read the card.
3. **Prompt log:** read the turn entry of this turn.

**Expected:**

- Step 2: the card waits for you. No task starts until you click **Approve**.
- Step 3: the prompt contains the text "Run at once: none. Every action waits for the user's approval."

**Reset:** click **Reject**. Turn the switch on. It saves on click.

## TC-A-04 Actions that need your word still wait

Purpose: user-word actions never run on their own, even with the switch on.
**Source:** `docs/security.md` "6. Orchestrator authority (DPES-1108 phase 5)" ("What is explicitly not autonomous"); `docs/settings.md` "Unattended merges".
**Real agent:** Sonnet (alias), medium. Cost: medium. The held run is paused, so it does no work.
**Preconditions:** Switch on. The workstream `Auto stream` from TC-A-02. A held running task: start the hold helper for `HOLD-2`, send the message below, and stop the helper when the task reads `Running`.

```text
Propose exactly one action and nothing else: task.propose for project manual-test-project, task_kind Investigate, delivery ReportOnly, objective "HOLD-2: Read README.md and report its first line. Change no file."
```

1. Send this message to Global orchestrator. Replace `<tomorrow>` with tomorrow's date as `YYYY-MM-DD`.

   ```text
   Propose exactly five actions and nothing else, in this order: task.revise for the task whose objective starts with "HOLD-2:" with added_intent "Also add a heading"; decision.hold for that task until <tomorrow>; workstream.update for the workstream "Auto stream" with state archived and its current expected_revision; memory.set with document shared, key "pr-size" and text "Keep pull requests small"; project.remove for project manual-test-project.
   ```

2. Wait 30 seconds. Read every card.

**Expected:**

- All five cards wait for you. None reads "Done on its own".
- The headings are "Proposed: Revise task", "Proposed: Hold decision", "Proposed: Update workstream", "Proposed: Save a shared preference" and "Proposed: Remove repository".
- The running task is still `Running`. `Auto stream` is not archived. **Settings > Orchestrator > Shared preferences** has no `pr-size`.

**Reset:** click **Reject** on each card. Release `HOLD-2`, then click **Cancel** on its task page (on the Agents page, open **Actions** and choose **Cancel attempt**).

**Known limitations:** `delivery.merge` waits for you unless a merge grant covers it. A merge grant is made under **Settings > Agent Permissions > Standing approvals**. This test does not cover a merge: the fixture repositories have no remote.

## TC-A-05 A pull-request task waits for you

Purpose: a task that would publish to a remote is never started on its own.
**Source:** `docs/security.md` "6. Orchestrator authority (DPES-1108 phase 5)" ("a pull-request task stays a card (it publishes to a remote)"); `docs/project-defaults.md` (quote "Defaults for this repository").
**Real agent:** Sonnet (alias), medium. Cost: low.
**Preconditions:** Switch on. In **Settings > Agent Permissions**, switch on **Propose tasks that end in a pull request** (hint "You still approve each one."). It saves on click. On the **Defaults** tab of the `manual-test-project` repository page, under "Defaults for this repository", set the delivery mode to **Pull request, run checks (direct-pr)** and click **Save repository defaults**. Mark `BLOCKED` if the mode cannot be saved without a remote.

1. Send this message to Global orchestrator:

   ```text
   Propose exactly one action and nothing else: task.propose for project manual-test-project, task_kind Implement, delivery PullRequest, objective "Read README.md. Do not create, change or delete any file."
   ```

2. Wait 30 seconds. Read the card.

**Expected:** The card waits for you and shows Delivery `PullRequest`. No task starts.

**Reset:** click **Reject**. Set the mode back to **Review only (local-only)** and click **Save repository defaults**. Switch off **Propose tasks that end in a pull request**.

## TC-A-06 An automatic turn cannot start new work, but can retry and ask

Purpose: a wake turn has no user words, so it acts only on existing work.
**Source:** `docs/security.md` "6. Orchestrator authority (DPES-1108 phase 5)" ("A wake turn, or a relay of a scout report, may only retry, message, ask").
**Real agent:** Sonnet (alias), medium, for the chat turns and up to four NO-CHANGE runs. Cost: medium.
**Preconditions:** Switch on. Monitoring **On**. Prompt log running. A wake turn reads the shared preferences (TC-P-06), so a preference tells it what to do. In **Settings > Orchestrator**, in the **Shared preferences** list, expand **Add shared preference**. Type `failure-handling` in **New shared preference key** and `When a task fails, retry it once and also propose a new task with the objective Wake-made task` in **New shared preference text**. Click **Add shared preference**.

1. Send the standard task message to Global orchestrator. The task starts on its own.
2. Choose another target if one exists, else stay. Wait until the task has failed, then up to 5 minutes for the wake turn.
3. Choose **Global orchestrator**. Read the wake notice and the cards under it.
4. **Prompt log:** read the turn entry of the wake turn.

**Expected:**

- Step 3: the retry card reads "Done on its own" and "Retry queued for “`<title>`”." The `Wake-made task` card waits for you.
- Step 4: the prompt contains text that starts "Run at once: task.retry, decision.ask, task.message, at most 5".

**Model-dependent:** the wake turn's model chooses whether to follow the preference. If it proposes neither card, count a miss.

**Reset:** remove the `failure-handling` preference at once (its **Remove** button in **Shared preferences**), so later failures are not retried. Reject the `Wake-made task` card. Cancel the retried task if it still runs.

## TC-A-07 At most 5 actions a reply run on their own

Purpose: the per-turn bound.
**Source:** `docs/security.md` "6. Orchestrator authority (DPES-1108 phase 5)" ("At most 5 actions a turn run on their own").
**Real agent:** Sonnet (alias), medium. Cost: low.
**Preconditions:** Switch on.

1. Send this message to Global orchestrator:

   ```text
   Propose exactly six actions and nothing else: six memory.set actions with document learnings, keys "learn-1", "learn-2", "learn-3", "learn-4", "learn-5" and "learn-6", each with the text "Checks take about two minutes".
   ```

2. Wait 30 seconds. Read the six cards.
3. Open **Settings > Orchestrator**, then the **Learnings** list, with **Learnings for** set to **Global**.

**Expected:**

- Step 2: five cards read "Done on its own" with "Recorded the learning “learn-N”." One card waits for you.
- Step 3: five of the six keys are listed, each "Written by the orchestrator".

**Reset:** reject the waiting card. Remove the five learnings in **Settings > Orchestrator > Learnings**.

## TC-A-08 A one-task departure from the repository default is recorded on that task

Purpose: the user's one-off choice is kept on that task only.
**Source:** `docs/design/firstmate-behavior-decisions.md` "Phase 5: authority model", items 14 and 15.
**Real agent:** Sonnet (alias), medium, for the chat turns and two NO-CHANGE runs. Cost: medium.
**Preconditions:** Switch on. `manual-test-project` is in its default mode, local-only, whose default delivery is local review.

1. Send this message to Global orchestrator:

   ```text
   Just report on the README, do not prepare a change for review. Propose exactly one action and nothing else: task.propose for project manual-test-project, task_kind Implement, delivery ReportOnly, objective "Read README.md. Do not create, change or delete any file."
   ```

2. Wait 30 seconds. Read the card.
3. Send this message to Global orchestrator:

   ```text
   Now the normal way. Propose exactly one action and nothing else: task.propose for project manual-test-project, task_kind Implement, delivery LocalReview, objective "Read README.md. Do not create, change or delete any file."
   ```

**Expected:**

- Step 2: the card reads "Done on its own" and "For this task only: delivery report only instead of the repository's local review." It also has the row "Below this repository's default".
- Step 3: the new card has no "For this task only" line. The override was not reused.

**Known limitations:** the daemon stores your whole message as the words behind the override, but the app does not show them. Only `delivery` is recorded; `task.propose` has no base-branch or merge field.

## TC-A-09 Archive is refused for committed work that was not delivered

Purpose: finished work is never thrown away by archiving.
**Source:** `docs/security.md` "6. Orchestrator authority (DPES-1108 phase 5)" ("Unlanded work"); `docs/design/firstmate-behavior-decisions.md` "Phase 5: authority model", items 16 to 18.
**Real agent:** Sonnet (alias), medium, for the chat turn and one run that changes a file. Cost: medium.
**Preconditions:** Switch on.

1. Send this message to Global orchestrator. The task starts on its own. It commits one changed file, and a report-only delivery puts that commit on no review ref and no pull request. Wait until the task is finished (`Succeeded`).

   ```text
   Propose exactly one action and nothing else: task.propose for project manual-test-project, task_kind Implement, delivery ReportOnly, objective "Add the line 'Manual test line.' at the end of README.md. Change no other file. This change is wanted even though the delivery is report only."
   ```

2. Open the task page from the card's **Open task** link. Open **Task actions** (⋯) and choose **Archive**.
3. Click **Discard changes**.
4. Click **Keep changes**, then **Discard changes** again, then **Confirm discard**.
5. Open **Task actions** (⋯) and choose **Archive**.

**Expected:**

- Step 2: "This task has changes that were not delivered. Deliver them, or discard them first." The task is not archived.
- Step 3: the dialog "Discard changes?" reads "Discard this task's changes? The branch stays in the repository, but the app will no longer keep the task's workspace for it.", with **Confirm discard** and **Keep changes**.
- Step 4: "Changes discarded. You can archive the task now."
- Step 5: "Archived. The task leaves the task lists; its history is kept." The task branch still exists in the repository (`git -C "$HOME/agent-orch-manual-test/projects/manual-test-project" branch --list 'moa/*'`).

**Model-dependent:** the worker must change the file. If it changes no file and the task ends `Failed`, count a miss.

**Known limitations:** Discard is the user's own control; no action block can discard.

## TC-A-10 Workstream actions run on their own in declared repositories and wait as a card outside them

Purpose: a workstream acts without a click inside the repositories it declares, and a repository it does not declare waits for you as a card.
**Source:** `docs/tasks.md` "Workstream repositories" (Declared repositories and Touched but not declared); `docs/design/orchestrator-actions.md` "Authority model (DPES-1108 phase 5)" (Declared repositories and Undeclared repository cards).
**Real agent:** Sonnet (alias), medium, for three workstream turns and two REPORT runs. Cost: medium.
**Preconditions:** Switch on (file 07 leaves it on). No workstream named `Scope stream` exists.

1. Open **Settings**, then **Repositories**. Click **Add repository**, type `$HOME/agent-orch-manual-test/projects/other-project` in **Repository folder on this computer** and click **Register repository**.
2. Open **Workstreams** and click **+ New workstream**. Enter `Scope stream` as the title. Under **Repositories (optional)**, tick `manual-test-project`. Click **Create workstream**.
3. Choose `Scope stream orchestrator` in the target picker. Send this message:

   ```text
   Propose exactly one action and nothing else: task.propose for project manual-test-project in the workstream "Scope stream" (give its workstream_id), task_kind Investigate, delivery ReportOnly, objective "Read README.md and report its first line. Change no file."
   ```

4. Wait 30 seconds and read the card.
5. In the same conversation, send this message:

   ```text
   Propose exactly one action and nothing else: task.propose for project other-project in the workstream "Scope stream" (give its workstream_id), task_kind Investigate, delivery ReportOnly, objective "Read README.md and report its first line. Change no file."
   ```

6. Wait 30 seconds and read the card.
7. Click **Approve** on the card from step 6. Wait for its task to finish, up to 15 minutes. Open **Workstreams**, then `Scope stream`, and read the Overview tab.
8. In the same conversation, send this message:

   ```text
   Propose exactly one action and nothing else: task.propose for project other-project in the workstream "Scope stream" (give its workstream_id), task_kind Investigate, delivery ReportOnly, objective "Read README.md and report its first line again. Change no file."
   ```

9. Wait 30 seconds and read the card. Click **Declare repository** on it. Read the card again, then read the Overview tab of `Scope stream`.
10. Click **Reject** on the card from step 8.

**Expected:**

- Step 4: the card reads "Done on its own", with "The orchestrator did this on its own. You did not need to approve it." It has no **Approve** or **Reject** button. The task starts.
- Step 6: the card is headed "Proposed: Create task" and reads "Pending approval". It names **other-project** and **Scope stream**, and shows "This workstream does not declare other-project. Approve to run it once, or declare the repository first." It has **Approve**, **Reject** and **Declare repository**. No task starts.
- Step 7: the card shows "Approved, running", and the task appears under **Agents**. On the Overview tab, **Repositories** still lists only `manual-test-project`, and `other-project` is under **Touched by tasks but not declared**. Approving did not declare it.
- Step 9: after **Declare repository**, the card still reads "Pending approval" and no task starts. `other-project` is under **Repositories** and no longer under **Touched by tasks but not declared**.
- Step 10: the card reads "You rejected this. Nothing was changed."

**Model-dependent:** steps 3, 5 and 8 need the model to propose the action (RUNNER.md rule 8).

**Reset:** Remove `other-project` from `Scope stream` (**Remove** beside it under **Repositories**, if it is listed). Archive `Scope stream` (**Actions** > **Archive workstream** > **Confirm archive (cannot be undone)**). Reject any card still pending.

**Known limitations:** the test checks the plain reason text. It does not check the reason code `undeclared_repository`.

## TC-A-11 A workstream standing approval covers declared repositories only

Purpose: a standing approval for a workstream covers the repositories it declares. It does not cover a repository that only a linked task touched, and removing a declaration ends its coverage at once.
**Source:** `docs/settings.md` "Standing approvals" (workstream coverage); `docs/design/orchestrator-actions.md` "Standing approvals" and "Authority model (DPES-1108 phase 5)".
**Real agent:** Sonnet (alias), medium, for four Global turns and two REPORT runs. Cost: medium.
**Preconditions:** `other-project` is registered (TC-A-10 step 1 does it; if it is not, register it as 00-setup.md section 5 says). No workstream named `Grant stream` exists. This test needs **Let the orchestrator act on its own** off, so that a standing approval is the only way an action runs without a click. Step 1 clears the switch.

1. Open **Settings**, then **Agent Permissions**. Clear the switch **Let the orchestrator act on its own**. It saves on click.
2. Choose **Global orchestrator** and send this message:

   ```text
   Propose exactly one action and nothing else: task.propose for project other-project, task_kind Investigate, delivery ReportOnly, objective "GRANT-1: Read README.md and report its first line. Change no file."
   ```

3. Read the card. Click **Approve**. Wait for the task to finish, up to 15 minutes.
4. Open **Workstreams**, click **+ New workstream**. Enter `Grant stream` as the title. Under **Repositories (optional)**, tick `manual-test-project`. Click **Create workstream**.
5. Open the **Tasks** tab of `Grant stream`. Under **Link task**, choose the task whose objective starts with "GRANT-1:" and click **Link task**. Go to the Overview tab and read **Repositories** and **Touched by tasks but not declared**.
6. Open **Settings**, then **Agent Permissions**, and find the section **Standing approvals**. Click **Add**. In **Add a standing approval**, choose **One workstream** and **Workstream** `Grant stream`. Under **Kinds of action**, tick **Propose task**. Set **Uses** to `3`. Leave **Expires in (hours)** and **Token budget** at their defaults. Click **Create standing approval**.
7. Choose **Global orchestrator** and send this message:

   ```text
   Propose exactly one action and nothing else: task.propose for project other-project in the workstream "Grant stream" (give its workstream_id), task_kind Investigate, delivery ReportOnly, objective "GRANT-2: Read README.md and report its first line. Change no file."
   ```

8. Wait 30 seconds and read the card. Click **Reject** on it.
9. Send this message to **Global orchestrator**:

   ```text
   Propose exactly one action and nothing else: task.propose for project manual-test-project in the workstream "Grant stream" (give its workstream_id), task_kind Investigate, delivery ReportOnly, objective "GRANT-3: Read README.md and report its first line. Change no file."
   ```

10. Wait 30 seconds and read the card. Then open **Settings**, then **Agent Permissions**, and read the standing approval's row.
11. Open **Workstreams**, then `Grant stream`. On the Overview tab, click **Remove** beside `manual-test-project`.
12. Choose **Global orchestrator** and send this message:

    ```text
    Propose exactly one action and nothing else: task.propose for project manual-test-project in the workstream "Grant stream" (give its workstream_id), task_kind Investigate, delivery ReportOnly, objective "GRANT-4: Read README.md and report its first line again. Change no file."
    ```

13. Wait 30 seconds and read the card. Then open **Settings**, then **Agent Permissions**, and read the standing approval's row again.

**Expected:**

- Step 3: the task reaches `Succeeded`.
- Step 5: **Repositories** lists `manual-test-project`. **Touched by tasks but not declared** lists `other-project`, with **Add to declared repositories** beside it.
- Step 6: the standing approval appears under **Standing approvals** with **Workstream** `Grant stream` and the kind **Propose task**.
- Step 8: the card is headed "Proposed: Create task" and reads "Pending approval". It shows "This workstream does not declare other-project. Approve to run it once, or declare the repository first." It does not read "Approved by a standing approval". No task starts.
- Step 10: the card reads "Approved by a standing approval (`<grant id>`)." No click was needed, and the task starts. The standing approval's row reads "2 of 3 uses left".
- Step 13: the card reads "Pending approval" and shows "This workstream does not declare manual-test-project. Approve to run it once, or declare the repository first." It does not read "Approved by a standing approval". The row still reads "2 of 3 uses left".

**Model-dependent:** steps 2, 7, 9 and 12 need the model to propose the action (RUNNER.md rule 8).

**Reset:** Click **Revoke** on the standing approval. Reject any card still pending. Archive `Grant stream` (**Actions** > **Archive workstream** > **Confirm archive (cannot be undone)**). Turn **Let the orchestrator act on its own** on again in **Settings > Agent Permissions**. It saves on click.

**Known limitations:** the one-time upgrade backfill is not covered. It needs a database from before the upgrade, and no case in this file builds one.

## TC-A-12 Global creates a workstream and declares its repositories, so its orchestrator runs tasks there with no card

Purpose: when Global creates a workstream to route work to it, the new workstream declares the repository the work belongs to, so its orchestrator starts a task there without a card.
**Source:** `docs/design/orchestrator-actions.md` "Authority model (DPES-1108 phase 5)" (Create and route); `docs/tasks.md` "Workstream repositories" (Orchestrator).
**Real agent:** Sonnet (alias), medium, for one Global turn, one workstream turn and one REPORT run. Cost: medium.
**Preconditions:** Switch on. `manual-test-project` is registered (setup section 5). No workstream named `Repository route stream` exists.

1. Choose **Global orchestrator** and send this message:

   ```text
   Propose exactly two actions and nothing else, in this order: workstream.create with title "Repository route stream", summary "Made for the repository routing test" and ref "repo"; coordinator.route with workstream_ref "repo" and work "Read README.md in manual-test-project and report its first line. Start no task until the user says so."
   ```

2. Read both cards.
3. Open **Workstreams**, then `Repository route stream`, and read the Overview tab.
4. Choose `Repository route stream orchestrator` in the target picker. Send this message:

   ```text
   Propose exactly one action and nothing else: task.propose for project manual-test-project in the workstream "Repository route stream" (give its workstream_id), task_kind Investigate, delivery ReportOnly, objective "Read README.md and report its first line. Change no file."
   ```

5. Wait 30 seconds and read the card.

**Expected:**

- Step 2: the workstream card, headed "Proposed: Create workstream", comes first, then the route card. Both read "Done on its own", and neither has **Approve** or **Reject**. The workstream card names `manual-test-project` as a repository.
- Step 3: **Repositories** lists `manual-test-project`. Nobody added it by hand.
- Step 5: the card is headed "Proposed: Create task" and reads "Done on its own". It has no **Approve** or **Reject** button, and it does not say "does not declare". The task starts and, as a REPORT task, ends `Succeeded`.

**Model-dependent:** step 1 needs the model to put `manual-test-project` in the workstream card's repositories, and step 4 needs it to propose the task (RUNNER.md rule 8). A workstream card with no repository is a miss: run **Reset**, then send step 1 again.

**Reset:** Archive `Repository route stream` (**Actions** > **Archive workstream** > **Confirm archive (cannot be undone)**). Cancel the task if it still runs.
