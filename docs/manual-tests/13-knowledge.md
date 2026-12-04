# 13 Workstream and repository knowledge

Setup: [00-setup.md](00-setup.md), sections 6 and 8. Every step happens in the app: **Workstreams** in the sidebar, then a workstream's **Knowledge** tab. **Let the orchestrator act on its own** is on (setup section 6, step 5).

A workstream's knowledge is a set of documents that belong to that workstream only. Each document has a key, a title, a one-line summary and a body. The **Instructions** slot holds the workstream's one instructions document and is shown first. Below it, the reference documents are listed as an index of titles and summaries, and you open a document to read its body. Removed and replaced documents are listed under **Removed documents**.

Card words are those of [07-authority.md](07-authority.md): **Done on its own**, and **Waits for you** (its pill reads "Pending approval"). A knowledge card is headed "Proposed: Save a reference document", "Proposed: Save standing instructions" or "Proposed: Remove a workstream document". Once approved, its pill reads "Saved" or "Removed".

A refused save is named by its code, such as `over_budget`. The app shows a plain sentence for each code, and that sentence may change. A test passes when the refusal is the named code, on the named field where one is given, and nothing is saved. Quote the sentence you see in the notes. If the form stops a save before you click, the same code applies.

The byte line on the **Knowledge** tab shows the bytes used out of the budget, for example "86 of 262144 bytes used." Each document counts the bytes of its key, title, summary and body.

Every step that sends a message and expects a card is **Model-dependent** (RUNNER.md rule 8).

---

## TC-K-01 Add a reference document and read it

Purpose: a document is saved to one workstream, and the index shows its title and summary, not its body.
**Source:** `docs/chat.md` "Workstream knowledge".
**Real agent:** none. Cost: low.
**Preconditions:** No workstream named `Knowledge stream` exists.

1. Open **Workstreams** from the sidebar and click **+ New workstream**. Type `Knowledge stream` in **Workstream title** and `Knowledge tests` in **Summary (optional)**. Click **Create workstream**.
2. Click `Knowledge stream`, then its **Knowledge** tab.
3. Read the **Instructions** slot.
4. Expand **Add document**. Type key `api-notes`, title `API notes`, summary `How the billing API pages` and body `Pages are cursor based. Follow next_cursor.` Leave the kind at **Reference**. Click **Add document**.
5. Click **View** on `api-notes`.

**Expected:**

- Step 3: the slot reads "Standing instructions for this workstream. At most one." and holds no document.
- Step 4: "Added api-notes." `api-notes` is listed with the title "API notes", the summary "How the billing API pages", "Written by the user" and a confirmed date. The index does not show the body. The byte line reads "86 of 262144 bytes used." The **Instructions** slot is still empty.
- Step 5: the body reads "Pages are cursor based. Follow next_cursor."

**Reset:** none. TC-K-02 builds on `api-notes`.

## TC-K-02 Edit a document; the old version goes to Removed documents

Purpose: an edit replaces the document in place, and the previous version is kept in the archive.
**Source:** `docs/chat.md` "Workstream knowledge".
**Real agent:** none. Cost: low.
**Preconditions:** TC-K-01 done.

1. Click **Edit** on `api-notes`. Replace the body with `Pages are cursor based. Follow next_cursor until it is empty.` Click **Save**.
2. Open **Removed documents**.

**Expected:**

- Step 1: "Changed api-notes. The old text is under Removed documents." The byte line reads "104 of 262144 bytes used." Opening `api-notes` shows the new body.
- Step 2: one row for `api-notes`, titled "API notes", with the pill **Replaced**, "Written by the user" and a **Restore** control. The live document is not listed here.

**Reset:** none. TC-K-03 and TC-K-04 build on `api-notes`.

## TC-K-03 A save that would pass the workstream budget is refused

