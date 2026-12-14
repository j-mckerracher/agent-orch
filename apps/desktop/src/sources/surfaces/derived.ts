/**
 * Daemon-derived D9-D17 adapters. D9 uses workstreams.list/get and tasks.list;
 * D10 uses conversations.get/send/cancel for Global and workstream turns. D11 prefers queue.snapshot with tasks.list and
 * approvals.list. D12 uses usage.summary and the usage.localTools methods; D13 uses host.metrics; D14 uses
 * agents.capabilities/catalog/validate_selection; D16 joins approvals.list and tasks.list and adds actions.pending;
 * D17 uses settings.get, settings.set, the storage.* methods and the skills.* methods. D15 indexes D9 and D16 locally. No daemon method is added here.
 *
 * Failed reads retain daemon provenance and never fall back to fixtures. Missing
 * methods are unsupported; other failures are unavailable. Unobserved metadata
 * stays unknown or explicitly nullable. Simulated actions reject with DaemonError.
 * Writes reject on failure and never return simulated receipts.
 */
import type { ConnectionManager } from "../../daemon/connection";
import { DaemonError, asDaemonError, isMissingFeature, presentError } from "../../daemon/errors";
import { IdempotencyTracker } from "../../daemon/idempotency";
import type { ActionsPendingWire, Approval, TaskRecord } from "../../daemon/types";
import { createDerivedActivity } from "./activity";
import { mapProposal } from "./actionProposals";
import { createLiveConversation, LIVE_METHODS } from "./conversationLive";
import { createLiveMetrics } from "./liveMetrics";
import { createLiveModels, MODELS_METHODS } from "./modelCatalogLive";
import { notOk, observation, okResult } from "./result";
import { createSearchSource } from "./search";
import { createLiveMonitoring, MONITORING_METHODS } from "./monitoringLive";
import { createLiveGrants, GRANTS_METHODS } from "./grants";
import { CLI_PERMISSIONS_METHODS, createLiveCliPermissions } from "./cliPermissions";
import { createLiveMcpServers, MCP_SERVERS_METHODS } from "./mcpServers";
import { createLiveMemory, MEMORY_METHODS } from "./memory";
import { createLiveKnowledge, KNOWLEDGE_METHODS } from "./knowledge";
import { createLivePulls, PULLS_METHODS } from "./pulls";
import { createLiveHolds, HOLDS_METHODS } from "./holds";
import { createLiveQuestions, QUESTIONS_METHODS } from "./questions";
import { createLiveProjectDefaults, PROJECT_DEFAULTS_METHODS } from "./projectDefaults";
import { createLiveSettings, SETTINGS_METHODS } from "./settingsLive";
import { createLiveStorage, STORAGE_METHODS } from "./storage";
import { createLiveSkills, SKILLS_METHODS } from "./skills";
import { createLiveWorkflows, WORKFLOWS_METHODS } from "./workflows";
import { createLiveLocalToolsSource } from "./localToolsLive";
import { createLiveUsageSource } from "./usageLive";
import { createLiveWorkstreams } from "./workstreamsLive";
import type {
  ConversationSource,
  DecisionItem,
  DecisionQueueSource,
  ModelCatalogSource,
  Provenance,
  ProposalItem,
  SurfaceId,
  SurfaceResult,
  SurfaceSources,
  SystemMetricsSource,
  LocalToolsSource,
  UsageSource,
  WorkstreamSource,
} from "./types";

const prov = (id: SurfaceId, methods: readonly string[]): Provenance => ({ kind: "daemon", id, methods });

function fixtureOnly(what: string): DaemonError {
  return new DaemonError("method-unavailable", `Simulated ${what} exists only for fixture data.`);
}

/** Maps a failed live call. Retry may help for `unavailable`; it will not for `unsupported`. */
function failure<T>(provenance: Provenance, error: unknown, now: () => number): SurfaceResult<T> {
  const failed = asDaemonError(error);
  const reason = `${presentError(failed).reason} (${failed.kind}: ${failed.message})`;
  return notOk(provenance, isMissingFeature(failed) ? "unsupported" : "unavailable", reason, observation(now()));
}

async function guarded<T>(provenance: Provenance, now: () => number, read: () => Promise<T>): Promise<SurfaceResult<T>> {
  try {
    const data = await read();
    return okResult(provenance, data, observation(now()));
  } catch (error) {
    return failure(provenance, error, now);
  }
}

function approvalKind(approval: Approval): string {
  const kind = approval.action.kind;
  return kind.type === "delivery" ? kind.kind : kind.type;
}

function projectOf(tasks: readonly TaskRecord[]): Map<string, string> {
  return new Map(tasks.map((task) => [task.contract.id, task.contract.project_id]));
}

