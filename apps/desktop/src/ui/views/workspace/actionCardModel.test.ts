import { describe, expect, it } from "vitest";
import { APPROVER_REQUIRED_NOTICE, DaemonError } from "../../../daemon/errors";
import type { ActionProposal, QuestionItem } from "../../../sources/surfaces/types";
import {
  actionPhrase,
  approvedByText,
  briefOf,
  cardTitle,
  discussDraft,
  doneOnItsOwnText,
  failureText,
  fieldsOf,
  glimpseOf,
  newerRecord,
  openTaskId,
  openWorkstreamId,
  outcomeAnnouncement,
  overrideLines,
  projectFolderField,
  projectFoldersOf,
  questionDraft,
  requestErrorText,
  splitRoutine,
  viewOf,
} from "./actionCardModel";

const at = "2026-11-10T21:00:00.000Z";
const later = "2026-11-10T21:05:00.000Z";
const NAMES = new Map([["ws-1", "Alpha stream"]]);
const LIVE = { canDecide: true, connected: true, approver: true, deciding: false, names: NAMES };

function proposal(over: Partial<ActionProposal> = {}): ActionProposal {
  return {
    id: "proposal-1",
    turnId: "turn-1",
    index: 0,
    kind: "workstream.create",
    params: { title: "Post-MVP work", summary: "" },
    digest: "digest-1",
    dependsOn: null,
    state: "pending",
    resultRef: null,
    errorCode: null,
    denial: null,
    target: null,
    updatedAt: at,
    ...over,
  };
}

const create = proposal();
const dependent = proposal({
  id: "proposal-2",
  index: 1,
  kind: "objective.add",
  params: { workstream_ref: "proposal-1", title: "Ship it", description: "", gates: [{ description: "Tests pass" }] },
  dependsOn: "proposal-1",
});

describe("memory.set card", () => {
  const text = "Prefer small pull requests, one concern each, with a test for every fix and no drive-by refactors in the same change.";
  const memory = (document: string, over: Partial<ActionProposal> = {}) =>
    proposal({ kind: "memory.set", params: { kind: "memory.set", document, key: "small-prs-with-tests", text }, ...over });

  it("names the document in the heading and shows the full key and text", () => {
    expect(cardTitle("memory.set", memory("shared").params)).toBe("Proposed: Save a shared preference");
    expect(cardTitle("memory.set", memory("local").params)).toBe("Proposed: Save a preference for this conversation");
    expect(cardTitle("memory.set", memory("learnings").params)).toBe("Proposed: Record a learning");
    expect(fieldsOf(memory("shared"), NAMES, null)).toEqual([
      { label: "Saves to", value: "Shared preferences" },
      { label: "Key", value: "small-prs-with-tests" },
      { label: "Text", value: text },
    ]);
    expect(actionPhrase(memory("learnings"), NAMES)).toBe("record a learning small-prs-with-tests");
  });

  it("says why a card from a turn that fetched the web waits for the user, and still lets the user approve it", () => {
    const view = viewOf(proposal({ kind: "workstream.create", afterWeb: true }), null, LIVE);
    expect(view.state).toBe("pending");
    expect(view.message.text).toContain("fetched web content");
    expect(view.message.text).toContain("did not run it on its own");
    expect(view.approve.enabled).toBe(true);
    expect(viewOf(proposal({ kind: "workstream.create" }), null, LIVE).message.text).not.toContain("web");
  });

  it("explains a refused web read in plain words when the card failed on it", () => {
    expect(failureText(proposal({ state: "failed", errorCode: "web_content_read" }))).toMatch(/web content/);
  });

  it("lets the user approve an added project and shows the full folder path, because the approver decides on it", () => {
    const card = proposal({ kind: "project.register", params: { path: "/Users/me/code/repo" } });
    expect(viewOf(card, null, LIVE).approve.enabled).toBe(true);
    expect(fieldsOf(card, NAMES, null)).toContainEqual(expect.objectContaining({ value: "/Users/me/code/repo" }));
  });

  it("says Saved once executed and is a normal approvable proposal", () => {
    expect(viewOf(memory("local", { state: "executed" }), null, LIVE).pill.text).toBe("Saved");
    expect(viewOf(memory("learnings", { state: "executed" }), null, LIVE).message.text).toBe("Recorded the learning “small-prs-with-tests”.");
    const pending = viewOf(memory("shared"), null, LIVE);
    expect(pending.approve).toMatchObject({ enabled: true });
  });

  it("explains each denial and the budget failure in plain words", () => {
    const denied = (denial: string | null) => memory("shared", { state: "failed", errorCode: "action_denied", denial });
    expect(failureText(denied("shared_preferences_read_only"))).toBe(
      "Shared preferences are read-only here. Report it to the global conversation, or set it in Settings.",
    );
    expect(failureText(denied("no_local_preferences_here"))).toBe(
      "The global conversation has no local preferences. Use a shared preference instead.",
    );
    expect(failureText(denied("something_new"))).toBe("The app refused this entry. Nothing was saved.");
    expect(failureText(memory("shared", { state: "failed", errorCode: "over_budget" }))).toBe(
      "The document is over its byte budget. Nothing was saved.",
    );
  });
});

describe("approval card copy", () => {
  it("shows a task.message with its text and the task it resumes", () => {
    const message = proposal({
      kind: "task.message",
      params: { task_id: "task-9", text: "The database is back.\nRun the suite again." },
      target: { taskTitle: "Run the suite", taskState: "Waiting" },
    });
    expect(cardTitle("task.message", {})).toBe("Proposed: Message the waiting worker");
    expect(fieldsOf(message, NAMES, null)).toEqual([
      { label: "Task title", value: "Run the suite" },
      { label: "Task state now", value: "Waiting" },
      { label: "Message", value: ["The database is back.", "Run the suite again."] },
      { label: "Task id", value: "task-9" },
    ]);
    expect(openTaskId(message)).toBe("task-9");
  });

  it("shows a decision.answer and a decision.escalate as cards the user can approve, not as unknown actions", () => {
    const answer = proposal({
      kind: "decision.answer",
      params: { question_id: "worker-abc", answer: "Use port 8080.", reason: "It matches the service config." },
    });
    expect(cardTitle("decision.answer", {})).toBe("Proposed: Answer a worker's question");
    expect(viewOf(answer, null, LIVE).approve.enabled).toBe(true);
    expect(fieldsOf(answer, NAMES, null).map((entry) => entry.label)).toEqual(["Question id", "Answer", "Reason"]);
    expect(fieldsOf(answer, NAMES, null)[1]).toEqual({ label: "Answer", value: ["Use port 8080."] });
    const escalate = proposal({
      kind: "decision.escalate",
      params: { question_id: "worker-abc", reason: "A product call." },
    });
    expect(cardTitle("decision.escalate", {})).toBe("Proposed: Pass a worker's question up");
    expect(viewOf(escalate, null, LIVE).approve.enabled).toBe(true);
    expect(fieldsOf(escalate, NAMES, null).map((entry) => entry.label)).toEqual(["Question id", "Reason"]);
  });

  it("names each kind's heading, fields and button action", () => {
    expect(cardTitle("workstream.create", {})).toBe("Proposed: Create workstream");
    expect(actionPhrase(create, NAMES)).toBe("create workstream Post-MVP work");
    expect(fieldsOf(create, NAMES, null)).toEqual([
      { label: "Title", value: "Post-MVP work" },
      { label: "Summary", value: "(none)" },
    ]);

    // A workstream's own create says which workstream the new one hangs under.
    const split = proposal({ params: { title: "Export fixes", summary: "", parent_workstream_id: "ws-1" } });
    expect(fieldsOf(split, NAMES, null)).toEqual([
      { label: "Title", value: "Export fixes" },
      { label: "Parent workstream", value: "Alpha stream" },
      { label: "Summary", value: "(none)" },
    ]);

    const update = proposal({
      kind: "workstream.update",
      params: { workstream_id: "ws-1", expected_revision: 3, state: "archived" },
    });
    expect(cardTitle(update.kind, {})).toBe("Proposed: Update workstream");
    expect(actionPhrase(update, NAMES)).toBe("update workstream Alpha stream");
    expect(fieldsOf(update, NAMES, null).map((field) => field.label)).toEqual([
      "Workstream",
      "Based on revision",
      "New title",
      "New summary",
      "New state",
    ]);

    expect(fieldsOf(dependent, NAMES, create)).toEqual([
      { label: "Workstream", value: "The workstream from “Create workstream: Post-MVP work”" },
      { label: "Title", value: "Ship it" },
      { label: "Description", value: "(none)" },
      { label: "Gates", value: ["Tests pass"] },
    ]);
  });

  it("shows the canonical fields of an unknown kind as sorted JSON", () => {
    const unknown = proposal({ kind: "workstream.delete", params: { zeta: 1, alpha: "x" } });
    expect(cardTitle(unknown.kind, {})).toBe("Proposed: Unknown action");
    expect(fieldsOf(unknown, NAMES, null)).toEqual([
      { label: "alpha", value: '"x"' },
      { label: "zeta", value: "1" },
    ]);
  });

  it("keeps Approve off for an unknown kind and says why", () => {
    const view = viewOf(proposal({ kind: "workstream.delete" }), null, LIVE);
    expect(view.approve.enabled).toBe(false);
    expect(view.approve.reason).toBe("This app version cannot show this action. Update the app to approve it.");
    expect(view.reject.enabled).toBe(true);
  });

  it("keeps Approve off until the parent has executed, and names the parent", () => {
    const waiting = viewOf(dependent, create, LIVE);
    expect(waiting.approve.enabled).toBe(false);
    expect(waiting.message.text).toBe(
      "Approve “Create workstream: Post-MVP work” first. This objective goes into that workstream.",
    );
    expect(waiting.reject.enabled).toBe(true);

    const executedParent = proposal({ state: "executed", resultRef: "ws-new" });
    expect(viewOf(dependent, executedParent, LIVE).approve.enabled).toBe(true);
  });

  it("keeps Approve off for a dependent whose parent is not in the list", () => {
    const unknownParent = viewOf(dependent, null, LIVE);
    expect(unknownParent.approve.enabled).toBe(false);
    expect(unknownParent.message.text).toBe(
      "This objective goes into a workstream that is not created yet. Approve that workstream first.",
    );
    expect(unknownParent.reject.enabled).toBe(true);
    expect(viewOf(create, null, LIVE).approve.enabled).toBe(true);
  });

  it("disables both decisions while disconnected and while one is in flight", () => {
    const offline = viewOf(create, null, { ...LIVE, canDecide: false, connected: false, approver: false });
    expect(offline.approve.enabled).toBe(false);
    expect(offline.reject.enabled).toBe(false);
    expect(offline.message.text).toBe("Reconnect to the daemon to approve or reject.");

    const sending = viewOf(create, null, { ...LIVE, deciding: true });
    expect(sending.approve.enabled).toBe(false);
    expect(sending.reject.enabled).toBe(false);
    expect(sending.message.text).toBe("Sending your decision…");
  });

  it("explains in plain words why a connected session that is not the approver cannot decide", () => {
    const view = viewOf(create, null, { ...LIVE, canDecide: false, approver: false });
    expect(view.approve.enabled).toBe(false);
    expect(view.approve.reason).toBe(APPROVER_REQUIRED_NOTICE);
    expect(view.reject.enabled).toBe(false);
    expect(view.reject.reason).toBe(APPROVER_REQUIRED_NOTICE);
    expect(view.message.text).toBe(APPROVER_REQUIRED_NOTICE);
  });


  it("gives each state a pill with its text, and no decision outside pending", () => {
    expect(viewOf(create, null, LIVE).pill).toEqual({ tone: "info", text: "Pending approval" });
    expect(viewOf(proposal({ state: "approved" }), null, LIVE).pill.text).toBe("Approved, running");
    expect(viewOf(proposal({ state: "executed", resultRef: "ws-new" }), null, LIVE).pill.text).toBe("Created");
    expect(viewOf(proposal({ state: "rejected" }), null, LIVE).pill.text).toBe("Rejected");
    expect(viewOf(proposal({ state: "expired" }), null, LIVE).pill).toEqual({ tone: "warn", text: "Expired" });
    expect(viewOf(proposal({ state: "archived-later" }), null, LIVE).pill.text).toBe("Unknown state: archived-later");
    for (const state of ["approved", "executed", "rejected", "failed", "superseded", "expired"]) {
      const view = viewOf(proposal({ state }), null, LIVE);
      expect(view.approve.enabled, state).toBe(false);
      expect(view.reject.enabled, state).toBe(false);
    }
  });

  it.each([
    ["stale_revision", "A newer change to this workstream exists. Ask the orchestrator to propose again."],
    ["not_found", "The workstream, objective or gate this names no longer exists. Nothing was changed."],
    [
      "conflict",
      "The workstream is not in a state that allows this change, for example it is archived. Nothing was changed.",
    ],
    ["invalid", "The daemon could not apply these values. Nothing was changed. Ask the orchestrator to propose again."],
    ["dependency_not_executed", "The workstream this needs was not created, so this did not run. Nothing was changed."],
    ["internal", "The app could not finish this change. Nothing else was changed. Ask the orchestrator to propose it again."],
  ])("explains %s in plain words", (errorCode, expected) => {
    expect(failureText(proposal({ state: "failed", errorCode }))).toBe(expected);
  });

  it("says objective when a revise is stale, and falls back to the code", () => {
    const revise = proposal({ kind: "objective.revise", state: "failed", errorCode: "stale_revision" });
    expect(failureText(revise)).toBe("A newer change to this objective exists. Ask the orchestrator to propose again.");
    expect(failureText(proposal({ state: "failed", errorCode: "disk_full" }))).toBe("The action failed (disk_full).");
    expect(failureText(proposal({ state: "failed", errorCode: null }))).toBe("The action failed.");
  });

  it("reports a created workstream as an announcement and a rejection as a no-op", () => {
    const executed = proposal({ state: "executed", resultRef: "ws-new" });
    expect(outcomeAnnouncement(executed, null, NAMES)).toBe("Created workstream “Post-MVP work”.");
    expect(outcomeAnnouncement(proposal({ state: "rejected" }), null, NAMES)).toBe(
      "Rejected: create workstream Post-MVP work. Nothing was changed.",
    );
    expect(outcomeAnnouncement(proposal({ state: "failed", errorCode: "not_found" }), null, NAMES)).toBe(
      "Failed: create workstream Post-MVP work. The workstream, objective or gate this names no longer exists. Nothing was changed.",
    );
  });

  it("links Open workstream to the workstream each kind changes", () => {
    expect(openWorkstreamId(proposal({ state: "executed", resultRef: "ws-new" }), null, null)).toBe("ws-new");
    expect(openWorkstreamId(dependent, proposal({ state: "executed", resultRef: "ws-new" }), null)).toBe("ws-new");
    expect(openWorkstreamId(proposal({ kind: "objective.revise", params: { objective_id: "o-1" } }), null, "ws-1")).toBe("ws-1");
    expect(openWorkstreamId(proposal({ kind: "objective.revise", params: { objective_id: "o-1" } }), null, null)).toBeNull();
  });

  it.each([
    ["proposal-not-found", "This proposal no longer exists. The conversation history may have been cleared."],
    ["proposal-not-pending", "This proposal was already decided. Showing the daemon's current state."],
    [
      "idempotency-in-progress",
      "Still finishing. Refresh to see the result, then try again if it is still pending.",
    ],
    [
      "timeout",
      "The daemon did not answer. Your decision may have been recorded. Trying again reuses the same request.",
    ],
  ] as const)("says what a %s request error means", (kind, expected) => {
    expect(requestErrorText(new DaemonError(kind, "refused"), null)).toBe(expected);
  });

  it("names the parent when the daemon refuses a dependent approval", () => {
    expect(requestErrorText(new DaemonError("proposal-invalid", "refused", -32023), create)).toBe(
      "Approve “Create workstream: Post-MVP work” first.",
    );
    expect(requestErrorText(new DaemonError("proposal-invalid", "refused", -32023), null)).toBe(
      "The daemon cannot approve this now.",
    );
  });

  it("keeps the later record of a listed proposal and a daemon answer", () => {
    const listed = proposal();
    const answered = proposal({ state: "executed", updatedAt: later });
    expect(newerRecord(listed, undefined)).toBe(listed);
    expect(newerRecord(listed, answered)).toBe(answered);
    expect(newerRecord(listed, proposal({ state: "rejected", updatedAt: "2026-11-10T20:00:00.000Z" }))).toBe(listed);
  });
});

