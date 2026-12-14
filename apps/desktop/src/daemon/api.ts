/**
 * Typed wrapper over the accepted M5-02 methods used by M5-03.
 *
 * Mutation helpers refuse fixture-like ids, including historical colon-less ids, so a
 * placeholder id can never reach a real daemon mutation even if a caller wires
 * a fixture record into a real action by mistake.
 */
import { DaemonError, asDaemonError, isMissingFeature } from "./errors";
import { parseQueueSnapshot, type QueueSnapshotWire } from "./queue";
import type { DaemonSession } from "./session";
import type {
  AgentCapabilityEntry,
  AgentCatalogEntry,
  Approval,
  ConversationCancelResult,
  ConversationAttachmentResult,
  ConversationInterruptResult,
  ConversationSteerResult,
  SendDelivery,
  ConversationSelectionWire,
  ConversationSendResult,
  ConversationWirePage,
  PermissionLevelWire,
  ConversationWireTarget,
  IntakeNormalizeResult,
  ModeSelectionWire,
  ModelSelectionWire,
  SelectionCheck,
  WorkClassInput,
  WorkClassesSaveResult,
  WorkClassesWire,
  DaemonHealth,
  DeliveryRequest,
  DeliveryResult,
  ProjectRow,
  ProjectRemoveResultWire,
  ProjectDefaultsResultWire,
  ProjectDefaultsWire,
  EffectivePolicyParams,
  EffectivePolicyResult,
  ResolveDecision,
  ReviewApprovalRequest,
  ReviewApprovalResult,
  ReviewChangesResult,
  ReviewEvidenceWire,
  RecentTaskEventWire,
  SessionEntry,
  SessionEventsPage,
  SessionOutputTail,
  SessionActivityPage,
  SessionThinkingPage,
  TaskMessageWire,
  TaskInterruptWire,
  TaskMessageDelivery,
  TaskSteerWire,
  TaskRecord,
  ForceStopOutcome,
  ForceStopResult,
  TaskSubmission,
  WorkspaceDiff,
  WorkspaceDiffRequest,
  GateDraft,
  ObjectiveWire,
  WorkstreamDetailWire,
  WorkstreamPlanEditWire,
  WorkstreamRemoveTaskWire,
  WorkstreamRepositoryRequest,
  WorkstreamReviseObjectiveRequest,
  WorkstreamSetGateRequest,
  WorkstreamStateWire,
  WorkstreamListItemWire,
  WorkstreamTaskLinkWire,
  WorkstreamTaskPolicyPatch,
  WorkstreamUpdateRequest,
  WorkstreamWire,
  ActionsPendingWire,
  ActionsResolveWire,
  ConversationClearResult,
  CopilotSignInRecord,
  CheckSignInResponse,
  LoginResponse,
  HarnessCheckRecord,
  LoadLimitsWire,
  SettingsWire,
  SettingsPatchWire,
  RetentionSettings,
  StorageCleanupReport,
  StoragePreviewReport,
  StorageUsageReport,
  MonitoringWire,
  MonitoringAckWire,
  BriefAckWire,
  BriefResultWire,
  GrantCreateResultWire,
  GrantRevokeResultWire,
  GrantDeleteResultWire,
  GrantsCreateParams,
  GrantsListWire,
  CliGrantsGrantParams,
  CliGrantsGrantResultWire,
  CliGrantsListWire,
  CliGrantsRevokeResultWire,
  CloudFetchWire,
  McpServersAddParams,
  McpServersAddResultWire,
  McpServersDiscoverResultWire,
  McpServersListWire,
  McpServersRemoveResultWire,
  McpServersSetEnabledResultWire,
  CloudLogsWire,
  CloudResultImportWire,
  CloudGithubAuthorizationWire,
  CloudGithubPollWire,
  CloudGithubRevocationWire,
  CloudGithubStatusWire,
  CloudSignInCheckWire,
  CloudRunViewWire,
  CloudSourceExportParams,
  CloudSourceExportWire,
  CloudSubmitParams,
  CloudSubmitReceiptWire,
  CloudWorkCalls,
  MemoryKindWire,
  MemoryListWire,
  MemoryRemoveWire,
  MemoryRestoreWire,
  MemorySetWire,
  KnowledgeConfirmWire,
  KnowledgeDocumentInputWire,
  KnowledgeGetWire,
  KnowledgeListWire,
  KnowledgeOwner,
  KnowledgeRemoveWire,
  KnowledgeRestoreWire,
  KnowledgeSetWire,
  HoldResultWire,
  HoldsListWire,
  QuestionResultWire,
  QuestionsListWire,
  PullsListWire,
  PullsFeedbackWire,
  PullsRefreshWire,
  SkillSummary,
  SkillInstallWire,
  SkillSourceWire,
  SkillStageWire,
  SkillUninstallWire,
  SkillsListWire,
  WorkflowsJiraProjectsWire,
  WorkflowsJiraProjectMetadataWire,
  WorkflowsJiraCodeContextWire,
  WorkflowsJiraPublishParams,
  WorkflowsJiraPublishResultWire,
  WorkflowsCaptureLessonsResultWire,
  LessonAuditBatchWire,
  WorkflowsLessonsAuditPendingWire,
  LessonAuditApplyParams,
  LessonAuditApplyResultWire,
} from "./types";
import type { HostMetricsWire } from "./hostMetrics";
import type { LocalToolsSetEnabledRequest, LocalToolsWindowRequest, UsageSummaryRequest } from "./usageWire";

export const FIXTURE_ID_PREFIX = "fixture:";

export function isFixtureId(id: string): boolean {
  return id.trim().toLowerCase().startsWith("fixture");
}

/** Guard failures reject asynchronously, like every other API failure. */
function realId(id: string): string {
  if (isFixtureId(id)) {
    throw new DaemonError("invalid-params", "placeholder ids cannot be sent to the daemon");
  }
  return id;
}

/** A `knowledge.*` owner as its wire field: `workstream_id` for a workstream, `project_id` for a repository. */
function knowledgeOwnerFields(owner: KnowledgeOwner): { workstream_id: string } | { project_id: string } {
  return owner.kind === "workstream" ? { workstream_id: realId(owner.id) } : { project_id: realId(owner.id) };
}

/** A memory scope is `global`, `workstream:` plus an id, or `project:` plus an id; the id must not be a placeholder. */
function realScope(scope: string): string {
  for (const prefix of ["workstream:", "project:"]) {
    if (scope.startsWith(prefix)) realId(scope.slice(prefix.length));
  }
  return scope;
}

/**
 * Check ID-bearing fields before forwarding spread contracts or proposal JSON.
 * Walk nested records and ID arrays, including unknown extension fields, so a spread
 * cannot bypass the guard. Free text and verification commands stay unchanged.
 * Schema validation and authorization remain the daemon's responsibility.
 */
function realIdFields(value: unknown, idField = false): void {
  if (typeof value === "string") {
    if (idField) realId(value);
  } else if (Array.isArray(value)) {
    for (const item of value) realIdFields(item, idField);
  } else if (value !== null && typeof value === "object") {
    for (const [field, item] of Object.entries(value)) {
      const isId = /^(id|ids|dependencies|agent|model|effort|candidate_commit|candidateCommit)$/.test(field)
        || /(_ids?$|[a-z]Ids?$)/.test(field);
      realIdFields(item, isId);
    }
  }
}

/** The daemon waits up to 15 s for Pi; the desktop request must outlast that. */
const STEER_REQUEST_TIMEOUT_MS = 20_000;

/** Allows three authenticated cloud HTTP legs and the bounded confirmation wait. */
const FORCE_STOP_TIMEOUT_MS = 480_000;

/** Bounds `cloud.submit`: the daemon exports the source, uploads its archive and starts the run before it answers. */
const CLOUD_SOURCE_UPLOAD_TIMEOUT_MS = 60 * 60_000;

/** Bounds `cloud.fetch` and `cloud.result_import`: the daemon downloads and verifies the result bundle before it answers. */
const CLOUD_RESULT_DOWNLOAD_TIMEOUT_MS = 60 * 60_000;
/** A GitHub control call refreshes credentials, mints an ID token, and calls the controller (60 s recv bound each). */
const CLOUD_GITHUB_TIMEOUT_MS = 180_000;
const CLOUD_WORK_STATUS_TIMEOUT_MS = 180_000;

