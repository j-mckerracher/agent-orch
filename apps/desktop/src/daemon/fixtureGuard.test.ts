import { describe, expect, it } from "vitest";
import { DaemonApi, isFixtureId } from "./api";
import { DaemonError } from "./errors";
import { isFixtureLikeId } from "../sources/surfaces/fixtureIds";
import { DaemonSession } from "./session";
import { ALL_CAPABILITIES } from "./types";
import { FakeDaemon, StubRpcError } from "../test/fakeDaemon";

/**
 * M7-30: a placeholder id from fixture mode must never reach a daemon mutation. Every `DaemonApi`
 * method that takes an id, or a body containing one, is listed here with the argument that carries
 * it; the coverage test fails when a new method is added without a row.
 */
const FX = "fixture:placeholder-id";
const REAL = "real-id-1";
const GRANT_PARAMS = { kinds: ["task.propose"], expires_in_secs: 3600, max_uses: 5, token_budget: 1000 };
const DEFAULTS_WIRE = { mode: "local-only", base_branch: null, branch_prefix: null, checks: [], merge_method: "squash", agent: null };
const DIGEST = "0".repeat(64);
const DOCUMENT = { key: "k", kind: "reference" as const, title: "t", summary: "s", body: "b" };

type Row = { method: keyof DaemonApi; wire: string; bad: (api: DaemonApi) => Promise<unknown>; good: (api: DaemonApi) => Promise<unknown> };

const row = (method: keyof DaemonApi, wire: string, bad: Row["bad"], good: Row["good"]): Row => ({ method, wire, bad, good });

const submission = (project: string, parent: string | null, deps: string[]) => ({
  project_id: project,
  parent_id: parent,
  objective: "o",
  kind: "Implement" as const,
  profile: "standard" as const,
  agent: "a",
  dependencies: deps,
  verification: "None" as const,
  delivery: "LocalReview" as const,
  autonomy: "ApprovalRequired" as const,
  max_retries: 1,
  max_repairs: 1,
});

const cloudSubmission = (taskId: string) => ({ task_id: taskId });