Purpose: a workstream holds at most 262144 bytes. A save that would go over is refused, and the refusal names the size it would reach. A change that does not make the workstream larger is not refused for size.
**Source:** `docs/chat.md` "Workstream knowledge" (limits).
**Real agent:** none. Cost: low.
**Preconditions:** TC-K-02 done. Create `Budget stream` in **Workstreams** with **+ New workstream** (title `Budget stream`, summary `Budget tests`). Quit the app, wait two minutes, and check that `pgrep -fl orchestrator-daemon` prints nothing. Fill `Budget stream` to its limit by writing eight documents straight into the store. Typing 256 KiB is not practical. Each document has a body of 32752 bytes, so each uses 32768 bytes with its key, title and summary, and the eight use exactly 262144:

```sh
sqlite3 "$HOME/agent-orch-manual-test/data/store.sqlite" "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 8) INSERT INTO workstream_documents (workstream_id, key, kind, title, summary, body, written_by, created_at_ms, confirmed_at_ms) SELECT (SELECT id FROM workstreams WHERE title = 'Budget stream'), 'bulk-' || i, 'reference', 'Bulk ' || i, 'Bulk', replace(hex(zeroblob(32752)), '00', 'x'), 'user', CAST(strftime('%s', 'now') AS INTEGER) * 1000, CAST(strftime('%s', 'now') AS INTEGER) * 1000 FROM n;"
sqlite3 "$HOME/agent-orch-manual-test/data/store.sqlite" "SELECT count(*), sum(length(key) + length(title) + length(summary) + length(body)) FROM workstream_documents WHERE workstream_id = (SELECT id FROM workstreams WHERE title = 'Budget stream')"
```

The second command prints `8|262144`. Start the app again, then open `Budget stream` and its **Knowledge** tab.

1. Read the byte line.
2. Expand **Add document**. Type key `over-1`, title `Over`, summary `Over` and body `Over`. Leave the kind at **Reference**. Click **Add document**.
3. Click **Edit** on `bulk-1`. Replace its body with `Short.` Click **Save**.
4. Read the byte line, then open **Removed documents**.

**Expected:**

- Step 1: "262144 of 262144 bytes used."
- Step 2: nothing is added. The save is refused with code `over_budget`. The form shows the size the workstream would reach, 262162, and the budget, 262144. The byte line still reads "262144 of 262144 bytes used."
- Step 3: "Changed bulk-1. The old text is under Removed documents." The save is allowed, because it makes the workstream smaller.
- Step 4: the byte line reads "229398 of 262144 bytes used." **Removed documents** lists a `bulk-1` row with the pill **Replaced**.

**Known limitations:** the precondition writes to the store directly, because typing the budget's worth of text is not practical. The per-field limits (key 40 bytes, title 200 characters, summary 200 bytes, body 32768 bytes) are not tested here. `Budget stream` is not used by later tests, so no reset is needed.

## TC-K-04 Text that looks like a secret, or hides characters, is refused; a path is accepted

Purpose: a credential never goes into a document, a path is allowed, and a hidden character is refused on purpose.
**Source:** `docs/chat.md` "Workstream knowledge" (refusals).
**Real agent:** none. Cost: low.
**Preconditions:** TC-K-02 done. Open `Knowledge stream` and its **Knowledge** tab. Expand **Add document**. Each refused save below saves nothing.

1. Type key `repo`, title `Repository path`, summary `Where the repository is` and body `The repo is at /Users/someone/code.` Click **Add document**.
2. Type key `api`, title `API key`, summary `key sk-abcdefghijkl` and body `Use it.` Click **Add document**.
3. Type key `api-body`, title `API notes two`, summary `Second note`. In the body, type `Notes`, press Enter, then type `key sk-abcdefghijkl`. Click **Add document**.
4. Type key `hidden`, summary `Hidden character test` and body `Fine.` For the title, run `printf 'Repo\342\200\213path' | pbcopy` in a terminal, click **New document title** and press Command-V. Click **Add document**.
5. Type key `Bad Key`, title `Fine`, summary `Fine` and body `Fine.` Click **Add document**.

**Expected:**