/** Allows 600 s for browser sign-in, two 130 s HTTP auth requests, and slack. */
const CLOUD_LOGIN_TIMEOUT_MS = 900_000;

/**
 * Bounds `skills.stage`: the daemon fetches a git source (120 s at most), then runs four git steps (30 s each), before
 * it answers. Five minutes leaves room for the reply after that worst case.
 */
const SKILLS_STAGE_TIMEOUT_MS = 5 * 60_000;

/** `sessions.attach` / `sessions.detach`: whether this connection holds the single steer writer claim. */
export interface SessionClaim {
  task_id: string;
  session_id: string;
  writer: boolean;
}

/** `sessions.steer`: `queued` means Pi delivers it after its current tool calls, not that Pi read it. */
export interface SessionSteer {
  task_id: string;
  session_id: string;
  disposition: "handled" | "queued";
}

export class DaemonApi {
  constructor(private readonly session: DaemonSession) {}

  health(): Promise<DaemonHealth> {
    return this.session.request("health");
  }

  projectsList(): Promise<ProjectRow[]> {
    return this.session.request("projects.list");
  }

  projectsRegister(path: string): Promise<ProjectRow> {
    return this.session.request("projects.register", { path });
  }

  /** Archives a project so it no longer appears in the repository list. User-only. */
  async projectsRemove(projectId: string, idempotencyKey: string): Promise<ProjectRemoveResultWire> {
    return this.session.request("projects.remove", { project_id: realId(projectId), idempotency_key: idempotencyKey });
  }

  /** DPES-1105. A project's delivery defaults; `local-only` when none are saved. A daemon without the method rejects as a missing feature. */
  async projectsGetDefaults(projectId: string): Promise<ProjectDefaultsResultWire> {
    return this.session.request("projects.get_defaults", { project_id: realId(projectId) });
  }

  /** DPES-1105. Replaces a project's delivery defaults. A user-only method: the daemon refuses it without the approver secret. */
  async projectsSetDefaults(
    projectId: string,
    defaults: ProjectDefaultsWire,
    idempotencyKey: string,
  ): Promise<ProjectDefaultsResultWire> {
    return this.session.request("projects.set_defaults", {
      project_id: realId(projectId),
      ...defaults,
      idempotency_key: idempotencyKey,
    });
  }

  /**
   * DPES-692 (capability `projects`). The delivery and verification a task would get, each with the layer that decides it:
   * the task's own choice, then the project's saved defaults, then the machine-wide default. Omit a field the task did not choose.
   */
  async projectsEffectivePolicy(params: EffectivePolicyParams): Promise<EffectivePolicyResult> {
    return this.session.request("projects.effective_policy", {
      project_id: realId(params.project_id),
      ...(params.delivery === undefined ? {} : { delivery: params.delivery }),
      ...(params.verification === undefined ? {} : { verification: params.verification }),
      ...(params.agent === undefined ? {} : { agent: params.agent }),
      ...(params.work_class === undefined ? {} : { work_class: params.work_class }),
      ...(params.kind === undefined ? {} : { kind: params.kind }),
    });
  }

  tasksList(): Promise<TaskRecord[]> {
    return this.session.request("tasks.list");
  }

  async tasksGet(taskId: string): Promise<TaskRecord> {
    return this.session.request("tasks.get", { task_id: realId(taskId) });
  }

  async tasksRecentEvents(taskId: string): Promise<RecentTaskEventWire[]> {
    return this.session.request("tasks.recent_events", { task_id: realId(taskId) });
  }

  /**
   * DPES-673 (capability `tasks`). Pure and read-only: turns pasted text, a Jira key or a GitHub issue
   * reference into a draft work item to show for confirmation. Nothing is fetched or stored; over-limit
   * input (20 000 bytes, 200-character title, 20 criteria, 500 characters each) is refused with `invalid-params`.
   */
  intakeNormalize(input: string): Promise<IntakeNormalizeResult> {
    return this.session.request("intake.normalize", { input });
  }

  /** `tasks.submit` queues work; it does not prove an agent launched. */
  async tasksSubmit(idempotencyKey: string, contract: TaskSubmission): Promise<TaskRecord> {
    realIdFields(contract);
    return this.session.request("tasks.submit", {
      idempotency_key: idempotencyKey,
      contract: {
        ...contract,
        project_id: realId(contract.project_id),
        parent_id: contract.parent_id ? realId(contract.parent_id) : null,
        dependencies: contract.dependencies.map(realId),
      },
    });
  }

  /** The daemon acknowledges the request; process termination is separate. */
  async tasksCancel(taskId: string, idempotencyKey: string): Promise<TaskRecord> {
    return this.session.request("tasks.cancel", {
      task_id: realId(taskId),
      idempotency_key: idempotencyKey,
    });
  }

  /**
   * Escalates a Running task's stop: a best-effort attempt on verified local processes, or a request to stop a
   * placed cloud run and wait for confirmation. User-only.
   * A cloud task's call reaches the service, so send it on a connection of its own (`ConnectionManager.onSeparateConnection`).
   */
  async tasksForceStop(taskId: string, idempotencyKey: string): Promise<ForceStopResult> {
    const result = await this.session.request<ForceStopResult>("tasks.force_stop", {
      task_id: realId(taskId),
      idempotency_key: idempotencyKey,
    }, FORCE_STOP_TIMEOUT_MS);
    if (!isForceStopOutcome(result?.outcome) || typeof result.audit_recorded !== "boolean") {
      throw new DaemonError("protocol", "tasks.force_stop returned an unknown outcome");
    }
    return result;
  }

  /** Archives finished tasks (DPES-1106). The result lists only the ids this call newly archived. */
  async tasksArchive(taskIds: string[], idempotencyKey: string): Promise<{ archived: string[] }> {
    return this.session.request("tasks.archive", {
      task_ids: taskIds.map(realId),
      idempotency_key: idempotencyKey,
    });
  }

  /**
   * DPES-1108. Records the user's word that a finished task's committed work is not wanted, so it can be archived.
   * Deletes nothing: the branch stays. User-only. Conflict when the task is not finished.
   */
  async tasksDiscard(taskId: string, idempotencyKey: string): Promise<{ task_id: string; discarded: boolean }> {
    return this.session.request("tasks.discard", {
      task_id: realId(taskId),
      idempotency_key: idempotencyKey,
    });
  }

  /**
   * Starts a Queued task now, past the worker caps and the load gate. User-only. Conflict when the task is not queued,
   * the restart gate is closed, or something other than capacity (a dependency, an open question) holds it back.
   */
  async tasksForceStart(taskId: string, idempotencyKey: string): Promise<{ task_id: string; forced: boolean }> {
    return this.session.request("tasks.force_start", {
      task_id: realId(taskId),
      idempotency_key: idempotencyKey,
    });
  }

  /**
   * DPES-1106. Queues the user's message for the task's next run; a finished task is reopened and resumes its session. `delivery: "steer"` steers a running task instead (DPES-1133). User-only.
   * Conflict when the task is being verified, a question is open, the task cannot be resumed, or it already holds the most messages.
   * `images` (J2-01) are the pictures the message carries. They go only to a task waiting for its next message.
   */
  async tasksMessage(
    taskId: string,
    text: string,
    idempotencyKey: string,
    delivery?: TaskMessageDelivery,
    images?: readonly { mime_type: string; data: string }[],
  ): Promise<TaskMessageWire> {
    return this.session.request("tasks.message", {
      task_id: realId(taskId),
      text,
      idempotency_key: idempotencyKey,
      ...(delivery === undefined ? {} : { delivery }),
      ...(images === undefined || images.length === 0 ? {} : { images }),
    });
  }

  /** The skills a message to the task's worker can invoke with `/name`, sorted by name. */
  async tasksSkills(taskId: string): Promise<{ skills: SkillSummary[] }> {
    return this.session.request("tasks.skills", { task_id: realId(taskId) });
  }