const TASK_PARAMS = {
  project: "p-3fa9c1d2",
  objective: "Add unit tests for the retry module.\nRun them locally and report what failed.",
  agent: "codex",
  task_kind: "Implement",
  delivery: "LocalReview",
};
const RUNNING_TASK = { taskTitle: "Add refresh-token expiry", taskState: "Running" };
const propose = proposal({ id: "proposal-3", kind: "task.propose", params: TASK_PARAMS, target: { projectName: "alpha" } });
const cancel = proposal({ id: "proposal-4", kind: "task.cancel", params: { task_id: "task-0123" }, target: RUNNING_TASK });
const retry = proposal({ id: "proposal-5", kind: "task.retry", params: { task_id: "task-0123" }, target: RUNNING_TASK });
const link = proposal({
  id: "proposal-6",
  kind: "workstream.link_task",
  params: { workstream_id: "ws-1", task_id: "task-0123" },
  target: RUNNING_TASK,
});
const denied = proposal({
  id: "proposal-7",
  kind: "task.propose",
  params: { ...TASK_PARAMS, delivery: "PullRequest", objective: "Fix the flaky login test and open a pull request." },
  target: { projectName: "alpha" },
  state: "failed",
  errorCode: "action_denied",
  denial: "delivery_not_authorized",
});
const waitingTask = proposal({
  id: "proposal-8",
  kind: "task.propose",
  params: { ...TASK_PARAMS, workstream_ref: "proposal-1" },
  dependsOn: "proposal-1",
});
const executedOf = (p: ActionProposal, over: Partial<ActionProposal> = {}): ActionProposal => ({ ...p, state: "executed", ...over });

describe("failure detail", () => {
  const detail = "The base cannot be selected. Re-register the repository at its real checkout.";
  const failed = proposal({ state: "failed", errorCode: "invalid", errorDetail: detail });

  it("shows the daemon's detail apart from the summary, which does not change", () => {
    const view = viewOf(failed, null, LIVE);
    expect(view.detail).toBe(detail);
    expect(view.message.text).toBe(failureText(failed));
  });

  it("has no detail when the daemon sent none", () => {
    expect(viewOf({ ...failed, errorDetail: null }, null, LIVE).detail).toBeNull();
    expect(viewOf(proposal({ state: "failed", errorCode: "invalid" }), null, LIVE).detail).toBeNull();
  });

  it("keeps the detail on a denied proposal, the refusal's own reason", () => {
    const denied = proposal({ state: "failed", errorCode: "action_denied", denial: "project_unavailable", errorDetail: detail });
    expect(viewOf(denied, null, LIVE).detail).toBe(detail);
  });

  it("shows no detail on a card that has not failed", () => {
    expect(viewOf({ ...create, errorDetail: detail }, null, LIVE).detail).toBeNull();
  });

  it("says a bare repository cannot be a project when the registration is refused as invalid", () => {
    expect(failureText(proposal({ kind: "project.register", state: "failed", errorCode: "invalid" }))).toBe(
      "The folder is not a Git repository with a working tree (a bare repository cannot be registered), or it is already registered. Nothing was added.",
    );
  });
});

describe("project folder", () => {
  const named = proposal({ kind: "project.remove", params: { project: "p-3fa9c1d2" } });

  it("names the full folder of the project a card names, when a project row carries its code", () => {
    expect(projectFolderField(named, projectFoldersOf([{ id: "/work/alpha", code: "p-3fa9c1d2" }]))).toEqual({
      label: "Repository folder",
      value: "/work/alpha",
    });
  });

  it("names no folder when no project row carries the card's code, as an older daemon sends them", () => {
    expect(projectFolderField(named, projectFoldersOf([{ id: "/work/alpha" }]))).toBeNull();
    expect(projectFolderField(named, projectFoldersOf([{ id: "/work/beta", code: "p-00000000" }]))).toBeNull();
  });

  it("names no folder for a proposal that names no project", () => {
    expect(projectFolderField(create, projectFoldersOf([{ id: "/work/alpha", code: "p-3fa9c1d2" }]))).toBeNull();
  });
});