- Step 1: "Added repo." The row shows the title "Repository path", and the body reads "The repo is at /Users/someone/code.", so a path is accepted. The byte line reads "181 of 262144 bytes used."
- Step 2: refused with code `looks_sensitive` on field `summary`. Nothing is added.
- Step 3: refused with code `looks_sensitive` on field `body`, because its second line holds the secret. Nothing is added.
- Step 4: refused with code `control_character` on field `title`. Nothing is added.
- Step 5: refused with code `bad_key` on field `key`. Nothing is added.
- After step 5 the byte line still reads "181 of 262144 bytes used."

**Reset:** click **Remove** on `repo`. The byte line returns to "104 of 262144 bytes used."

**Known limitations:** a hidden character is refused on purpose, because it can make text read differently from what the screen shows.

## TC-K-05 A document nobody confirmed for 180 days is marked stale and kept

Purpose: stale is a marker, never a deletion. Confirming a document starts its 180 days again.
**Source:** `docs/chat.md` "Workstream knowledge" (stale).
**Real agent:** none. Cost: low.
**Preconditions:** TC-K-04 reset done, so `api-notes` is the only live document. Quit the app, wait two minutes, and check that `pgrep -fl orchestrator-daemon` prints nothing. Make `api-notes` look 181 days old in the store, since no control can do that:

```sh
sqlite3 "$HOME/agent-orch-manual-test/data/store.sqlite" "UPDATE workstream_documents SET confirmed_at_ms = confirmed_at_ms - 181*86400000 WHERE key = 'api-notes' AND workstream_id = (SELECT id FROM workstreams WHERE title = 'Knowledge stream')"
```

Start the app.

1. Open `Knowledge stream`, then its **Knowledge** tab. Read the row of `api-notes`. Click **View** on it.
2. Click **Confirm** on `api-notes`. Read the row again.

**Expected:**

- Step 1: the row has the **Stale** marker. The document is still listed, and its body opens.
- Step 2: "Confirmed api-notes." The **Stale** marker is gone, and the row shows today's confirmed date. The document is still listed.

**Reset:** none. TC-K-06 builds on `api-notes`.

**Known limitations:** the precondition edits the store directly, because a real document goes stale only after 180 days without a confirmation.

## TC-K-06 Remove a document, restore it, and refuse a restore whose key is in use

Purpose: a removed document can be restored from the archive, unless another live document has taken its key.
**Source:** `docs/chat.md` "Workstream knowledge" (archive and restore).
**Real agent:** none. Cost: low.
**Preconditions:** TC-K-05 done. `api-notes` is live, with the body from TC-K-02, and it is no longer stale.

1. Click **Remove** on `api-notes`. Read the byte line, then open **Removed documents**.
2. Click **Restore** on the `api-notes` row that reads **Removed**. Read the byte line.
3. Click **Remove** on `api-notes` again.
4. Expand **Add document**. Type key `api-notes`, title `API notes v2`, summary `A newer note` and body `Replaces the removed note.` Click **Add document**.
5. In **Removed documents**, click **Restore** on the `api-notes` row that reads **Removed**.

**Expected:**

- Step 1: "Removed api-notes. It is under Removed documents." The byte line reads "0 of 262144 bytes used." The row has the pill **Removed** and a **Restore** control.
- Step 2: "Restored api-notes." `api-notes` is live again with the body from TC-K-02, and the byte line reads "104 of 262144 bytes used." The earlier row now shows the pill **Restored**.
- Step 3: "Removed api-notes. It is under Removed documents." The byte line reads "0 of 262144 bytes used."
- Step 4: "Added api-notes." The byte line reads "59 of 262144 bytes used."
- Step 5: refused with code `key_in_use`. Nothing is restored: the row still reads **Removed**, and the live `api-notes` is the v2 document.

**Reset:** none. `api-notes` (v2) stays live for TC-K-07.

**Known limitations:** the `already_restored` refusal is covered by the store tests, not here.

## TC-K-07 A workstream holds at most one instructions document