const ROWS: Row[] = [
  row("tasksGet", "tasks.get", (a) => a.tasksGet(FX), (a) => a.tasksGet(REAL)),
  row("tasksSubmit", "tasks.submit", (a) => a.tasksSubmit("k", submission(FX, null, [])), (a) => a.tasksSubmit("k", submission("/p", null, []))),
  row("tasksCancel", "tasks.cancel", (a) => a.tasksCancel(FX, "k"), (a) => a.tasksCancel(REAL, "k")),
  row("tasksArchive", "tasks.archive", (a) => a.tasksArchive([REAL, FX], "k"), (a) => a.tasksArchive([REAL], "k")),
  row("tasksDiscard", "tasks.discard", (a) => a.tasksDiscard(FX, "k"), (a) => a.tasksDiscard(REAL, "k")),
  row("tasksForceStart", "tasks.force_start", (a) => a.tasksForceStart(FX, "k"), (a) => a.tasksForceStart(REAL, "k")),
  row("tasksMessage", "tasks.message", (a) => a.tasksMessage(FX, "hi", "k"), (a) => a.tasksMessage(REAL, "hi", "k")),
  row("tasksSkills", "tasks.skills", (a) => a.tasksSkills(FX), (a) => a.tasksSkills(REAL)),
  row("tasksInterrupt", "tasks.interrupt", (a) => a.tasksInterrupt(FX, "k"), (a) => a.tasksInterrupt(REAL, "k")),
  row("tasksSteer", "tasks.steer", (a) => a.tasksSteer(FX, "hi", "k"), (a) => a.tasksSteer(REAL, "hi", "k")),
  row("tasksRetry", "tasks.retry", (a) => a.tasksRetry(FX, "k"), (a) => a.tasksRetry(REAL, "k")),
  row("sessionsList", "sessions.list", (a) => a.sessionsList(FX), (a) => a.sessionsList(REAL)),
  row("sessionsGet", "sessions.get", (a) => a.sessionsGet(REAL, FX), (a) => a.sessionsGet(REAL, "s1")),
  row("sessionsEvents", "sessions.events", (a) => a.sessionsEvents(REAL, FX), (a) => a.sessionsEvents(REAL, "s1")),
  row("sessionsOutputTail", "sessions.output_tail", (a) => a.sessionsOutputTail(REAL, FX), (a) => a.sessionsOutputTail(REAL, "s1")),
  row("sessionsThinking", "sessions.thinking", (a) => a.sessionsThinking(FX), (a) => a.sessionsThinking("s1")),
  row("sessionsActivity", "sessions.activity", (a) => a.sessionsActivity(FX), (a) => a.sessionsActivity("s1")),
  row("sessionsAttach", "sessions.attach", (a) => a.sessionsAttach(FX, "s1"), (a) => a.sessionsAttach(REAL, "s1")),
  row("sessionsDetach", "sessions.detach", (a) => a.sessionsDetach(REAL, FX), (a) => a.sessionsDetach(REAL, "s1")),
  row("sessionsSteer", "sessions.steer", (a) => a.sessionsSteer(FX, "s1", "stop"), (a) => a.sessionsSteer(REAL, "s1", "stop")),
  row("approvalsResolve", "approvals.resolve", (a) => a.approvalsResolve(FX, "approve", "k"), (a) => a.approvalsResolve(REAL, "approve", "k")),
  row("workspacesDiff", "workspaces.diff", (a) => a.workspacesDiff({ task_id: FX }), (a) => a.workspacesDiff({ task_id: REAL })),
  row(
    "deliveryRequest",
    "delivery.request",
    (a) => a.deliveryRequest({ task_id: REAL, approval_id: FX, verification_run_id: "v", action: "local_review" }, "k"),
    (a) => a.deliveryRequest({ task_id: REAL, approval_id: "ap", verification_run_id: "v", action: "local_review" }, "k"),
  ),
  row("coordinatorSendMessage", "coordinator.send_message", (a) => a.coordinatorSendMessage(FX, "hi", "k"), (a) => a.coordinatorSendMessage("/p", "hi", "k")),
  row("coordinatorPropose", "coordinator.propose", (a) => a.coordinatorPropose(FX, "{}", "k"), (a) => a.coordinatorPropose("/p", "{}", "k")),
  row("coordinatorClear", "coordinator.clear", (a) => a.coordinatorClear(FX, "k"), (a) => a.coordinatorClear("/p", "k")),
  row("coordinatorRemove", "coordinator.remove", (a) => a.coordinatorRemove(FX, "k"), (a) => a.coordinatorRemove("/p", "k")),
  row("coordinatorSetScope", "coordinator.set_scope", (a) => a.coordinatorSetScope(FX, "Docs", "k"), (a) => a.coordinatorSetScope("/p", "Docs", "k")),
  row("coordinatorGet", "coordinator.get", (a) => a.coordinatorGet(FX), (a) => a.coordinatorGet("/p")),
  row(
    "reviewRequestApproval",
    "review.request_approval",
    (a) => a.reviewRequestApproval({ task_id: REAL, verification_run_id: FX, action: "local_review" }, "k"),
    (a) => a.reviewRequestApproval({ task_id: REAL, verification_run_id: "v", action: "local_review" }, "k"),
  ),
  row("reviewEvidence", "review.evidence", (a) => a.reviewEvidence(REAL, FX), (a) => a.reviewEvidence(REAL, "ap")),
  row("reviewRequestChanges", "review.request_changes", (a) => a.reviewRequestChanges(FX, "abc", "fix it", "k"), (a) => a.reviewRequestChanges(REAL, "abc", "fix it", "k")),
  row("workstreamsGet", "workstreams.get", (a) => a.workstreamsGet(FX), (a) => a.workstreamsGet(REAL)),
  row("workstreamsUpdate", "workstreams.update", (a) => a.workstreamsUpdate({ workstream_id: FX, expected_revision: 1, title: "t" }, "k"), (a) => a.workstreamsUpdate({ workstream_id: REAL, expected_revision: 1, title: "t" }, "k")),
  row("workstreamsCreate", "workstreams.create", (a) => a.workstreamsCreate("Title", undefined, "k", [FX]), (a) => a.workstreamsCreate("Title", undefined, "k", [REAL])),
  row("workstreamsAddRepository", "workstreams.add_repository", (a) => a.workstreamsAddRepository({ workstream_id: REAL, project_id: FX, expected_revision: 1 }, "k"), (a) => a.workstreamsAddRepository({ workstream_id: REAL, project_id: "/repo", expected_revision: 1 }, "k")),
  row("workstreamsRemoveRepository", "workstreams.remove_repository", (a) => a.workstreamsRemoveRepository({ workstream_id: FX, project_id: REAL, expected_revision: 1 }, "k"), (a) => a.workstreamsRemoveRepository({ workstream_id: REAL, project_id: "/repo", expected_revision: 1 }, "k")),
  row("workstreamsPrioritize", "workstreams.prioritize", (a) => a.workstreamsPrioritize(FX, "k"), (a) => a.workstreamsPrioritize(REAL, "k")),
  row("workstreamsAddObjective", "workstreams.add_objective", (a) => a.workstreamsAddObjective(FX, { title: "t" }, "k"), (a) => a.workstreamsAddObjective(REAL, { title: "t" }, "k")),
  row("workstreamsReviseObjective", "workstreams.revise_objective", (a) => a.workstreamsReviseObjective({ objective_id: FX, expected_revision: 1, title: "t" }, "k"), (a) => a.workstreamsReviseObjective({ objective_id: REAL, expected_revision: 1, title: "t" }, "k")),
  row(
    "workstreamsSetGate",
    "workstreams.set_gate",
    (a) => a.workstreamsSetGate({ objective_id: REAL, expected_revision: 1, gate_id: "g", state: "verified", evidence_task_id: FX }, "k"),
    (a) => a.workstreamsSetGate({ objective_id: REAL, expected_revision: 1, gate_id: "g", state: "verified", evidence_task_id: "t1" }, "k"),
  ),
  row(
    "workstreamsSetGate",
    "workstreams.set_gate",
    (a) => a.workstreamsSetGate({ objective_id: REAL, expected_revision: 1, gate_id: FX, state: "verified" }, "k"),
    (a) => a.workstreamsSetGate({ objective_id: REAL, expected_revision: 1, gate_id: "g", state: "verified" }, "k"),
  ),
  row("workstreamsLinkTask", "workstreams.link_task", (a) => a.workstreamsLinkTask(REAL, FX, undefined, "k"), (a) => a.workstreamsLinkTask(REAL, "t1", undefined, "k")),
  row("workstreamsUnlinkTask", "workstreams.unlink_task", (a) => a.workstreamsUnlinkTask(FX, REAL, "k"), (a) => a.workstreamsUnlinkTask(REAL, "t1", "k")),
  row("workstreamsAddTask", "workstreams.add_task", (a) => a.workstreamsAddTask(REAL, undefined, submission("/p", null, [FX]), "k"), (a) => a.workstreamsAddTask(REAL, undefined, submission("/p", null, []), "k")),
  row("workstreamsSplitTask", "workstreams.split_task", (a) => a.workstreamsSplitTask(REAL, FX, ["a", "b"], "k"), (a) => a.workstreamsSplitTask(REAL, "t1", ["a", "b"], "k")),
  row("workstreamsCombineTasks", "workstreams.combine_tasks", (a) => a.workstreamsCombineTasks(REAL, ["t1", FX], "o", "k"), (a) => a.workstreamsCombineTasks(REAL, ["t1", "t2"], "o", "k")),
  row("workstreamsRemoveTask", "workstreams.remove_task", (a) => a.workstreamsRemoveTask(REAL, FX, "k"), (a) => a.workstreamsRemoveTask(REAL, "t1", "k")),
  row("workstreamsReassignTask", "workstreams.reassign_task", (a) => a.workstreamsReassignTask(FX, REAL, "codex", undefined, "k"), (a) => a.workstreamsReassignTask(REAL, "t1", "codex", undefined, "k")),
  row("workstreamsSetTaskPolicy", "workstreams.set_task_policy", (a) => a.workstreamsSetTaskPolicy(REAL, FX, { max_retries: 2 }, "k"), (a) => a.workstreamsSetTaskPolicy(REAL, "t1", { max_retries: 2 }, "k")),
  row("conversationsSend", "conversations.send", (a) => a.conversationsSend({ kind: "workstream", workstream_id: FX }, "hi", "k"), (a) => a.conversationsSend({ kind: "global" }, "hi", "k")),
  row("conversationsGet", "conversations.get", (a) => a.conversationsGet({ kind: "workstream", workstream_id: FX }), (a) => a.conversationsGet({ kind: "global" })),
  row("conversationsAttachment", "conversations.attachment", (a) => a.conversationsAttachment(FX), (a) => a.conversationsAttachment(REAL)),
  row("conversationsCancel", "conversations.cancel", (a) => a.conversationsCancel({ kind: "global" }, FX, "k"), (a) => a.conversationsCancel({ kind: "global" }, "turn-1", "k")),
  row("conversationsInterrupt", "conversations.interrupt", (a) => a.conversationsInterrupt({ kind: "global" }, FX, "k"), (a) => a.conversationsInterrupt({ kind: "global" }, "turn-1", "k")),
  row("conversationsSteer", "conversations.steer", (a) => a.conversationsSteer({ kind: "global" }, FX, "hi", "k"), (a) => a.conversationsSteer({ kind: "global" }, "turn-1", "hi", "k")),
  row("conversationsClear", "conversations.clear", (a) => a.conversationsClear({ kind: "workstream", workstream_id: FX }, "k"), (a) => a.conversationsClear({ kind: "workstream", workstream_id: "ws-1" }, "k")),
  row("conversationsSetComposer", "conversations.set_composer", (a) => a.conversationsSetComposer({ kind: "workstream", workstream_id: FX }), (a) => a.conversationsSetComposer({ kind: "global" })),
  row("conversationsSkills", "conversations.skills", (a) => a.conversationsSkills({ kind: "workstream", workstream_id: FX }), (a) => a.conversationsSkills({ kind: "global" })),
  row("monitoringAck", "monitoring.ack", (a) => a.monitoringAck({ kind: "workstream", workstream_id: FX }, "k"), (a) => a.monitoringAck({ kind: "workstream", workstream_id: "ws-1" }, "k")),
  row("holdsSet", "holds.set", (a) => a.holdsSet("approval", FX, "2026-11-21", "k"), (a) => a.holdsSet("approval", REAL, "2026-11-21", "k")),
  row("holdsRelease", "holds.release", (a) => a.holdsRelease(FX, "k"), (a) => a.holdsRelease(REAL, "k")),
  row("decisionsAnswer", "decisions.answer", (a) => a.decisionsAnswer(FX, "yes", "k"), (a) => a.decisionsAnswer(REAL, "yes", "k")),
  row("decisionsDefer", "decisions.defer", (a) => a.decisionsDefer(FX, "2026-11-21", "k"), (a) => a.decisionsDefer(REAL, "2026-11-21", "k")),
  row("decisionsReconcile", "decisions.reconcile", (a) => a.decisionsReconcile(FX, "moot", "k"), (a) => a.decisionsReconcile(REAL, "moot", "k")),
  row("pullsRefresh", "pulls.refresh", (a) => a.pullsRefresh(FX), (a) => a.pullsRefresh(REAL)),
  row("memoryList", "memory.list", (a) => a.memoryList("preference", `workstream:${FX}`), (a) => a.memoryList("preference", "workstream:ws-1")),
  row("memorySet", "memory.set", (a) => a.memorySet("learning", `project:${FX}`, "k", "t", "k"), (a) => a.memorySet("learning", "project:/p", "k", "t", "k")),
  row("memoryRemove", "memory.remove", (a) => a.memoryRemove("preference", `project:${FX}`, "k", "k"), (a) => a.memoryRemove("preference", "workstream:ws-1", "k", "k")),
  row("knowledgeList", "knowledge.list", (a) => a.knowledgeList({ kind: "workstream", id: FX }), (a) => a.knowledgeList({ kind: "workstream", id: REAL })),
  row("knowledgeGet", "knowledge.get", (a) => a.knowledgeGet({ kind: "workstream", id: FX }, "k"), (a) => a.knowledgeGet({ kind: "workstream", id: REAL }, "k")),
  row("knowledgeSet", "knowledge.set", (a) => a.knowledgeSet({ kind: "workstream", id: FX }, DOCUMENT, "k"), (a) => a.knowledgeSet({ kind: "workstream", id: REAL }, DOCUMENT, "k")),
  row("knowledgeConfirm", "knowledge.confirm", (a) => a.knowledgeConfirm({ kind: "workstream", id: FX }, "k", "k"), (a) => a.knowledgeConfirm({ kind: "workstream", id: REAL }, "k", "k")),
  row("knowledgeRemove", "knowledge.remove", (a) => a.knowledgeRemove({ kind: "workstream", id: FX }, "k", "k"), (a) => a.knowledgeRemove({ kind: "workstream", id: REAL }, "k", "k")),
  row("grantsRevoke", "grants.revoke", (a) => a.grantsRevoke(FX, "k"), (a) => a.grantsRevoke(REAL, "k")),
  row("grantsDelete", "grants.delete", (a) => a.grantsDelete(FX, "k"), (a) => a.grantsDelete(REAL, "k")),
  row(
    "grantsCreate",
    "grants.create",
    (a) => a.grantsCreate({ ...GRANT_PARAMS, scope: { kind: "workstream", id: FX } }, "k"),
    (a) => a.grantsCreate({ ...GRANT_PARAMS, scope: { kind: "workstream", id: "ws-1" } }, "k"),
  ),
  row("cliPermissionsRevoke", "cli_permissions.revoke", (a) => a.cliPermissionsRevoke(FX, "k"), (a) => a.cliPermissionsRevoke(REAL, "k")),
  row("mcpServersSetEnabled", "mcp_servers.set_enabled", (a) => a.mcpServersSetEnabled(FX, true, "k"), (a) => a.mcpServersSetEnabled(REAL, true, "k")),
  row("mcpServersRemove", "mcp_servers.remove", (a) => a.mcpServersRemove(FX, "k"), (a) => a.mcpServersRemove(REAL, "k")),
  row(
    "mcpServersAdd",
    "mcp_servers.add",
    (a) => a.mcpServersAdd({ idempotency_key: "k", name: "docs", transport: { kind: "http", url: "https://mcp.example.com/mcp" }, scope: { kind: "project", id: FX } }),
    (a) => a.mcpServersAdd({ idempotency_key: "k", name: "docs", transport: { kind: "http", url: "https://mcp.example.com/mcp" }, scope: { kind: "project", id: REAL } }),
  ),
  row(
    "cliPermissionsGrant",
    "cli_permissions.grant",
    (a) => a.cliPermissionsGrant({ cli: "gh", scope: { kind: "project", id: FX }, duration: "30d", idempotency_key: "k" }),
    (a) => a.cliPermissionsGrant({ cli: "gh", scope: { kind: "project", id: REAL }, duration: "30d", idempotency_key: "k" }),
  ),
  row("projectsGetDefaults", "projects.get_defaults", (a) => a.projectsGetDefaults(FX), (a) => a.projectsGetDefaults(REAL)),
  row("projectsRemove", "projects.remove", (a) => a.projectsRemove(FX, "k"), (a) => a.projectsRemove(REAL, "k")),
  row(
    "projectsSetDefaults",
    "projects.set_defaults",
    (a) => a.projectsSetDefaults(FX, DEFAULTS_WIRE, "k"),
    (a) => a.projectsSetDefaults(REAL, DEFAULTS_WIRE, "k"),
  ),
  row(
    "projectsEffectivePolicy",
    "projects.effective_policy",
    (a) => a.projectsEffectivePolicy({ project_id: FX }),
    (a) => a.projectsEffectivePolicy({ project_id: REAL }),
  ),
  row("actionsResolve", "actions.resolve", (a) => a.actionsResolve(FX, "approve", DIGEST, "k"), (a) => a.actionsResolve(REAL, "approve", DIGEST, "k")),
  row("agentsValidateSelection", "agents.validate_selection", (a) => a.agentsValidateSelection(FX, { model: "m" }), (a) => a.agentsValidateSelection("codex", { model: "m" })),
  row("settingsWorkClassesSet", "settings.workClasses.set", (a) => a.settingsWorkClassesSet([{ name: "review", agent: FX }]), (a) => a.settingsWorkClassesSet([{ name: "review", agent: "codex" }])),
  row("agentsHarnessCheck", "agents.harness_check", (a) => a.agentsHarnessCheck(FX), (a) => a.agentsHarnessCheck("codex")),
  row("agentsHarnessCheckStatus", "agents.harness_check_status", (a) => a.agentsHarnessCheckStatus(FX), (a) => a.agentsHarnessCheckStatus("codex")),
  row("cloudSubmit", "cloud.submit", (a) => a.cloudSubmit(cloudSubmission(FX)), (a) => a.cloudSubmit(cloudSubmission(REAL))),
  row("cloudStatus", "cloud.status", (a) => a.cloudStatus(FX), (a) => a.cloudStatus(REAL)),
  row("cloudLogs", "cloud.logs", (a) => a.cloudLogs(FX), (a) => a.cloudLogs(REAL)),
  row("cloudCancel", "cloud.cancel", (a) => a.cloudCancel(FX), (a) => a.cloudCancel(REAL)),
  row("cloudFetch", "cloud.fetch", (a) => a.cloudFetch(FX, "/out"), (a) => a.cloudFetch(REAL, "/out")),
  row("cloudResultImport", "cloud.result_import", (a) => a.cloudResultImport(FX, "/repo"), (a) => a.cloudResultImport(REAL, "/repo")),
  row("skillsStage", "skills.stage", (a) => a.skillsStage({ kind: "folder", path: "/skill" }, [FX]), (a) => a.skillsStage({ kind: "folder", path: "/skill" }, [REAL])),
  row("skillsInstall", "skills.install", (a) => a.skillsInstall(FX, false, "k"), (a) => a.skillsInstall(REAL, false, "k")),
  row("skillsUninstall", "skills.uninstall", (a) => a.skillsUninstall(FX, "pdf-tools", "k"), (a) => a.skillsUninstall(REAL, "pdf-tools", "k")),
  row("skillsDiscard", "skills.discard", (a) => a.skillsDiscard(FX), (a) => a.skillsDiscard(REAL)),
];