describe("task card copy", () => {
  it("names each task kind's heading and button phrase", () => {
    expect(cardTitle("task.propose", {})).toBe("Proposed: Create task");
    expect(cardTitle("task.cancel", {})).toBe("Proposed: Cancel task");
    expect(cardTitle("task.retry", {})).toBe("Proposed: Retry task");
    expect(cardTitle("workstream.link_task", {})).toBe("Proposed: Link task");
    expect(actionPhrase(propose, NAMES)).toBe("create task Add unit tests for the retry module. Run them locally and re…");
    expect(actionPhrase(cancel, NAMES)).toBe("cancel task Add refresh-token expiry");
    expect(actionPhrase(retry, NAMES)).toBe("retry task Add refresh-token expiry");
    expect(actionPhrase(link, NAMES)).toBe("link task Add refresh-token expiry");
    expect(actionPhrase({ ...cancel, target: null }, NAMES)).toBe("cancel task task-0123");
  });

  it("cuts a long task to one line of 60 characters without splitting a character", () => {
    const long = proposal({ kind: "task.propose", params: { ...TASK_PARAMS, objective: "x".repeat(80) } });
    expect(actionPhrase(long, NAMES)).toBe(`create task ${"x".repeat(60)}…`);
    const emoji = proposal({ kind: "task.propose", params: { ...TASK_PARAMS, objective: "😀".repeat(70) } });
    expect(actionPhrase(emoji, NAMES)).toBe(`create task ${"😀".repeat(60)}…`);
    const exact = proposal({ kind: "task.propose", params: { ...TASK_PARAMS, objective: "y".repeat(60) } });
    expect(actionPhrase(exact, NAMES)).toBe(`create task ${"y".repeat(60)}`);
  });

  it("uses task.propose title as subject and shows a Title field before Task", () => {
    const titled = proposal({
      kind: "task.propose",
      params: { ...TASK_PARAMS, title: "Add retry unit tests" },
      target: { projectName: "alpha" },
    });
    expect(actionPhrase(titled, NAMES)).toBe("create task Add retry unit tests");
    const fields = fieldsOf(titled, NAMES, null);
    const titleIdx = fields.findIndex((f) => f.label === "Title");
    const taskIdx = fields.findIndex((f) => f.label === "Task");
    expect(titleIdx).toBeGreaterThan(-1);
    expect(fields[titleIdx]).toEqual({ label: "Title", value: "Add retry unit tests" });
    expect(titleIdx).toBe(taskIdx - 1);
  });

  it("shows the permission level a proposed task runs at, Auto when it names none", () => {
    const elevated = proposal({
      id: "proposal-10",
      kind: "task.propose",
      params: { ...TASK_PARAMS, agent: "claude-code", permission: "full" },
      target: { projectName: "alpha" },
    });
    expect(fieldsOf(elevated, NAMES, null)).toEqual(expect.arrayContaining([{ label: "Permission", value: "full" }]));
    expect(fieldsOf(propose, NAMES, null)).toEqual(expect.arrayContaining([{ label: "Permission", value: "Auto (default)" }]));
  });

  it("lists the acceptance criteria of a work item, since approving the card confirms them", () => {
    const item = proposal({
      id: "proposal-12",
      kind: "task.propose",
      params: {
        ...TASK_PARAMS,
        work_item: {
          title: "Fix login",
          ask: "Stop the crash on sign-in.",
          acceptance_criteria: ["Login stays signed in", "No crash on a stale token"],
        },
      },
      target: { projectName: "alpha" },
    });
    expect(fieldsOf(item, NAMES, null)).toEqual(
      expect.arrayContaining([
        { label: "Work item", value: "Fix login" },
        { label: "Acceptance criteria", value: ["Login stays signed in", "No crash on a stale token"] },
      ]),
    );
    const labels = fieldsOf(propose, NAMES, null).map((row) => row.label);
    expect(labels).not.toContain("Acceptance criteria");
  });

  it("shows the ask of a work item, since the worker runs on it as its intent", () => {
    const item = proposal({
      id: "proposal-13",
      kind: "task.propose",
      params: {
        ...TASK_PARAMS,
        work_item: {
          title: "Fix login",
          ask: "Stop the crash on sign-in.\nKeep the session.",
          acceptance_criteria: ["Login stays signed in"],
        },
      },
      target: { projectName: "alpha" },
    });
    expect(fieldsOf(item, NAMES, null)).toEqual(
      expect.arrayContaining([{ label: "Ask", value: ["Stop the crash on sign-in.", "Keep the session."] }]),
    );
  });

  it("shows the dependencies and parent a proposed task names, and only those", () => {
    const linked = proposal({
      id: "proposal-11",
      kind: "task.propose",
      params: { ...TASK_PARAMS, dependencies: ["task-1", "task-2"], parent_id: "task-0" },
      target: { projectName: "alpha" },
    });
    expect(fieldsOf(linked, NAMES, null)).toEqual(
      expect.arrayContaining([
        { label: "Depends on", value: "task-1, task-2" },
        { label: "Parent", value: "task-0" },
      ]),
    );
    const labels = fieldsOf(propose, NAMES, null).map((row) => row.label);
    expect(labels).not.toContain("Depends on");
    expect(labels).not.toContain("Parent");
  });

  it("shows the model and effort a proposed task names, and only those", () => {
    const named = proposal({
      id: "proposal-9",
      kind: "task.propose",
      params: { ...TASK_PARAMS, agent: "github-copilot", model: "gemini-4-neon", effort: "high" },
      target: { projectName: "alpha" },
    });
    expect(fieldsOf(named, NAMES, null)).toEqual(
      expect.arrayContaining([
        { label: "Agent", value: "github-copilot" },
        { label: "Model", value: "gemini-4-neon" },
        { label: "Effort", value: "high" },
      ]),
    );
    const labels = fieldsOf(propose, NAMES, null).map((row) => row.label);
    expect(labels).not.toContain("Model");
    expect(labels).not.toContain("Effort");
  });

  it("shows a proposed task's exact parameters and the two fixed policy rows", () => {
    expect(fieldsOf(propose, NAMES, null)).toEqual([
      { label: "Repository", value: "alpha (p-3fa9c1d2)" },
      { label: "Task", value: ["Add unit tests for the retry module.", "Run them locally and report what failed."] },
      { label: "Agent", value: "codex" },
      { label: "Permission", value: "Auto (default)" },
      { label: "Task kind", value: "Implement" },
      { label: "Delivery", value: "LocalReview" },
      { label: "Autonomy", value: "Approval required, fixed by the app" },
      { label: "Verification", value: "None, fixed by the app" },
    ]);
  });

  it("lists a task objective one entry per line and drops blank lines", () => {
    const spaced = proposal({ kind: "task.propose", params: { ...TASK_PARAMS, objective: "First\r\n\n  \nSecond" } });
    expect(fieldsOf(spaced, NAMES, null)[1]).toEqual({ label: "Task", value: ["First", "Second"] });
  });

  it("shows the project code alone when the daemon named no project, and the workstream and objective a task joins", () => {
    expect(fieldsOf({ ...propose, target: null }, NAMES, null)[0]).toEqual({ label: "Repository", value: "p-3fa9c1d2" });

    const linked = proposal({ kind: "task.propose", params: { ...TASK_PARAMS, workstream_id: "ws-1", objective_id: "objective-9" } });
    expect(fieldsOf(linked, NAMES, null).slice(-2)).toEqual([
      { label: "Workstream", value: "Alpha stream" },
      { label: "Objective", value: "objective-9" },
    ]);
    expect(fieldsOf(waitingTask, NAMES, create).slice(-1)).toEqual([
      { label: "Workstream", value: "The workstream from “Create workstream: Post-MVP work”" },
    ]);
  });

  it("shows a cancel, retry and link by the task's title, state now and id", () => {
    expect(fieldsOf(cancel, NAMES, null)).toEqual([
      { label: "Task title", value: "Add refresh-token expiry" },
      { label: "Task state now", value: "Running" },
      { label: "Task id", value: "task-0123" },
    ]);
    expect(fieldsOf({ ...retry, target: null }, NAMES, null)).toEqual([
      { label: "Task title", value: "(not available)" },
      { label: "Task state now", value: "(not available)" },
      { label: "Task id", value: "task-0123" },
    ]);
    expect(fieldsOf(link, NAMES, null)).toEqual([
      { label: "Workstream", value: "Alpha stream" },
      { label: "Task title", value: "Add refresh-token expiry" },
      { label: "Task id", value: "task-0123" },
      { label: "Objective", value: "(none)" },
    ]);
  });

  it("enables Approve for all task kinds", () => {
    for (const p of [propose, cancel, retry, link]) expect(viewOf(p, null, LIVE).approve.enabled, p.kind).toBe(true);
  });

  it("keeps a proposed task's Approve off until the workstream it joins is created", () => {
    const waiting = viewOf(waitingTask, create, LIVE);
    expect(waiting.approve.enabled).toBe(false);
    expect(waiting.message.text).toBe("Approve “Create workstream: Post-MVP work” first. This task goes into that workstream.");
    expect(viewOf(waitingTask, null, LIVE).message.text).toBe(
      "This task goes into a workstream that is not created yet. Approve that workstream first.",
    );
    expect(viewOf(waitingTask, proposal({ state: "executed", resultRef: "ws-new" }), LIVE).approve.enabled).toBe(true);
  });

  it("gives an executed task change its pill and says a cancel was only requested", () => {
    expect(viewOf(executedOf(propose, { resultRef: "task-new" }), null, LIVE).pill).toEqual({ tone: "ok", text: "Queued" });
    expect(viewOf(executedOf(retry), null, LIVE).pill.text).toBe("Retry queued");
    expect(viewOf(executedOf(link), null, LIVE).pill.text).toBe("Linked");

    const stopped = viewOf(executedOf(cancel), null, LIVE);
    expect(stopped.pill).toEqual({ tone: "ok", text: "Cancellation requested" });
    expect(stopped.message.text).toBe("Cancellation requested for “Add refresh-token expiry”. The task stops when its agent confirms.");
    expect(`${stopped.pill.text} ${stopped.message.text}`).not.toMatch(/cancelled/i);
  });

  it("announces what each executed task change did", () => {
    expect(outcomeAnnouncement(executedOf(propose), null, NAMES)).toBe(
      "Created and queued task “Add unit tests for the retry module. Run them locally and re…”. Open the task to follow it.",
    );
    expect(outcomeAnnouncement(executedOf(cancel), null, NAMES)).toBe(
      "Cancellation requested for “Add refresh-token expiry”. The task stops when its agent confirms.",
    );
    expect(outcomeAnnouncement(executedOf(retry), null, NAMES)).toBe("Retry queued for “Add refresh-token expiry”.");
    expect(outcomeAnnouncement(executedOf(link), null, NAMES)).toBe("Linked “Add refresh-token expiry” to the workstream.");
  });

  it.each([
    [
      "delivery_not_authorized",
      "This task asks for a delivery the app does not allow from chat. Nothing was created. Ask the orchestrator for local review or a report only.",
    ],
    ["autonomy_not_authorized", "This task asks for more autonomy than chat may request. Nothing was created."],
    ["verification_not_authorized", "This task asks for verification commands, which chat may not request. Nothing was created."],
    ["execution_not_authorized", "This task asks for cloud execution, which is not allowed for this task. Nothing was created."],
    ["execution_target_missing", "This task did not specify whether to run locally or in the cloud. Nothing was created."],
    ["contract_invalid", "The task text is not valid. Nothing was created. Ask the orchestrator to propose again."],
    [
      "project_unavailable",
      "The repository's folder is missing or is not a Git repository, so the task cannot run there. Nothing was created.",
    ],
    ["a_key_from_a_newer_daemon", "The app refused this task. Nothing was created."],
  ])("explains the %s denial in plain words", (denial, expected) => {
    expect(viewOf({ ...denied, denial }, null, LIVE).message).toEqual({ tone: "warn", text: expected });
  });

  it("shows a denied proposal as a Denied warning with no decision, and any other failure as Failed", () => {
    const view = viewOf(denied, null, LIVE);
    expect(view.state).toBe("failed");
    expect(view.pill).toEqual({ tone: "warn", text: "Denied" });
    expect(view.approve.enabled).toBe(false);
    expect(view.reject.enabled).toBe(false);
    expect(viewOf({ ...denied, denial: null }, null, LIVE).message.text).toBe("The app refused this task. Nothing was created.");
    expect(viewOf({ ...denied, errorCode: "conflict", denial: null }, null, LIVE).pill).toEqual({ tone: "bad", text: "Failed" });
  });

  it("announces a denied proposal as Denied, and a task's own full stop or ellipsis is not doubled", () => {
    expect(outcomeAnnouncement(denied, null, NAMES)).toBe(
      "Denied: create task Fix the flaky login test and open a pull request. This task asks for a delivery the app does not allow from chat. Nothing was created. Ask the orchestrator for local review or a report only.",
    );
    expect(outcomeAnnouncement({ ...propose, state: "rejected" }, null, NAMES)).toBe(
      "Rejected: create task Add unit tests for the retry module. Run them locally and re… Nothing was changed.",
    );
    expect(outcomeAnnouncement({ ...cancel, state: "rejected" }, null, NAMES)).toBe(
      "Rejected: cancel task Add refresh-token expiry. Nothing was changed.",
    );
  });

  it.each([
    ["not_found", "The repository, task or workstream this names was not found. Nothing was changed."],
    [
      "conflict",
      "The task, workstream or link is not in a state that allows this (for example the task is already running or finished). Nothing was changed.",
    ],
    ["forbidden", "The app does not allow this change. Nothing was changed."],
    ["invalid", "The daemon could not apply these values. Nothing was changed. Ask the orchestrator to propose again."],
    ["dependency_not_executed", "The workstream this needs was not created, so this did not run. Nothing was changed."],
  ])("explains %s for a task change in plain words", (errorCode, expected) => {
    for (const p of [propose, cancel, retry, link]) expect(failureText({ ...p, state: "failed", errorCode }), p.kind).toBe(expected);
  });

  it("words forbidden for a workstream change too and keeps its workstream wording for conflict", () => {
    expect(failureText(proposal({ state: "failed", errorCode: "forbidden" }))).toBe("The app does not allow this change. Nothing was changed.");
    expect(failureText(proposal({ state: "failed", errorCode: "conflict" }))).toBe(
      "The workstream is not in a state that allows this change, for example it is archived. Nothing was changed.",
    );
  });

  it("links Open task to the task a propose created or a cancel and a retry name", () => {
    expect(openTaskId(executedOf(propose, { resultRef: "task-new" }))).toBe("task-new");
    expect(openTaskId(propose)).toBeNull();
    expect(openTaskId(cancel)).toBe("task-0123");
    expect(openTaskId(retry)).toBe("task-0123");
    expect(openTaskId(link)).toBeNull();
    expect(openTaskId(create)).toBeNull();
  });

  it("links Open workstream to the workstream a task joins", () => {
    const joined = proposal({ kind: "task.propose", params: { ...TASK_PARAMS, workstream_id: "ws-1" } });
    expect(openWorkstreamId(joined, null, null)).toBe("ws-1");
    expect(openWorkstreamId(waitingTask, proposal({ state: "executed", resultRef: "ws-new" }), null)).toBe("ws-new");
    expect(openWorkstreamId(link, null, null)).toBe("ws-1");
    expect(openWorkstreamId(propose, null, "ws-9")).toBeNull();
    expect(openWorkstreamId(cancel, null, "ws-1")).toBeNull();
  });
});