  async tasksInterrupt(taskId: string, idempotencyKey: string): Promise<TaskInterruptWire> {
    return this.session.request("tasks.interrupt", {
      task_id: realId(taskId),
      idempotency_key: idempotencyKey,
    });
  }

  async tasksSteer(taskId: string, text: string, idempotencyKey: string): Promise<TaskSteerWire> {
    return this.session.request("tasks.steer", {
      task_id: realId(taskId),
      text,
      idempotency_key: idempotencyKey,
    });
  }

  async sessionsList(taskId: string | null): Promise<SessionEntry[]> {
    return this.session.request("sessions.list", { task_id: taskId === null ? null : realId(taskId) });
  }

  async sessionsGet(taskId: string, sessionId: string): Promise<SessionEntry> {
    return this.session.request("sessions.get", {
      task_id: realId(taskId),
      session_id: realId(sessionId),
    });
  }

  async sessionsEvents(taskId: string, sessionId: string, afterSequence?: number): Promise<SessionEventsPage> {
    return this.session.request("sessions.events", {
      task_id: realId(taskId),
      session_id: realId(sessionId),
      ...(afterSequence === undefined ? {} : { after_sequence: afterSequence }),
    });
  }

  /**
   * Read-only; `limit` defaults to 40 and is clamped to 100 by the daemon. Output is
   * best-effort redacted for common credential patterns, may still contain secrets, and is
   * kept in memory only.
   */
  async sessionsOutputTail(
    taskId: string,
    sessionId: string,
    options: { limit?: number; afterSequence?: number } = {},
  ): Promise<SessionOutputTail> {
    return this.session.request("sessions.output_tail", {
      task_id: realId(taskId),
      session_id: realId(sessionId),
      ...(options.limit === undefined ? {} : { limit: options.limit }),
      ...(options.afterSequence === undefined ? {} : { after_sequence: options.afterSequence }),
    });
  }

  /** Read-only; `after` is the previous page's `next_cursor`. */
  async sessionsThinking(sessionId: string, options: { after?: number; limit?: number } = {}): Promise<SessionThinkingPage> {
    return this.session.request("sessions.thinking", {
      session_id: realId(sessionId),
      ...(options.after === undefined ? {} : { after: options.after }),
      ...(options.limit === undefined ? {} : { limit: options.limit }),
    });
  }

  /** Read-only; `after` is the previous page's `next_cursor`. */
  async sessionsActivity(sessionId: string, options: { after?: number; limit?: number } = {}): Promise<SessionActivityPage> {
    return this.session.request("sessions.activity", {
      session_id: realId(sessionId),
      ...(options.after === undefined ? {} : { after: options.after }),
      ...(options.limit === undefined ? {} : { limit: options.limit }),
    });
  }

  /** User-only. Takes the steer writer claim if it is free; `writer: false` means another connection holds it. */
  async sessionsAttach(taskId: string, sessionId: string): Promise<SessionClaim> {
    return this.session.request("sessions.attach", {
      task_id: realId(taskId),
      session_id: realId(sessionId),
    });
  }

  /** User-only. Releases the claim; a no-op on the daemon when this connection does not hold it. */
  async sessionsDetach(taskId: string, sessionId: string): Promise<SessionClaim> {
    return this.session.request("sessions.detach", {
      task_id: realId(taskId),
      session_id: realId(sessionId),
    });
  }

  /** User-only. Refusals arrive as DaemonError; `steer-unconfirmed` means delivery is unknown. */
  async sessionsSteer(taskId: string, sessionId: string, message: string): Promise<SessionSteer> {
    return this.session.request(
      "sessions.steer",
      { task_id: realId(taskId), session_id: realId(sessionId), message },
      STEER_REQUEST_TIMEOUT_MS,
    );
  }

  approvalsList(): Promise<Approval[]> {
    return this.session.request("approvals.list");
  }

  /** Only approve/reject exist; there is no request-changes decision. */
  async approvalsResolve(approvalId: string, decision: ResolveDecision, idempotencyKey: string): Promise<Approval> {
    return this.session.request("approvals.resolve", {
      approval_id: realId(approvalId),
      decision,
      idempotency_key: idempotencyKey,
    });
  }

  async workspacesDiff(request: WorkspaceDiffRequest): Promise<WorkspaceDiff> {
    return this.session.request("workspaces.diff", {
      ...request,
      task_id: realId(request.task_id),
      ...(request.workspace_id === undefined ? {} : { workspace_id: realId(request.workspace_id) }),
    });
  }

  /** Approval alone never delivers; this is the separate delivery request. */
  async deliveryRequest(request: DeliveryRequest, idempotencyKey: string): Promise<DeliveryResult> {
    return this.session.request("delivery.request", {
      ...request,
      task_id: realId(request.task_id),
      approval_id: realId(request.approval_id),
      verification_run_id: realId(request.verification_run_id),
      ...(request.workspace_id === undefined ? {} : { workspace_id: realId(request.workspace_id) }),
      idempotency_key: idempotencyKey,
    });
  }

  /** Read-only scheduler capacity and queue view (`queue` capability); takes no parameters. */
  async queueSnapshot(): Promise<QueueSnapshotWire> {
    return parseQueueSnapshot(await this.session.request("queue.snapshot"));
  }

  /** Legal only for a Failed or VerificationFailed task within its retry or repair budget. */
  async tasksRetry(taskId: string, idempotencyKey: string): Promise<TaskRecord> {
    return this.session.request("tasks.retry", {
      task_id: realId(taskId),
      idempotency_key: idempotencyKey,
    });
  }

  agentsCapabilities(): Promise<AgentCapabilityEntry[]> {
    return this.session.request("agents.capabilities");
  }

  /** Cached host meters (capability `host`); the daemon never probes on the call. */
  hostMetrics(): Promise<HostMetricsWire> {
    return this.session.request("host.metrics");
  }

  /** The result is untyped wire JSON; the usage adapter validates it. */
  usageSummary(request: UsageSummaryRequest): Promise<unknown> {
    return this.session.request("usage.summary", request);
  }

  /** Cached figures from other AI tools' local session files; the daemon never runs a reader on the call. */
  usageLocalTools(request: LocalToolsWindowRequest): Promise<unknown> {
    return this.session.request("usage.localTools", request);
  }

  /** Opts this machine in or out of reading those files. Off clears the daemon's cached figures. */
  usageLocalToolsSetEnabled(request: LocalToolsSetEnabledRequest): Promise<unknown> {
    return this.session.request("usage.localTools.setEnabled", request);
  }

  /** Asks the background collector to refresh now (rate limited); the snapshot comes back at once. */
  usageLocalToolsRefresh(request: LocalToolsWindowRequest): Promise<unknown> {
    return this.session.request("usage.localTools.refresh", request);
  }

  async reviewRequestApproval(request: ReviewApprovalRequest, idempotencyKey: string): Promise<ReviewApprovalResult> {
    return this.session.request("review.request_approval", {
      ...request,
      task_id: realId(request.task_id),
      verification_run_id: realId(request.verification_run_id),
      ...(request.workspace_id === undefined ? {} : { workspace_id: realId(request.workspace_id) }),
      idempotency_key: idempotencyKey,
    });
  }

  async reviewEvidence(taskId: string, approvalId?: string, path?: string): Promise<ReviewEvidenceWire> {
    return this.session.request("review.evidence", {
      task_id: realId(taskId),
      ...(approvalId === undefined ? {} : { approval_id: realId(approvalId) }),
      ...(path === undefined ? {} : { path }),
    });
  }

  async reviewRequestChanges(
    approvalId: string,
    candidateCommit: string,
    feedback: string,
    idempotencyKey: string,
  ): Promise<ReviewChangesResult> {
    return this.session.request("review.request_changes", {
      approval_id: realId(approvalId),
      candidate_commit: realId(candidateCommit),
      feedback,
      idempotency_key: idempotencyKey,
    });
  }

  workstreamsList(state?: WorkstreamStateWire): Promise<WorkstreamListItemWire[]> {
    return this.session.request("workstreams.list", state === undefined ? {} : { state });
  }