/** Methods that take no id (or only free text / a path), so there is nothing to guard. */
const NO_ID_METHODS = new Set<string>([
  "health",
  "projectsList",
  "projectsRegister",
  "tasksList",
  "approvalsList",
  "queueSnapshot",
  "agentsCapabilities",
  "hostMetrics",
  "usageSummary",
  "usageLocalTools",
  "usageLocalToolsSetEnabled",
  "usageLocalToolsRefresh",
  "workstreamsList",
  "agentsCatalog",
  "agentsCopilotSignInCheck",
  "agentsCheckSignIn",
  "agentsLogin",
  "actionsPending",
  "settingsGet",
  "settingsSet",
  "settingsSetGroups",
  "monitoringGet",
  "monitoringSet",
  "briefGet",
  "briefAck",
  "holdsList",
  "decisionsList",
  "pullsList",
  "pullsFeedback",
  "grantsList",
  "cliPermissionsList",
  "mcpServersList",
  "mcpServersDiscover",
  // The archive id is a daemon row number; no placeholder string can stand in for it.
  "memoryRestore",
  "knowledgeRestore",
  "settingsWorkClassesGet",
  "intakeNormalize",
  "cloudSourceExport",
  "storageUsage",
  "storageUsageRefresh",
  "storagePreview",
  "storageCleanup",
  "skillsList",
]);