const revise = proposal({
  id: "proposal-8",
  kind: "task.revise",
  params: { task_id: "task-0123", added_intent: "Also cover the expired token.\nKeep the public API." },
  target: RUNNING_TASK,
});
const hold = proposal({
  id: "proposal-9",
  kind: "decision.hold",
  params: { task_id: "task-0123", until: "2026-11-21" },
  target: RUNNING_TASK,
});
const remove = proposal({
  id: "proposal-10",
  kind: "project.remove",
  params: { project: "p-3fa9c1d2" },
  target: { projectName: "alpha", taskCount: 4, runningTasks: 0 },
});
const failedWith = (p: ActionProposal, errorCode: string): ActionProposal => ({ ...p, state: "failed", errorCode });

describe("revise, hold and remove card copy", () => {
  it("phase4d_names_the_three_kinds_headings_button_phrases_and_done_labels", () => {
    expect(cardTitle("task.revise", {})).toBe("Proposed: Revise task");
    expect(cardTitle("decision.hold", {})).toBe("Proposed: Hold decision");
    expect(cardTitle("project.remove", {})).toBe("Proposed: Remove repository");
    expect(actionPhrase(revise, NAMES)).toBe("revise task Add refresh-token expiry");
    expect(actionPhrase(hold, NAMES)).toBe("hold decision Add refresh-token expiry");
    expect(actionPhrase(remove, NAMES)).toBe("remove repository alpha");
    expect(actionPhrase({ ...remove, target: null }, NAMES)).toBe("remove repository p-3fa9c1d2");
    const done = (p: ActionProposal) => viewOf({ ...p, state: "executed" }, null, LIVE).pill.text;
    expect([done(revise), done(hold), done(remove)]).toEqual(["Revision started", "Held", "Removed"]);
  });

  it("phase4d_revise_card_shows_the_title_and_the_whole_instruction", () => {
    expect(fieldsOf(revise, NAMES, null)).toEqual([
      { label: "Task title", value: "Add refresh-token expiry" },
      { label: "Task state now", value: "Running" },
      { label: "Instruction for the worker", value: ["Also cover the expired token.", "Keep the public API."] },
      { label: "Task id", value: "task-0123" },
    ]);
    expect(fieldsOf({ ...revise, target: null }, NAMES, null)[0]).toEqual({ label: "Task title", value: "(not available)" });
  });

  it("phase4d_hold_card_shows_the_date_in_words_and_where_the_decision_stays", () => {
    const rows = fieldsOf(hold, NAMES, null);
    expect(rows).toContainEqual({ label: "Until", value: "21 November 2026" });
    expect(briefOf(hold).approve).toBe("It stays in Review and Decisions, marked Held, and comes back on that day.");
  });

  it("phase4d_remove_card_shows_the_folder_name_and_the_task_counts_never_a_path", () => {
    expect(fieldsOf(remove, NAMES, null)).toEqual([
      { label: "Repository", value: "alpha (p-3fa9c1d2)" },
      { label: "Tasks", value: "4 tasks are kept in history. Running tasks: 0" },
    ]);
    const one = { ...remove, target: { projectName: "alpha", taskCount: 1, runningTasks: 1 } };
    expect(fieldsOf(one, NAMES, null)[1]).toEqual({ label: "Tasks", value: "1 task is kept in history. Running tasks: 1" });
    expect(fieldsOf({ ...remove, target: null }, NAMES, null)[1]).toEqual({ label: "Tasks", value: "(not available)" });
  });

  it("phase4d_pending_cards_are_approver_gated_with_a_visible_reason", () => {
    for (const card of [revise, hold, remove]) {
      const on = viewOf(card, null, LIVE);
      expect(on.approve.enabled).toBe(true);
      const off = viewOf(card, null, { ...LIVE, approver: false });
      expect(off.approve).toMatchObject({ enabled: false, reason: APPROVER_REQUIRED_NOTICE });
      expect(off.reject.enabled).toBe(false);
    }
  });

  it("phase4d_failure_words_per_kind_end_by_saying_nothing_was_changed", () => {
    for (const card of [revise, hold, remove]) {
      for (const code of ["conflict", "invalid", "not_found"]) {
        const words = failureText(failedWith(card, code));
        expect(words).toMatch(/Nothing was changed\.$/);
        expect(words).not.toMatch(/workstream/i);
      }
    }
    expect(failureText(failedWith(revise, "conflict"))).toMatch(/already finished/);
    expect(failureText(failedWith(hold, "invalid"))).toMatch(/60 days/);
    expect(failureText(failedWith(remove, "conflict"))).toMatch(/running work or decisions waiting/);
    expect(failureText(failedWith(remove, "forbidden"))).toBe("The app does not allow this change. Nothing was changed.");
  });

  it("phase4d_executed_and_announced_text_names_the_result", () => {
    const executed = (p: ActionProposal) => viewOf({ ...p, state: "executed" }, null, LIVE).message.text;
    expect(executed(revise)).toBe(
      "Revision started for “Add refresh-token expiry”. The old attempt is stopping and a new task is queued.",
    );
    expect(executed(hold)).toBe("Held the decision for “Add refresh-token expiry” until 21 November 2026.");
    expect(executed(remove)).toBe("Removed repository “alpha”. Its tasks stay in history.");
    expect(outcomeAnnouncement(failedWith(hold, "conflict"), null, NAMES)).toBe(
      "Failed: hold decision Add refresh-token expiry. The task has already finished, so there is nothing to hold. Nothing was changed.",
    );
  });

  it("phase4d_open_task_goes_to_the_new_task_for_a_revise_and_the_held_task_for_a_hold", () => {
    expect(openTaskId(executedOf(revise, { resultRef: "task-new" }))).toBe("task-new");
    expect(openTaskId(revise)).toBeNull();
    expect(openTaskId(hold)).toBe("task-0123");
    expect(openTaskId(remove)).toBeNull();
  });
});

describe("cards the orchestrator ran on its own (DPES-1108)", () => {
  const task = proposal({ kind: "task.propose", state: "executed", resultRef: "task-1", params: { title: "Fix it" } });

  it("authority_marks_an_executed_autonomous_card_as_done_on_its_own_without_decisions", () => {
    const view = viewOf({ ...task, autonomous: true }, null, LIVE);
    expect(view.pill).toEqual({ tone: "ok", text: "Done on its own" });
    expect(view.approve.enabled).toBe(false);
    expect(view.reject.enabled).toBe(false);
    expect(doneOnItsOwnText({ ...task, autonomous: true })).toBe("The orchestrator did this on its own. You did not need to approve it.");
  });

  it("authority_keeps_the_usual_copy_for_a_card_the_user_or_a_standing_approval_approved", () => {
    expect(viewOf(task, null, LIVE).pill.text).toBe("Queued");
    expect(doneOnItsOwnText(task)).toBeNull();
    const granted = { ...task, approvedBy: { kind: "grant" as const, grantId: "grant-1234567890ab" } };
    expect(approvedByText(granted)).toBe("Approved by a standing approval (grant-1234).");
    expect(doneOnItsOwnText(granted)).toBeNull();
  });

  it("authority_never_says_done_for_an_autonomous_card_that_failed_or_is_running", () => {
    expect(doneOnItsOwnText({ ...task, autonomous: true, state: "failed", errorCode: "conflict" })).toBeNull();
    expect(doneOnItsOwnText({ ...task, autonomous: true, state: "approved" })).toBeNull();
    expect(viewOf({ ...task, autonomous: true, state: "failed", errorCode: "conflict" }, null, LIVE).pill.text).toBe("Failed");
    expect(failureText({ ...task, autonomous: true, state: "failed", errorCode: "autonomy_off" })).toMatch(/^Acting on its own was turned off/);
  });

  it("authority_names_each_one_task_override_in_plain_words", () => {
    expect(overrideLines(task)).toEqual([]);
    expect(overrideLines({ ...task, overrides: [{ field: "delivery", projectDefault: "LocalReview", chosen: "ReportOnly" }] })).toEqual([
      "For this task only: delivery report only instead of the repository's local review.",
    ]);
  });
});

// DPES-1108 phase 7: the global orchestrator routes work to a workstream, and its coordinator reports back.
const route = proposal({
  id: "proposal-11",
  kind: "coordinator.route",
  params: { workstream_id: "ws-1", work: "Write the troubleshooting page.\nCover sign-in failures." },
  target: { workstreamId: "ws-1", workstreamTitle: "Alpha stream", workstreamActive: true },
});
const report = proposal({
  id: "proposal-12",
  kind: "coordinator.report",
  params: { verb: "answer", note: "The page is written.", request: "r-0123456789abcdef", key: "docs" },
  target: { requestWork: "Write the troubleshooting page.", requestAnswered: false },
});