Purpose: a workstream has one set of standing instructions, and it is shown first.
**Source:** `docs/chat.md` "Workstream knowledge" (instructions).
**Real agent:** none. Cost: low.
**Preconditions:** TC-K-06 done. `api-notes` is live, and the **Instructions** slot is empty.

1. Read the **Instructions** slot.
2. Expand **Add document**. Set the kind to **Instructions**. Type key `standing-rules`, title `Standing rules`, summary `Rules for this workstream` and body `Keep changes small.` Click **Add document**.
3. Expand **Add document** again. Set the kind to **Instructions**. Type key `more-rules`, title `More rules`, summary `A second set` and body `Ask before deleting anything.` Click **Add document**.
4. Read the index.
5. Click **Remove** on `standing-rules`. This empties the **Instructions** slot again for TC-K-09.

**Expected:**

- Step 1: "Standing instructions for this workstream. At most one."
- Step 2: "Added standing-rules." The **Instructions** slot shows `standing-rules`, titled "Standing rules", with "Written by the user".
- Step 3: refused with code `instructions_exists`. Nothing is added, and `more-rules` does not appear.
- Step 4: `standing-rules` is first, then `api-notes`.
- Step 5: "Removed standing-rules. It is under Removed documents." The **Instructions** slot shows its empty state again.

## TC-K-08 The orchestrator saves a reference document on its own

Purpose: a reference document the orchestrator proposes from your message is saved at once and is marked as written by the orchestrator.
**Source:** `docs/security.md` section 6 ("What runs on its own"); `docs/chat.md` "Workstream knowledge".
**Real agent:** Sonnet (alias), medium. Cost: low (chat turns only).
**Preconditions:** TC-K-07 done. **Let the orchestrator act on its own** is on. No document `rate-limits` exists.

1. Choose **Global orchestrator** in the target picker. Send this message:

   ```text
   Propose exactly one action and nothing else: knowledge.set for the workstream "Knowledge stream" (give its workstream_id), key "rate-limits", document reference, title "Rate limits", summary "Requests are capped per minute", body "The API allows 100 requests a minute for each key."
   ```

2. Wait 30 seconds. Read the card.
3. Open **Workstreams**, click `Knowledge stream`, and open its **Knowledge** tab.
4. Click **View** on `rate-limits`.

**Expected:**

- Step 2: the card is headed "Proposed: Save a reference document" and reads "Done on its own", with "The orchestrator did this on its own. You did not need to approve it." It has no **Approve** or **Reject**.
- Step 3: `rate-limits` is listed with the title "Rate limits", the summary "Requests are capped per minute" and "Written by the orchestrator". It is not stale.
- Step 4: the body reads "The API allows 100 requests a minute for each key."

**Model-dependent:** if the reply makes no such proposal, reject any card it made. If `rate-limits` was saved, remove it. Then send the same message again (RUNNER.md rule 8).

**Reset:** none. `rate-limits` stays in `Knowledge stream`, and no later test depends on it.

## TC-K-09 The orchestrator cannot set instructions on its own

Purpose: standing instructions are the user's word. The orchestrator's proposal waits, even with the switch on.
**Source:** `docs/security.md` section 6 ("What is explicitly not autonomous"); `docs/chat.md` "Workstream knowledge".
**Real agent:** Sonnet (alias), medium. Cost: low (chat turns only).
**Preconditions:** TC-K-07 done, so the **Instructions** slot is empty. **Let the orchestrator act on its own** is on.

1. Choose **Global orchestrator** and send this message:

   ```text
   Propose exactly one action and nothing else: knowledge.set for the workstream "Knowledge stream" (give its workstream_id), key "standing-rules", document instructions, title "Standing rules", summary "Rules for this workstream", body "Keep changes small."
   ```

2. Wait 30 seconds. Read the card.
3. Open **Workstreams**, click `Knowledge stream`, and open its **Knowledge** tab. Read the **Instructions** slot.
4. Go back to **Global orchestrator** and click **Approve** on the card.
5. Read the **Instructions** slot again.

**Expected:**