  async workstreamsGet(workstreamId: string): Promise<WorkstreamDetailWire> {
    return this.session.request("workstreams.get", { workstream_id: realId(workstreamId) });
  }

  async workstreamsCreate(
    title: string,
    summary: string | undefined,
    idempotencyKey: string,
    repositories?: string[],
  ): Promise<WorkstreamWire> {
    return this.session.request("workstreams.create", {
      title,
      ...(summary === undefined ? {} : { summary }),
      ...(repositories === undefined ? {} : { repositories: repositories.map(realId) }),
      idempotency_key: idempotencyKey,
    });
  }

  async workstreamsUpdate(request: WorkstreamUpdateRequest, idempotencyKey: string): Promise<WorkstreamWire> {
    return this.session.request("workstreams.update", {
      ...request,
      workstream_id: realId(request.workstream_id),
      idempotency_key: idempotencyKey,
    });
  }

  async workstreamsAddRepository(request: WorkstreamRepositoryRequest, idempotencyKey: string): Promise<WorkstreamWire> {
    return this.session.request("workstreams.add_repository", {
      workstream_id: realId(request.workstream_id),
      project_id: realId(request.project_id),
      expected_revision: request.expected_revision,
      idempotency_key: idempotencyKey,
    });
  }

  async workstreamsRemoveRepository(request: WorkstreamRepositoryRequest, idempotencyKey: string): Promise<WorkstreamWire> {
    return this.session.request("workstreams.remove_repository", {
      workstream_id: realId(request.workstream_id),
      project_id: realId(request.project_id),
      expected_revision: request.expected_revision,
      idempotency_key: idempotencyKey,
    });
  }

  async workstreamsPrioritize(workstreamId: string, idempotencyKey: string): Promise<WorkstreamWire> {
    return this.session.request("workstreams.prioritize", {
      workstream_id: realId(workstreamId),
      idempotency_key: idempotencyKey,
    });
  }

  async workstreamsAddObjective(
    workstreamId: string,
    objective: { title: string; description?: string; gates?: GateDraft[] },
    idempotencyKey: string,
  ): Promise<ObjectiveWire> {
    return this.session.request("workstreams.add_objective", {
      ...objective,
      workstream_id: realId(workstreamId),
      idempotency_key: idempotencyKey,
    });
  }

  async workstreamsReviseObjective(request: WorkstreamReviseObjectiveRequest, idempotencyKey: string): Promise<ObjectiveWire> {
    return this.session.request("workstreams.revise_objective", {
      ...request,
      objective_id: realId(request.objective_id),
      idempotency_key: idempotencyKey,
    });
  }

  async workstreamsSetGate(request: WorkstreamSetGateRequest, idempotencyKey: string): Promise<ObjectiveWire> {
    return this.session.request("workstreams.set_gate", {
      ...request,
      objective_id: realId(request.objective_id),
      gate_id: realId(request.gate_id),
      ...(request.evidence_task_id === undefined ? {} : { evidence_task_id: realId(request.evidence_task_id) }),
      idempotency_key: idempotencyKey,
    });
  }

  async workstreamsLinkTask(
    workstreamId: string,
    taskId: string,
    objectiveId: string | undefined,
    idempotencyKey: string,
  ): Promise<WorkstreamTaskLinkWire> {
    return this.session.request("workstreams.link_task", {
      workstream_id: realId(workstreamId),
      task_id: realId(taskId),
      ...(objectiveId === undefined ? {} : { objective_id: realId(objectiveId) }),
      idempotency_key: idempotencyKey,
    });
  }

  async workstreamsUnlinkTask(workstreamId: string, taskId: string, idempotencyKey: string): Promise<{ removed: boolean }> {
    return this.session.request("workstreams.unlink_task", {
      workstream_id: realId(workstreamId),
      task_id: realId(taskId),
      idempotency_key: idempotencyKey,
    });
  }

  /** Queues a task and links it to the workstream (and objective) in one request; `contract` is `tasks.submit`'s. */
  async workstreamsAddTask(
    workstreamId: string,
    objectiveId: string | undefined,
    contract: TaskSubmission,
    idempotencyKey: string,
  ): Promise<WorkstreamPlanEditWire> {
    realIdFields(contract);
    return this.session.request("workstreams.add_task", {
      workstream_id: realId(workstreamId),
      ...(objectiveId === undefined ? {} : { objective_id: realId(objectiveId) }),
      contract: {
        ...contract,
        project_id: realId(contract.project_id),
        parent_id: contract.parent_id ? realId(contract.parent_id) : null,
        dependencies: contract.dependencies.map(realId),
      },
      idempotency_key: idempotencyKey,
    });
  }

  /** Replaces one task with 2 to 8 tasks, one per objective text. */
  async workstreamsSplitTask(
    workstreamId: string,
    taskId: string,
    objectives: string[],
    idempotencyKey: string,
  ): Promise<WorkstreamPlanEditWire> {
    return this.session.request("workstreams.split_task", {
      workstream_id: realId(workstreamId),
      task_id: realId(taskId),
      objectives,
      idempotency_key: idempotencyKey,
    });
  }

  /** Replaces 2 to 8 tasks of one project and kind with one task. */
  async workstreamsCombineTasks(
    workstreamId: string,
    taskIds: string[],
    objective: string,
    idempotencyKey: string,
  ): Promise<WorkstreamPlanEditWire> {
    return this.session.request("workstreams.combine_tasks", {
      workstream_id: realId(workstreamId),
      task_ids: taskIds.map(realId),
      objective,
      idempotency_key: idempotencyKey,
    });
  }

  /** Cancels a not-yet-started task, then unlinks it; a finished task is only unlinked. */
  async workstreamsRemoveTask(workstreamId: string, taskId: string, idempotencyKey: string): Promise<WorkstreamRemoveTaskWire> {
    return this.session.request("workstreams.remove_task", {
      workstream_id: realId(workstreamId),
      task_id: realId(taskId),
      idempotency_key: idempotencyKey,
    });
  }

  /** Replaces the task with a copy that runs on `agent`. */
  async workstreamsReassignTask(
    workstreamId: string,
    taskId: string,
    agent: string,
    modelSelection: ModelSelectionWire | undefined,
    idempotencyKey: string,
  ): Promise<WorkstreamPlanEditWire> {
    if (modelSelection !== undefined) realIdFields(modelSelection);
    return this.session.request("workstreams.reassign_task", {
      workstream_id: realId(workstreamId),
      task_id: realId(taskId),
      agent: realId(agent),
      ...(modelSelection === undefined ? {} : { model_selection: modelSelection }),
      idempotency_key: idempotencyKey,
    });
  }

  /** Replaces the task with a copy under the changed policy fields; the daemon refuses an empty patch. */
  async workstreamsSetTaskPolicy(
    workstreamId: string,
    taskId: string,
    patch: WorkstreamTaskPolicyPatch,
    idempotencyKey: string,
  ): Promise<WorkstreamPlanEditWire> {
    const fields = Object.fromEntries(Object.entries(patch).filter(([, value]) => value !== undefined));
    return this.session.request("workstreams.set_task_policy", {
      workstream_id: realId(workstreamId),
      task_id: realId(taskId),
      ...fields,
      idempotency_key: idempotencyKey,
    });
  }

  /**
   * M7-08. Records the message and starts a turn; the turn can still fail (e.g. `runtime_unavailable`).
   * `selection` is omitted unless the caller has one, so an older daemon sees the request it always did.
   * `images` and `files` are omitted when empty, for the same reason.
   */
  async conversationsSend(
    target: ConversationWireTarget,
    text: string,
    idempotencyKey: string,
    selection?: ConversationSelectionWire,
    permission?: PermissionLevelWire,
    mode?: ModeSelectionWire,
    delivery?: SendDelivery,
    images?: readonly { mime_type: string; data: string }[],
    files?: readonly { name: string; data: string }[],
  ): Promise<ConversationSendResult> {
    return this.session.request("conversations.send", {
      target: realTarget(target),
      text,
      idempotency_key: idempotencyKey,
      ...(selection === undefined ? {} : { selection }),
      // Sent only when the daemon advertises `permission_levels`: an older daemon rejects unknown fields.
      ...(permission === undefined ? {} : { permission }),
      // Sent only when the daemon advertises `chat_modes`. The daemon refuses both `permission` and `mode` together.
      ...(mode === undefined ? {} : { mode }),
      ...(delivery === undefined ? {} : { delivery }),
      ...(images === undefined || images.length === 0 ? {} : { images }),
      ...(files === undefined || files.length === 0 ? {} : { files }),
    });
  }

