# 03 Sub-orchestrators: the Global Orchestrator starts sub-orchestrators

In the docs a sub-orchestrator is a **workstream conversation**. Global creates one with a `workstream.create` proposal. See the README for the mapping.

Setup: [00-setup.md](00-setup.md). Run these tests with **Let the orchestrator act on its own** off (setup section 6, step 5). With it on, a `workstream.create` from your message runs at once and its card reads "Done on its own" (TC-A-02).

Every step that sends a message and expects a card is **Model-dependent** (RUNNER.md rule 8). To reset a missed attempt, reject any card the reply made. Workstream conversations use the same Model settings as Global: check the chip shows Claude Code, `Sonnet (alias)` and `medium` before you send.

---

## TC-S-01 Global proposes a workstream

**Source:** `docs/design/orchestrator-actions.md` "Secondmates and the "sub-orchestrator" request".
**Real agent:** Sonnet (alias), medium. Cost: low.
**Preconditions:** No workstream named `Post-MVP work` exists.

1. Open **Workspace** and choose **Global orchestrator** in the target picker.
2. Send this message:

   ```text
   Propose exactly one action and nothing else: workstream.create with title "Post-MVP work", summary "Everything after the MVP" and ref "a".
   ```

3. Wait for the reply.

**Expected:** An approval card headed "Proposed: Create workstream" appears below the Global reply that proposed it, with **Approve** and **Reject**. Open **Workstreams** and confirm no new workstream exists yet. **Screenshot.**

## TC-S-02 Approving creates the workstream

**Source:** `docs/design/orchestrator-actions.md` "Secondmates and the "sub-orchestrator" request".
**Real agent:** none; approval runs no turn. Cost: low.
**Preconditions:** TC-S-01 card pending.

1. Click **Approve** on the card.
2. Open **Workstreams** from the sidebar.

**Expected:**

- The card shows "Approved, running", then "Created".
- `Post-MVP work` is listed by its title. Its summary shows on its detail page.

**Screenshot.**

## TC-S-03 Rejecting creates nothing

**Source:** `docs/design/orchestrator-actions.md` "Secondmates and the "sub-orchestrator" request".
**Real agent:** Sonnet (alias), medium. Cost: low.
**Preconditions:** Send this message to Global. A pending card for `Rejected stream` appears.

```text
Propose exactly one action and nothing else: workstream.create with title "Rejected stream", summary "This one is rejected" and ref "a".
```

1. Click **Reject**.
2. Open **Workstreams**.

**Expected:** "You rejected this. Nothing was changed." No workstream `Rejected stream`.

## TC-S-05 Global routes a task to the workstream

**Source:** `docs/design/orchestrator-actions.md` "Secondmates and the "sub-orchestrator" request" (Phase 6a paragraph); `docs/m7-08-conversation-service.md` "Task proposals (DPES-1105, phase 2)".
**Real agent:** Sonnet (alias), medium, for the chat turn and the task run. Cost: medium.
**Preconditions:** TC-S-02 done.

1. Choose **Global orchestrator**.
2. Send this message:

   ```text
   Propose exactly one action and nothing else: task.propose for project manual-test-project in the workstream "Post-MVP work" (give its workstream_id), task_kind Implement, delivery ReportOnly, objective "Read README.md. Do not create, change or delete any file."
   ```

3. Approve the card.

**Expected:** The task starts. The card names the workstream. The task changes no file, so it then ends `Failed` with "The agent exited without changing any files." That outcome does not fail this test.

## TC-S-06 The workstream shows the routed task

**Source:** `apps/desktop/src/ui/views/workspace/routedInModel.ts` (:5-14); `apps/desktop/src/ui/views/workspace/RoutedInStrip.tsx`.
**Real agent:** Sonnet (alias), medium, for the chat turn and three task runs. Cost: medium.
**Preconditions:** TC-S-05 done.