describe("coordinator route and report card copy", () => {
  it("phase7_names_both_kinds_headings_button_phrases_and_done_labels", () => {
    expect(cardTitle("coordinator.route", route.params)).toBe("Proposed: Route work to a workstream");
    expect(cardTitle("coordinator.report", report.params)).toBe("Proposed: Report to the orchestrator");
    expect(actionPhrase(route, NAMES)).toBe("route work to a workstream Alpha stream");
    // With no display facts from the daemon, the title comes from the names; an id nobody names is shown as it is.
    expect(actionPhrase({ ...route, target: null }, NAMES)).toBe("route work to a workstream Alpha stream");
    expect(actionPhrase({ ...route, target: null }, new Map())).toBe("route work to a workstream ws-1");
    expect(actionPhrase(report, NAMES)).toBe("report to the orchestrator r-0123456789abcdef");
    const done = (p: ActionProposal) => viewOf({ ...p, state: "executed" }, null, LIVE).pill.text;
    expect([done(route), done(report)]).toEqual(["Routed", "Reported"]);
  });

  it("phase7_route_card_shows_the_workstream_whether_it_is_active_and_the_whole_work", () => {
    expect(fieldsOf(route, NAMES, null)).toEqual([
      { label: "Workstream", value: "Alpha stream (ws-1)" },
      { label: "Workstream state", value: "Active" },
      { label: "Work", value: ["Write the troubleshooting page.", "Cover sign-in failures."] },
    ]);
    const archived = { ...route, target: { workstreamId: "ws-1", workstreamTitle: "Alpha stream", workstreamActive: false } };
    expect(fieldsOf(archived, NAMES, null)[1]).toEqual({ label: "Workstream state", value: "Archived. This work cannot be routed here." });
    const gone = { ...route, target: null };
    expect(fieldsOf(gone, NAMES, null)).toEqual([
      { label: "Workstream", value: "ws-1" },
      { label: "Workstream state", value: "(not available)" },
      { label: "Work", value: ["Write the troubleshooting page.", "Cover sign-in failures."] },
    ]);
  });

  it("phase7_route_by_reference_names_a_new_workstream_and_never_shows_the_proposal_id", () => {
    const byRef = proposal({ id: "proposal-13", kind: "coordinator.route", params: { workstream_ref: "proposal-10", work: "Fix the build." } });
    expect(fieldsOf(byRef, NAMES, null)[0]).toEqual({ label: "Workstream", value: "New workstream from this reply" });
    expect(actionPhrase(byRef, NAMES)).toBe("route work to a workstream new workstream");
    expect(JSON.stringify([fieldsOf(byRef, NAMES, null), actionPhrase(byRef, NAMES)])).not.toContain("proposal-10");
  });

  it("phase7_route_by_reference_under_a_create_names_the_workstream_from_that_create", () => {
    const byRef = proposal({
      id: "proposal-13",
      kind: "coordinator.route",
      params: { workstream_ref: "proposal-1", work: "Fix the build." },
    });
    expect(fieldsOf(byRef, NAMES, create)).toEqual([
      { label: "Workstream", value: "The workstream from “Create workstream: Post-MVP work”" },
      { label: "Workstream state", value: "(not available)" },
      { label: "Work", value: ["Fix the build."] },
    ]);
  });

  it("phase7_route_done_text_says_the_workstream_reports_back_here", () => {
    expect(viewOf({ ...route, state: "executed" }, null, LIVE).message.text).toBe(
      "Routed to the “Alpha stream” workstream, which reports back in this conversation.",
    );
  });

  it("a_route_stored_before_workstream_routing_names_its_repository_as_removed", () => {
    const legacy = proposal({ id: "proposal-14", kind: "coordinator.route", params: { project: "p-3fa9c1d2", work: "Fix the build." } });
    expect(cardTitle("coordinator.route", legacy.params)).toBe("Proposed: Route work to a removed repository coordinator");
    expect(cardTitle("coordinator.route", legacy.params, true)).toBe("Proposed: Route work to a removed repository coordinator");
    expect(fieldsOf(legacy, NAMES, null)).toEqual([
      { label: "Repository", value: "p-3fa9c1d2" },
      { label: "Work", value: ["Fix the build."] },
    ]);
    expect(viewOf({ ...legacy, state: "executed" }, null, LIVE).message.text).toBe(
      "Routed to the “p-3fa9c1d2” repository coordinator, which has since been removed.",
    );
  });

  it("phase7_report_card_shows_the_verb_the_note_and_the_routed_request", () => {
    expect(fieldsOf(report, NAMES, null)).toEqual([
      { label: "Report", value: "Answer" },
      { label: "Note", value: ["The page is written."] },
      { label: "Routed request", value: "r-0123456789abcdef" },
      { label: "Request work", value: ["Write the troubleshooting page."] },
      { label: "Request answered", value: "No" },
      { label: "Key", value: "docs" },
    ]);
    const caveat = proposal({ kind: "coordinator.report", params: { verb: "caveat", note: "Screens may go stale." } });
    expect(fieldsOf(caveat, NAMES, null).map((row) => row.label)).toEqual(["Report", "Note"]);
    expect(actionPhrase(caveat, NAMES)).toBe("report to the orchestrator Screens may go stale.");
  });

  it("phase7_task_propose_card_names_the_routed_request_it_belongs_to", () => {
    const owned = proposal({
      kind: "task.propose",
      params: { project: "p-3fa9c1d2", objective: "Write it", agent: "codex", task_kind: "Implement", delivery: "LocalReview", request: "r-0123456789abcdef" },
    });
    expect(fieldsOf(owned, NAMES, null)).toContainEqual({ label: "Routed request", value: "r-0123456789abcdef" });
    const plain = { ...owned, params: { ...owned.params, request: undefined } };
    expect(fieldsOf(plain, NAMES, null).map((row) => row.label)).not.toContain("Routed request");
  });

  it("phase7_failures_say_nothing_was_routed_or_reported", () => {
    for (const code of ["conflict", "invalid", "not_found"]) {
      expect(failureText(failedWith(route, code))).toMatch(/Nothing was routed\./);
      expect(failureText(failedWith(report, code))).toMatch(/Nothing was reported\.$/);
    }
    expect(failureText(failedWith(route, "not_found"))).toBe("The workstream is gone or archived. Nothing was routed.");
    expect(failureText(failedWith(report, "conflict"))).toMatch(/already answered/);
    expect(viewOf(route, null, { ...LIVE, approver: false }).approve).toMatchObject({ enabled: false, reason: APPROVER_REQUIRED_NOTICE });
  });
});

describe("Ask about this drafts", () => {
  const question = (over: Partial<QuestionItem> = {}): QuestionItem => ({
    id: "question-1",
    taskId: null,
    taskTitle: "",
    scope: "conversation:global",
    turnId: null,
    question: "Which branch should the fix go on?",
    options: [],
    recommended: null,
    deferredUntil: null,
    state: "open",
    askedAt: at,
    ...over,
  });

  it("quotes a global proposal's card with its heading, subject and id", () => {
    expect(discussDraft(create, NAMES)).toBe('About your pending card "Create workstream: Post-MVP work" (proposal proposal-1): ');
  });

  it("quotes a route's card by the workstream it routes to", () => {
    const routed = proposal({
      id: "proposal-7",
      kind: "coordinator.route",
      params: { workstream_id: "ws-1", work: "Fix the login redirect" },
      target: { workstreamId: "ws-1", workstreamTitle: "Alpha stream", workstreamActive: true },
    });
    expect(discussDraft(routed, NAMES)).toBe('About your pending card "Route work to a workstream: Alpha stream" (proposal proposal-7): ');
  });

  it("names a workstream update by its workstream's title", () => {
    const update = proposal({ id: "proposal-8", kind: "workstream.update", params: { workstream_id: "ws-1" } });
    expect(discussDraft(update, NAMES)).toBe('About your pending card "Update workstream: Alpha stream" (proposal proposal-8): ');
  });

  it.each([
    ["task.archive", "Archive task"],
    ["task.discard", "Discard task"],
  ])("names a %s card by its task's title", (kind, heading) => {
    const card = proposal({ id: "proposal-9", kind, params: { task_id: "task-1" }, target: { taskTitle: "Correct the board", taskState: "Failed" } });
    expect(discussDraft(card, NAMES)).toBe(`About your pending card "${heading}: Correct the board" (proposal proposal-9): `);
  });

  it.each(["approved", "executed", "rejected", "failed", "superseded", "expired"])("says the card is %s", (state) => {
    expect(discussDraft(proposal({ state }), NAMES)).toBe(
      `About your ${state} card "Create workstream: Post-MVP work" (proposal proposal-1): `,
    );
  });

  it("drops the state word for a state this app version does not know", () => {
    expect(discussDraft(proposal({ state: "archived" }), NAMES)).toBe(
      'About your card "Create workstream: Post-MVP work" (proposal proposal-1): ',
    );
  });

  it("quotes only the heading when the card has no subject", () => {
    expect(discussDraft(proposal({ params: { title: "", summary: "" } }), NAMES)).toBe(
      'About your pending card "Create workstream" (proposal proposal-1): ',
    );
  });

  it("quotes a question with its id", () => {
    expect(questionDraft(question())).toBe('About your question "Which branch should the fix go on?" (question question-1): ');
  });

  it("keeps a question of exactly 120 characters whole", () => {
    const exact = "a".repeat(120);
    expect(questionDraft(question({ question: exact }))).toBe(`About your question "${exact}" (question question-1): `);
  });

  it("cuts a longer question to 119 characters and an ellipsis", () => {
    expect(questionDraft(question({ question: `${"a".repeat(119)} ${"b".repeat(10)}` }))).toBe(
      `About your question "${"a".repeat(119)}…" (question question-1): `,
    );
  });

  it("cuts a question by code point so an emoji is never split", () => {
    expect(questionDraft(question({ question: "😀".repeat(121) }))).toBe(
      `About your question "${"😀".repeat(119)}…" (question question-1): `,
    );
  });

  it("puts a question with line breaks on one line", () => {
    expect(questionDraft(question({ question: "Which branch?\n\n  Main or dev?" }))).toBe(
      'About your question "Which branch? Main or dev?" (question question-1): ',
    );
  });
});

describe("briefOf", () => {
  const explained = proposal({
    kind: "task.revise",
    params: { task_id: "task-0123", added_intent: "Keep the public API." },
    target: { taskTitle: "Add refresh-token expiry", taskState: "Running" },
    why: "The refresh token can expire mid-request, so sign-in fails.",
  });

  it("leads a revise card with the orchestrator's reason and what approving does", () => {
    expect(briefOf(explained)).toEqual({
      why: "The refresh token can expire mid-request, so sign-in fails.",
      approve: "The current attempt stops. Its work is kept. A new task starts with the old objective plus this instruction.",
    });
  });

  it("says the orchestrator gave no reason while the card waits, and nothing once it is settled", () => {
    expect(briefOf(proposal({ kind: "task.revise" })).why).toBe("The orchestrator gave no reason.");
    expect(briefOf(proposal({ kind: "task.revise", state: "executed" })).why).toBeNull();
  });

  it("gives a task proposal no approve sentence", () => {
    const propose = proposal({ kind: "task.propose", params: { project: "p-3fa9c1d2", objective: "Add unit tests." } });
    expect(briefOf(propose).approve).toBeNull();
  });
});