  /** Cursor read; there is no push stream. Omit `afterSequence` to read from the start. */
  async conversationsGet(
    target: ConversationWireTarget,
    afterSequence?: number,
    epoch?: string,
    options?: { limit?: number; metadataOnLastPage?: boolean },
  ): Promise<ConversationWirePage> {
    return this.session.request("conversations.get", {
      target: realTarget(target),
      ...(afterSequence === undefined ? {} : { after_sequence: afterSequence }),
      ...(epoch === undefined ? {} : { epoch }),
      ...(options?.limit === undefined ? {} : { limit: options.limit }),
      ...(options?.metadataOnLastPage === undefined ? {} : { metadata_on_last_page: options.metadataOnLastPage }),
    });
  }

  /** The bytes of one image a message carries. History reads carry metadata only, so each image is read by id. */
  async conversationsAttachment(attachmentId: string): Promise<ConversationAttachmentResult> {
    return this.session.request("conversations.attachment", { attachment_id: realId(attachmentId) });
  }

  async conversationsCancel(
    target: ConversationWireTarget,
    turnId: string,
    idempotencyKey: string,
  ): Promise<ConversationCancelResult> {
    return this.session.request("conversations.cancel", {
      target: realTarget(target),
      turn_id: realId(turnId),
      idempotency_key: idempotencyKey,
    });
  }

  async conversationsInterrupt(
    target: ConversationWireTarget,
    turnId: string,
    idempotencyKey: string,
  ): Promise<ConversationInterruptResult> {
    return this.session.request("conversations.interrupt", {
      target: realTarget(target),
      turn_id: realId(turnId),
      idempotency_key: idempotencyKey,
    });
  }

  async conversationsSteer(
    target: ConversationWireTarget,
    turnId: string,
    text: string,
    idempotencyKey: string,
    selection?: ConversationSelectionWire,
    permission?: PermissionLevelWire,
    mode?: ModeSelectionWire,
  ): Promise<ConversationSteerResult> {
    return this.session.request("conversations.steer", {
      target: realTarget(target),
      turn_id: realId(turnId),
      text,
      idempotency_key: idempotencyKey,
      ...(selection === undefined ? {} : { selection }),
      ...(permission === undefined ? {} : { permission }),
      ...(mode === undefined ? {} : { mode }),
    });
  }

  /** DPES-1105. Permanently deletes one conversation's history; refused with `conversation-busy` while a reply runs. */
  async conversationsClear(target: ConversationWireTarget, idempotencyKey: string): Promise<ConversationClearResult> {
    return this.session.request("conversations.clear", {
      target: realTarget(target),
      idempotency_key: idempotencyKey,
    });
  }

  /**
   * Stores the composer selection this conversation's automatic replies run at. Sends only the choices the caller has;
   * the daemon refuses `permission` and `mode` together.
   */
  async conversationsSetComposer(
    target: ConversationWireTarget,
    selection?: ConversationSelectionWire,
    permission?: PermissionLevelWire,
    mode?: ModeSelectionWire,
  ): Promise<{ ok: boolean; scope: string }> {
    return this.session.request("conversations.set_composer", {
      target: realTarget(target),
      ...(selection === undefined ? {} : { selection }),
      ...(permission === undefined ? {} : { permission }),
      ...(mode === undefined ? {} : { mode }),
    });
  }

  /** The skills a message to this conversation can invoke with `/name`, sorted by name. */
  async conversationsSkills(target: ConversationWireTarget): Promise<{ skills: SkillSummary[] }> {
    return this.session.request("conversations.skills", { target: realTarget(target) });
  }

  /**
   * DPES-1105. Approves or rejects one proposed action. The daemon answers with the proposal as it now stands,
   * which may be `failed` with an `error_code` when the approved change could not be applied.
   */
  async actionsResolve(
    proposalId: string,
    decision: "approve" | "reject",
    digest: string,
    idempotencyKey: string,
  ): Promise<ActionsResolveWire> {
    return this.session.request("actions.resolve", {
      proposal_id: realId(proposalId),
      decision,
      digest,
      idempotency_key: idempotencyKey,
    });
  }

  /**
   * DPES-1105. Every pending proposal across all conversations, newest first. A read only: nothing is decided here.
   * An older daemon has no such method or capability, so that reads as nothing pending, never as a failure.
   */
  async actionsPending(): Promise<ActionsPendingWire> {
    try {
      return await this.session.request("actions.pending", {});
    } catch (error) {
      if (isMissingFeature(asDaemonError(error))) return { proposals: [], more: false };
      throw error;
    }
  }

  /**
   * DPES-1105. The machine load limits and the live state of the gate that holds new task starts. A read only.
   * A daemon without the `settings` capability rejects it as a missing feature, which callers read as "not available".
   */
  settingsGet(): Promise<SettingsWire> {
    return this.session.request("settings.get", {});
  }

  /**
   * DPES-1105. Changes some of the load limits and answers with `settings.get` as it now stands. A user-only method:
   * the daemon refuses it unless this session proved the approver secret. The new limits apply from the next sample.
   */
  settingsSet(patch: Partial<LoadLimitsWire>, idempotencyKey: string): Promise<SettingsWire> {
    return this.session.request("settings.set", { idempotency_key: idempotencyKey, load: patch });
  }

  /**
   * DPES-1105 Phase 3. Changes the supervision or wake-limit groups. Only the groups present are sent: a group
   * must name at least one field. User-only, like `settingsSet`.
   */
  settingsSetGroups(
    patch: Pick<SettingsPatchWire, "supervision" | "wake_limits" | "chat_pr_delivery" | "autonomous_actions" | "mcp" | "home_directory" | "dispatch_defaults" | "orchestrator_rules" | "retention" | "unattended_pr_tasks" | "unattended_full_permission" | "default_task_permission" | "worker_limits" | "auto_create_pull_requests" | "question_stance" | "cloud_overflow" | "cloud_defaults">,
    idempotencyKey: string,
  ): Promise<SettingsWire> {
    return this.session.request("settings.set", { idempotency_key: idempotencyKey, ...patch });
  }

  /** DPES-1220. What Motif keeps on this machine: the database, each record kind, each orchestrator and the worktrees. A read. */
  storageUsage(): Promise<StorageUsageReport> {
    return this.session.request("storage.usage", {});
  }

  /** DPES-1220. Measures again, then answers the fresh report. A read. */
  storageUsageRefresh(): Promise<StorageUsageReport> {
    return this.session.request("storage.usage.refresh", {});
  }

  /** DPES-1220. What the proposed retention would remove now. Removes nothing. */
  storagePreview(retention: RetentionSettings): Promise<StoragePreviewReport> {
    return this.session.request("storage.preview", { retention });
  }

  /** DPES-1220. One pruning pass with the saved retention, now. */
  storageCleanup(): Promise<StorageCleanupReport> {
    return this.session.request("storage.cleanup", {});
  }

  /** DPES-1105 Phase 3. Monitoring mode, paused scopes and unseen counts. A read; needs the `monitoring` capability. */
  monitoringGet(): Promise<MonitoringWire> {
    return this.session.request("monitoring.get", {});
  }

  /** DPES-1105 Phase 3. Sets the monitoring mode and answers with `monitoring.get` as it now stands. User-only. */
  monitoringSet(mode: string, idempotencyKey: string): Promise<MonitoringWire> {
    return this.session.request("monitoring.set", { idempotency_key: idempotencyKey, mode });
  }