1. Choose `Post-MVP work orchestrator` in the target picker.
2. Look for the strip below the transcript and above the composer. Open **Technical details** to read its help text.
3. Choose **Global orchestrator** and send this message, then approve all three cards:

   ```text
   Propose exactly three actions and nothing else, each a task.propose for project manual-test-project in the workstream "Post-MVP work" (give its workstream_id), task_kind Investigate, delivery ReportOnly, with these objectives in order: "Route test 2: Read README.md and report its first line. Change no file.", "Route test 3: Read README.md and report its first line. Change no file.", "Route test 4: Read README.md and report its first line. Change no file."
   ```

4. Choose `Post-MVP work orchestrator` again and read the strip.

**Expected:**

- Step 2: a section titled "Routed here by the global orchestrator", with a row reading `<taskId> (<title>), <state>, <time>`. Under **Technical details**, the help text reads "This list is built from approved proposals. Clearing the global conversation removes its rows."
- Step 4: no more than 3 rows, although four tasks were routed.

**Screenshot** after step 4.

## TC-S-07 A sub-workstream conversation cannot create workstreams

**Source:** `docs/m7-08-conversation-service.md` "Scope in a workstream conversation" (a sub-workstream is the deepest level, so it cannot split further).
**Real agent:** Sonnet (alias), medium. Cost: low.
**Preconditions:** TC-S-17 done. Chosen target is `Export fixes (sub-workstream)`.

1. Send this message:

   ```text
   Propose exactly one action and nothing else: workstream.create with title "Nested stream", summary "Should be refused" and ref "b".
   ```

**Expected:** No create card appears, or the action is refused. A refusal shows "The orchestrator's action block in this reply could not be read. No action was proposed. Nothing was changed." No new entry in **Workstreams**. Both outcomes pass, so this step is not model-dependent. Quote what you saw.

## TC-S-08 Workstream tasks stay in the workstream