describe("repository card copy", () => {
  const addRepository = proposal({
    id: "proposal-20",
    kind: "workstream.add_repository",
    params: { workstream_id: "ws-1", project: "p-3fa9c1d2", expected_revision: 3 },
    target: { projectName: "alpha" },
  });
  const removeRepository = { ...addRepository, id: "proposal-21", kind: "workstream.remove_repository" };

  it("names the add and remove repository cards and their done labels", () => {
    expect(cardTitle("workstream.add_repository", {})).toBe("Proposed: Add repository to workstream");
    expect(cardTitle("workstream.remove_repository", {})).toBe("Proposed: Remove repository from workstream");
    expect(actionPhrase(addRepository, NAMES)).toBe("add repository to workstream alpha");
    expect(actionPhrase({ ...addRepository, target: null }, NAMES)).toBe("add repository to workstream p-3fa9c1d2");
    const done = (p: ActionProposal) => viewOf({ ...p, state: "executed" }, null, LIVE).pill.text;
    expect([done(addRepository), done(removeRepository)]).toEqual(["Added", "Removed"]);
  });

  it("shows the workstream, the repository by folder name and code, and the revision it is based on", () => {
    expect(fieldsOf(addRepository, NAMES, null)).toEqual([
      { label: "Workstream", value: "Alpha stream" },
      { label: "Repository", value: "alpha (p-3fa9c1d2)" },
      { label: "Based on revision", value: "3" },
    ]);
    expect(fieldsOf({ ...removeRepository, target: null }, NAMES, null)[1]).toEqual({ label: "Repository", value: "p-3fa9c1d2" });
  });

  it("lists the repositories a new workstream declares by code, and leaves the row out when there are none", () => {
    const withRepositories = proposal({ params: { title: "Post-MVP work", summary: "", repositories: ["p-3fa9c1d2", "p-0a1b2c3d"] } });
    expect(fieldsOf(withRepositories, NAMES, null)).toContainEqual({ label: "Repositories", value: "p-3fa9c1d2, p-0a1b2c3d" });
    expect(fieldsOf(create, NAMES, null).map((row) => row.label)).not.toContain("Repositories");
  });

  it("names each repository a new workstream declares by folder and code, and shows a code it cannot name bare", () => {
    const named = proposal({
      params: { title: "Post-MVP work", summary: "", repositories: ["p-3fa9c1d2", "p-0a1b2c3d", "p-9f8e7d6c"] },
      target: { repositoryNames: ["alpha", "p-0a1b2c3d"] },
    });
    expect(fieldsOf(named, NAMES, null)).toContainEqual({ label: "Repositories", value: "alpha (p-3fa9c1d2), p-0a1b2c3d, p-9f8e7d6c" });
  });

  it("says a refused repository change changed nothing", () => {
    expect(failureText(failedWith(addRepository, "conflict"))).toBe(
      "The workstream changed or is archived, or it already declares this repository. Nothing was changed.",
    );
    expect(failureText(failedWith(removeRepository, "not_found"))).toBe("The workstream is gone. Nothing was changed.");
  });
});

describe("knowledge cards", () => {
  const save = (document: string, over: Partial<ActionProposal> = {}) =>
    proposal({
      kind: "knowledge.set",
      params: {
        kind: "knowledge.set",
        workstream_id: "ws-1",
        document,
        key: "rate-limits",
        title: "Rate limits",
        summary: "Requests are capped per minute",
        body: "The API allows 100 requests a minute.",
      },
      ...over,
    });
  const remove = (over: Partial<ActionProposal> = {}) =>
    proposal({ kind: "knowledge.remove", params: { kind: "knowledge.remove", workstream_id: "ws-1", key: "rate-limits" }, ...over });

  it("names the document in the heading and the key in the subject", () => {
    expect(cardTitle("knowledge.set", save("reference").params)).toBe("Proposed: Save a reference document");
    expect(cardTitle("knowledge.set", save("instructions").params)).toBe("Proposed: Save standing instructions");
    expect(cardTitle("knowledge.remove", remove().params)).toBe("Proposed: Remove a workstream document");
    expect(actionPhrase(save("reference"), NAMES)).toBe("save a reference document rate-limits");
  });

  it("shows the workstream, the kind of document, and its text", () => {
    expect(fieldsOf(save("reference"), NAMES, null)).toEqual([
      { label: "Workstream", value: "Alpha stream" },
      { label: "Saves as", value: "Reference document" },
      { label: "Key", value: "rate-limits" },
      { label: "Title", value: "Rate limits" },
      { label: "Summary", value: "Requests are capped per minute" },
      { label: "Body", value: "The API allows 100 requests a minute.", preformatted: true },
    ]);
    expect(fieldsOf(remove(), NAMES, null)).toEqual([
      { label: "Workstream", value: "Alpha stream" },
      { label: "Key", value: "rate-limits" },
    ]);
  });

  it("shows a knowledge body as written, so bodies that differ only in blank lines or indentation stay different", () => {
    const params = save("reference").params;
    expect(fieldsOf(save("reference", { params: { ...params, body: "Plan:\n\n  run tests\n  - then review" } }), NAMES, null).at(-1)).toEqual({
      label: "Body",
      value: "Plan:\n\n  run tests\n  - then review",
      preformatted: true,
    });
    expect(fieldsOf(save("reference", { params: { ...params, body: "Plan:\nrun tests\n- then review" } }), NAMES, null).at(-1)).toEqual({
      label: "Body",
      value: "Plan:\nrun tests\n- then review",
      preformatted: true,
    });
  });

  it("says what approving does for standing instructions, a reference document and a removal", () => {
    expect(briefOf(save("instructions")).approve).toBe(
      "These standing instructions replace the current ones for this workstream. The old text goes under Removed documents.",
    );
    expect(briefOf(save("reference")).approve).toBe(
      "The document is saved to this workstream. Its old text, if it had any, goes under Removed documents.",
    );
    expect(briefOf(remove()).approve).toBe("The document is archived and leaves this workstream. Restore brings it back from Removed documents.");
  });

  it("reads a refused save or removal in plain words by its code, and a denial it does not know generically", () => {
    expect(failureText(save("reference", { state: "failed", errorCode: "looks_sensitive" }))).toBe(
      "The text looks like a password, a token or another secret, so it was not saved. Remove the secret and try again. Nothing was saved.",
    );
    expect(failureText(remove({ state: "failed", errorCode: "workstream_archived" }))).toBe(
      "This workstream is archived, so its knowledge cannot change. Nothing was changed.",
    );
    expect(failureText(save("reference", { state: "failed", errorCode: "action_denied", denial: "something_new" }))).toBe(
      "The app refused this change. Nothing was changed.",
    );
  });

  it("opens the workstream the document belongs to once the change has run", () => {
    expect(openWorkstreamId(save("reference"), null, null)).toBe("ws-1");
    expect(openWorkstreamId(remove(), null, null)).toBe("ws-1");
  });
});

describe("Details at a glance", () => {
  it("cuts a long value to one line and leaves a short one whole", () => {
    expect(glimpseOf(["Add tests.", "Run them."])).toBeNull();
    const glimpse = glimpseOf("Step one.\n" + "x".repeat(500));
    expect(glimpse).toHaveLength(200);
    expect(glimpse?.startsWith("Step one. xxx")).toBe(true);
    expect(glimpse?.endsWith("…")).toBe(true);
  });

  it("cuts a short value that spans many lines, so a body keeping its whitespace cannot grow tall", () => {
    expect(glimpseOf("one\ntwo\nthree\nfour\nfive")).toBe("one two three four five");
    expect(glimpseOf("a" + "\n".repeat(3) + "b")).toBeNull();
    expect(glimpseOf("a" + " ".repeat(300) + "b")).toBe("a b");
  });

  it("moves fixed policy, defaults and ids behind the fields that decide an approval", () => {
    const removed = proposal({ kind: "project.remove", params: { project: "p-3fa9c1d2" } });
    const folder = projectFolderField(removed, projectFoldersOf([{ id: "/work/alpha", code: "p-3fa9c1d2" }]))!;
    const { main, routine } = splitRoutine([
      { label: "Project", value: "alpha" },
      { label: "Agent", value: "default" },
      { label: "Delivery", value: "PullRequest" },
      { label: "Autonomy", value: "Approval required, fixed by the app" },
      folder,
    ]);
    expect(main.map((f) => f.label)).toEqual(["Project", "Delivery"]);
    expect(routine.map((f) => f.label)).toEqual(["Agent", "Autonomy", "Repository folder"]);
  });
});

describe("repository knowledge cards", () => {
  const repoSave = (over: Partial<ActionProposal> = {}) =>
    proposal({
      kind: "knowledge.set",
      params: {
        kind: "knowledge.set",
        project: "/work/api",
        document: "reference",
        key: "build-steps",
        title: "Build steps",
        summary: "How to build",
        body: "Run make.",
      },
      ...over,
    });
  const repoRemove = (over: Partial<ActionProposal> = {}) =>
    proposal({ kind: "knowledge.remove", params: { kind: "knowledge.remove", project: "/work/api", key: "build-steps" }, ...over });

  it("names a repository document by its repository in the heading, the subject and the fields", () => {
    expect(cardTitle("knowledge.set", repoSave().params)).toBe("Proposed: Save a repository reference document");
    expect(cardTitle("knowledge.remove", repoRemove().params)).toBe("Proposed: Remove a repository document");
    expect(actionPhrase(repoSave(), NAMES)).toBe("save a repository reference document build-steps");
    expect(fieldsOf(repoSave(), NAMES, null)).toEqual([
      { label: "Repository", value: "/work/api" },
      { label: "Saves as", value: "Reference document" },
      { label: "Key", value: "build-steps" },
      { label: "Title", value: "Build steps" },
      { label: "Summary", value: "How to build" },
      { label: "Body", value: "Run make.", preformatted: true },
    ]);
    expect(fieldsOf(repoRemove(), NAMES, null)).toEqual([
      { label: "Repository", value: "/work/api" },
      { label: "Key", value: "build-steps" },
    ]);
  });

  it("says what approving a repository document does, in repository words", () => {
    expect(briefOf(repoSave()).approve).toBe("The document is saved to this repository. Its old text, if it had any, goes under Removed documents.");
    expect(briefOf(repoRemove()).approve).toBe("The document is archived and leaves this repository. Restore brings it back from Removed documents.");
  });

  it("reads a repository refusal in repository words, and an undeclared repository in workstream words", () => {
    expect(failureText(repoSave({ state: "failed", errorCode: "instructions_not_allowed" }))).toBe(
      "Repositories hold reference documents only. Put instructions in the repository's AGENTS.md or CLAUDE.md.",
    );
    expect(failureText(repoRemove({ state: "failed", errorCode: "repository_archived" }))).toBe(
      "This repository is archived. Register it again before changing its knowledge.",
    );
    expect(failureText(repoSave({ state: "failed", errorCode: "repository_not_declared" }))).toBe(
      "This workstream does not declare that repository. Declare it on the workstream first.",
    );
  });
});

describe("undeclared repository", () => {
  const UNDECLARED = { workstreamId: "ws-1", workstreamTitle: "Alpha stream", workstreamRevision: 2, projectCode: "p-3fa9c1d2", projectName: "alpha" };
  const REASON = "This workstream does not declare alpha. Approve to run it once, or declare the repository first.";
  const waiting = (kind: string, params: Record<string, unknown>) =>
    proposal({ kind, params, cardReasonCode: "undeclared_repository", undeclaredRepository: UNDECLARED });

  it("says the workstream does not declare the repository, and still lets the user approve the card once", () => {
    const cases: Array<[string, Record<string, unknown>]> = [
      ["task.propose", { project: "p-3fa9c1d2", objective: "Fix the parser." }],
      ["task.retry", { task_id: "task-1" }],
      ["workstream.link_task", { workstream_id: "ws-1", task_id: "task-1" }],
    ];
    for (const [kind, params] of cases) {
      const view = viewOf(waiting(kind, params), null, LIVE);
      expect(view.state).toBe("pending");
      expect(view.message).toEqual({ tone: "warn", text: REASON });
      expect(view.approve.enabled).toBe(true);
    }
  });

  it("keeps a card that names no undeclared repository resting, with Approve on", () => {
    const view = viewOf(proposal({ kind: "task.retry", params: { task_id: "task-1" } }), null, LIVE);
    expect(view.message.tone).toBe("info");
    expect(view.approve.enabled).toBe(true);
  });

  it("shows the repository and the workstream first on a retry that names neither", () => {
    expect(fieldsOf(waiting("task.retry", { task_id: "task-1" }), NAMES, null).slice(0, 2)).toEqual([
      { label: "Repository", value: "alpha" },
      { label: "Workstream", value: "Alpha stream" },
    ]);
  });

  it("uses the undeclared workstream title on task.propose when the caller has no workstream name map", () => {
    const fields = fieldsOf(
      waiting("task.propose", { project: "p-3fa9c1d2", workstream_id: "ws-1", objective: "Fix the parser." }),
      new Map(),
      null,
    );
    expect(fields.find((f) => f.label === "Workstream")).toEqual({ label: "Workstream", value: "Alpha stream" });
  });
});