  /** DPES-1105 Phase 3. Marks a scope's wake records seen. Changes no decision, so it is not user-only. */
  async monitoringAck(target: ConversationWireTarget, idempotencyKey: string): Promise<MonitoringAckWire> {
    return this.session.request("monitoring.ack", { idempotency_key: idempotencyKey, target: realTarget(target) });
  }

  /** DPES-1105 Phase 5b. The return brief for the away window, or `brief: null`. A read; needs `standing_approvals`. */
  briefGet(): Promise<BriefResultWire> {
    return this.session.request("monitoring.brief", {});
  }

  /** DPES-1105 Phase 5b. Marks the closed brief seen. Changes no decision and deletes no data, so it is not user-only. */
  briefAck(idempotencyKey: string): Promise<BriefAckWire> {
    return this.session.request("monitoring.brief_ack", { idempotency_key: idempotencyKey });
  }

  /** DPES-1105 Phase 4. Hides one decision until a date (`YYYY-MM-DD`). User-only; needs the `holds` capability. */
  async holdsSet(subjectKind: string, subjectId: string, until: string, idempotencyKey: string): Promise<HoldResultWire> {
    return this.session.request("holds.set", {
      subject_kind: subjectKind,
      subject_id: realId(subjectId),
      until,
      idempotency_key: idempotencyKey,
    });
  }

  /** DPES-1105 Phase 4. Ends a hold before its date. User-only. */
  async holdsRelease(holdId: string, idempotencyKey: string): Promise<HoldResultWire> {
    return this.session.request("holds.release", { hold_id: realId(holdId), idempotency_key: idempotencyKey });
  }

  /** DPES-1105 Phase 4. The holds in force now. A read. */
  async holdsList(): Promise<HoldsListWire> {
    return this.session.request("holds.list", {});
  }

  /** DPES-1108. Every open question for the user, oldest first. A read; needs `holds`. */
  async decisionsList(): Promise<QuestionsListWire> {
    return this.session.request("decisions.list", {});
  }

  async decisionsRecent(): Promise<QuestionsListWire> {
    return this.session.request("decisions.recent", {});
  }

  /** DPES-1108. Answers a question with the user's exact words, sent as typed. User-only. */
  async decisionsAnswer(questionId: string, answer: string, idempotencyKey: string): Promise<QuestionResultWire> {
    return this.session.request("decisions.answer", { question_id: realId(questionId), answer, idempotency_key: idempotencyKey });
  }

  async decisionsAmend(questionId: string, answer: string, idempotencyKey: string): Promise<QuestionResultWire> {
    return this.session.request("decisions.amend", { question_id: realId(questionId), answer, idempotency_key: idempotencyKey });
  }

  async decisionsRetract(questionId: string, idempotencyKey: string): Promise<QuestionResultWire> {
    return this.session.request("decisions.retract", { question_id: realId(questionId), idempotency_key: idempotencyKey });
  }

  /** DPES-1108. Defers a question until a date (`YYYY-MM-DD`); it stays open. User-only. */
  async decisionsDefer(questionId: string, until: string, idempotencyKey: string): Promise<QuestionResultWire> {
    return this.session.request("decisions.defer", { question_id: realId(questionId), until, idempotency_key: idempotencyKey });
  }

  /** DPES-1108. Closes a question that became moot, with evidence text. User-only. */
  async decisionsReconcile(questionId: string, evidence: string, idempotencyKey: string): Promise<QuestionResultWire> {
    return this.session.request("decisions.reconcile", { question_id: realId(questionId), evidence, idempotency_key: idempotencyKey });
  }

  /** DPES-1105 Phase 4c. The pull requests the daemon watches. A read; needs `landing`. */
  async pullsList(): Promise<PullsListWire> {
    return this.session.request("pulls.list", {});
  }

  /** DPES-1105 Phase 4c. Reads one task's pull request again. A read; the daemon allows it once per 10 seconds per task. */
  async pullsRefresh(taskId: string): Promise<PullsRefreshWire> {
    return this.session.request("pulls.refresh", { task_id: realId(taskId) });
  }

  /** DPES-852. The review feedback the daemon last read for each delivered pull request. A read; needs `landing`. */
  async pullsFeedback(): Promise<PullsFeedbackWire> {
    return this.session.request("pulls.feedback", {});
  }

  /** DPES-1105 Phase 5. The standing approvals and the limits for a new one. A read; needs `standing_approvals`. */
  async grantsList(includeEnded = true): Promise<GrantsListWire> {
    return this.session.request("grants.list", { include_ended: includeEnded, limit: 50 });
  }

  /** DPES-1105 Phase 5. Creates one standing approval. User-only. */
  async grantsCreate(params: GrantsCreateParams, idempotencyKey: string): Promise<GrantCreateResultWire> {
    realId(params.scope.id);
    return this.session.request("grants.create", { ...params, idempotency_key: idempotencyKey });
  }

  /** DPES-1105 Phase 5. Ends a standing approval now. User-only. */
  async grantsRevoke(grantId: string, idempotencyKey: string): Promise<GrantRevokeResultWire> {
    return this.session.request("grants.revoke", { grant_id: realId(grantId), idempotency_key: idempotencyKey });
  }

  /** Soft-deletes a standing approval (revoking first if active). User-only. */
  async grantsDelete(grantId: string, idempotencyKey: string): Promise<GrantDeleteResultWire> {
    return this.session.request("grants.delete", { grant_id: realId(grantId), idempotency_key: idempotencyKey });
  }

  /** Time-bound CLI permissions and guarded CLI policy. A read; needs `cli_permissions`. */
  async cliPermissionsList(includeEnded = true, limit = 50): Promise<CliGrantsListWire> {
    return this.session.request("cli_permissions.list", { include_ended: includeEnded, limit });
  }

  /** Grants one CLI for a duration and scope. User-only. */
  async cliPermissionsGrant(params: CliGrantsGrantParams): Promise<CliGrantsGrantResultWire> {
    if (params.scope.kind === "project") realId(params.scope.id);
    return this.session.request("cli_permissions.grant", params);
  }

  /** Revokes a CLI permission grant immediately. User-only. */
  async cliPermissionsRevoke(grantId: string, idempotencyKey: string): Promise<CliGrantsRevokeResultWire> {
    return this.session.request("cli_permissions.revoke", { grant_id: realId(grantId), idempotency_key: idempotencyKey });
  }

  /** Lists the MCP servers the user configured (capability `mcp_servers`). A read: header and environment values are never returned, only their names. */
  async mcpServersList(): Promise<McpServersListWire> {
    return this.session.request("mcp_servers.list");
  }

  /** Adds an MCP server at machine or project scope. Header and environment values are sent once. User-only. */
  async mcpServersAdd(params: McpServersAddParams): Promise<McpServersAddResultWire> {
    if (params.scope.kind === "project") realId(params.scope.id);
    return this.session.request("mcp_servers.add", params);
  }

  /** Turns one MCP server on or off. User-only. */
  async mcpServersSetEnabled(serverId: string, enabled: boolean, idempotencyKey: string): Promise<McpServersSetEnabledResultWire> {
    return this.session.request("mcp_servers.set_enabled", { server_id: realId(serverId), enabled, idempotency_key: idempotencyKey });
  }

  /** Removes one MCP server and the secret values it holds. User-only. */
  async mcpServersRemove(serverId: string, idempotencyKey: string): Promise<McpServersRemoveResultWire> {
    return this.session.request("mcp_servers.remove", { server_id: realId(serverId), idempotency_key: idempotencyKey });
  }

  /** Lists the MCP servers other AI tools on this computer configure: names and transports only. User-only. */
  async mcpServersDiscover(): Promise<McpServersDiscoverResultWire> {
    return this.session.request("mcp_servers.discover");
  }

  /**
   * Creates a cloud run for a task; the daemon derives every other submit value. User-only; needs `cloud`. The daemon
   * owns the request id: a retry sends the same task.
   * Send it on a connection of its own (`ConnectionManager.onSeparateConnection`): the daemon answers only after the upload.
   */
  async cloudSubmit(params: CloudSubmitParams): Promise<CloudSubmitReceiptWire> {
    realId(params.task_id);
    if (params.assignment_id) realId(params.assignment_id);
    return this.session.request("cloud.submit", params, CLOUD_SOURCE_UPLOAD_TIMEOUT_MS);
  }