async function api(fake: FakeDaemon) {
  return new DaemonApi(new DaemonSession(await fake.open(ALL_CAPABILITIES), { requestTimeoutMs: 1000 }));
}

function sentMethods(fake: FakeDaemon): string[] {
  return fake.calls.map((c) => c.method).filter((m) => m !== "events.subscribe");
}

describe("DaemonApi fixture-id mutation blocking (M7-30)", () => {
  it("has a row or an explicit no-id entry for every public DaemonApi method", () => {
    const methods = Object.getOwnPropertyNames(DaemonApi.prototype).filter((name) => name !== "constructor");
    const covered = new Set<string>([...ROWS.map((r) => r.method as string), ...NO_ID_METHODS]);
    expect(methods.filter((name) => !covered.has(name))).toEqual([]);
  });

  it.each(ROWS.map((r) => [r.method, r] as const))("%s rejects a fixture id as invalid-params and sends nothing", async (_name, r) => {
    const fake = new FakeDaemon();
    await expect(r.bad(await api(fake))).rejects.toMatchObject({ kind: "invalid-params" });
    expect(sentMethods(fake)).toEqual([]);
  });

  it.each(ROWS.map((r) => [r.method, r] as const))("%s still sends a real id (the guard is not a blanket block)", async (_name, r) => {
    const fake = new FakeDaemon();
    fake.stub(r.wire, {});
    await r.good(await api(fake)).catch(() => undefined);
    expect(sentMethods(fake)).toContain(r.wire);
  });

  it.each(["FIXTURE:x", "  fixture:x", "Fixture:Task-1"])("treats %j as a fixture id regardless of case or leading space", async (id) => {
    const fake = new FakeDaemon();
    await expect((await api(fake)).tasksCancel(id, "k")).rejects.toMatchObject({ kind: "invalid-params" });
    expect(sentMethods(fake)).toEqual([]);
  });

  it("checks every id in a multi-id body (task submission parent and dependencies)", async () => {
    const fake = new FakeDaemon();
    const target = await api(fake);
    await expect(target.tasksSubmit("k", submission("/p", FX, []))).rejects.toMatchObject({ kind: "invalid-params" });
    await expect(target.tasksSubmit("k", submission("/p", null, [REAL, FX]))).rejects.toMatchObject({ kind: "invalid-params" });
    expect(sentMethods(fake)).toEqual([]);
  });
});