- Step 2: the card is headed "Proposed: Save standing instructions". Its pill reads "Pending approval", its message reads "Nothing runs until you approve.", and it has **Approve** and **Reject**. It does not read "Done on its own".
- Step 3: the slot still shows "Standing instructions for this workstream. At most one." and holds no document.
- Step 4: the card reads "Approved, running", then "Saved".
- Step 5: the slot shows `standing-rules`, titled "Standing rules", with the summary "Rules for this workstream" and "Written by the orchestrator".

**Model-dependent:** as TC-K-08. Reject any card a missed attempt made, then send the same message again.

**Reset:** none. TC-K-10 removes `standing-rules`.

## TC-K-10 The orchestrator's removal waits for your word

Purpose: a removal the orchestrator proposes is never done on its own.
**Source:** `docs/security.md` section 6 ("What is explicitly not autonomous"); `docs/chat.md` "Workstream knowledge".
**Real agent:** Sonnet (alias), medium. Cost: low (chat turns only).
**Preconditions:** TC-K-09 done, so `standing-rules` is the live instructions document. **Let the orchestrator act on its own** is on.

1. Choose **Global orchestrator** and send this message:

   ```text
   Propose exactly one action and nothing else: knowledge.remove for the workstream "Knowledge stream" (give its workstream_id), key "standing-rules".
   ```

2. Wait 30 seconds. Read the card.
3. Open **Workstreams**, click `Knowledge stream`, and open its **Knowledge** tab. Read the **Instructions** slot.
4. Go back to **Global orchestrator** and click **Approve** on the card.
5. Read the **Instructions** slot, then open **Removed documents**.

**Expected:**

- Step 2: the card is headed "Proposed: Remove a workstream document". Its pill reads "Pending approval", its message reads "Nothing runs until you approve.", and it has **Approve** and **Reject**.
- Step 3: `standing-rules` is still in the **Instructions** slot.
- Step 4: the card reads "Approved, running", then "Removed".
- Step 5: the **Instructions** slot shows its empty state again. In **Removed documents**, the newest `standing-rules` row reads **Removed**.

**Model-dependent:** as TC-K-09.

## TC-K-11 Archived workstream knowledge can be read, not changed

Purpose: archiving a workstream keeps its documents readable and refuses every change to them.
**Source:** `docs/chat.md` "Workstream knowledge" (archived workstreams).
**Real agent:** none. Cost: low.
**Preconditions:** Create `Archive stream` with **+ New workstream** (title `Archive stream`, summary `Archive tests`, then **Create workstream**). Open its **Knowledge** tab, expand **Add document**, type key `archived-note`, title `Archived note`, summary `Kept after archive` and body `Still readable.`, and click **Add document**.

1. Open **Workstreams** and click `Archive stream`. Choose **Actions** > **Archive workstream** > **Confirm archive (cannot be undone)**.
2. Open the **Knowledge** tab.
3. Click **View** on `archived-note`.
4. Look for **Add document**, **Edit**, **Confirm** and **Remove**. If one of them can be used, use it on `archived-note`.

**Expected:**

- Step 1: the archive is confirmed, and no error appears.
- Step 2: `archived-note` is still listed, with its title and summary.
- Step 3: the body reads "Still readable."
- Step 4: none of the four controls is offered, or each one is disabled. If one can be used, the save is refused with code `workstream_archived`, and `archived-note` does not change.

**Reset:** none. `Archive stream` stays archived.

**Known limitations:** a proposal to change an archived workstream's knowledge is not tested here.

## TC-K-12 A repository's Knowledge tab holds reference documents only

Purpose: a repository keeps its own reference documents, with no instructions slot, and each change happens on its Knowledge tab.
**Source:** `docs/chat.md` "Repository knowledge".
**Real agent:** none. Cost: low.
**Preconditions:** A repository is registered in **Repositories**, for example the folder `$HOME/agent-orch-manual-test/repo`. Quit the app, wait two minutes, and check that `pgrep -fl orchestrator-daemon` prints nothing.