  /** Owner-only standalone work. A result can take a signed storage transfer to verify. */
  async cloudWork<K extends keyof CloudWorkCalls>(method: K, params: CloudWorkCalls[K]["params"]): Promise<CloudWorkCalls[K]["result"]> {
    if ("reference" in params) realId(params.reference.run_id);
    const timeout = method === "cloud.work_submit" ? CLOUD_SOURCE_UPLOAD_TIMEOUT_MS
      : method === "cloud.work_result" || method === "cloud.work_save" ? CLOUD_RESULT_DOWNLOAD_TIMEOUT_MS
        : method === "cloud.work_status" ? CLOUD_WORK_STATUS_TIMEOUT_MS
          : undefined;
    return this.session.request(method, params, timeout);
  }

  /** One cloud run's status. A read; needs `cloud`. */
  async cloudStatus(runId: string): Promise<CloudRunViewWire> {
    return this.session.request("cloud.status", { run_id: realId(runId) });
  }

  /** One log page from `cursor`. A read; needs `cloud`. */
  async cloudLogs(runId: string, cursor?: string, limit?: number): Promise<CloudLogsWire> {
    return this.session.request("cloud.logs", { run_id: realId(runId), cursor, limit });
  }

  /** Cancels a cloud run. User-only; needs `cloud`. */
  async cloudCancel(runId: string): Promise<CloudRunViewWire> {
    return this.session.request("cloud.cancel", { run_id: realId(runId) });
  }

  /** Exports a commit and its task file into `out_dir`. User-only; needs `cloud`. */
  async cloudSourceExport(params: CloudSourceExportParams): Promise<CloudSourceExportWire> {
    return this.session.request("cloud.source_export", params);
  }

  /**
   * Downloads a finished run's verified result into `outDir`. User-only; needs `cloud`.
   * Send it on a connection of its own (`ConnectionManager.onSeparateConnection`).
   */
  async cloudFetch(runId: string, outDir: string): Promise<CloudFetchWire> {
    return this.session.request("cloud.fetch", { run_id: realId(runId), out_dir: outDir }, CLOUD_RESULT_DOWNLOAD_TIMEOUT_MS);
  }

  /**
   * Imports a finished run's result as a local review branch in `repo`. User-only; needs `cloud`.
   * Send it on a connection of its own (`ConnectionManager.onSeparateConnection`).
   */
  async cloudResultImport(runId: string, repo: string): Promise<CloudResultImportWire> {
    return this.session.request("cloud.result_import", { run_id: realId(runId), repo }, CLOUD_RESULT_DOWNLOAD_TIMEOUT_MS);
  }

  /** `cloud.github.status`: whether GitHub sign-in is available here, and the connected login. A read; needs `cloud`. */
  async cloudGithubStatus(): Promise<CloudGithubStatusWire> {
    return this.session.request("cloud.github.status", {}, CLOUD_GITHUB_TIMEOUT_MS);
  }

  /** Starts GitHub sign-in for cloud agents. User-only; needs `cloud`. Send it on a connection of its own. */
  async cloudGithubConnect(): Promise<CloudGithubAuthorizationWire> {
    return this.session.request("cloud.github.connect", {}, CLOUD_GITHUB_TIMEOUT_MS);
  }

  /** One poll of a pending GitHub sign-in. User-only; needs `cloud`. Send it on a connection of its own. */
  async cloudGithubPoll(flowId: string): Promise<CloudGithubPollWire> {
    return this.session.request("cloud.github.poll", { flow_id: realId(flowId) }, CLOUD_GITHUB_TIMEOUT_MS);
  }

  /** Revokes the GitHub grant at GitHub and deletes it. User-only; needs `cloud`. Send it on a connection of its own. */
  async cloudGithubDisconnect(): Promise<CloudGithubRevocationWire> {
    return this.session.request("cloud.github.disconnect", {}, CLOUD_GITHUB_TIMEOUT_MS);
  }

  /**
   * `cloud.check_sign_in`: deterministic check of this machine's Google Cloud sign-in. User-only; needs `cloud`.
   * Send it on a connection of its own (`ConnectionManager.onSeparateConnection`) so a slow gcloud or ADC probe
   * cannot block event delivery or unrelated requests.
   */
  async cloudCheckSignIn(): Promise<CloudSignInCheckWire> {
    return this.session.request("cloud.check_sign_in", {}, CLOUD_GITHUB_TIMEOUT_MS);
  }

  /** Opens browser sign-in and returns verified status. Approver-only; use a separate connection. */
  async cloudLogin(): Promise<CloudSignInCheckWire> {
    return this.session.request("cloud.login", {}, CLOUD_LOGIN_TIMEOUT_MS);
  }

  /** Skills on this machine: every skill root, the skills in each, and the install history. A read; needs `skills`. */
  async skillsList(): Promise<SkillsListWire> {
    return this.session.request("skills.list");
  }

  /**
   * Stages a local folder or a git commit for review. User-only; needs `skills`. A git source is fetched before the
   * daemon answers, so the request waits for it.
   */
  async skillsStage(source: SkillSourceWire, targets: string[]): Promise<SkillStageWire> {
    return this.session.request("skills.stage", { source, targets: targets.map(realId) }, SKILLS_STAGE_TIMEOUT_MS);
  }

  /** Installs a staged copy. User-only; needs `skills`. `overwrite` replaces a same-named skill the stage conflicts with. */
  async skillsInstall(stageId: string, overwrite: boolean, idempotencyKey: string): Promise<SkillInstallWire> {
    return this.session.request("skills.install", { stage_id: realId(stageId), overwrite, idempotency_key: idempotencyKey });
  }

  /** Removes one skill folder from an install-target root. User-only; needs `skills`. */
  async skillsUninstall(rootId: string, name: string, idempotencyKey: string): Promise<SkillUninstallWire> {
    return this.session.request("skills.uninstall", { root_id: realId(rootId), name, idempotency_key: idempotencyKey });
  }

  /** Drops a staged copy without installing it. User-only; needs `skills`. */
  async skillsDiscard(stageId: string): Promise<Record<string, never>> {
    return this.session.request("skills.discard", { stage_id: realId(stageId) });
  }

  /** DPES-1108 phase 6. One memory document with its archive and limits. A read; needs `standing_approvals`. */
  async memoryList(kind: MemoryKindWire, scope: string): Promise<MemoryListWire> {
    return this.session.request("memory.list", { kind, scope: realScope(scope) });
  }

  /** DPES-1108 phase 6. Adds, changes or confirms one entry by key. User-only. */
  async memorySet(kind: MemoryKindWire, scope: string, key: string, text: string, idempotencyKey: string): Promise<MemorySetWire> {
    return this.session.request("memory.set", { kind, scope: realScope(scope), key, text, idempotency_key: idempotencyKey });
  }

  /** DPES-1108 phase 6. Moves one entry to the archive. User-only. */
  async memoryRemove(kind: MemoryKindWire, scope: string, key: string, idempotencyKey: string): Promise<MemoryRemoveWire> {
    return this.session.request("memory.remove", { kind, scope: realScope(scope), key, idempotency_key: idempotencyKey });
  }

  /** DPES-1108 phase 6. Puts one archived entry back. User-only. */
  async memoryRestore(archiveId: number, idempotencyKey: string): Promise<MemoryRestoreWire> {
    return this.session.request("memory.restore", { archive_id: archiveId, idempotency_key: idempotencyKey });
  }

  /** DPES-1108. One owner's index, limits and a page of its archive, with no bodies. A read; needs `standing_approvals`. */
  async knowledgeList(owner: KnowledgeOwner, archiveBeforeId?: number): Promise<KnowledgeListWire> {
    return this.session.request("knowledge.list", {
      ...knowledgeOwnerFields(owner),
      ...(archiveBeforeId === undefined ? {} : { archive_before_id: archiveBeforeId }),
    });
  }

  /** DPES-1108. One document with its body. A read; needs `standing_approvals`. */
  async knowledgeGet(owner: KnowledgeOwner, key: string): Promise<KnowledgeGetWire> {
    return this.session.request("knowledge.get", { ...knowledgeOwnerFields(owner), key });
  }