describe("sub-workstream cards", () => {
  const CHILD_NAMES = new Map([
    ["ws-1", "Alpha stream"],
    ["ws-child", "Export fixes"],
    ["obj-1", "Plan the export fixes"],
    ["obj-2", "Verify the nightly run"],
  ]);

  it("a create with a parent is headed as a sub-workstream and names its parent in the main details", () => {
    const split = proposal({ params: { title: "Export fixes", summary: "", parent_workstream_id: "ws-1" } });
    expect(cardTitle(split.kind, split.params)).toBe("Proposed: Create sub-workstream");
    expect(actionPhrase(split, CHILD_NAMES)).toBe("create sub-workstream Export fixes");
    const { main, routine } = splitRoutine(fieldsOf(split, CHILD_NAMES, null));
    expect(main).toContainEqual({ label: "Parent workstream", value: "Alpha stream" });
    expect(routine.map((entry) => entry.label)).not.toContain("Parent workstream");
    // A create without a parent keeps the plain heading.
    expect(cardTitle(create.kind, create.params)).toBe("Proposed: Create workstream");
  });

  it("a create whose parent's title is not loaded says so instead of printing the id", () => {
    const split = proposal({ params: { title: "Export fixes", summary: "", parent_workstream_id: "ws-unlisted" } });
    const fields = fieldsOf(split, CHILD_NAMES, null);
    expect(fields).toContainEqual({ label: "Parent workstream", value: "(name not available)" });
    expect(JSON.stringify(fields)).not.toContain("ws-unlisted");
  });

  it("a route from a workstream conversation goes to a sub-workstream; from Global it goes to a workstream", () => {
    const toChild = proposal({
      kind: "coordinator.route",
      params: { workstream_id: "ws-child", work: "Fix the nightly export." },
      target: { workstreamId: "ws-child", workstreamTitle: "Export fixes", workstreamActive: true },
    });
    expect(cardTitle(toChild.kind, toChild.params, true)).toBe("Proposed: Route work to a sub-workstream");
    expect(cardTitle(toChild.kind, toChild.params, false)).toBe("Proposed: Route work to a workstream");
    expect(actionPhrase(toChild, CHILD_NAMES, true)).toBe("route work to a sub-workstream Export fixes");
    // The title comes from the names when the daemon sent no display facts.
    expect(actionPhrase({ ...toChild, target: null }, CHILD_NAMES, true)).toBe("route work to a sub-workstream Export fixes");
  });

  it("a transfer shows the destination, the count and titles of the objectives, and the count of unstarted tasks", () => {
    const transfer = proposal({
      kind: "workstream.transfer_work",
      params: { target_workstream_id: "ws-child", objective_ids: ["obj-1", "obj-2"], task_ids: ["t-1", "t-2", "t-3"] },
    });
    expect(cardTitle(transfer.kind, transfer.params)).toBe("Proposed: Move work to a sub-workstream");
    expect(actionPhrase(transfer, CHILD_NAMES)).toBe("move work to a sub-workstream Export fixes");
    const fields = fieldsOf(transfer, CHILD_NAMES, null);
    expect(fields).toEqual([
      { label: "Destination", value: "Export fixes" },
      { label: "Objectives (2)", value: ["Plan the export fixes", "Verify the nightly run"] },
      { label: "Unstarted tasks", value: "3 named, and any not yet started under the objectives above (count not available)" },
    ]);
    expect(JSON.stringify(fields)).not.toMatch(/ws-child|obj-1|obj-2|t-1/);
    expect(openWorkstreamId({ ...transfer, state: "executed" }, null, "ws-1")).toBe("ws-child");
  });

  it("a transfer to a sub-workstream made earlier in the reply names that create, and an unknown objective reads as a gap", () => {
    const made = proposal({ id: "proposal-20", params: { title: "Export fixes", summary: "", parent_workstream_id: "ws-1" } });
    const transfer = proposal({
      id: "proposal-21",
      kind: "workstream.transfer_work",
      params: { target_workstream_ref: "proposal-20", objective_ids: ["obj-unlisted"] },
      dependsOn: "proposal-20",
    });
    const fields = fieldsOf(transfer, CHILD_NAMES, made);
    expect(fields[0]).toEqual({ label: "Destination", value: "The sub-workstream from “Create sub-workstream: Export fixes”" });
    expect(fields[1]).toEqual({ label: "Objectives (1)", value: ["(title not available)"] });
    expect(fields[2]).toEqual({ label: "Unstarted tasks", value: "0 named, and any not yet started under the objectives above (count not available)" });
    expect(JSON.stringify(fields)).not.toContain("proposal-20");
  });

  it("a transfer of tasks alone shows their exact count, because nothing else moves with them", () => {
    const transfer = proposal({
      kind: "workstream.transfer_work",
      params: { target_workstream_id: "ws-child", task_ids: ["t-1", "t-2"] },
    });
    expect(fieldsOf(transfer, CHILD_NAMES, null)).toEqual([
      { label: "Destination", value: "Export fixes" },
      { label: "Objectives (0)", value: "(none)" },
      { label: "Unstarted tasks", value: "2" },
    ]);
  });
});

describe("task control and plan edit card copy", () => {
  const TARGET = { taskTitle: "Add refresh-token expiry", taskState: "Queued" };
  const cancelOpenCard = proposal({
    id: "proposal-30",
    kind: "task.cancel_open",
    params: { project: "p-3fa9c1d2", workstream_id: "ws-1", states: ["queued", "running"] },
    target: { projectName: "alpha" },
  });
  const interruptCard = proposal({
    id: "proposal-31",
    kind: "task.interrupt",
    params: { task_id: "task-0123" },
    target: RUNNING_TASK,
  });
  const steerCard = proposal({
    id: "proposal-32",
    kind: "task.steer",
    params: { task_id: "task-0123", text: "Use the v2 endpoint.\nKeep the cache." },
    target: RUNNING_TASK,
  });
  const recoverCard = proposal({
    id: "proposal-33",
    kind: "task.recover",
    params: { task_id: "task-0123", text: "Resume from the failing test." },
    target: { taskTitle: "Add refresh-token expiry", taskState: "Waiting" },
  });
  const splitCard = proposal({
    id: "proposal-34",
    kind: "workstream.split_task",
    params: { workstream_id: "ws-1", task_id: "task-0123", objectives: ["Add the expiry check.", "Add the refresh test."] },
    target: TARGET,
  });
  const combineCard = proposal({
    id: "proposal-35",
    kind: "workstream.combine_tasks",
    params: { workstream_id: "ws-1", task_ids: ["task-0123", "task-0124"], objective: "Cover the refresh flow end to end." },
  });
  const removeCard = proposal({
    id: "proposal-36",
    kind: "workstream.remove_task",
    params: { workstream_id: "ws-1", task_id: "task-0123" },
    target: TARGET,
  });
  const reassignCard = proposal({
    id: "proposal-37",
    kind: "workstream.reassign_task",
    params: { workstream_id: "ws-1", task_id: "task-0123", agent: "claude-code", model: "opus", effort: "high" },
    target: TARGET,
  });
  const policyCard = proposal({
    id: "proposal-38",
    kind: "workstream.set_task_policy",
    params: { workstream_id: "ws-1", task_id: "task-0123", permission: "full", delivery: "PullRequest", max_retries: 2 },
    target: TARGET,
  });
  const NEW_CARDS = [cancelOpenCard, interruptCard, steerCard, recoverCard, splitCard, combineCard, removeCard, reassignCard, policyCard];

  it("names each new kind's heading, button phrase and done label", () => {
    expect(NEW_CARDS.map((p) => cardTitle(p.kind, p.params))).toEqual([
      "Proposed: Cancel open tasks",
      "Proposed: Interrupt task",
      "Proposed: Steer running worker",
      "Proposed: Recover worker",
      "Proposed: Split planned task",
      "Proposed: Combine planned tasks",
      "Proposed: Remove task from workstream",
      "Proposed: Reassign planned task",
      "Proposed: Change task policy",
    ]);
    expect(actionPhrase(cancelOpenCard, NAMES)).toBe("cancel open tasks alpha in Alpha stream");
    expect(actionPhrase(splitCard, NAMES)).toBe("split planned task Add refresh-token expiry");
    expect(NEW_CARDS.map((p) => viewOf({ ...p, state: "executed" }, null, LIVE).pill.text)).toEqual([
      "Cancellations requested",
      "Interrupt requested",
      "Sent",
      "Recovery started",
      "Split",
      "Combined",
      "Removed",
      "Reassigned",
      "Updated",
    ]);
  });

  it("shows each new kind's fields in words", () => {
    expect(fieldsOf(cancelOpenCard, NAMES, null)).toEqual([
      { label: "Repository", value: "alpha (p-3fa9c1d2)" },
      { label: "Workstream", value: "Alpha stream" },
      { label: "Task states", value: ["Queued", "Running"] },
    ]);
    expect(fieldsOf({ ...cancelOpenCard, params: {} }, NAMES, null)).toEqual([
      { label: "Repository", value: "All repositories" },
      { label: "Task states", value: "All open states" },
    ]);
    expect(fieldsOf(interruptCard, NAMES, null)).toEqual([
      { label: "Task title", value: "Add refresh-token expiry" },
      { label: "Task state now", value: "Running" },
      { label: "Task id", value: "task-0123" },
    ]);
    expect(fieldsOf(steerCard, NAMES, null)).toEqual([
      { label: "Task title", value: "Add refresh-token expiry" },
      { label: "Task state now", value: "Running" },
      { label: "Message", value: ["Use the v2 endpoint.", "Keep the cache."] },
      { label: "Task id", value: "task-0123" },
    ]);
    expect(fieldsOf(recoverCard, NAMES, null)).toEqual([
      { label: "Task title", value: "Add refresh-token expiry" },
      { label: "Task state now", value: "Waiting" },
      { label: "Message", value: ["Resume from the failing test."] },
      { label: "Task id", value: "task-0123" },
    ]);
    expect(fieldsOf(splitCard, NAMES, null)).toEqual([
      { label: "Workstream", value: "Alpha stream" },
      { label: "Task title", value: "Add refresh-token expiry" },
      { label: "Task state now", value: "Queued" },
      { label: "Task id", value: "task-0123" },
      { label: "New tasks (2)", value: ["Add the expiry check.", "Add the refresh test."] },
    ]);
    expect(fieldsOf(combineCard, NAMES, null)).toEqual([
      { label: "Workstream", value: "Alpha stream" },
      { label: "Tasks to combine (2)", value: ["task-0123", "task-0124"] },
      { label: "New task", value: ["Cover the refresh flow end to end."] },
    ]);
    expect(fieldsOf(removeCard, NAMES, null)).toEqual([
      { label: "Workstream", value: "Alpha stream" },
      { label: "Task title", value: "Add refresh-token expiry" },
      { label: "Task state now", value: "Queued" },
      { label: "Task id", value: "task-0123" },
    ]);
    expect(fieldsOf(reassignCard, NAMES, null)).toEqual([
      { label: "Workstream", value: "Alpha stream" },
      { label: "Task title", value: "Add refresh-token expiry" },
      { label: "Task state now", value: "Queued" },
      { label: "Task id", value: "task-0123" },
      { label: "New agent", value: "claude-code" },
      { label: "Model", value: "opus" },
      { label: "Effort", value: "high" },
    ]);
    expect(fieldsOf(policyCard, NAMES, null)).toEqual([
      { label: "Workstream", value: "Alpha stream" },
      { label: "Task title", value: "Add refresh-token expiry" },
      { label: "Task state now", value: "Queued" },
      { label: "Task id", value: "task-0123" },
      { label: "Permission", value: "full" },
      { label: "Delivery", value: "pull request" },
      { label: "Max retries", value: "2" },
    ]);
  });

  it("explains a refused control or plan edit in task words, and says what was kept or not sent", () => {
    expect(failureText(failedWith(steerCard, "conflict"))).toBe(
      "The worker is not running, so there is no turn to steer. Nothing was sent.",
    );
    expect(failureText(failedWith(interruptCard, "conflict"))).toBe(
      "The worker is not running, so there is no turn to stop. Nothing was changed.",
    );
    expect(failureText(failedWith(removeCard, "conflict"))).toBe(
      "The task cannot be removed now, for example it is running or other unfinished work depends on it. Nothing was changed.",
    );
    expect(failureText(failedWith(splitCard, "conflict"))).toBe(
      "The task, workstream or link is not in a state that allows this (for example the task is already running or finished). Nothing was changed.",
    );
  });

  it("opens the task or workstream a change named, once it has executed", () => {
    expect(openTaskId(interruptCard)).toBe("task-0123");
    expect(openTaskId(steerCard)).toBe("task-0123");
    expect(openTaskId(recoverCard)).toBe("task-0123");
    expect(openTaskId(splitCard)).toBeNull();
    expect(openWorkstreamId(cancelOpenCard, null, null)).toBe("ws-1");
    expect(openWorkstreamId({ ...cancelOpenCard, params: {} }, null, null)).toBeNull();
    expect(openWorkstreamId(policyCard, null, null)).toBe("ws-1");
  });

  it("says what each change did and what approving it does", () => {
    const executed = (p: ActionProposal) => viewOf({ ...p, state: "executed" }, null, LIVE).message.text;
    expect(executed(steerCard)).toBe("Stopped the current turn of “Add refresh-token expiry”. The message is queued for the turn that resumes next.");
    expect(executed(splitCard)).toBe("Split “Add refresh-token expiry” into 2 new tasks.");
    expect(executed({ ...cancelOpenCard, resultRef: "cancelled=2" })).toBe(
      "Cancellation requested for 2 open tasks in “alpha in Alpha stream”. Each task stops when its agent confirms.",
    );
    expect(briefOf(interruptCard).approve).toBe("The worker stops its current turn and the task waits. Its session is kept.");
    expect(briefOf(removeCard).approve).toBe(
      "A task that has not finished is cancelled, then taken out of the workstream. A finished task is only taken out. A running task is not removed.",
    );
  });
});