/** A pending proposal and the conversation that holds its card, from `actions.pending`. */
function proposalItemOf(wire: ActionsPendingWire["proposals"][number]): ProposalItem {
  return {
    proposal: mapProposal(wire),
    scope:
      wire.scope.kind === "global"
        ? { kind: "global" }
        : wire.scope.kind === "project"
          ? { kind: "project", projectId: wire.scope.project_id }
          : { kind: "workstream", workstreamId: wire.scope.workstream_id },
  };
}

export function createDerivedSurfaces(connection: ConnectionManager, now: () => number = Date.now): SurfaceSources {
  const keys = new IdempotencyTracker();

  const wsProvenance = prov("D9", ["workstreams.list", "workstreams.get", "tasks.list"]);
  const workstreams: WorkstreamSource = {
    provenance: wsProvenance,
    ...createLiveWorkstreams(connection, now, keys, guarded, wsProvenance),
  };

  const conversationProvenance = prov("D10", LIVE_METHODS);
  const conversation: ConversationSource = {
    provenance: conversationProvenance,
    ...createLiveConversation(connection, conversationProvenance, keys, now),
  };

  const activity = createDerivedActivity(connection, now);

  const usage: UsageSource = createLiveUsageSource(connection, now);

  const localTools: LocalToolsSource = createLiveLocalToolsSource(connection, now);

  const metrics: SystemMetricsSource = createLiveMetrics(connection, { now });

  const modelsProvenance = prov("D14", MODELS_METHODS);
  const models: ModelCatalogSource = createLiveModels(connection, modelsProvenance, now);

  const decisionProvenance = prov("D16", ["approvals.list", "tasks.list", "actions.pending"]);
  const decisions: DecisionQueueSource = {
    provenance: decisionProvenance,
    queue: () =>
      guarded(decisionProvenance, now, async () => {
        const api = connection.api();
        // `actionsPending` answers an older daemon with an empty list, so the queue never fails for the missing method.
        const [approvals, tasks, pending] = await Promise.all([api.approvalsList(), api.tasksList(), api.actionsPending()]);
        const projects = projectOf(tasks);
        const reason = "The daemon has no decision for this action; use approve or reject on the review screen.";
        return {
          items: approvals.map<DecisionItem>((approval) => ({
            id: approval.id,
            taskId: approval.action.task_id,
            projectId: projects.get(approval.action.task_id) ?? null,
            kind: approvalKind(approval),
            candidateCommit: approval.action.candidate_commit,
            state: approval.state.state,
            priority: "unknown",
            latestResponseAt: null,
          })),
          proposals: pending.proposals.map<ProposalItem>(proposalItemOf),
          actions: {
            postpone: { available: false, reason },
            dismiss: { available: false, reason },
            escalate: { available: false, reason },
          },
        };
      }),
    simulatePostpone: () => Promise.reject(fixtureOnly("postpone")),
    simulateDismiss: () => Promise.reject(fixtureOnly("dismissal")),
  };

  const settings = createLiveSettings(connection, prov("D17", SETTINGS_METHODS), keys, now);
  // Monitoring belongs to the conversations, so it carries their id (D10) rather than a new surface id.
  const monitoring = createLiveMonitoring(connection, prov("D10", MONITORING_METHODS), keys, now);
  // Holds hide decisions, so they carry the decision queue's id (D16).
  const holds = createLiveHolds(connection, prov("D16", HOLDS_METHODS), keys, now);
  const questions = createLiveQuestions(connection, prov("D16", QUESTIONS_METHODS), keys, now);
  const pulls = createLivePulls(connection, prov("D16", PULLS_METHODS), now);
  const projectDefaults = createLiveProjectDefaults(connection, prov("D17", PROJECT_DEFAULTS_METHODS), keys, now);
  const grants = createLiveGrants(connection, prov("D17", GRANTS_METHODS), keys, now);
  const cliPermissions = createLiveCliPermissions(connection, prov("D17", CLI_PERMISSIONS_METHODS), keys, now);
  const mcpServers = createLiveMcpServers(connection, prov("D17", MCP_SERVERS_METHODS), keys, now);
  const memory = createLiveMemory(connection, prov("D17", MEMORY_METHODS), keys, now);
  const knowledge = createLiveKnowledge(connection, prov("D9", KNOWLEDGE_METHODS), keys, now);
  const storage = createLiveStorage(connection, prov("D17", STORAGE_METHODS), now);
  const skills = createLiveSkills(connection, prov("D17", SKILLS_METHODS), now);
  const workflows = createLiveWorkflows(connection, prov("D17", WORKFLOWS_METHODS), keys, now);

  return {
    workstreams,
    conversation,
    activity,
    usage,
    localTools,
    metrics,
    models,
    search: createSearchSource(workstreams, decisions, now),
    decisions,
    settings,
    monitoring,
    holds,
    questions,
    pulls,
    projectDefaults,
    grants,
    cliPermissions,
    mcpServers,
    memory,
    knowledge,
    storage,
    skills,
    workflows,
  };

}