  /** DPES-1108. Adds, changes or confirms one document by key. User-only. A refusal comes back as an outcome. */
  async knowledgeSet(owner: KnowledgeOwner, document: KnowledgeDocumentInputWire, idempotencyKey: string): Promise<KnowledgeSetWire> {
    return this.session.request("knowledge.set", {
      ...knowledgeOwnerFields(owner),
      key: document.key,
      kind: document.kind,
      title: document.title,
      summary: document.summary,
      body: document.body,
      idempotency_key: idempotencyKey,
    });
  }

  /** DPES-1108. Confirms one document as still true, which starts its stale clock again. User-only. */
  async knowledgeConfirm(owner: KnowledgeOwner, key: string, idempotencyKey: string): Promise<KnowledgeConfirmWire> {
    return this.session.request("knowledge.confirm", { ...knowledgeOwnerFields(owner), key, idempotency_key: idempotencyKey });
  }

  /** DPES-1108. Moves one document to the archive. User-only. */
  async knowledgeRemove(owner: KnowledgeOwner, key: string, idempotencyKey: string): Promise<KnowledgeRemoveWire> {
    return this.session.request("knowledge.remove", { ...knowledgeOwnerFields(owner), key, idempotency_key: idempotencyKey });
  }

  /** DPES-1108. Puts one archived document back, as confirmed now. A repository's archive is named by its `project_id`; a workstream's needs none. User-only. */
  async knowledgeRestore(archiveId: number, idempotencyKey: string, owner?: KnowledgeOwner): Promise<KnowledgeRestoreWire> {
    return this.session.request("knowledge.restore", {
      archive_id: archiveId,
      ...(owner?.kind === "repository" ? { project_id: realId(owner.id) } : {}),
      idempotency_key: idempotencyKey,
    });
  }

  /** M7-09. Per-model efforts; a cold catalog answers state `unknown` ("retry shortly"). */
  agentsCatalog(): Promise<AgentCatalogEntry[]> {
    return this.session.request("agents.catalog");
  }

  /**
   * DPES-1105. The one billable Copilot sign-in check: the daemon runs a single cheapest-model call
   * only when asked, caches the result for the session, and returns it as text. `force` runs it again.
   */
  agentsCopilotSignInCheck(force = false): Promise<CopilotSignInRecord> {
    return this.session.request("agents.check_copilot_sign_in", { force });
  }

  /** DPES-1234. Read OMP provider sign-in statuses (`get_login_providers`). */
  agentsCheckSignIn(provider?: string): Promise<CheckSignInResponse> {
    return this.session.request("agents.check_sign_in", provider ? { provider } : {});
  }

  /**
   * DPES-1234. Start OMP interactive provider login flow; OMP stores credentials in its agent.db. The daemon waits up
   * to 60 s for OMP to open the sign-in page, so this call waits a little longer than that.
   */
  agentsLogin(provider: string): Promise<LoginResponse> {
    return this.session.request("agents.login", { provider }, 65_000);
  }

  /** DPES-696. Starts one harness check in the background; spends agent usage, so call it only on a user press. */
  async agentsHarnessCheck(agent: string): Promise<HarnessCheckRecord> {
    return this.session.request("agents.harness_check", { agent: realId(agent) });
  }

  /** DPES-696. Latest harness check for an agent; free and read-only, never starts a run. */
  async agentsHarnessCheckStatus(agent: string): Promise<HarnessCheckRecord> {
    return this.session.request("agents.harness_check_status", { agent: realId(agent) });
  }

  /** DPES-677 (capability `agents`). A broken settings file reads as state `invalid_configuration`, never an error. */
  settingsWorkClassesGet(): Promise<WorkClassesWire> {
    return this.session.request("settings.workClasses.get");
  }

  /** DPES-677. Replaces the whole set; checks every class's model and effort against the live catalog and writes nothing when one is refused. */
  async settingsWorkClassesSet(classes: WorkClassInput[]): Promise<WorkClassesSaveResult> {
    realIdFields(classes);
    return this.session.request("settings.workClasses.set", { classes });
  }

  /** At least one of model and effort is required by the daemon. */
  async agentsValidateSelection(agent: string, selection: ModelSelectionWire): Promise<SelectionCheck> {
    return this.session.request("agents.validate_selection", {
      agent: realId(agent),
      ...(selection.model === undefined ? {} : { model: selection.model }),
      ...(selection.effort === undefined ? {} : { effort: selection.effort }),
    });
  }

  /** Lists Jira projects visible to the user's configured Jira CLI/session. User-only. */
  workflowsJiraProjects(): Promise<WorkflowsJiraProjectsWire> {
    return this.session.request("workflows.jira.projects", {}, 30_000);
  }

  /** Reads issue types and required fields for one Jira project. User-only. */
  workflowsJiraProjectMetadata(projectKey: string, issueType?: string): Promise<WorkflowsJiraProjectMetadataWire> {
    return this.session.request(
      "workflows.jira.project_metadata",
      {
        project_key: projectKey,
        ...(issueType === undefined ? {} : { issue_type: issueType }),
      },
      50_000,
    );
  }

  /** Reads pinned default-branch files from GitHub for Jira drafting context. User-only. */
  workflowsJiraCodeContext(repo: string, paths?: string[]): Promise<WorkflowsJiraCodeContextWire> {
    return this.session.request(
      "workflows.jira.code_context",
      {
        repo,
        ...(paths === undefined ? {} : { paths }),
      },
      150_000,
    );
  }

  /** Publishes an approved batch of Jira work items. User-only. */
  workflowsJiraPublish(params: WorkflowsJiraPublishParams): Promise<WorkflowsJiraPublishResultWire> {
    const deadlineMs = Math.max(90_000, params.items.length * 70_000 + 15_000);
    return this.session.request("workflows.jira.publish", params, deadlineMs);
  }

  /** Starts an incremental fleet-wide lesson capture sweep. User-only. */
  workflowsCaptureLessonsRun(idempotencyKey: string): Promise<WorkflowsCaptureLessonsResultWire> {
    return this.session.request("workflows.capture_lessons.run", { idempotency_key: idempotencyKey }, 60_000);
  }

  /** Starts a fleet-wide audit of saved lessons and creates a pending batch for Review. User-only. */
  workflowsLessonsAuditStart(idempotencyKey: string): Promise<LessonAuditBatchWire> {
    return this.session.request("workflows.lessons_audit.start", { idempotency_key: idempotencyKey }, 60_000);
  }

  /** Returns the currently pending lesson audit batch, if any. User-only. */
  workflowsLessonsAuditPending(): Promise<WorkflowsLessonsAuditPendingWire> {
    return this.session.request("workflows.lessons_audit.pending", {});
  }

  /** Applies one user-approved batch of lesson audit decisions. User-only. */
  async workflowsLessonsAuditApply(params: LessonAuditApplyParams): Promise<LessonAuditApplyResultWire> {
    return this.session.request(
      "workflows.lessons_audit.apply",
      {
        idempotency_key: params.idempotency_key,
        batch_id: realId(params.batch_id),
        decisions: params.decisions.map((decision) => ({ ...decision, scope: realScope(decision.scope) })),
      },
      60_000,
    );
  }
}


function realTarget(target: ConversationWireTarget): ConversationWireTarget {
  return target.kind === "global" ? target : { kind: "workstream", workstream_id: realId(target.workstream_id) };
}

const UNCONFIRMED_REASONS: readonly string[] = [
  "identity_unverifiable", "kill_survivors", "local_stop_unverified", "owner_not_live", "cloud_stop_pending", "cloud_unreachable",
];

function isForceStopOutcome(value: unknown): value is ForceStopOutcome {
  if (typeof value !== "object" || value === null) return false;
  const { proof, reason, detail } = value as Record<string, unknown>;
  if (proof === "unconfirmed") {
    return typeof reason === "string" && UNCONFIRMED_REASONS.includes(reason) && (detail === undefined || typeof detail === "string");
  }
  return proof === "cloud_cancelled";
}