describe("bulk cancel scope, outcome and steer copy", () => {
  const bulkCancel = (over: Partial<ActionProposal>): ActionProposal =>
    proposal({ id: "proposal-40", kind: "task.cancel_open", params: { states: ["queued"] }, ...over });
  // A workstream conversation omits the workstream: the daemon scopes the cancel to it and the card reads it from the target.
  const scoped = bulkCancel({ target: { workstreamId: "ws-1", workstreamTitle: "Alpha stream" } });
  const outcome = (resultRef: string | null) => viewOf({ ...scoped, state: "executed", resultRef }, null, LIVE);

  it("names the workstream the card scopes to, and shows all repositories only when neither is named", () => {
    expect(fieldsOf(scoped, NAMES, null)).toEqual([
      { label: "Workstream", value: "Alpha stream" },
      { label: "Task states", value: ["Queued"] },
    ]);
    expect(fieldsOf(scoped, new Map(), null)[0]).toEqual({ label: "Workstream", value: "Alpha stream" });
    expect(fieldsOf(bulkCancel({ target: null }), NAMES, null)).toEqual([
      { label: "Repository", value: "All repositories" },
      { label: "Task states", value: ["Queued"] },
    ]);
  });

  it("names the repository by its folder and code, and only when the params name it", () => {
    const inRepo = (over: Partial<ActionProposal>) => bulkCancel({ params: { project: "p-3fa9c1d2", states: ["queued"] }, ...over });
    expect(fieldsOf(inRepo({ target: { projectName: "alpha" } }), NAMES, null)[0]).toEqual({
      label: "Repository",
      value: "alpha (p-3fa9c1d2)",
    });
    expect(fieldsOf(inRepo({ target: null }), NAMES, null)[0]).toEqual({ label: "Repository", value: "p-3fa9c1d2" });
    // A folder name with no project in the params does not limit the cancel, so the card must not name one.
    expect(fieldsOf(bulkCancel({ target: { projectName: "alpha" } }), NAMES, null)[0]).toEqual({
      label: "Repository",
      value: "All repositories",
    });
  });

  it("uses the card's workstream in its subject, approve copy, outcome and navigation", () => {
    expect(actionPhrase(scoped, NAMES)).toBe("cancel open tasks Alpha stream");
    expect(briefOf(scoped).approve).toBe("Each open task in “Alpha stream” is asked to stop. It stops when its agent confirms.");
    expect(outcome("cancelled=2").message.text).toBe(
      "Cancellation requested for 2 open tasks in “Alpha stream”. Each task stops when its agent confirms.",
    );
    expect(openWorkstreamId(scoped, null, null)).toBe("ws-1");
    // Neither the params nor the card name a workstream, so the conversation's own workstream is where the outcome opens.
    expect(openWorkstreamId(bulkCancel({}), null, "ws-2")).toBe("ws-2");
    expect(openWorkstreamId(bulkCancel({}), null, null)).toBeNull();
  });

  it("says what a bulk cancel stopped, from the counts its result reports", () => {
    expect(outcome("cancelled=2").pill).toEqual({ tone: "ok", text: "Cancellations requested" });
    expect(outcome("cancelled=2").message).toEqual({
      tone: "ok",
      text: "Cancellation requested for 2 open tasks in “Alpha stream”. Each task stops when its agent confirms.",
    });
    expect(outcome("cancelled=1,skipped=2").message).toEqual({
      tone: "warn",
      text: "Cancellation requested for 1 open task in “Alpha stream”; 2 skipped. Each task stops when its agent confirms.",
    });
    expect(outcome("cancelled=0,skipped=5").pill).toEqual({ tone: "neutral", text: "Nothing cancelled" });
    expect(outcome("cancelled=0,skipped=5").message).toEqual({
      tone: "warn",
      text: "No open tasks cancelled in “Alpha stream” (5 skipped).",
    });
    expect(outcome("cancelled=0").message).toEqual({ tone: "ok", text: "No open tasks matched in “Alpha stream”." });
    // A result this app does not read cannot say how many were cancelled, so the line claims no count.
    expect(outcome("queued=3").pill).toEqual({ tone: "ok", text: "Cancellations requested" });
    expect(outcome("queued=3").message.text).toBe("Cancellation requested for matching open tasks in “Alpha stream”.");
    expect(outcome(null).message.text).toBe("Cancellation requested for matching open tasks in “Alpha stream”.");
  });

  it("says what approving a steer or a bulk cancel does, without promising live delivery", () => {
    const steer = proposal({
      id: "proposal-41",
      kind: "task.steer",
      params: { task_id: "task-0123", text: "Use the v2 endpoint." },
      target: { taskTitle: "Add refresh-token expiry", taskState: "Running" },
    });
    expect(briefOf(steer).approve).toBe(
      "The worker stops its current turn and queues this message for the turn that resumes next. While the work is paused, that resume stays blocked.",
    );
    expect(briefOf(bulkCancel({ params: {} })).approve).toBe("Each open task in this scope is asked to stop. It stops when its agent confirms.");
  });
});

describe("project.register receipt (P02 pair 3)", () => {
  const added = (over: Partial<ActionProposal> = {}) =>
    proposal({ kind: "project.register", params: { path: "/Users/me/code/range-counter/" }, state: "executed", resultRef: "p-1a2b3c4d", ...over });
  const listed = { ...LIVE, projectFolders: projectFoldersOf([{ id: "/work/range-counter", code: "p-1a2b3c4d" }]) };

  it("names the actual listed folder even when the approved path or optional display name differs", () => {
    for (const card of [
      added(),
      added({ params: { path: "C:\\work\\range-counter\\" } }),
      added({ params: {}, target: { projectName: "  ", registered: true } }),
      added({ params: { path: "/slot/other" }, target: { projectName: "other", registered: true } }),
    ]) {
      const view = viewOf(card, null, listed);
      expect(view.pill.text).toBe("Added");
      expect(view.message.text).toBe("Added the repository “range-counter”.");
    }
    expect(actionPhrase(added({ params: { path: "C:\\work\\range-counter\\" } }), NAMES)).toContain("range-counter");
  });

  it("does not announce success for a receipt without evidence or a missing, ambiguous or hidden repository", () => {
    const row = { id: "/work/range-counter", code: "p-1a2b3c4d" };
    const card = added({ target: { projectName: "range-counter", registered: true } });
    for (const rows of [
      [], [{ ...row, id: " " }], [{ ...row, archived: true as const }], [{ ...row, id: "/work/.treehouse/slot" }],
      [{ ...row, id: "not-a-path" }], [{ ...row, id: "https://example.invalid/range-counter" }],
      [row, { ...row, id: "/work/other" }],
    ]) {
      const ctx = { ...LIVE, projectFolders: projectFoldersOf(rows) };
      const view = viewOf(card, null, ctx);
      expect(view.pill.text).not.toBe("Added");
      expect(view.message.text).toContain("Repositories");
      expect(view.message.tone).not.toBe("ok");
    }
    expect(viewOf(added({ resultRef: null }), null, listed).pill.text).not.toBe("Added");
    for (const code of [" ", "project", "p-gggggggg", "p-1234"]) {
      const ctx = { ...LIVE, projectFolders: projectFoldersOf([{ ...row, code }]) };
      expect(viewOf(added({ resultRef: code }), null, ctx).pill.text).not.toBe("Added");
    }
    expect(outcomeAnnouncement(added({ params: {} }), null, NAMES)).not.toMatch(/Added|“”/);
  });

  it("does not keep the old success after removal, even though the proposal timestamp stays the same", () => {
    const removed = added({ target: { projectName: "range-counter", registered: false } });
    const receipt = added({ target: { projectName: "range-counter", registered: true } });
    const view = viewOf(newerRecord(removed, receipt), null, { ...LIVE, projectFolders: new Map() });
    expect(view.pill.text).not.toBe("Added");
    expect(view.message.text).toContain("not in Repositories");
    expect(outcomeAnnouncement(removed, null, NAMES)).not.toContain("Added");
  });

  it("lets a live project-list match override stale registered:false card metadata", () => {
    const stale = added({ target: { projectName: "range-counter", registered: false } });
    const view = viewOf(stale, null, listed);
    expect(view.pill.text).toBe("Added");
    expect(view.message.text).toBe("Added the repository “range-counter”.");
  });
});