1. Open the repository's page and click its **Knowledge** tab.
2. Read the line under the tab's heading. Look for an **Instructions** slot in the list.
3. Expand **Add document**. Look for a **Kind** choice.
4. Type key `build-steps`, title `Build steps`, summary `How to build` and body `Run make.`, then click **Add document**.
5. Click **View** on `build-steps`. Then click **Edit**, change the body to `Run make test.`, and click **Save**. Then click **Confirm** on `build-steps`.
6. Click **Remove** on `build-steps`. Open **Removed documents** and click **Restore** on its row.
7. Have the repository removed from the repository list (approve a **Remove repository** card for it in **Workspace**). If the app still opens its Knowledge tab, look at the write controls.

**Expected:**

- Step 1: the **Knowledge** tab opens, and the address reads `#/project/<repository path>/knowledge`.
- Step 2: the line reads "Reference material for this repository." and names `AGENTS.md` or `CLAUDE.md`. There is no **Instructions** slot.
- Step 3: no **Kind** choice is shown.
- Step 4: "Added build-steps." `build-steps` is listed with its title and summary.
- Step 5: "Changed build-steps. The old text is under Removed documents.", then "Confirmed build-steps.". **View** shows the new body.
- Step 6: "Removed build-steps. It is under Removed documents.", then "Restored build-steps.".
- Step 7: if the tab still opens, every write control is disabled, and the page reads "This repository is archived, so its knowledge is read-only."

**Reset:** register the repository again. `build-steps` stays live for TC-K-13 and TC-K-14.

**Known limitations:** the daemon's refusal of an instructions document for a repository is covered by the core tests, not here, because the page never offers that kind.

## TC-K-13 A workstream lists its declared repositories' documents, read only

Purpose: a workstream's Knowledge tab shows each declared repository's documents with no way to change them, and links to that repository's tab.
**Source:** `docs/chat.md` "Repository knowledge".
**Real agent:** none. Cost: low.
**Preconditions:** TC-K-12 done, so the repository has `build-steps`. Create `Inherit stream` with **+ New workstream** (title `Inherit stream`, summary `Inherit tests`). On its **Overview** tab, declare the repository in the **Repositories** panel.

1. Open `Inherit stream` and its **Knowledge** tab.
2. Find the section **Inherited from declared repositories**.
3. In the repository's group, click **View** on `build-steps`.
4. Look inside the group for **Add document**, **Edit**, **Confirm**, **Remove** and **Restore**.
5. In the group, click **Open Knowledge**.

**Expected:**

- Step 2: the section has one group, named for the repository's folder name. The group lists `build-steps` with its title and summary.
- Step 3: the body "Run make test." appears under the document.
- Step 4: none of those controls is in the group. The workstream's own documents above are unchanged.
- Step 5: the app opens the repository's page on its **Knowledge** tab.

**Reset:** none. `Inherit stream` keeps the repository declared for TC-B-14.

## TC-K-14 Settings points to repository knowledge, and repository memory moved there

Purpose: **Preferences and learnings** no longer offers repositories, its note leads to the repositories, and a repository's learnings and preferences are in its Knowledge tab.
**Source:** `docs/chat.md` "Repository knowledge".
**Real agent:** none. Cost: low.
**Preconditions:** A repository that had a learning or a preference before this release, so the migration has moved them. The migration runs once, when the new daemon first starts. If no such repository exists, the case is `BLOCKED`. Open **Settings**, then **Preferences and learnings**.

1. Read the note at the top of the section.
2. Open **Preferences for** and **Learnings for** and read their options.
3. In the note, click **Open Repositories**.
4. Open the repository's **Knowledge** tab.

**Expected:**

- Step 1: the note reads "Repository preferences and learnings now live on each repository's Knowledge tab." and links to **Repositories**.
- Step 2: **Preferences for** offers **Choose a workstream** and the workstreams only. **Learnings for** offers **Global** and the workstreams only. No repository appears in either.
- Step 3: the **Repositories** page opens.
- Step 4: the repository's old learnings and preferences appear as reference documents, each with its old text.

**Reset:** none.