const fixtureForms = ["fixture:placeholder-id", "fixture0001", "  FIXTURE0001  "];
const contractWithIds = () => ({
  ...submission("/p", "parent-1", ["dependency-1"]),
  id: "contract-1",
  agent: "codex",
  workstream_id: "ws-1",
  model_selection: { model: "model-1", effort: "high" },
  extension: { taskId: "task-1", nested: { session_ids: ["session-1"] } },
});
const idPaths = [
  ["id"], ["project_id"], ["parent_id"], ["dependencies", "0"], ["agent"],
  ["workstream_id"], ["model_selection", "model"], ["model_selection", "effort"],
  ["extension", "taskId"], ["extension", "nested", "session_ids", "0"],
];
function withIdAt(path: string[], id: string) {
  const contract = contractWithIds();
  let target: Record<string, unknown> = contract;
  for (const key of path.slice(0, -1)) target = target[key] as Record<string, unknown>;
  target[path.at(-1)!] = id;
  return contract;
}

describe("A1b shared mutation boundaries", () => {
  it("shares one fixture predicate with source adapters", () => {
    expect(isFixtureId).toBe(isFixtureLikeId);
    for (const id of fixtureForms) expect(isFixtureId(id)).toBe(true);
    expect(isFixtureId(REAL)).toBe(false);
  });

  it.each(idPaths.map((path) => [path.join("."), path] as const))(
    "tasksSubmit guards the spread field %s before transport", async (_name, path) => {
      const fake = new FakeDaemon();
      const target = await api(fake);
      for (const id of fixtureForms) {
        const failure = target.tasksSubmit("k", withIdAt(path, id));
        await expect(failure).rejects.toBeInstanceOf(DaemonError);
        await expect(failure).rejects.toMatchObject({ kind: "invalid-params" });
      }
      expect(sentMethods(fake)).toEqual([]);
    },
  );

  it.each(idPaths.map((path) => [path.join("."), path] as const))(
    "coordinatorPropose guards nested contract IDs at %s before transport", async (_name, path) => {
      const fake = new FakeDaemon();
      const target = await api(fake);
      for (const id of fixtureForms) {
        const proposal = { objective: "plan", tasks: [{ title: "task", contract: withIdAt(path, id) }] };
        const failure = target.coordinatorPropose("/p", JSON.stringify(proposal), "k");
        await expect(failure).rejects.toBeInstanceOf(DaemonError);
        await expect(failure).rejects.toMatchObject({ kind: "invalid-params" });
      }
      expect(sentMethods(fake)).toEqual([]);
    },
  );

  it("coordinatorPropose refuses malformed JSON without transport", async () => {
    const fake = new FakeDaemon();
    await expect((await api(fake)).coordinatorPropose("/p", "{", "k")).rejects.toMatchObject({ kind: "invalid-params" });
    expect(sentMethods(fake)).toEqual([]);
  });

  it.each(fixtureForms)("reviewRequestChanges refuses fixture candidate %j before transport", async (candidate) => {
    const fake = new FakeDaemon();
    const failure = (await api(fake)).reviewRequestChanges(REAL, candidate, "fix", "k");
    await expect(failure).rejects.toBeInstanceOf(DaemonError);
    await expect(failure).rejects.toMatchObject({ kind: "invalid-params" });
    expect(sentMethods(fake)).toEqual([]);
  });

  it.each(["approve", "reject"] as const)("approvalsResolve refuses prefixed and colon-less approval IDs for %s", async (decision) => {
    const fake = new FakeDaemon();
    const target = await api(fake);
    for (const id of fixtureForms) {
      const failure = target.approvalsResolve(id, decision, "k");
      await expect(failure).rejects.toBeInstanceOf(DaemonError);
      await expect(failure).rejects.toMatchObject({ kind: "invalid-params" });
    }
    expect(sentMethods(fake)).toEqual([]);
  });

  it("forwards real spread IDs and nested proposal IDs without blocking fixture-like free text", async () => {
    const fake = new FakeDaemon();
    fake.stub("coordinator.propose", {});
    const target = await api(fake);
    const contract = {
      ...contractWithIds(), objective: "fixture0001 is free text",
      verification: { Commands: { commands: [["echo", "fixture:free-text"]] } },
    };
    await target.tasksSubmit("k", contract);
    const proposal = JSON.stringify({ objective: "fixture:free-text", tasks: [{ title: "fixture0001", contract }] });
    await target.coordinatorPropose("/p", proposal, "proposal-key");
    expect(sentMethods(fake)).toEqual(["tasks.submit", "coordinator.propose"]);
    expect(fake.callsTo("tasks.submit")[0]?.params).toMatchObject({ contract });
    expect(fake.callsTo("coordinator.propose")[0]?.params).toEqual({ project_id: "/p", proposal, idempotency_key: "proposal-key" });
  });

  it("forwards the caller's execution target and sends none when the caller gives none", async () => {
    const fake = new FakeDaemon();
    const target = await api(fake);
    await target.tasksSubmit("k-cloud", { ...contractWithIds(), execution_target: "cloud" });
    await target.tasksSubmit("k-none", contractWithIds());
    const [cloud, none] = fake.callsTo("tasks.submit");
    expect(cloud?.params).toMatchObject({ contract: { execution_target: "cloud" } });
    expect(none?.params).not.toHaveProperty("contract.execution_target");
  });

  it("forwards real candidates and approval IDs for both decisions", async () => {
    const fake = new FakeDaemon();
    fake.stub("review.request_changes", {});
    fake.stub("approvals.resolve", {});
    const target = await api(fake);
    await target.reviewRequestChanges(REAL, "a".repeat(40), "fixture0001 is feedback", "k");
    await target.approvalsResolve(REAL, "approve", "a");
    await target.approvalsResolve(REAL, "reject", "r");
    expect(sentMethods(fake)).toEqual(["review.request_changes", "approvals.resolve", "approvals.resolve"]);
  });
});