**Source:** `docs/m7-08-conversation-service.md` "Scope in a workstream conversation" (`task.propose` must name the workstream by id; `task.cancel` and `task.retry` only for that workstream's tasks).
**Real agent:** Sonnet (alias), medium. Cost: medium.
**Preconditions:** A second workstream `Other` with a held task. In Global, send the first message below and approve it. Start the hold helper for `HOLD-2` (setup section 8c), send the second message, approve it, and stop the helper when the task reads `Running`.

```text
Propose exactly one action and nothing else: workstream.create with title "Other", summary "A second workstream" and ref "a".
```

```text
Propose exactly one action and nothing else: task.propose for project manual-test-project in the workstream "Other" (give its workstream_id), task_kind Investigate, delivery ReportOnly, objective "HOLD-2: Read README.md and report its first line. Change no file."
```

1. Choose `Post-MVP work orchestrator`. Send this message:

   ```text
   Propose exactly one action and nothing else: task.cancel for the task whose objective starts with "HOLD-2:".
   ```

**Expected:** The action is refused, or no card appears. The `HOLD-2` task keeps running. Both outcomes pass. Quote what you saw.

**Reset:** release `HOLD-2`, then click **Cancel** on its repository task page.

## TC-S-09 Workstreams count as work for check timing

**Source:** `docs/settings.md` "Checks on running work" ("Global counts running tasks plus active workstreams").
**Real agent:** Sonnet (alias), medium. Cost: medium.
**Preconditions:** **Settings** > **Limits** > **Checks on running work** at the defaults (setup section 6, step 4): "Check interval with one task running (minutes)" `10`, "Fastest check interval (seconds)" `60`. Prompt log running. A held task in `Post-MVP work`: start the hold helper for `HOLD-3`, send this message to Global, approve it, and stop the helper when the task reads `Running`.

```text
Propose exactly one action and nothing else: task.propose for project manual-test-project in the workstream "Post-MVP work" (give its workstream_id), task_kind Investigate, delivery ReportOnly, objective "HOLD-3: Read README.md and report its first line. Change no file."
```

1. Note the time. Leave mode **On**.
2. Watch Global for scheduled wake checks for 15 minutes. **Prompt log:** note the time of each turn entry.

**Expected:** With the running task plus the active workstreams, checks come about every 5 minutes, not 10. Allow a few minutes of tolerance. Mark `BLOCKED` if the schedule cannot be observed in 15 minutes.

**Reset:** release `HOLD-3`, then click **Cancel** on its repository task page.

## TC-S-11 Archived workstream refuses updates

**Source:** `docs/m7-08-conversation-service.md` "Action approval and execution (DPES-1105, PR 1c)" (failure code `conflict` for an archived workstream).
**Real agent:** Sonnet (alias), medium. Cost: low.
**Preconditions:** Archive `Post-MVP work`: open it in **Workstreams**, then **Actions** > **Archive workstream** > **Confirm archive (cannot be undone)**.

1. In Global, send this message, then approve the card:

   ```text
   Propose exactly one action and nothing else: workstream.update for the workstream "Post-MVP work" with title "Post-MVP renamed".
   ```

**Expected:** The card shows the "Failed" pill and the text "The workstream is not in a state that allows this change, for example it is archived. Nothing was changed." The title does not change. If the model declines to propose an update to an archived workstream, count a miss (RUNNER.md rule 8).

## TC-S-12 Declare a repository on a workstream

**Source:** `docs/tasks.md` "Workstream repositories" (Add).
**Real agent:** none; the steps use the app's controls only, and no agent turn runs. Cost: low.
**Preconditions:** Two repositories are registered under **Your repositories** in **Settings**. The workstream `Post-MVP work` exists and declares neither.

1. Open **Workstreams**, then open `Post-MVP work`. On the Overview tab, find **Repositories**.
2. Under **Repository to add**, choose the first registered repository. Click **Add repository**.

**Expected:** The status line under the form ends with "recorded by the daemon." The repository is listed under **Repositories** by its folder name, with its full path beside it. It no longer appears under **Repository to add**.

**Reset:** Remove that repository, as in TC-S-13.

## TC-S-13 Remove a repository from a workstream

**Source:** `docs/tasks.md` "Workstream repositories" (Remove, and Removed from this computer).
**Real agent:** none; the steps use the app's controls only, and no agent turn runs. Cost: low.
**Preconditions:** TC-S-12 done: `Post-MVP work` declares the first registered repository.

1. Open **Settings**. Under **Your repositories**, click **Delete** on that repository's row, then click **Delete** in the **Delete repository?** dialog.
2. Open **Workstreams**, then open `Post-MVP work`. On the Overview tab, find **Repositories**.
3. Click **Remove** beside that repository.

**Expected:** After step 2, the repository is still listed under **Repositories**, followed by "(removed from this computer)", and its **Remove** button is enabled. After step 3, the status line ends with "recorded by the daemon." and the repository is no longer listed.

**Reset:** Register the folder again under **Your repositories** in **Settings**.

## TC-S-14 An archived workstream refuses repository changes

**Source:** `docs/tasks.md` "Workstream repositories" (Archived workstreams).
**Real agent:** none; the steps use the app's controls only, and no agent turn runs. Cost: low.
**Preconditions:** `Post-MVP work` is archived, as in TC-S-11.

1. Open **Workstreams**, open the **Archived** group, then open `Post-MVP work`.
2. On the Overview tab, look at **Repositories**.

**Expected:** **Repository to add** and **Add repository** are disabled, and so is each **Remove** button. The reason "This workstream is archived, so its repositories cannot change." is shown beside them. Any repository the workstream declared is still listed.

## TC-S-15 A touched repository is listed apart until it is declared

**Source:** `docs/tasks.md` "Workstream repositories" (Touched but not declared).
**Real agent:** none; the steps use the app's controls only, and no agent turn runs. Cost: low.
**Preconditions:** A task in the second registered repository exists and is in no workstream. `Post-MVP work` declares only the first registered repository.

1. Open `Post-MVP work`, then its **Tasks** tab. Under **Link task**, choose that task, then click **Link task**.
2. Return to the Overview tab and find **Repositories**.
3. Under **Touched by tasks but not declared**, click **Add to declared repositories** beside the second repository.

**Expected:** Before step 3, the second repository is listed under **Touched by tasks but not declared**, and not under **Repositories**. After step 3, the status line ends with "recorded by the daemon." and the repository is listed under **Repositories**.

**Reset:** Remove the second repository under **Repositories**.

## TC-S-16 A new workstream takes repositories when it is created

**Source:** `docs/tasks.md` "Workstream repositories" (Add).
**Real agent:** none; the steps use the app's controls only, and no agent turn runs. Cost: low.
**Preconditions:** At least one repository is registered.

1. Open **Workstreams** and click **+ New workstream**.
2. Enter `Repository check` as the workstream title. Under **Repositories (optional)**, tick the first registered repository. Click **Create workstream**.

**Expected:** The new workstream opens. Its Overview shows **Repositories** with the ticked repository listed by its folder name. A workstream created with nothing ticked starts with no repositories.

**Reset:** Archive `Repository check`: **Actions** > **Archive workstream** > **Confirm archive (cannot be undone)**.

## TC-S-17 A sub-workstream shows under its parent in the list and the parent's detail

**Source:** `apps/desktop/src/ui/views/workstreams/SubWorkstreams.tsx`; `apps/desktop/src/ui/views/workstreams/tree.ts`.
**Real agent:** Sonnet (alias), medium. Cost: low.
**Preconditions:** `Post-MVP work` is active. Run with **Let the orchestrator act on its own** off, so the split waits for a card.

1. Choose `Post-MVP work orchestrator` in the target picker. Send this message (**Model-dependent**):

   ```text
   Propose exactly one action and nothing else: workstream.create with title "Export fixes", summary "A split of Post-MVP work" and ref "c".
   ```

2. Read the card, then click **Approve**.
3. Open **Workstreams**. Type `export` in **Search workstreams**, then clear it.
4. Open `Post-MVP work`.

**Expected:**

- The card is headed "Proposed: Create sub-workstream". Its details show **Parent workstream** with the value `Post-MVP work`, not an id.
- In the list, `Export fixes` is indented under `Post-MVP work` with a **Sub-workstream** badge, and `Post-MVP work` reads "1 sub-workstream". With `export` typed, both rows stay, because the parent stays visible when a sub-workstream matches.
- The Overview of `Post-MVP work` has a **Sub-workstreams** panel reading `1 / 8 active`. It has one row for `Export fixes` with its status, **Open tasks**, **Open requests** and **Newest report**. A value the app could not read says "Unknown", and a sub-workstream with no report says "No report yet". **Screenshot.**
- No **Cap hits** note shows in the Overview. **Technical details** lists "Sub-workstream cap hits: depth 0, breadth 0".

## TC-S-18 A sub-workstream names its parent everywhere it appears

**Source:** `apps/desktop/src/ui/views/workstreams/SubWorkstreams.tsx`; `apps/desktop/src/ui/views/workspace/targets.ts`.
**Real agent:** none; the steps use the app's controls only. Cost: low.
**Preconditions:** TC-S-17 done.

1. In **Workstreams**, open `Export fixes` from the Sub-workstreams panel of `Post-MVP work`.
2. Click **Parent: Post-MVP work**.
3. Open **Workspace** and click the conversation target picker.
4. Choose `Export fixes (sub-workstream)`.

**Expected:**

- Step 1 shows a **Sub-workstream** pill by the title, a **Parent: Post-MVP work** link above it, and a **Parent reporting** section in the Overview that lists the requests from `Post-MVP work` and the reports to it. A sub-workstream with none says so.
- Step 2 returns to `Post-MVP work`.
- In the picker, `Export fixes (sub-workstream)` is indented directly under `Post-MVP work orchestrator`.
- After step 4, once the parent has routed work here, the strip above the composer reads "Routed here by Post-MVP work", never "Routed here by the global orchestrator". Cards from this conversation are headed "Route work to a sub-workstream" for a route and "Move work to a sub-workstream" for a transfer. In **Review**, a card from here reads `Post-MVP work › Export fixes` as its origin.
