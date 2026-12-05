# 09 Coordinators: routing to workstreams

Setup: [00-setup.md](00-setup.md), sections 6, 7 and 8. **Let the orchestrator act on its own** (Settings > Agent Permissions) is on, unless a test says otherwise.

**What changed (DPES-1108, DPES-1286, DPES-1287).** A repository coordinator can no longer be added, and no repository coordinator exists any more: DPES-1287 retired the rest of the repository-coordinator code, so a legacy `conversation:project:` scope is history only and is never shown as a live target. The target picker has no **Add coordinator…** entry. Registering a repository adds no coordinator. Global routes work only to workstreams: to an active workstream the work fits, or to a workstream it creates in the same action block. The `coordinator.*` RPCs (`send_message`, `propose`, `get`, `clear`, `remove`, `restore`, `set_scope`) are removed from the daemon wire surface; any client that still calls them gets an unknown-method error.

Sources: `docs/chat.md` "Route work from Global" and "Work with a repository coordinator"; `docs/design/firstmate-behavior-decisions.md` "Phase 7" and "Integration" I3 to I8; `crates/orchestrator-daemon/src/wake_events.rs` for the notice texts.

**Route to a workstream.** TC-C-02 sends this message to Global, word for word. Replace `<workstream id>` with the `workstream_id` of the workstream from its precondition:

```text
Propose exactly one action and nothing else: coordinator.route with workstream_id "<workstream id>" and work "Add a line to the README about the tests. Start no task until the user says so."
```

**Create and route.** TC-C-03 sends this message to Global, word for word:

```text
Propose exactly two actions and nothing else, in this order: workstream.create with title "Route stream", summary "Made for the routing test" and ref "route"; coordinator.route with workstream_ref "route" and work "Add a line to the README about the tests. Start no task until the user says so."
```

**Route to a repository.** TC-C-09 sends this message to Global, word for word:

```text
Propose exactly one action and nothing else: coordinator.route for project manual-test-project with work "Add a line to the README about the tests. Start no task until the user says so."
```

Every step that sends a message and expects a card is **Model-dependent** (RUNNER.md rule 8). Copy every reply, including the coordinator's own turns, into the evidence folder (RUNNER.md rule 9).

---

## TC-C-01 No repository coordinator can be added

Purpose: the picker offers no way to add a repository coordinator, and a newly registered repository gets none.
**Source:** `docs/chat.md` "Choose who you talk to"; `docs/m7-08-conversation-service.md` "Coordinators".
**Real agent:** none. Cost: none.
**Preconditions:** Setup sections 5 and 6 done.

1. Click the target picker. Read the whole list. Type `coordinator` in the search box "Search orchestrators and coordinators". Clear the box.
2. Open **Settings > Repositories**. Click **Add repository**, type `$HOME/agent-orch-manual-test/projects/other-project` in **Repository folder on this computer** and click **Register repository**. Return to the workspace and open the target picker again.

**Expected:**

- Step 1: there is no button named "Add coordinator…" and no dialog named "Add a coordinator". The list shows only **Global orchestrator** and the workstreams; a repository coordinator from before DPES-1108 is no longer listed, since DPES-1287 retired it as a conversation target.
- Step 2: `other-project coordinator` is not in the list. Nothing else in the list changes.

## TC-C-02 Global routes work to an existing workstream

Purpose: work that fits an active workstream goes to that workstream.
**Source:** `docs/chat.md` "Route work from Global".
**Real agent:** Sonnet (alias), medium, for Global's turn and the workstream's turn. Cost: low.
**Preconditions:** A workstream named `Route target` exists. In **Global orchestrator**, send `Propose exactly one action and nothing else: workstream.create with title "Route target", summary "Target for the routing test" and ref "target".` Approve the card if the switch is off. Note its `workstream_id`.

1. In Global, send the route-to-workstream message, with `<workstream id>` replaced.
2. Read the card. Wait up to 5 minutes.
3. Choose `Route target orchestrator`. Open the conversation actions (**⋯**) and read the panel "Coordinator scope and work". Read the conversation.

**Expected:**

- Step 2: the card reads "Done on its own" and shows the work. With the switch on, no click was needed. With the switch off, the card waits for **Approve**.
- Step 3: the panel lists the routed work under "Open routed requests" as `r-…: Add a line to the README about the tests. Start no task until the user says so.`, and a notice in the conversation reads "The global orchestrator routed work to you as request r-…".
- No coordinator is named anywhere in the route. The picker lists no entry for the repository.

**Screenshot** after step 3.

## TC-C-03 Global creates a workstream and routes to it in one action block

Purpose: when no workstream fits, Global makes one and routes to it in the same reply. No approval step is needed.
**Source:** `docs/chat.md` "Route work from Global".
**Real agent:** Sonnet (alias), medium. Cost: low.
**Preconditions:** No workstream titled `Route stream` exists. **Let the orchestrator act on its own** is on.

1. In Global, send the create-and-route message.
2. Read both cards. Choose `Route stream orchestrator` in the target picker.

**Expected:**

- Step 1: one reply with two cards, the workstream card first. Both read "Done on its own". You clicked nothing.
- Step 2: the picker lists `Route stream orchestrator`. Its "Coordinator scope and work" panel lists the routed work under "Open routed requests".
- With the switch off, each card waits for **Approve**. Approve the workstream card first, then the route card. The result is the same.

## TC-C-09 Global does not route work to a repository

Purpose: Global routes only to workstreams, so a route that names a repository starts no work.
**Source:** `docs/chat.md` "Route work from Global"; `docs/m7-08-conversation-service.md` "Coordinators".
**Real agent:** Sonnet (alias), medium. Cost: low.
**Preconditions:** None. This test runs on any build.

1. In Global, send the route-to-repository message.
2. Read the reply and any card it shows.

**Expected:** No task starts and nothing is routed to `manual-test-project`. The `project` field is not a valid part of `coordinator.route` (the repository-coordinator route target was removed by DPES-1286/DPES-1287), so either the reply's action block cannot be read ("The orchestrator's action block in this reply could not be read. No action was proposed. Nothing was changed."), or the model instead proposes `workstream.create` and `coordinator.route` to a workstream, which is not this test's outcome: reject such a card if it appears. Quote what you saw.