describe("work class settings client (DPES-677)", () => {
  it("reads and replaces the classes over the agents capability and sends work_class with a submission", async () => {
    const fake = new FakeDaemon();
    const classes = [{ name: "review", agent: "codex", model: "m", effort: "high" }];
    fake.stub("settings.workClasses.get", { schema_version: 1, state: "off", classes: [], max_classes: 16 });
    fake.stub("settings.workClasses.set", { saved: false, error: { code: "invalid_work_class", class: "review", field: "model", reason: "unknown_model", detail: "d" } });
    fake.stub("tasks.submit", {});
    const target = await api(fake);
    await expect(target.settingsWorkClassesGet()).resolves.toMatchObject({ state: "off", classes: [] });
    await expect(target.settingsWorkClassesSet(classes)).resolves.toMatchObject({ saved: false, error: { class: "review", field: "model" } });
    await target.tasksSubmit("k", { ...submission("/p", null, []), agent: undefined, work_class: "review" });
    expect(fake.callsTo("settings.workClasses.get")[0]?.params).toBeUndefined();
    expect(fake.callsTo("settings.workClasses.set")[0]?.params).toEqual({ classes });
    expect((fake.callsTo("tasks.submit")[0]?.params as { contract: Record<string, unknown> }).contract).toMatchObject({ work_class: "review" });
  });

  it("is refused locally, and sends nothing, when the agents capability was not negotiated", async () => {
    const fake = new FakeDaemon();
    fake.capabilitiesOverride = ["health", "tasks"];
    const target = await api(fake);
    await expect(target.settingsWorkClassesGet()).rejects.toMatchObject({ kind: "capability-not-negotiated" });
    await expect(target.settingsWorkClassesSet([])).rejects.toMatchObject({ kind: "capability-not-negotiated" });
    expect(sentMethods(fake)).toEqual([]);
  });
});

describe("work item intake client (DPES-673)", () => {
  const draft = {
    work_item: {
      source: { kind: "jira" as const, reference: "DPES-673" },
      title: "DPES-673",
      ask: "DPES-673",
      acceptance_criteria: [{ text: "Done and verified", drafted: true, confirmed: false }],
    },
  };

  it("sends the pasted text as input over the tasks capability and returns the draft untouched", async () => {
    const fake = new FakeDaemon();
    fake.stub("intake.normalize", draft);
    const target = await api(fake);
    await expect(target.intakeNormalize("DPES-673")).resolves.toEqual(draft);
    expect(fake.callsTo("intake.normalize")[0]?.params).toEqual({ input: "DPES-673" });
  });

  it("surfaces an over-limit refusal as invalid-params", async () => {
    const fake = new FakeDaemon();
    fake.stub("intake.normalize", () => {
      throw new StubRpcError(-32602, "invalid params");
    });
    const target = await api(fake);
    await expect(target.intakeNormalize("x".repeat(20_001))).rejects.toMatchObject({ kind: "invalid-params" });
  });

  it("is refused locally, and sends nothing, when the tasks capability was not negotiated", async () => {
    const fake = new FakeDaemon();
    fake.capabilitiesOverride = ["health", "agents"];
    const target = await api(fake);
    await expect(target.intakeNormalize("DPES-673")).rejects.toMatchObject({ kind: "capability-not-negotiated" });
    expect(sentMethods(fake)).toEqual([]);
  });

  it("sends a confirmed work item with a submission and leaves the field out when there is none", async () => {
    const fake = new FakeDaemon();
    fake.stub("tasks.submit", {});
    const target = await api(fake);
    const confirmed = { ...draft.work_item, acceptance_criteria: [{ text: "Done and verified", drafted: true, confirmed: true }] };
    await target.tasksSubmit("k1", { ...submission("/p", null, []), work_item: confirmed });
    await target.tasksSubmit("k2", submission("/p", null, []));
    const sent = fake.callsTo("tasks.submit").map((c) => (c.params as { contract: Record<string, unknown> }).contract);
    expect(sent[0]?.work_item).toEqual(confirmed);
    expect(sent[1]).not.toHaveProperty("work_item");
  });

  it("surfaces an unconfirmed-item refusal from tasks.submit as invalid-params", async () => {
    const fake = new FakeDaemon();
    fake.failNext("tasks.submit", { code: -32602, message: "invalid params" });
    const target = await api(fake);
    await expect(target.tasksSubmit("k", { ...submission("/p", null, []), work_item: draft.work_item })).rejects.toMatchObject({ kind: "invalid-params" });
  });
});
