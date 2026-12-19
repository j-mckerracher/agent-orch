/**
 * Wire types for the accepted M5-02 daemon contract (source 7435ea3).
 *
 * Mirrors `crates/orchestrator-daemon/src/api.rs` and `crates/orchestrator-ipc`.
 * Rust enums use serde's default external tagging, so unit variants are bare
 * strings. Values the UI does not interpret stay `unknown` so that new daemon
 * variants render as raw records instead of being coerced.
 */

export type Capability =
  | "health"
  | "projects"
  | "tasks"
  | "sessions"
  | "events"
  | "approvals"
  | "queue"
  | "workspaces"
  | "delivery"
  | "agents"
  | "host"
  | "coordinator"
  | "review"
  | "workstreams"
  | "conversation_history"
  | "conversation_selection"
  | "conversation_images"
  | "conversation_light_pages"
  | "task_images"
  | "permission_levels"
  | "chat_modes"
  | "orchestrator_actions"
  | "settings"
  | "monitoring"
  | "holds"
  | "landing"
  | "standing_approvals"
  | "cli_permissions"
  | "skills"
  | "mcp_servers"
  | "cloud"
  | "workflows";

export const ALL_CAPABILITIES: readonly Capability[] = [
  "health",
  "projects",
  "tasks",
  "sessions",
  "events",
  "approvals",
  "queue",
  "workspaces",
  "delivery",
  "agents",
  "host",
  "coordinator",
  "review",
  "workstreams",
  "conversation_history",
  "conversation_selection",
  "conversation_images",
  "conversation_light_pages",
  "task_images",
  "permission_levels",
  "chat_modes",
  "orchestrator_actions",
  "settings",
  "monitoring",
  "holds",
  "landing",
  "standing_approvals",
  "cli_permissions",
  "mcp_servers",
  "cloud",
  "skills",
  "workflows",
];

/** The capabilities the UI requests: every capability the daemon offers (M5-02, M5-02b, M5-02c). */
export const M5_03_CAPABILITIES: readonly Capability[] = ALL_CAPABILITIES;

/**
 * Capabilities a daemon may lack without making the app unusable. The handshake asks for them, and
 * `ConnectionManager` repeats it with only the ones the daemon offers when it refuses; each missing feature
 * then degrades to `unsupported`. Older daemons reject any capability name they do not know.
 */
export const OPTIONAL_CAPABILITIES: readonly Capability[] = [
  "queue",
  "host",
  "workstreams",
  "conversation_history",
  "conversation_selection",
  "conversation_images",
  "conversation_light_pages",
  "task_images",
  "permission_levels",
  "chat_modes",
  "orchestrator_actions",
  "settings",
  "monitoring",
  "holds",
  "landing",
  "standing_approvals",
  "cli_permissions",
  "mcp_servers",
  "cloud",
  "skills",
  "workflows",
];

export interface Welcome {
  version: number;
  capabilities: Capability[];
  /** Names the durable journal; absent from daemons without a store epoch. */
  journal_epoch?: string;
  /** True when this session proved the approver secret; absent from older daemons. */
  approver?: boolean;
}

export type TaskState =
  | "Created"
  | "Queued"
  | "Running"
  /** The worker ended its turn to wait for the user's decision or for help (DPES-1108). */
  | "Waiting"
  | "Verifying"
  | "Succeeded"
  | "VerificationFailed"
  | "Failed"
  | "Cancelled";

export type AttemptState =
  | "Pending"
  | "Running"
  | "Waiting"
  | "CandidateReady"
  | "Failed"
  | "Succeeded"
  | "Cancelled";

export type SessionState = "Spawning" | "Running" | "Exited" | "Aborted";

export type TaskKind = "Implement" | "Investigate";
export type DeliveryPolicy = "ReportOnly" | "LocalReview" | "PullRequest";
export type AutonomyPolicy = "ReadOnly" | "WorkspaceWrites" | "ApprovalRequired";
export type VerificationPolicy = "None" | { Commands: { commands: string[][] } };

export interface TaskContract {
  id: string;
  project_id: string;
  parent_id: string | null;
  /** Optional orchestrator-written summary of at most 5 words; absent on older tasks. */
  title?: string;
  objective: string;
  kind: TaskKind;
  agent: string;
  dependencies: string[];
  verification: VerificationPolicy;
  delivery: DeliveryPolicy;
  autonomy: AutonomyPolicy;
  max_retries: number;
  max_repairs: number;
  /** DPES-882. Where the task runs; absent on legacy records written before the field. */
  execution_target?: "local" | "cloud";
  /** DPES-1105. Present only when the level is not Restricted; absent from older daemons. */
  permission?: PermissionLevelWire;
  /** DPES-673. The confirmed intake record; absent on tasks submitted without one. */
  work_item?: WorkItemWire;
}

/** The task's short display title when present, falling back to its full objective. */
export function taskDisplayTitle(contract: { title?: string | null; objective: string }): string {
  return contract.title?.trim() || contract.objective;
}

export interface Attempt {
  id: string;
  task_id: string;
  attempt_number: number;
  state: AttemptState;
  /** Safe explanation for a failed attempt; absent in older task records. */
  failure_reason?: string;
  /** The attempt's audit correlation id (DPES-741), which its commit trailers and pull request body carry. */
  correlation_id?: string | null;
}

export interface Session {
  id: string;
  attempt_id: string;
  adapter: string;
  state: SessionState;
}

/** Stall the daemon reports for a running attempt, as of its last check. Absent when not stalled. */
export interface TaskStallWire {
  for_ms: number;
}

/** Why a task runs on the cloud (DPES-1296). `observed` and `limit` are percents for cpu, memory and disk, and counts for running agents. */
export type PlacementReasonWire =
  | { source: "cloud_first" }
  | { source: "load" | "admission"; reason_code: string; observed: number; limit: number; held_ms: number };

/** The cloud agent, model and thinking a placed task runs with (DPES-1296). `null` on a task that is not placed. */
export interface PlacementTargetWire {
  agent: string;
  model: string;
  thinking: string;
}

/** What a Waiting task waits for (DPES-1108): its worker's pull request, with the number once MCAO has adopted it. */
export interface WaitingOnWire {
  kind: "pull_request";
  number: number | null;
}

export interface TaskRecord {
  contract: TaskContract;
  state: TaskState;
  attempts: Attempt[];
  sessions: Session[];
  /** Audit transitions in order; unit variants such as "TaskAdmitted". */
  events: string[];
  version: number;
  /** Present only while the daemon sees the running attempt as stalled; absent or null otherwise. */
  stalled?: TaskStallWire | null;
  /** DPES-1126. The level the agent actually ran with. Absent from older daemons; read it with `taskPermissionLevel`. */
  permission_level?: string;
  /** DPES-1126. Tools the worker lacked during the run. Absent or null when there were none. */
  tools_notice?: ToolsNoticeWire | null;
  /** Stored when the task was admitted; null for a task admitted before profiles existed, absent from older daemons. */
  assignment?: TaskAssignmentWire | null;
  /** DPES-1108. What a Waiting task waits for; null for any other task, and absent from older daemons. */
  waiting_on?: WaitingOnWire | null;
  /** DPES-1296. Where the task runs: `null` on this machine, `"cloud"` when overflow placed it. Absent from older daemons. */
  placement?: string | null;
  /** DPES-1296. Why the task was placed on the cloud; `null` otherwise. Absent from older daemons. */
  placement_reason?: PlacementReasonWire | null;
  /** DPES-1296. The cloud agent, model and thinking the placed task runs with; `null` when none is named. Absent from older daemons. */
  placement_target?: PlacementTargetWire | null;
  /** Persisted cloud run facts, separate from task state. Null for local tasks; absent from older daemons. */
  cloud_run?: { run_id: string | null; started_at: string | null; outcome_unknown: boolean; orchestrator: string } | null;
  /** DPES-1292. The GitHub connection a queued task waits for before overflow can place it; absent or null otherwise. */
  placement_wait?: string | null;
  /** DPES-1292. The pushed commit a GitHub-sourced run's result named, and what the check against origin found. */
  delivery_check?: { state: string; branch: string; pushed_sha: string } | null;
}

/** Assignment profiles the New task form and the daemon share; the daemon rejects a missing or unknown value. */
export const ASSIGNMENT_PROFILES = ["docs-only", "small", "standard", "high-risk"] as const;
export type AssignmentProfile = (typeof ASSIGNMENT_PROFILES)[number];

export const isAssignmentProfile = (value: unknown): value is AssignmentProfile => ASSIGNMENT_PROFILES.some((profile) => profile === value);

/** The provisional assignment decision the daemon stored at admission (`TaskRecord.assignment`). */
export interface TaskAssignmentWire {
  profile: AssignmentProfile;
  stage: "provisional";
  reason_codes: string[];
  evidence_obligations: string[];
  policy_version: "assignment-profile-policy-v1";
  policy_source: "docs/assignment-profile-policy-v1.md";
  policy_digest: `sha256:${string}`;
  contract_digest: `sha256:${string}`;
  base_commit: string | null;
}

/** `tasks.message` delivery mode: queue for next turn (default) or steer active turn (DPES-1133). */
export type TaskMessageDelivery = "queue" | "steer";

/** `tasks.message` result: the message is queued for the worker's next resume (DPES-1106). A steer (DPES-1133) answers `steered` instead, with no `queued`. */
export interface TaskMessageWire {
  task_id: string;
  queued?: boolean;
  steered?: boolean;
}

/** `tasks.interrupt` result: stops the active turn and parks the task in Waiting (DPES-1133). */
export interface TaskInterruptWire {
  task_id: string;
  interrupted: boolean;
}

/** `tasks.steer` result: steers the active turn (DPES-1133). */
export interface TaskSteerWire {
  task_id: string;
  steered: boolean;
}

/** `projects.list` row. The id is the canonical repository root. */
export interface ProjectRow {
  id: string;
  /** The project's delivery mode; present only for a project with saved defaults (DPES-1105). */
  mode?: string;
  /** True only for a project whose tasks run directly in its folder, like the home directory: such a task has no review and no landing, so it takes `ReportOnly` delivery only. */
  in_place?: true;
  /** True only for an archived project. The daemon already hides those from the list. */
  archived?: true;
  /** True only when the repository allows cloud tasks (direct-pr or no-mistakes with cloud_execution on). */
  cloud_execution?: true;
  /** Why the project's folder cannot run tasks; omitted when the folder is fine. Absent from older daemons. */
  root_state?: "missing" | "not_git" | "linked_worktree";
  /** The `p-xxxxxxxx` code a proposal names the project by. Absent from older daemons. */
  code?: string;
}

/** `projects.remove` result (user-only). `removed` is false when already archived. */
export interface ProjectRemoveResultWire {
  id: string;
  removed: boolean;
}

/** A project's delivery defaults on the wire (`projects.get_defaults` and `projects.set_defaults`, DPES-1105). */
export interface ProjectDefaultsWire {
  /** `local-only`, `direct-pr` or `no-mistakes`; kept a string so a newer mode survives. */
  mode: string;
  base_branch: string | null;
  branch_prefix: string | null;
  /** Argument arrays, never a shell string. */
  checks: string[][];
  /** `merge`, `squash` or `rebase`. */
  merge_method: string;
  /** Canonical agent id; null inherits the machine default agent. */
  agent: string | null;
  /** The checks a `small` task runs; a save without it keeps the stored marks. Absent from older daemons. */
  focused_checks?: string[][];
  /** Per-project standing rules injected into orchestrator turns; `null` when none are set. Absent from older daemons. */
  rules?: string | null;
  /** DPES-1296. Whether cloud execution is on for the project; its tasks can overflow only when it is. Absent from older daemons. */
  cloud_execution?: boolean;
  /** DPES-1296. Whether the project's tasks may overflow to the cloud; a save without it keeps the stored value. Absent from older daemons. */
  cloud_overflow?: boolean;
  /** Check commands detected from the repository root's manifests; `[]` when none are recognized. Read-only: never sent back. Absent from older daemons. */
  suggested_checks?: string[][];
  /** Whether a stored defaults row exists for the project; `projects.set_defaults` always answers true. Read-only: never sent back. Absent from older daemons. */
  configured?: boolean;
}

/** `projects.get_defaults` and `projects.set_defaults` result. */
export interface ProjectDefaultsResultWire {
  defaults: ProjectDefaultsWire;
}

/** What one run launched with (DPES-1106): its own session's adapter and launch selection, so a backup run after a provider failover reports the backup, not the admitted contract. A null field is unknown. */
export interface EffectiveConfigurationWire {
  agent: string;
  provider: string | null;
  /** `adapter_default` means the task chose none and the harness picked, which the daemon does not record. */
  model: { value: string | null; source: string };
  effort: { value: string | null; source: string };
  /** The workflow agent the run launched as; null when the daemon cannot say. */
  workflow_agent: string | null;
  /** The skills the run launched with; null when the daemon cannot say. */
  skills: string[] | null;
}

export interface SessionEntry {
  task_id: string;
  session: Session;
  /** Absent from `sessions.list` rows of older daemons. */
  effective_configuration?: EffectiveConfigurationWire;
}

export interface DaemonEvent {
  /** Database-wide monotonic sequence. */
  sequence: number;
  task_id: string;
  session_id: string | null;
  kind: string;
  payload: unknown;
  created_at: string;
}

/** `tasks.recent_events`: bounded journal activity, newest first. */
export interface RecentTaskEventWire {
  sequence: number;
  kind: string;
  created_at: string;
  audit: string | null;
}

export interface SessionEventsPage {
  task_id: string;
  session_id: string;
  events: DaemonEvent[];
  more: boolean;
  next_after_sequence: number;
}

export interface OutputLine {
  /** Monotonic per session. */
  sequence: number;
  stream: "stdout" | "stderr";
  text: string;
  /** The line was cut to the daemon's per-line byte cap. */
  line_truncated: boolean;
}

/** `sessions.output_tail`: a bounded, read-only view of a session's recent output, best-effort redacted by the daemon. */
export interface SessionOutputTail {
  task_id: string;
  session_id: string;
  /** False when no output is retained: not started, evicted after ending, or the daemon restarted. */
  available: boolean;
  ended: boolean;
  limit: number;
  lines: OutputLine[];
  /** Newer-than-cursor lines exist that are not returned (dropped from the ring or beyond `limit`). */
  truncated_lines: boolean;
  last_sequence: number;
}

/** `sessions.thinking`: one page of a session's recorded thinking, in order. */
export interface SessionThinkingPage {
  chunks: Array<{ sequence: number; body: string }>;
  /** Pass as `after` to read what follows this page. */
  next_cursor: number;
  /** The daemon's size cap was reached, so the log ends early. */
  truncated: boolean;
}

/** What the agent is doing now: the daemon's durations are measured when it answers, never timestamps. */
export interface LiveActivityWire {
  /** `starting`, `thinking`, `tool`, `replying` or `approval`. An unknown word is shown as is. */
  phase: string;
  tool: { id: string; name: string; summary: string } | null;
  phase_ms: number;
  idle_ms: number;
}

/**
 * `sessions.activity`: one page of a session's recorded activity in order. A `thinking` body is the text; a
 * `tool_started` body is `{id, name, summary}` or the cap marker `{truncated: true}`; a `tool_finished` body is
 * `{id, ok, summary}`. `live` is null once the session is not running.
 */
export interface SessionActivityPage {
  entries: Array<{ sequence: number; kind: string; body: string }>;
  next_cursor: number;
  truncated: boolean;
  live: LiveActivityWire | null;
}

/** `Actor` serializes as `{kind, id}`. */
export interface Actor {
  kind: "user" | "agent" | "approved";
  id: string;
}

/** `ApprovalState` is tagged by `state`. */
export type ApprovalState =
  | { state: "requested" }
  | { state: "approved"; by: Actor }
  | { state: "rejected" }
  | { state: "superseded"; approved_by: Actor | null };

/** `ApprovalActionKind`; the delivery kind is the Rust `ActionKind` variant name. */
export type ApprovalActionKind =
  | { type: "delivery"; kind: "LocalReviewMerge" | "PullRequestCreate" | "ReportPublish" }
  | { type: "policy_change" }
  | { type: "candidate_check" };

export interface ApprovalAction {
  kind: ApprovalActionKind;
  /** `ParameterDigest` is `#[serde(transparent)]` over `[u8; 32]`: 32 numbers, not hex. */
  parameter_digest: number[];
  candidate_commit: string;
  task_id: string;
}

export interface Approval {
  id: string;
  action: ApprovalAction;
  state: ApprovalState;
}

export type ResolveDecision = "approve" | "reject";

/** `workspaces.diff` params; `path` plus `workspace_id` scopes the diff to one file. */
export interface WorkspaceDiffRequest {
  task_id: string;
  workspace_id?: string;
  path?: string;
}

export interface WorkspaceDiff {
  task_id: string;
  workspace_id: string;
  diff: string;
}

export type DeliveryActionName = "report_only" | "local_review";

/** `delivery.request` params (the idempotency key is passed separately). */
export interface DeliveryRequest {
  task_id: string;
  workspace_id?: string;
  approval_id: string;
  verification_run_id: string;
  action: DeliveryActionName;
  target_ref?: string;
}

export interface DeliveryResult {
  task_id: string;
  step_id: string;
  outcome: string;
}

export interface DaemonHealth {
  package_version: string;
  uptime_seconds: number;
  data_directory: string;
}

/** `agents.capabilities` row (M5-02b). The flags are null when the agent was not detected. */
export interface AgentCapabilityEntry {
  agent: string;
  installed: boolean;
  launchable: boolean;
  capabilities: {
    streaming: boolean;
    interactive_input: boolean;
    structured_output: boolean;
    cancellation: boolean;
    session_resumption: boolean;
    approvals: boolean;
    model_selection: boolean;
  } | null;
  /** DPES-1105: GitHub Copilot only. Its session sign-in record. */
  sign_in?: CopilotSignInRecord | null;
  /** Keyed by mode option id: why a mode cannot run with this agent yet. Read from this row, as the other agent capabilities are. */
  mode_compatibility?: Record<string, { retryable: boolean; reason: string }>;
  /** DPES-1234: OMP binary provenance ("bundled" | "override" | "path"). */
  source?: "bundled" | "override" | "path" | null;
  /** DPES-1234: detected OMP CLI version string. */
  version?: string | null;
  /** True when the daemon's cold version probe is still running in the background. */
  probe_pending?: boolean;
}

export interface ProposalTaskSummary {
  id: string;
  title: string;
  dependencies: string[];
  contract: Partial<TaskContract> & Record<string, unknown>;
}

export interface ProposalError {
  code: string;
  task_key: string | null;
  message: string;
}

/** `validation` is always advisory: `authority` is "none" and no task or approval is created. */
export type ProposalValidation =
  | { status: "valid"; authority: "none"; objective: string; tasks: ProposalTaskSummary[] }
  | { status: "invalid"; authority: "none"; errors: ProposalError[] };

export type ReviewApprovalAction = "report_only" | "local_review";

export interface ReviewApprovalRequest {
  task_id: string;
  workspace_id?: string;
  verification_run_id: string;
  action: ReviewApprovalAction;
  target_ref?: string;
}

export interface ReviewApprovalSummary {
  id: string;
  state: "requested" | "approved" | "rejected" | "superseded";
  kind: string;
  task_id: string;
  candidate_commit: string;
}

export interface ReviewApprovalResult {
  approval: ReviewApprovalSummary;
  action: {
    action: ReviewApprovalAction;
    destination: { project_id: string };
    base_sha: string;
    target_ref: string | null;
    candidate_commit: string;
  };
  digest: string;
  existing: boolean;
}

export interface ReviewVerificationRun {
  id: string;
  status: string;
  commit: string;
  started_at_ms: number | null;
  finished_at_ms: number | null;
  matches_candidate: boolean;
  details: unknown;
  details_truncated: boolean;
}

export interface ChangeRequestRecord {
  id: string;
  task_id: string;
  approval_id: string;
  candidate_commit: string;
  feedback: string;
  requested_by: string;
  created_at: string;
}

/** One session of the task under review: what the contract requested beside what usage receipts reported. */
export interface ReviewAttemptWire {
  session_id: string;
  agent: string;
  requested: { model: string | null; effort: string | null } | null;
  reported_model: string | null;
  /** A figure no receipt reported is null, never zero. */
  usage: {
    input_tokens: number | null;
    cache_read_tokens: number | null;
    cache_write_tokens: number | null;
    output_tokens: number | null;
    reasoning_tokens: number | null;
  };
  /** Reported cost in nano-units of `currency`. */
  cost: { amount_nanos: number; currency: string } | null;
  coverage: "reported" | "partial" | "unknown";
}

/** `review.evidence` result. */
export interface ReviewEvidenceWire {
  task_id: string;
  project_id: string;
  state: "current" | "stale" | "missing";
  reasons: string[];
  review_state: "not_requested" | "awaiting_decision" | "changes_requested" | "approved" | "rejected" | "superseded";
  decision_ready: boolean;
  approval: ReviewApprovalSummary | null;
  action: ReviewApprovalResult["action"] | null;
  digest_relationship: "matches" | "mismatch" | "unavailable";
  candidate: { commit: string | null; source: string; workspace_head: string | null };
  workspace: { id: string; branch: string; base_commit: string } | null;
  verification: ReviewVerificationRun[];
  artifacts: Array<{ id: string; kind: string; checksum: string }>;
  snapshot: {
    base_commit: string;
    candidate_commit: string;
    files: unknown[];
    files_truncated: boolean;
    path: string | null;
    diff: string | null;
    diff_state: "complete" | "too_large" | "unavailable";
    diff_bytes: number;
  } | null;
  change_request: ChangeRequestRecord | null;
  candidate_check?: {
    objective: string;
    branch: string;
    run_id: string;
    base_commit: string;
    verification: VerificationPolicy;
  } | null;
  attempts?: ReviewAttemptWire[];
  /** The verification record a delivery would cite, with its PR-body Markdown; absent on an older daemon. */
  test_evidence?: ReviewTestEvidenceWire | null;
}

/** The verification record a delivery would cite. `ran` lists the status of each command that ran. */
export interface ReviewTestEvidenceWire {
  run_id: string;
  status: string;
  required: string[][] | null;
  /** Each command's stored status, raw: a status may be missing (null) or not a string. */
  ran: unknown[];
  reason: string | null;
  decision: { task_id: string; policy_version: string; profile: string; digest: string } | null;
  admitted: boolean;
  markdown: string;
}

export interface ReviewChangesResult {
  change_request: ChangeRequestRecord;
  review_state: "changes_requested";
  approval_state: "requested";
}

export type WorkstreamStateWire = "active" | "suspended" | "archived";
export type GateStateWire = "pending" | "verified" | "failed";

/** `workstreams.*` records, mirroring `crates/orchestrator-core/src/workstream.rs`. */
export interface WorkstreamWire {
  id: string;
  title: string;
  summary: string;
  state: WorkstreamStateWire;
  revision: number;
  /** Declared repositories as project ids, sorted. Linked tasks may touch others; the detail's `project_ids` lists those. */
  repositories: string[];
  /** The parent workstream of a sub-workstream. Absent for a top-level workstream and from daemons before sub-workstreams. */
  parent_id?: string | null;
}

/** A `workstreams.list` row: the record and how many of its sub-workstreams are not archived (absent from older daemons). */
export interface WorkstreamListItemWire extends WorkstreamWire {
  active_children?: number;
}

export interface AcceptanceGateWire {
  id: string;
  description: string;
  state: GateStateWire;
  evidence_task_id: string | null;
}

export interface ObjectiveWire {
  id: string;
  workstream_id: string;
  title: string;
  description: string;
  gates: AcceptanceGateWire[];
  revision: number;
}

/** A task linked to a workstream, optionally under one of its objectives. */
export interface WorkstreamTaskLinkWire {
  task_id: string;
  workstream_id: string;
  objective_id: string | null;
  project_id: string;
  task_state: TaskState;
}

/** How often one workstream refused a sub-workstream, by cap (DPES-1108). `last_hit_at_ms` is null until the first hit. */
export interface CapHitsWire {
  depth: number;
  breadth: number;
  last_hit_at_ms: number | null;
}

export interface WorkstreamDetailWire {
  workstream: WorkstreamWire;
  objectives: ObjectiveWire[];
  tasks: WorkstreamTaskLinkWire[];
  project_ids: string[];
  /** Sub-workstreams that are not archived. Absent from daemons before sub-workstreams. */
  active_children?: number;
  /** Absent from daemons before sub-workstreams. */
  cap_hits?: CapHitsWire;
  /** Sub-workstreams only: open requests and the newest reports to the parent, as a workstream conversation carries them. */
  coordinator?: ConversationCoordinatorWire;
}

export interface WorkstreamUpdateRequest {
  workstream_id: string;
  expected_revision: number;
  title?: string;
  summary?: string;
  state?: WorkstreamStateWire;
}

/** The most repositories one workstream declares. The daemon refuses a create or an add beyond it. */
export const MAX_WORKSTREAM_REPOSITORIES = 50;

/** Params of `workstreams.add_repository` and `workstreams.remove_repository`. */
export interface WorkstreamRepositoryRequest {
  workstream_id: string;
  project_id: string;
  expected_revision: number;
}

export interface GateDraft {
  description: string;
}

export interface WorkstreamReviseObjectiveRequest {
  objective_id: string;
  expected_revision: number;
  title?: string;
  description?: string;
  add_gates?: GateDraft[];
}

export interface WorkstreamSetGateRequest {
  objective_id: string;
  expected_revision: number;
  gate_id: string;
  state: GateStateWire;
  evidence_task_id?: string;
}

/**
 * Result of the plan edits that add or replace tasks (`workstreams.add_task`, `split_task`, `combine_tasks`,
 * `reassign_task`, `set_task_policy`): the queued tasks and the tasks they replace.
 */
export interface WorkstreamPlanEditWire {
  created: string[];
  replaced: string[];
}

/** Result of `workstreams.remove_task`: a not-yet-started task is cancelled before it is unlinked. */
export interface WorkstreamRemoveTaskWire {
  task_id: string;
  cancelled: boolean;
  removed: boolean;
}

/** The policy fields `workstreams.set_task_policy` can change; at least one. ReadOnly autonomy is refused. */
export interface WorkstreamTaskPolicyPatch {
  permission?: PermissionLevelWire;
  autonomy?: Exclude<AutonomyPolicy, "ReadOnly">;
  delivery?: DeliveryPolicy;
  max_retries?: number;
  max_repairs?: number;
}

/** Body of `tasks.submit` `contract`; the daemon assigns the task id. */
export interface TaskSubmission extends TaskPolicyChoice {
  project_id: string;
  parent_id?: string | null;
  objective: string;
  kind: TaskKind;
  /** Required: the daemon rejects a missing or unknown profile with InvalidParams. */
  profile: AssignmentProfile;
  /** Required unless `work_class` names a class that sets the agent. */
  agent?: string;
  dependencies: string[];
  autonomy: AutonomyPolicy;
  max_retries: number;
  max_repairs: number;
  /** DPES-882. The caller supplies this; `tasksSubmit` passes it through unchanged. The daemon refuses a missing target. */
  execution_target?: "local" | "cloud";
  /** DPES-1126. Left out, the daemon picks Auto. Sent only when the daemon advertises `permission_levels`. */
  permission?: PermissionLevelWire;
  /** Optional; check it with `agents.validate_selection` first. At least one of model and effort. */
  model_selection?: ModelSelectionWire;
  /**
   * DPES-677. A work class whose settings fill in any of agent, model and effort the task leaves unset
   * (field by field; what the task names always wins). An unknown class, or one that no longer validates
   * against the live catalog, is refused with `invalid-params` and no task is created.
   */
  work_class?: string;
  /**
   * DPES-673. The intake record from `intake.normalize` after the user confirmed it: every criterion must have
   * `confirmed: true`. An unconfirmed item, or one with no criteria, is refused with `invalid-params` and no task is
   * created. It is stored on the task and returned in `contract.work_item`.
   */
  work_item?: WorkItemWire;
}

/** DPES-692. Which layer decided a policy: the task's own choice, the project's saved defaults, the machine-wide default, or a role default in Settings. */
export type PolicyLayer = "task" | "project" | "machine" | "role";

/** DPES-692. What a task explicitly chose for delivery and verification. An absent field inherits: the project's saved defaults, then the machine's. */
export interface TaskPolicyChoice {
  delivery?: DeliveryPolicy;
  verification?: VerificationPolicy;
}

/** DPES-692. What a task asks for: `agent`, `work_class` and `kind` are the task's own choices; a field left out inherits, and a `kind` left out is Implement. */
export interface EffectivePolicyChoice extends TaskPolicyChoice {
  agent?: string;
  work_class?: string;
  kind?: TaskKind;
}

/** DPES-692. Params of `projects.effective_policy`: the project and the task's own choices, if it made any. */
export interface EffectivePolicyParams extends EffectivePolicyChoice {
  project_id: string;
}

/** DPES-692. Result of `projects.effective_policy`: the value a task gets and the layer that decides it. `agent` is null when none is configured anywhere. */
export interface EffectivePolicyResult {
  delivery: { value: DeliveryPolicy; layer: PolicyLayer };
  verification: { value: VerificationPolicy; layer: PolicyLayer };
  /** Null when no agent is configured anywhere. */
  agent: { value: string; layer: PolicyLayer } | null;
}

/** DPES-673. Where a work item came from; `reference` is a Jira key or `owner/repo#N`, recorded and never fetched. */
export interface WorkSourceWire {
  kind: "github_issue" | "jira" | "text";
  reference: string | null;
}

/** DPES-673. One acceptance criterion. `drafted` marks one the intake step wrote; the user confirms each. */
export interface CriterionWire {
  text: string;
  drafted: boolean;
  confirmed: boolean;
}

/** DPES-673. `intake.normalize` result body: a draft to show for confirmation. Every criterion starts unconfirmed. */
export interface WorkItemWire {
  source: WorkSourceWire;
  title: string;
  ask: string;
  acceptance_criteria: CriterionWire[];
}

/** DPES-673. `intake.normalize` result. */
export interface IntakeNormalizeResult {
  work_item: WorkItemWire;
}

/** DPES-677. `settings.workClasses.get` result. `invalid_configuration` and `unavailable` list no classes. */
export type WorkClassesStateWire = "off" | "ok" | "invalid_configuration" | "unavailable";

export interface WorkClassWire {
  name: string;
  agent: string | null;
  model: string | null;
  effort: string | null;
}

export interface WorkClassesWire {
  schema_version: 1;
  state: WorkClassesStateWire;
  classes: WorkClassWire[];
  max_classes: number;
}

/** One class of `settings.workClasses.set`. `name` is lowercase letters, digits and hyphens, at most 32. */
export interface WorkClassInput {
  name: string;
  agent?: string;
  model?: string;
  effort?: string;
}

/** Names the class (null when the name itself is unusable) and the field the daemon refused. */
export interface WorkClassRefusal {
  code: "invalid_work_class";
  class: string | null;
  field: "classes" | "name" | "agent" | "model" | "effort";
  reason: string;
  detail: string;
}

/** `settings.workClasses.set` replaces the whole set or, when `saved` is false, writes nothing. */
export type WorkClassesSaveResult = (WorkClassesWire & { saved: true }) | { saved: false; error: WorkClassRefusal };

/** `model_selection` of a task contract and params of `agents.validate_selection` (M7-09). */
export interface ModelSelectionWire {
  model?: string;
  effort?: string;
}

export type CatalogStateWire = "available" | "unknown" | "unavailable" | "unsupported" | "authentication_failed";

export interface CatalogFacet<T> {
  state: CatalogStateWire;
  detail: string;
  items: T[];
}

export interface CatalogModelOption {
  id: string;
  display_name: string;
  efforts: string[];
  default_effort: string | null;
}

/** One `agents.catalog` row. `models.items[].efforts` are per model; `efforts` is adapter-wide. */
export interface AgentCatalogEntry {
  agent: string;
  provider: string | null;
  state: CatalogStateWire;
  detail: string;
  models: CatalogFacet<CatalogModelOption>;
  efforts: CatalogFacet<string>;
  /** Chat modes (DPES-1105). Absent from a daemon without `chat_modes`; validated at the boundary, not trusted. */
  modes?: unknown;
}

/** A turn's chat mode: each group id mapped to the option id that ran (DPES-1105). */
export type ModeSelectionWire = Record<string, string>;

/** One chat mode option as `agents.catalog` reports it (DPES-1105). The UI validates it at the boundary before use. */
export interface ModeOptionWire {
  id: string;
  label: string;
  description: string;
  available: boolean;
  unavailable_reason: string | null;
  needs_confirmation: boolean;
  default: boolean;
  allows_actions: boolean;
}

export interface ModeGroupWire {
  id: string;
  label: string;
  options: ModeOptionWire[];
}

export type SelectionReasonWire =
  | "agent_unavailable"
  | "authentication_failed"
  | "agent_state_unknown"
  | "agent_unsupported"
  | "models_unsupported"
  | "models_unknown"
  | "unknown_model"
  | "effort_requires_model"
  | "effort_unsupported"
  | "effort_unknown";

/** `agents.validate_selection` result. */
export type SelectionCheck = { valid: true } | { valid: false; reason: SelectionReasonWire; detail: string };

/** GitHub Copilot sign-in as the daemon last established it (DPES-1105). Counts are null when not reported. */
export type CopilotSignInState = "not_checked" | "checking" | "ready" | "not_signed_in" | "no_seat" | "error";

/** `agents.check_copilot_sign_in` result. Premium requests and AI credits are Copilot's units, never USD. */
export interface CopilotSignInRecord {
  state: CopilotSignInState;
  reason: string | null;
  checked_at_ms: number | null;
  premium_requests: number | null;
  ai_credits: number | null;
  /** A sanitized error a user hook reported during a completed run. Shown as a warning, never a blocker. */
  warning: string | null;
}

/** DPES-1234: provider status returned by `agents.check_sign_in`. */
export interface LoginProviderStatus {
  id: string;
  name: string;
  available: boolean;
  authenticated: boolean;
}

export interface CheckSignInResponse {
  providers: LoginProviderStatus[];
  /** Sign-ins this daemon started that are pending, or failed after their page opened; absent from an older daemon. */
  logins?: LoginResponse[];
}

export type LoginFlowState = "authenticated" | "pending" | "failed";

/** DPES-1234: interactive provider login result returned by `agents.login`. */
export interface LoginResponse {
  provider: string;
  state: LoginFlowState;
  verification_url: string | null;
  user_code: string | null;
  detail: string | null;
}

/** Harness check state (DPES-696). `running` is a background check in flight; `idle` means none has run. */
export type HarnessCheckState = "idle" | "running" | "passed" | "failed";

/** `agents.harness_check` and `agents.harness_check_status` result. `reason` is daemon-authored text, shown verbatim. */
export interface HarnessCheckRecord {
  agent: string;
  state: HarnessCheckState;
  reason: string | null;
  checked_at_ms: number | null;
}

/** A conversation target on the wire: Global, or a workstream or sub-workstream by its id. */
export type ConversationWireTarget =
  | { kind: "global" }
  | { kind: "workstream"; workstream_id: string };

export type ConversationEntryKind =
  | "user_message"
  | "thinking_chunk"
  | "tool_started"
  | "tool_finished"
  | "reply_chunk"
  | "turn_completed"
  | "turn_failed"
  | "turn_cancelled";

export interface ConversationWireEntry {
  sequence: number;
  id: string;
  turn_id: string;
  kind: ConversationEntryKind;
  author: "user" | "orchestrator" | "system";
  body: string;
  error_code: string | null;
  /** Set on a `turn_completed` entry (DPES-1105). Absent from older daemons; null when the turn had no action block. */
  action_block?: ActionBlockWire | null;
  /** Stored rejection details for the completed action block. Absent when none or on older daemons. */
  action_rejections?: string | null;
  /** The outcome of each action in the turn's ledger, in block order (DPES-1359). Set on each ended turn: completed, failed or cancelled (DPES-1360). Absent when it had none or on older daemons. */
  action_outcomes?: ActionOutcomeWire[];
  /**
   * Set on a `turn_completed` entry when the turn acted on or reported tasks with a recorded pull request (DPES-1108).
   * The daemon builds each URL from its own records, never from reply text. Absent otherwise and from older daemons.
   */
  pull_requests?: PullRequestLinkWire[];
  /** Set on a `version_mismatch` entry: the agent and version the turn refused (DPES-1106). */
  runtime?: { name: string; version: string };
  /** `wake` on the opening entry of an automatic turn only. Absent otherwise and from older daemons. */
  origin?: string;
  /** Set on a `user_message` entry whose message carried images. Absent otherwise and from older daemons. */
  attachments?: ConversationAttachmentWire[];
  created_at: string;
}

/** One recorded pull request of a turn's task. `url` is `https://github.com/<owner>/<name>/pull/<number>`. */
export interface PullRequestLinkWire {
  task_id: string;
  number: number;
  url: string;
}

/** The permission level a message runs at (DPES-1105). Absent from older daemons; null when no agent launched. */
export type PermissionLevelWire = "restricted" | "extended" | "auto" | "full";

/** DPES-1126. A task's record of tools its worker lacked. `reason` is the daemon's safe explanation. */
export interface ToolsNoticeWire {
  kind: "lacked_tools";
  tools: string[];
  reason: string;
}

export interface ConversationWireTurn {
  id: string;
  state: "running" | "completed" | "failed" | "cancelled";
  error_code: string | null;
  runtime: { name: string; version: string };
  /** False when the daemon has not verified the version the turn ran on (DPES-1106). Absent from older daemons. */
  verified?: boolean;
  reply_bytes: number;
  created_at: string;
  updated_at: string;
  /** The level the daemon recorded the agent ran with. Null before launch and for turns from before levels. */
  permission_level?: PermissionLevelWire | null;
  permission_profile?: string | null;
  /** The chat mode each group ran with (DPES-1105). Null for turns from before modes; absent from older daemons. */
  mode?: ModeSelectionWire | null;
  /** The outcome of the action block in this turn's reply (DPES-1105). Absent from older daemons. */
  action_block?: ActionBlockWire | null;
  /** Stored rejection details for the action block. Absent when none or on older daemons. */
  action_rejections?: string | null;
  /** `wake` for an automatic turn, `user` otherwise. Absent from older daemons. */
  trigger?: string;
}

/**
 * A message a history clear deleted (DPES-1105). Only its id and sequence survive; a replayed send
 * answers with this instead of the entry. `created_at` is null when the daemon had none to return.
 */
export interface ClearedEntryReference {
  id: string;
  sequence: number;
  created_at: string | null;
  cleared: true;
}

/**
 * The agent, model and effort the picker chose for one message (DPES-1105). Sent only when the daemon
 * negotiated `conversation_selection`. The daemon refuses a choice its catalog does not offer, as a failed turn.
 */
export interface ConversationSelectionWire {
  agent: string;
  model?: string;
  effort?: string;
}

/** A skill a message can invoke by starting with `/name` (`conversations.skills`). */
export interface SkillSummary {
  name: string;
  description: string;
}

/** `conversations.send` delivery mode (DPES-1133). Default is `"send"`. */
export type SendDelivery = "send" | "queue" | "steer";

/** A message waiting in the daemon's conversation queue (DPES-1133). */
export interface QueuedConversationMessageWire {
  id: string;
  text: string;
  created_at: string;
}

/** `conversations.send` result: the daemon recorded, queued, or steered the message. */
export interface ConversationSendResult {
  authority: "none";
  target: ConversationWireTarget;
  entry?: ConversationWireEntry | ClearedEntryReference;
  /** Null when the message was cleared, because its turn was cleared with it. */
  turn: ConversationWireTurn | null;
  epoch: string;
  queued?: boolean;
  queued_message?: QueuedConversationMessageWire;
  steered?: boolean;
}

/** An action proposal's kind on the wire (DPES-1105). Unknown kinds arrive as strings and render as unknown. */
export type ActionKindWire =
  | "workstream.create"
  | "workstream.update"
  | "objective.add"
  | "objective.revise"
  | "task.propose"
  | "task.cancel"
  | "task.retry"
  | "workstream.link_task"
  | "task.revise"
  | "decision.hold"
  | "decision.ask"
  | "decision.answer"
  | "decision.escalate"
  | "task.message"
  | "memory.set"
  | "project.remove"
  | "project.register"
  | "task.archive"
  | "task.discard"
  | "memory.remove"
  | "workstream.unlink_task"
  | "workstream.prioritize"
  | "workstream.add_repository"
  | "workstream.remove_repository"
  | "workstream.transfer_work"
  | "coordinator.route"
  | "coordinator.report"
  | "knowledge.set"
  | "knowledge.remove"
  | "task.cancel_open"
  | "task.interrupt"
  | "task.steer"
  | "task.recover"
  | "workstream.split_task"
  | "workstream.combine_tasks"
  | "workstream.remove_task"
  | "workstream.reassign_task"
  | "workstream.set_task_policy";

/** An action proposal's state on the wire (DPES-1105). Unknown states arrive as strings. */
export type ProposalStateWire = "pending" | "approved" | "executed" | "failed" | "rejected" | "superseded" | "expired";

/** What the orchestrator's action block in one reply became (DPES-1105). */
export type ActionBlockWire = "accepted" | "rejected" | "stripped";

/** What became of one action of a turn's block (DPES-1359). `approved` has not run yet, `failed` ended in an error after approval, and `refused` was turned away before it ran. */
export type ActionDispositionWire = "executed" | "pending_approval" | "approved" | "refused" | "failed" | "parse_failed";

/** One entry of a turn's action outcome ledger, in block order (DPES-1359). Fields an entry does not have are absent. */
export interface ActionOutcomeWire {
  disposition: ActionDispositionWire;
  /** Where the action stood in the block as written. Absent for a line about the whole block. */
  position?: number;
  kind?: string;
  /** The exact reason: a refusal code, a parse error, or how the proposal ended. */
  reason?: string;
  proposal_id?: string;
  result_ref?: string;
}

/** Display facts the daemon read live for a task proposal: a project's folder name, or a task's title and state now. */
export interface ProposalTargetWire {
  project_name?: string | null;
  task_title?: string;
  task_state?: string;
  /** Present only on a `task.propose` card; true when the task asks for less than the project's default. */
  below_project_default?: boolean;
  /** The project's mode string; sent with `below_project_default`. */
  project_mode?: string;
  /** Present only on a `project.remove` card: the tasks kept in history and the ones still running. */
  task_count?: number;
  running_tasks?: number;
  /** Present only on a `delivery.merge` card: the pull request as the daemon last read it. */
  pull?: PullFactsWire;
  /** Present only on a `coordinator.route` card (DPES-1108): the routed workstream's id and title now. The target is null when it is not created yet or is gone. */
  workstream_id?: string;
  workstream_title?: string;
  /** Present only on a `coordinator.route` card (DPES-1108): false when the routed workstream is archived, so it cannot take the work. */
  coordinator_active?: boolean;
  /** Present only on a `coordinator.report` card that names a routed request: its work and whether it is answered. */
  request_work?: string;
  request_answered?: boolean;
  /** Present only on a `workstream.create` card that declares repositories: each one's folder name, in the order of the card's `repositories` codes. */
  repository_names?: string[] | null;
  /** Present only on a `project.register` card: whether the repository it names is in the repository list now. */
  registered?: boolean;
}

/** A repository a pending proposal touches that its target workstream does not declare. The card offers to declare it. */
export interface UndeclaredRepositoryWire {
  workstream_id: string;
  workstream_title: string;
  workstream_revision: number;
  project_code: string;
  project_name: string;
}

/** One proposed action (DPES-1105). `params` is the canonical JSON the digest binds; it may hold `kind`. */
export interface ActionProposalWire {
  id: string;
  turn_id: string;
  index: number;
  kind: ActionKindWire | (string & {});
  params: Record<string, unknown>;
  digest: string;
  depends_on: string | null;
  state: ProposalStateWire | (string & {});
  result_ref: string | null;
  error_code: string | null;
  /** The envelope's reason when `error_code` is "action_denied"; null otherwise. Absent from older daemons. */
  denial?: string | null;
  /** Bounded, redacted text that explains a failure. Absent from older daemons, and null when the daemon has none. */
  error_detail?: string | null;
  /** The orchestrator's one-line reason for the person, shown on the card. Null when the agent gave none. Absent from older daemons. */
  why?: string | null;
  /** Null for kinds that need no display facts. Absent from older daemons. */
  target?: ProposalTargetWire | null;
  /**
   * Who approved it (DPES-1105 Phase 5): `{ kind: "user" }`, or a standing grant with its id. Null until approved.
   * Absent from older daemons. A bare `grant:<id>` event actor is read the same way.
   */
  approved_by?: { kind: "user" } | { kind: "grant"; grant_id: string } | string | null;
  /** The daemon sends the approving grant's id here (null when a person approved or nobody has). */
  grant_id?: string | null;
  /** True when the orchestrator approved and ran it itself after the user's message (DPES-1108). Absent from older daemons. */
  autonomous?: boolean;
  /** True when the turn that made the card started a web fetch or search, so the card never ran on its own (DPES-1105 part 3b). Absent from older daemons. */
  after_web?: boolean;
  /** The reason a pending card waits on, when one applies: `undeclared_repository` for a repository its workstream does not declare. Absent from older daemons; null when none applies. */
  card_reason_code?: string | null;
  /** Set when a pending card touches a repository its workstream does not declare. Absent from older daemons; null otherwise. */
  undeclared_repository?: UndeclaredRepositoryWire | null;
  /** On an executed `task.propose`: what this one task changes from the project default, at the user's request. Absent from older daemons. */
  overrides?: ProposalOverrideWire[];
  created_at: string;
  updated_at: string;
}

/** One field a task sets differently from its project's default, for that task only (DPES-1108). */
export interface ProposalOverrideWire {
  field: string;
  project_default: string;
  chosen: string;
}

/** `actions.resolve` result: the proposal as the daemon now holds it (DPES-1105). */
export interface ActionsResolveWire {
  proposal: ActionProposalWire;
}

/** The conversation that holds a proposal's card. */
export type ProposalScopeWire =
  | { kind: "global" }
  | { kind: "workstream"; workstream_id: string }
  | { kind: "project"; project_id: string };

/** `actions.pending` result: pending proposals only, newest first. `more` is true when any were left out. */
export interface ActionsPendingWire {
  proposals: Array<ActionProposalWire & { scope: ProposalScopeWire }>;
  more: boolean;
}

/** One machine meter that gates new task starts (capability `settings`, DPES-1105). GPU is never gated. */
export type LoadMeterName = "cpu" | "memory" | "disk";

/** The three machine load limits as whole percents from 50 to 100; 100 turns that meter's check off. */
export interface LoadLimitsWire {
  cpu_percent: number;
  memory_percent: number;
  disk_percent: number;
}

/** What the gate knows of one meter: a 60 second mean (whole percent), nothing yet, or a check that is off. */
export type LoadMeterWire =
  | { meter: LoadMeterName; state: "mean"; mean_percent: number }
  | { meter: LoadMeterName; state: "unknown"; reason: "warming_up" | "unavailable" }
  | { meter: LoadMeterName; state: "off" };

/** The meter that holds new starts back, with the mean that closed it and the mean at which it reopens. */
export interface LoadHoldWire {
  meter: LoadMeterName;
  mean_percent: number;
  limit_percent: number;
  reopen_percent: number;
}

/** `settings.get` and `settings.set` result. `feed` is `disabled_by_environment` only for a test daemon. */
/** How orchestrators handle worker questions: from always deciding and logging to always asking the user. */
export type QuestionStance =
  | "always_decide"
  | "decide_when_confident"
  | "escalate_uncertain"
  | "always_ask_user";

export interface SettingsWire {
  load: LoadLimitsWire;
  gate: { state: "open" | "closed"; hold: LoadHoldWire | null; meters: LoadMeterWire[] };
  feed?: "sampler" | "disabled_by_environment";
  /** Phase 3 groups. Absent from a daemon that cannot change them (DPES-1105). */
  supervision?: SupervisionWire;
  wake_limits?: WakeLimitsWire;
  /** Whether chat may propose tasks that end in a pull request. Absent from an older daemon (DPES-1105). */
  chat_pr_delivery?: boolean;
  /** Whether the orchestrator runs some actions itself after the user's messages (DPES-1108). Absent from an older daemon. */
  autonomous_actions?: boolean;
  /** The read-only task tools for the orchestrator chat. Absent from an older daemon (DPES-1105 phase 6b). */
  mcp?: McpWire;
  /** The folder a task runs in when it is not clear which project it belongs to; `null` while none is set. Absent from an older daemon. */
  home_directory?: string | null;
  dispatch_defaults?: DispatchDefaultsWire;
  /** Default model and effort for cloud tasks, plus the protocol-accepted options. Absent from an older daemon. */
  cloud_defaults?: CloudDefaultsWire;
  /** Global standing rules injected into every orchestrator turn; `null` while none are set. Absent from an older daemon. */
  orchestrator_rules?: string | null;
  /** Record retention: how long each kind of record is kept (DPES-1220). Absent from an older daemon. */
  retention?: RetentionSettings;
  /** How orchestrators handle worker questions. Absent from an older daemon. */
  question_stance?: QuestionStance;
  /** DPES-1108. The most resumes in a row one failing check may cause, 1 to 50. Absent from older daemons. */
  pr_resume_max_per_check?: number;
  /** DPES-1108. The most pull-request resumes in all, 1 to 50. Absent from older daemons. */
  pr_resume_max_per_pr?: number;
  /** Whether autonomous actions and standing approvals may start a pull-request task without an approval card. Absent from an older daemon. */
  unattended_pr_tasks?: boolean;
  /** Whether they may start a Full-permission task without an approval card. Absent from an older daemon. */
  unattended_full_permission?: boolean;
  /** The level a task starts at when none is chosen; never Extended. Absent from an older daemon. */
  default_task_permission?: "restricted" | "auto" | "full";
  /** The most worker agents that run at once, in all and in any one project. Absent from an older daemon. */
  worker_limits?: WorkerLimitsWire;
  /** DPES-1296. Overflow to cloud: the daemon-wide switch, the wait before it, and the named cloud agent. Absent from an older daemon. */
  cloud_overflow?: CloudOverflowWire;
  cloud_first?: boolean;
  /** Whether a local pull-request task that succeeds gets its branch pushed and a pull request opened. Absent from an older daemon. */
  auto_create_pull_requests?: boolean;
  /** Whether all orchestrators are paused from assigning work to agents. Absent from an older daemon. */
  work_paused?: boolean;
  /** Dispatch pauses while the battery is below this percent on battery power. `null` is off. Absent from an older daemon. */
  low_battery_threshold_percent?: number | null;
  /** The automatic low-battery pause and the reading behind it. Absent from an older daemon. */
  low_battery?: LowBatteryWire;
}

/** `settings.get` `low_battery`: whether the battery can be read, whether the automatic pause holds, and the reading behind it. */
export interface LowBatteryWire {
  supported: boolean;
  paused: boolean;
  percent: number | null;
  on_ac_power: boolean | null;
}

/** `settings.get` and `settings.set` worker limits: whole numbers from 1 to 64, always sent as a pair. */
export interface WorkerLimitsWire {
  max_concurrent_workers: number;
  max_workers_per_project: number;
}

/** `settings.get` cloud_overflow group (DPES-1296): the daemon-wide switch, the wait before overflow, and the standing cloud consent. */
export interface CloudOverflowWire {
  enabled: boolean;
  after_seconds: number;
  /** The cloud agent, model and thinking the standing consent names; read-only. Absent from an older daemon. */
  agent?: string | null;
  model?: string | null;
  thinking?: string | null;
}

/** `settings.set` cloud_overflow patch (DPES-1296): a key left out is unchanged. */
export interface CloudOverflowPatchWire {
  enabled?: boolean;
  after_seconds?: number;
}

/** `settings.get` cloud_defaults group: user overrides plus the cloud harness and accepted model/effort lists. */
export interface CloudDefaultsWire {
  harness: string;
  model: string | null;
  effort: string | null;
  default_model: string;
  default_effort: string;
  models: string[];
  efforts: string[];
}

/** `settings.set` cloud_defaults patch: `null` clears back to the protocol default; omitted leaves unchanged. */
export interface CloudDefaultsPatchWire {
  model?: string | null;
  effort?: string | null;
}

export interface DispatchDefaultsWire {
  default_agent: string | null;
  providers: Record<string, ModelSelectionWire>;
  /** The backup for implementation tasks; `null` while none is set. Absent from an older daemon. */
  implementation_backup?: AgentChoiceWire | null;
  /** The scout task roles. Absent from an older daemon. */
  scout?: RoleChoiceWire;
  /** The sub-orchestrator roles. Absent from an older daemon. */
  sub_orchestrator?: RoleChoiceWire;
}

/** A provider and the model and effort it runs with. A missing `selection` means the provider's own defaults. */
export interface AgentChoiceWire {
  agent: string;
  selection?: ModelSelectionWire;
}

/** A role's primary and backup. A `null` primary means the role's fallback; a `null` backup means none. */
export interface RoleChoiceWire {
  primary: AgentChoiceWire | null;
  backup: AgentChoiceWire | null;
}

/** `settings.get` mcp group: whether the read-only task tools are on. On by default for every install. */
export interface McpWire {
  enabled: boolean;
}

/** `settings.get` supervision group: the stall-check intervals in seconds, the attempt wall-time bound in minutes, and the global check intervals in minutes. */
export interface SupervisionWire {
  base_interval_secs: number;
  min_interval_secs: number;
  attempt_wall_minutes: number;
  /** The global check interval while work is open, 1 to 1440 minutes. Absent from an older daemon. */
  open_work_check_minutes?: number;
  /** The global check interval while nothing is open, 1 to 1440 minutes. Absent from an older daemon. */
  idle_check_minutes?: number;
}

/** `settings.get` wake_limits group. `null` is no limit. */
export interface WakeLimitsWire {
  hourly_cap: number | null;
  daily_cap: number | null;
  daily_token_budget: number | null;
}

/** `settings.set` patch: only the groups and fields that change; `null` in a wake limit clears it. */
export interface SettingsPatchWire {
  load?: Partial<LoadLimitsWire>;
  supervision?: Partial<SupervisionWire>;
  wake_limits?: Partial<WakeLimitsWire>;
  chat_pr_delivery?: boolean;
  autonomous_actions?: boolean;
  mcp?: McpWire;
  /** The folder to run in when no project is clear; `null` clears it. The daemon refuses a folder that does not exist. */
  home_directory?: string | null;
  dispatch_defaults?: DispatchDefaultsWire;
  /** Global standing rules injected into every orchestrator turn; `null` clears them. */
  orchestrator_rules?: string | null;
  /** Record retention, always the whole group (DPES-1220): every field is sent. */
  retention?: RetentionSettings;
  /** How orchestrators handle worker questions. */
  question_stance?: QuestionStance;
  /** DPES-1108. The most resumes in a row one failing check may cause, 1 to 50. Absent from older daemons. */
  pr_resume_max_per_check?: number;
  /** DPES-1108. The most pull-request resumes in all, 1 to 50. Absent from older daemons. */
  pr_resume_max_per_pr?: number;
  unattended_pr_tasks?: boolean;
  unattended_full_permission?: boolean;
  default_task_permission?: "restricted" | "auto" | "full";
  /** Sent whole: both limits. */
  worker_limits?: WorkerLimitsWire;
  auto_create_pull_requests?: boolean;
  work_paused?: boolean;
  /** `null` turns the low-battery pause off; a whole number from 5 to 95 sets the threshold. */
  low_battery_threshold_percent?: number | null;
  /** DPES-1296. Overflow to cloud, sent with `enabled`, `after_seconds`, or both. */
  cloud_overflow?: CloudOverflowPatchWire;
  cloud_defaults?: CloudDefaultsPatchWire;
  cloud_first?: boolean;
}

/** How long each kind of record is kept (DPES-1220). `null` is Forever, Off or Never, as the field's choices say. */
export interface RetentionSettings {
  transcript_days: number | null;
  activity_days: number;
  decision_log_days: number | null;
  session_handoffs_keep: number;
  brief_versions_keep: number;
  finished_task_days: number | null;
  idle_deps_days: number | null;
  idle_worktree_days: number | null;
  database_cap_mb: number | null;
  max_live_sessions: number;
  session_idle_minutes: number;
}

/** The notice a conversation carries when retention removed some of its older messages (DPES-1220). */
export interface RetentionNoticeWire {
  pruned_count: number;
  retention_days: number | null;
}

/** `storage.usage` and `storage.usage.refresh` result: what Motif keeps on this machine (DPES-1220). */
export interface StorageUsageReport {
  measured_at_ms: number;
  database_bytes: number;
  task_status_bytes: number;
  worktrees_bytes: number;
  by_kind: StorageRecordKindUsage[];
  by_orchestrator: StorageOrchestratorUsage[];
  worktrees_by_repo: StorageWorktreeRepoUsage[];
  cap_mb: number | null;
  cap_exceeded_protected_only: boolean;
}

export interface StorageRecordKindUsage {
  kind: string;
  label: string;
  bytes: number;
  rows: number;
}

export interface StorageOrchestratorUsage {
  target_kind: string;
  target_id: string | null;
  label: string;
  bytes: number;
  entries: number;
}

export interface StorageWorktreeRepoUsage {
  project_id: string;
  project_name: string;
  total_bytes: number;
  deps_bytes: number;
  slot_count: number;
  idle_slot_count: number;
}

/** `storage.preview` result: what the proposed retention would remove now. Removes nothing. */
export interface StoragePreviewReport {
  total_estimated_bytes: number;
  items: StoragePreviewItem[];
}

export interface StoragePreviewItem {
  kind: string;
  label: string;
  rows_to_remove: number;
  estimated_bytes: number;
  summary: string;
}

/** `storage.cleanup` result: what one pruning pass removed (DPES-1220). */
export interface StorageCleanupReport {
  ran_at_ms: number;
  freed_database_bytes: number;
  freed_task_status_bytes: number;
  freed_worktree_bytes: number;
  transcript_rows_removed: number;
  activity_rows_removed: number;
  decision_rows_removed: number;
  handoffs_removed: number;
  brief_versions_removed: number;
  /** Replaced versions of workstream knowledge documents beyond the newest kept per document. */
  knowledge_versions_removed: number;
  tasks_pruned: number;
  deps_dirs_removed: number;
  worktree_slots_removed: number;
  vacuumed: boolean;
}


/** One wake record inside `conversations.get`. `state`, `outcome` and `skip_reason` stay strings so unknown values survive. */
export interface WakeRecordWire {
  id: string;
  event: string;
  subject: string;
  /** The task the notice is about; null when it names none. Absent from an older daemon. */
  task_id?: string | null;
  notice: string;
  state: string;
  outcome: string | null;
  skip_reason: string | null;
  turn_id: string | null;
  anchor_sequence: number;
  notify: boolean;
  seen: boolean;
  created_at: string;
}

/** `monitoring.get` result, and the result of `monitoring.set`. `mode` and `reason` stay strings so unknown values survive. */
export interface MonitoringWire {
  authority: "none";
  mode: string;
  paused: Array<{ target: ConversationWireTarget; reason: string; until: string | null }>;
  unseen: Array<{ target: ConversationWireTarget; count: number }>;
  epoch: string;
  /** Phase 5b: set while the mode is `away`. Absent from a daemon without `standing_approvals`. */
  away_since_ms?: number | null;
  brief_pending?: boolean;
  /** RFC 3339 time of the next scheduled global check; null while monitoring is off, paused, or has no scheduler. Absent from an older daemon. */
  next_check_at?: string | null;
  /** The stored composer selection of each Global and workstream target. Absent from an older daemon. */
  composers?: MonitoringComposerWire[];
}

/** One target's stored composer selection and the authority its automatic replies act with. `level` and `mode_label` stay strings. */
export interface MonitoringComposerWire {
  target: ConversationWireTarget;
  agent: string | null;
  model: string | null;
  effort: string | null;
  level: string;
  mode_label: string;
}

/** Totals for the return brief window (capability `standing_approvals`, DPES-1105 Phase 5b). */
export interface BriefCountsWire {
  tasks_succeeded: number;
  tasks_failed: number;
  tasks_stalled: number;
  tasks_running: number;
  proposals_approved_by_user: number;
  proposals_approved_by_grant: number;
  executed_by_grant: number;
  failed_under_grant: number;
  proposals_waiting: number;
  deliveries_waiting: number;
  decisions_held: number;
  grant_uses: number;
  grants_expired: number;
  grants_revoked: number;
  quiet_updates: number;
  replies_paused_by_limit: number;
}

/** A standing approval used, expired or revoked in the window. `scope_label` is a project code or a cut title. */
export interface BriefGrantWire {
  id: string;
  scope_kind: "project" | "workstream" | (string & {});
  scope_label: string;
  uses_in_window: number;
  uses_used: number;
  max_uses: number;
  status: string;
}

/** One decision or problem in the brief. `kind` and `state` stay strings so a newer word survives. */
export interface BriefItemWire {
  kind: string;
  id: string;
  title: string;
  state: string;
  project: string | null;
  at_ms: number;
}

export interface BriefWire {
  from_ms: number;
  to_ms: number;
  /** True while the user is still away: the window ends now. */
  open: boolean;
  counts: BriefCountsWire;
  grants: BriefGrantWire[];
  waiting: BriefItemWire[];
  attention: BriefItemWire[];
}

/** `monitoring.brief` result: the brief, or `null` when none is due. */
export interface BriefResultWire {
  authority: "none";
  brief: BriefWire | null;
}

/** `monitoring.brief_ack` result. */
export interface BriefAckWire {
  authority: "none";
  brief_pending: boolean;
}

/** `monitoring.ack` result. */
export interface MonitoringAckWire {
  authority: "none";
  acked: number;
}

/** One decision hold (capability `holds`). `subject_kind` is `approval` (subject id is the task id) or `proposal`; both stay strings. */
export interface HoldWire {
  id: string;
  subject_kind: string;
  subject_id: string;
  /** `YYYY-MM-DD`: the day the decision returns. */
  until_date: string;
  state: string;
}

/** `holds.set` and `holds.release` result. */
export interface HoldResultWire {
  hold: HoldWire;
}

/** `holds.list` result: the holds in force now. */
export interface HoldsListWire {
  holds: HoldWire[];
}

/** One option on a decision question: either a plain label or an object with a one-line description. */
export type QuestionOptionWire = string | { label: string; description?: string | null };

/** One question for the user, bound to a task or conversation (capability `holds`). Kinds and states stay strings so a new value degrades. */
export interface QuestionWire {
  id: string;
  task_id: string | null;
  task_title: string;
  /** A `p-xxxxxxxx` project code, or "". */
  project: string;
  /** Conversation scope (`conversation:global`, `conversation:workstream:...`, `conversation:project:...`), or null. */
  scope?: string | null;
  /** Conversation turn id that raised the question via `decision.ask`, or null. */
  turn_id?: string | null;
  question: string;
  options: QuestionOptionWire[];
  /** Optional 0-based index into `options` marking the recommended choice. */
  recommended?: number | null;
  key: string | null;
  /** `orchestrator` or `worker`. */
  raised_by: string;
  /** `open`, `answered` or `reconciled`. */
  state: string;
  /** `YYYY-MM-DD` while a deferral is in the future, else null. */
  deferred_until: string | null;
  created_at: string;
  closing: { kind: string; text: string; recorded_at: string; amended?: boolean } | null;
  amendable?: boolean;
  retractable?: boolean;
}

/** `decisions.list` (open questions) or `decisions.recent` (recent user answers). */
export interface QuestionsListWire {
  questions: QuestionWire[];
}

/** A decision write returns the stored question. Amendments may be saved without delivery. */
export interface QuestionResultWire {
  question: QuestionWire;
  delivery?: "history_only";
}

/** One check of a pull request. `name` is remote text; `result` is the host's word for the outcome (pass, fail, pending). */
export interface PullCheckWire {
  name: string;
  result: string;
}

/** What `merge_verdict` and the merge worker last said of a task's merge request; null when none was made. */
export interface PullMergeWire {
  state: string;
  refusal: string | null;
}

/** The facts of a pull request the daemon last read, shared by a `pulls.*` row and a `delivery.merge` card's `target.pull`. */
export interface PullFactsWire {
  merge_method: string;
  required_total: number;
  required_passed: number;
  required_failed: number;
  checks: PullCheckWire[];
  observed_age_secs: number;
  /** The refusal code `merge_verdict` gives now (for example `checks_red`); null when a merge would be allowed. */
  refusal?: string | null;
}

/** One watched pull request (capability `landing`). `state` is open, merged or closed; `title`, `branch` and `base_branch` are remote text. */
export interface PullWire {
  task_id: string;
  number: number;
  state: string;
  /** The full 40 character commit. */
  head_sha: string;
  base_branch: string;
  branch: string;
  /** A boolean or the host's word; read by one mapping function. */
  mergeable: boolean | string | null;
  required_total: number;
  required_passed: number;
  required_failed: number;
  checks: PullCheckWire[];
  title: string;
  observed_age_secs: number;
  merge: PullMergeWire | null;
}

/** `pulls.list` result. */
export interface PullsListWire {
  pulls: PullWire[];
}

/** `pulls.refresh` result: the one row, after a fresh read. */
export type PullsRefreshWire = PullWire;

/** Why `pulls.feedback` could not read a pull request. `message` is text from `gh`: show it as plain text. */
export type PullRequestFeedbackFaultWire =
  | { kind: "not_installed" }
  | { kind: "not_authenticated" }
  | { kind: "forbidden" }
  | { kind: "rate_limited"; reset_at_ms: number | null }
  | { kind: "other"; message: string };

/** A review of a pull request. `reviewer` and `body` are remote text. */
export interface PullRequestReviewWire {
  id: string;
  reviewer: string | null;
  state: "changes_requested" | "commented";
  body: string;
  url: string;
  submitted_at: string | null;
}

/** A conversation comment, or a comment inside a review thread. `author` and `body` are remote text. */
export interface PullRequestCommentWire {
  id: string;
  author: string | null;
  body: string;
  url: string;
  created_at: string;
}

/** An unresolved review thread (the daemon drops resolved ones). `path` is remote text. */
export interface PullRequestThreadWire {
  id: string;
  path: string;
  line: number | null;
  is_outdated: boolean;
  url: string;
  comments: PullRequestCommentWire[];
}

/** The last successful read of a pull request's feedback. `complete: false` means a limit was reached and the lists are partial. */
export interface PullRequestFeedbackViewWire {
  reviews: PullRequestReviewWire[];
  comments: PullRequestCommentWire[];
  threads: PullRequestThreadWire[];
  complete: boolean;
}

/** One watched pull request's feedback. `new_keys` are `review:<id>`, `comment:<id>`, `thread:<id>` and `thread_comment:<id>`; always empty on the first read. */
export interface PullRequestFeedbackItemWire {
  task_id: string;
  project_id: string;
  number: number;
  url: string | null;
  fetched_at_ms: number | null;
  next_poll_at_ms: number;
  observed_at_ms: number | null;
  fault: PullRequestFeedbackFaultWire | null;
  feedback: PullRequestFeedbackViewWire;
  new_keys: string[];
}

/** `pulls.feedback` result (capability `landing`). A read; the daemon runs the operator's own `gh`. */
export interface PullsFeedbackWire {
  items: PullRequestFeedbackItemWire[];
}

/** What a standing approval is bound to: one project (by its short code) or one workstream. `label` is a folder name or a title, never a path. */
export interface GrantScopeWire {
  kind: "project" | "workstream" | (string & {});
  id: string;
  label?: string;
}

/** One standing approval (capability `standing_approvals`, DPES-1105 Phase 5). `status` stays a string so a newer state survives. */
export interface GrantWire {
  id: string;
  scope: GrantScopeWire;
  kinds: string[];
  created_at_ms: number;
  expires_at_ms: number;
  max_uses: number;
  uses_used: number;
  token_budget: number;
  /** Tokens the tasks started under the grant reported so far; tasks that report none count zero. */
  tokens_spent: number;
  status: "active" | "revoked" | "expired" | "exhausted" | "budget_exhausted" | (string & {});
  revoked_at_ms: number | null;
  /** N8 merge grant only: the head branch must start with this. Null on any other grant. */
  branch_prefix?: string | null;
  /** True for an unattended merge grant. Absent from older daemons. */
  confirm_unattended_merge?: boolean;
}

/** The limits and the kinds a grant may name; the form offers nothing else. */
export interface GrantPolicyWire {
  grantable_kinds: string[];
  default_expires_in_secs: number;
  max_expires_in_secs: number;
  min_expires_in_secs: number;
  default_max_uses: number;
  max_max_uses: number;
  max_token_budget: number;
  /** N8: true when the daemon takes an unattended merge grant. The merge kind is never in `grantable_kinds`. */
  merge_kind_available?: boolean;
  merge_default_max_uses?: number;
  merge_max_max_uses?: number;
  merge_max_expires_in_secs?: number;
}

/** `grants.list` result. */
export interface GrantsListWire {
  grants: GrantWire[];
  more: boolean;
  policy: GrantPolicyWire;
}

/** `grants.create` params (user-only). `token_budget` is required. */
export interface GrantsCreateParams {
  scope: { kind: "project" | "workstream"; id: string };
  kinds: string[];
  expires_in_secs: number;
  max_uses: number;
  token_budget: number;
  /** Sent as true only for an unattended merge grant (`delivery.merge`). */
  confirm_unattended_merge?: boolean;
  branch_prefix?: string;
}

/** `grants.create` result. */
export interface GrantCreateResultWire {
  grant: GrantWire;
}

/** `grants.revoke` result (user-only). `stopped` counts approved actions that had not started and were failed. */
export interface GrantRevokeResultWire {
  grant: GrantWire;
  stopped: number;
}

/** `grants.delete` result (user-only). `deleted` is false when already deleted; `stopped` counts pending approved actions stopped. */
export interface GrantDeleteResultWire {
  deleted: boolean;
  stopped: number;
}

/** Time-bound CLI permission duration code (capability `cli_permissions`). */
export type CliDurationCode = "1h" | "1d" | "30d" | "6m" | "1y" | "forever";

/** Status of a CLI permission grant. */
export type CliGrantStatus = "active" | "expired" | "revoked";

/** Scope of a CLI permission grant: machine-wide or a single project code. */
export type CliGrantScopeWire =
  | { kind: "machine" }
  | { kind: "project"; id: string; label?: string };

/** One CLI permission grant (capability `cli_permissions`). `status` stays open so newer states survive. */
export interface CliGrantWire {
  id: string;
  cli: string;
  scope: CliGrantScopeWire;
  duration: CliDurationCode | (string & {});
  created_at_ms: number;
  expires_at_ms: number | null;
  revoked_at_ms: number | null;
  status: CliGrantStatus | (string & {});
}

/** Guarded CLIs and allowed duration codes advertised by the daemon. */
export interface CliGrantPolicyWire {
  guarded_clis: string[];
  durations: CliDurationCode[];
}

/** `cli_permissions.list` result. */
export interface CliGrantsListWire {
  grants: CliGrantWire[];
  more: boolean;
  policy: CliGrantPolicyWire;
}

/** `cli_permissions.grant` params (user-only). */
export interface CliGrantsGrantParams {
  cli: string;
  scope: { kind: "machine" } | { kind: "project"; id: string };
  duration: CliDurationCode;
  idempotency_key: string;
}

/** `cli_permissions.grant` result. */
export interface CliGrantsGrantResultWire {
  grant: CliGrantWire;
}

/** `cli_permissions.revoke` result (user-only). */
export interface CliGrantsRevokeResultWire {
  grant: CliGrantWire;
}

/** Where a configured MCP server applies (capability `mcp_servers`): every project on this machine, or the project with this id. */
export type McpServerScopeWire = { kind: "machine" } | { kind: "project"; id: string };

/** A configured MCP server's transport as the daemon reports it. Header and environment values are never returned, only their names. */
export type McpServerTransportWire =
  | { kind: "http"; url: string; header_names: string[] }
  | { kind: "sse"; url: string; header_names: string[] }
  | { kind: "stdio"; command: string; args: string[]; env_names: string[] };

/** A transport `mcp_servers.add` takes. Header and environment values are secrets: sent once, never returned. */
export type McpServerTransportInputWire =
  | { kind: "http"; url: string; headers?: Array<{ name: string; value: string }> }
  | { kind: "sse"; url: string; headers?: Array<{ name: string; value: string }> }
  | { kind: "stdio"; command: string; args?: string[]; env?: Array<{ name: string; value: string }> };

/** One configured MCP server (capability `mcp_servers`). */
export interface McpServerWire {
  id: string;
  name: string;
  transport: McpServerTransportWire;
  scope: McpServerScopeWire;
  enabled: boolean;
  created_at_ms: number;
  updated_at_ms: number;
}

/** `mcp_servers.list` result. */
export interface McpServersListWire {
  servers: McpServerWire[];
}

/** `mcp_servers.add` params (user-only). */
export interface McpServersAddParams {
  idempotency_key: string;
  name: string;
  transport: McpServerTransportInputWire;
  scope: McpServerScopeWire;
  enabled?: boolean;
}

/** `mcp_servers.add` result. */
export interface McpServersAddResultWire {
  server: McpServerWire;
  created: boolean;
}

/** `mcp_servers.set_enabled` result (user-only). */
export interface McpServersSetEnabledResultWire {
  server: McpServerWire;
}

/** `mcp_servers.remove` result (user-only). */
export interface McpServersRemoveResultWire {
  removed: boolean;
  server_id: string;
}

/** One MCP server another AI tool on this computer configures (`mcp_servers.discover`). Only names are returned. */
export interface DiscoveredMcpServerWire {
  name: string;
  source: string;
  source_label: string;
  source_path: string;
  transport: McpServerTransportWire;
}

/** One place `mcp_servers.discover` looked. `found` is false when the file is missing or unreadable. */
export interface McpDiscoverySourceWire {
  source: string;
  label: string;
  path: string;
  found: boolean;
  server_count: number;
}

/** `mcp_servers.discover` result (user-only). */
export interface McpServersDiscoverResultWire {
  servers: DiscoveredMcpServerWire[];
  scanned_sources: McpDiscoverySourceWire[];
}

/**
 * DPES-881 `cloud.submit` params (user-only). The daemon derives every other submit value from the task and its
 * configuration, and refuses any present value that differs. The daemon owns the request id, so the app names none.
 */
export interface CloudSubmitParams {
  task_id: string;
  assignment_id?: string;
}

/** `cloud.submit` result: the run the service created or replayed. */
export interface CloudSubmitReceiptWire {
  run_id: string;
  request_uuid: string;
  status: string;
}

export type CloudWorkKind = "report" | "files";
export type CloudWorkPolicy = "synthetic" | "approved";

export interface CloudWorkDraft {
  kind: CloudWorkKind;
  input_policy: CloudWorkPolicy;
  task: string;
  inputs: string[];
  outputs: string[];
}

interface CloudWorkOutput {
  name: string;
  media_type: string;
}

interface CloudWorkFile extends CloudWorkOutput {
  size_bytes: number;
  sha256: string;
}

export interface CloudWorkPreview {
  approval: { request_uuid: string; approval_sha256: string };
  inputs: (CloudWorkFile & { path: string })[];
  source_sha256: string;
}

export interface CloudWorkReference {
  run_id: string;
  source_sha256: string;
  kind: CloudWorkKind;
  outputs: CloudWorkOutput[];
}

export interface CloudWorkResult {
  report: string;
  package_sha256: string;
  outputs: CloudWorkFile[];
}

type CloudWorkRunParams = { reference: CloudWorkReference };

export interface CloudWorkCalls {
  "cloud.work_preview": { params: CloudWorkDraft; result: CloudWorkPreview };
  "cloud.work_submit": {
    params: { draft: CloudWorkDraft; approval: CloudWorkPreview["approval"] };
    result: { reference: CloudWorkReference; status: string };
  };
  "cloud.work_status": { params: CloudWorkRunParams; result: { run_id: string; state: string; attempt: number } };
  "cloud.work_result": { params: CloudWorkRunParams; result: CloudWorkResult };
  "cloud.work_save": {
    params: CloudWorkRunParams & { package_sha256: string; name: string; directory: string };
    result: { saved: string };
  };
}

/** `cloud.status` and `cloud.cancel` result: the service's run view, passed through. */
export interface CloudRunViewWire {
  run_id: string;
  state: string;
  /** `null` while the run has no failure. */
  failure: unknown;
}

/** `cloud.logs` entry: a sequence number and its lines. */
export interface CloudLogEntryWire {
  seq: number;
  lines: string[];
}

/** `cloud.logs` gap: a sequence range the log does not hold. */
export interface CloudLogGapWire {
  from_seq: number;
  to_seq: number;
}

/** `cloud.logs` result: pages read from the cursor until caught up or `max_pages` ran out. */
export interface CloudLogsWire {
  attempt: number;
  entries: CloudLogEntryWire[];
  gaps: CloudLogGapWire[];
  next_cursor: string | null;
  caught_up: boolean;
  watermark: number;
}

/** `cloud.source_export` params. `commit` must be a full lowercase SHA-1. */
export interface CloudSourceExportParams {
  repo: string;
  commit: string;
  task_file: string;
  out_dir: string;
}

/** `cloud.source_export` result. */
export interface CloudSourceExportWire {
  base_sha: string;
  source_digest: string;
  task_digest: string;
  archive_path: string;
  archive_sha256: string;
  archive_size: number;
}

/** `cloud.fetch` result: the run's verified result, downloaded into `out_dir`. */
export interface CloudFetchWire {
  run_id: string;
  attempt: number;
  base_sha: string;
  final_sha: string;
  bundle: string;
  result: unknown;
}

/** `cloud.result_import` result: the local review branch created in the repo. */
export interface CloudResultImportWire {
  branch: string;
  sha: string;
  base_sha: string;
}

/** `cloud.github.status`. With the controller's GitHub source off, or no cloud configuration, `available` is false. */
export type CloudGithubStatusWire =
  | {
      available: false;
      reason: "source_off" | "cloud_not_configured";
      connected: false;
      login: null;
      refresh_expires_at: null;
    }
  | { available: true; reason: null; connected: false; login: null; refresh_expires_at: null }
  | { available: true; reason: null; connected: true; login: string; refresh_expires_at: string };

/** `cloud.github.connect`: the code to enter at GitHub and where to enter it. The device code stays on the controller. */
export interface CloudGithubAuthorizationWire {
  flow_id: string;
  app_slug: string;
  user_code: string;
  verification_uri: string;
  expires_in: number;
  interval: number;
}

/** `cloud.github.poll`: one poll of a pending flow. `pending` names the seconds to wait before the next poll. */
export type CloudGithubPollWire =
  | { status: "pending"; interval: number }
  | { status: "connected"; login: string; github_user_id: number }
  | { status: "expired" }
  | { status: "denied" };

/** `cloud.github.disconnect`. `revoked_at_github` is null when no grant existed, and false when GitHub did not confirm. */
export interface CloudGithubRevocationWire {
  connected: boolean;
  revoked_at_github: boolean | null;
}

/** `cloud.check_sign_in`: deterministic check of this machine's Google Cloud sign-in. */
export type CloudSignInStatusWire = "not_configured" | "signed_in" | "sign_in_required" | "unreachable";

export interface CloudSignInCheckWire {
  status: CloudSignInStatusWire;
  command?: string | null;
  detail?: string | null;
}

/** A memory document's kind (capability `standing_approvals`, DPES-1108 phase 6). */
export type MemoryKindWire = "preference" | "learning" | "brief" | "commitment";

/** Who wrote a memory entry: the user in Settings, or the orchestrator through an approved proposal. */
export type MemoryAuthorWire = "user" | "orchestrator";

/** One keyed, one-line memory entry. `stale` is the daemon's: unconfirmed for longer than `stale_after_days`. */
export interface MemoryEntryWire {
  key: string;
  text: string;
  written_by: MemoryAuthorWire;
  created_at_ms: number;
  confirmed_at_ms: number;
  stale: boolean;
}

/** A removed or replaced entry. Nothing is deleted: a row can be restored once. */
export interface MemoryArchivedWire {
  id: number;
  key: string;
  text: string;
  written_by: MemoryAuthorWire;
  archived_at_ms: number;
  reason: "removed" | "replaced";
  restored: boolean;
}

/**
 * `memory.list` result: one (kind, scope) document. `scope` is `global`, `workstream:` plus an id, or `project:` plus a
 * project id. Entries are most recently confirmed first; archived rows newest first, at most 50.
 */
export interface MemoryListWire {
  kind: MemoryKindWire;
  scope: string;
  entries: MemoryEntryWire[];
  /** Bytes used: the sum of key bytes plus text bytes of every entry. */
  bytes: number;
  budget: number;
  archived: MemoryArchivedWire[];
  limits: { max_key_bytes: number; max_text_bytes: number; stale_after_days: number | null };
}

/** `memory.set` result. It never echoes the text. `over_budget` wrote nothing; `bytes` is what the document would have been. */
export interface MemorySetWire {
  kind: MemoryKindWire;
  scope: string;
  key: string;
  outcome: "created" | "updated" | "confirmed" | "over_budget";
  bytes: number;
  budget: number;
}

/** `memory.remove` result. A removed entry moves to the archive. */
export interface MemoryRemoveWire {
  kind: MemoryKindWire;
  scope: string;
  key: string;
  removed: boolean;
}

/** `memory.restore` result. `bytes` and `budget` come with `over_budget`. */
export interface MemoryRestoreWire {
  archive_id: number;
  outcome: "restored" | "over_budget";
  bytes?: number;
  budget?: number;
}

/** A workstream document's kind (capability `standing_approvals`, DPES-1108). */
export type KnowledgeKindWire = "reference" | "instructions";

/** Who wrote a workstream document: the user, or the orchestrator through a proposal it made. */
export type KnowledgeAuthorWire = "user" | "orchestrator";

/** Whose knowledge a `knowledge.*` call names (DPES-1108): a workstream, or a repository by its project id. */
export type KnowledgeOwner = { kind: "workstream"; id: string } | { kind: "repository"; id: string };
/** The owner a `knowledge.*` reply names by its wire field: `workstream_id`, or `project_id` for a repository. */
export type KnowledgeOwnerIdWire = { workstream_id: string } | { project_id: string };
/** The owner a `knowledge.list` reply names, with that owner's archive flag. */
export type KnowledgeOwnerStateWire = { workstream_id: string; workstream_archived: boolean } | { project_id: string; repository_archived: boolean };

/** A refusal's stable code, named by the core. The app words it; the daemon never sends text. */
export type KnowledgeRefusalWire =
  | "bad_key"
  | "empty_title"
  | "title_too_long"
  | "empty_summary"
  | "summary_too_long"
  | "empty_body"
  | "body_too_long"
  | "instructions_too_long"
  | "control_character"
  | "looks_sensitive"
  | "over_budget"
  | "too_many_documents"
  | "instructions_exists"
  | "workstream_archived"
  | "key_in_use"
  | "already_restored"
  | "instructions_not_allowed"
  | "repository_archived";

/** The field a content refusal names. */
export type KnowledgeFieldWire = "key" | "title" | "summary" | "body";

/** One document in the index. No body. `stale` is the daemon's: unconfirmed for longer than `stale_after_days`. */
export interface KnowledgeDocumentWire {
  key: string;
  kind: KnowledgeKindWire;
  title: string;
  summary: string;
  written_by: KnowledgeAuthorWire;
  created_at_ms: number;
  confirmed_at_ms: number;
  stale: boolean;
  bytes: number;
}

/** A replaced or removed document. Nothing is deleted: a row can be restored once. No body. */
export interface KnowledgeArchivedWire {
  id: number;
  key: string;
  kind: KnowledgeKindWire;
  title: string;
  summary: string;
  written_by: KnowledgeAuthorWire;
  archived_at_ms: number;
  reason: "removed" | "replaced";
  archived_by: KnowledgeAuthorWire;
  restored: boolean;
  bytes: number;
}

/**
 * `knowledge.list` result: one owner's index (a workstream's instructions first, then most recently confirmed), one page of its archive
 * (newest first, at most 50, and the rows below `archive_before_id` when that was sent) and its limits. Bodies are never listed.
 */
export type KnowledgeListWire = KnowledgeOwnerStateWire & {
  documents: KnowledgeDocumentWire[];
  /** Bytes used: the key, title, summary and body bytes of every document. */
  bytes: number;
  budget: number;
  count: number;
  max_documents: number;
  archived: KnowledgeArchivedWire[];
  /** True when older removed rows exist below the last row of `archived`. */
  archive_has_more: boolean;
  limits: {
    max_key_bytes: number;
    max_title_chars: number;
    max_summary_bytes: number;
    max_body_bytes: number;
    max_instructions_bytes: number;
    stale_after_days: number;
  };
};

/** `knowledge.get` result: one document with its body. */
export type KnowledgeGetWire = KnowledgeOwnerIdWire & {
  key: string;
  kind: KnowledgeKindWire;
  title: string;
  summary: string;
  body: string;
  written_by: KnowledgeAuthorWire;
  created_at_ms: number;
  confirmed_at_ms: number;
  stale: boolean;
};

/** The document `knowledge.set` writes. The idempotency key is passed separately. */
export interface KnowledgeDocumentInputWire {
  key: string;
  kind: KnowledgeKindWire;
  title: string;
  summary: string;
  body: string;
}

/** `knowledge.set` result. It never echoes the title, summary or body. A refusal wrote nothing. */
export type KnowledgeSetWire = KnowledgeOwnerIdWire & {
  key: string;
  outcome: "created" | "updated" | "confirmed" | "refused";
  refusal?: KnowledgeRefusalWire;
  field?: KnowledgeFieldWire;
  /** The workstream's total after the write, or the size it would have had for `over_budget`. */
  bytes: number;
  budget: number;
};

/** `knowledge.confirm` result. */
export type KnowledgeConfirmWire = KnowledgeOwnerIdWire & {
  key: string;
  outcome: "confirmed" | "refused";
  refusal?: KnowledgeRefusalWire;
};

/** `knowledge.remove` result. A removed document moves to the archive. */
export type KnowledgeRemoveWire = KnowledgeOwnerIdWire & {
  key: string;
  outcome: "removed" | "refused";
  refusal?: KnowledgeRefusalWire;
};

/** `knowledge.restore` result. `bytes` and `budget` are sent with a refusal that concerns size. */
export interface KnowledgeRestoreWire {
  archive_id: number;
  outcome: "restored" | "refused";
  refusal?: KnowledgeRefusalWire;
  bytes?: number;
  budget?: number;
}

/** A task the global conversation routed to this workstream (DPES-1105 6a). `title` is the daemon's short objective. */
export interface ConversationRoutedInWire {
  task_id: string;
  title: string;
  routed_at: string;
  state: string;
}

/** A request the global orchestrator routed to a workstream (DPES-1108). `id` is the correlation id. */
export interface CoordinatorRoutedRequestWire {
  id: string;
  work: string;
  answered: boolean;
  created_at: string;
}

/** One entry of a coordinator's parent channel. A `daemon` row is an app fact; a `coordinator` note is agent text. */
export interface CoordinatorReportWire {
  id: string;
  author: "daemon" | "coordinator" | (string & {});
  verb: string;
  request_id: string | null;
  task_id: string | null;
  key: string | null;
  note: string | null;
  created_at: string;
}

/** A workstream's coordinator state on `conversations.get`. `scope_sentence` is the workstream's summary. Lists are newest first, at most 20 each. */
export interface ConversationCoordinatorWire {
  scope_sentence: string | null;
  open_tasks: number;
  open_requests: number;
  routed_requests: CoordinatorRoutedRequestWire[];
  reports: CoordinatorReportWire[];
}

/** `conversations.get` result: cursor paging, no push stream. */
export interface ConversationWirePage {
  authority: "none";
  target: ConversationWireTarget;
  entries: ConversationWireEntry[];
  more: boolean;
  next_after_sequence: number;
  latest_sequence: number;
  /** Advances on every clear. A reader that sees a new value discards what it has read (DPES-1105). */
  clear_generation: number;
  turn: ConversationWireTurn | null;
  /** Set only while the latest turn runs. Absent from older daemons. */
  activity?: LiveActivityWire | null;
  epoch: string;
  /** The scope's proposals, newest first, on every page (DPES-1105). Absent from older daemons. */
  proposals?: ActionProposalWire[];
  /** True when the daemon held more decided proposals than it sent (count or byte budget). Pending ones are always sent. Absent from older daemons. */
  proposals_more?: boolean;
  /** The scope's newest wake records, oldest first. Absent from daemons without `monitoring`. */
  wake_records?: WakeRecordWire[];
  wake_records_more?: boolean;
  /** Workstream target only: tasks the global conversation routed here, newest first. Absent or empty otherwise (DPES-1105). */
  routed_in?: ConversationRoutedInWire[];
  /** Workstream targets: the coordinator's open work and parent channel. Absent from older daemons (DPES-1108). */
  coordinator?: ConversationCoordinatorWire;
  /** Set only when retention removed some of this scope's older messages (DPES-1220). Absent from older daemons. */
  retention_notice?: RetentionNoticeWire | null;
  /** Messages queued behind a running turn, oldest first (DPES-1133). Absent from older daemons. */
  queued?: QueuedConversationMessageWire[];
}

/** `conversations.clear` result (DPES-1105). Idempotent: nothing to clear reports `cleared: false`. */
export interface ConversationClearResult {
  authority: "none";
  target: ConversationWireTarget;
  cleared: boolean;
  entries_deleted: number;
  turns_deleted: number;
  clear_generation: number;
  epoch: string;
}

export interface ConversationCancelResult {
  authority: "none";
  target: ConversationWireTarget;
  turn: ConversationWireTurn;
  cancel_applied: boolean;
  epoch: string;
}

export interface ConversationInterruptResult {
  authority: "none";
  target: ConversationWireTarget;
  turn: ConversationWireTurn;
  interrupt_applied: boolean;
  epoch: string;
}

export interface ConversationSteerResult {
  authority: "none";
  target: ConversationWireTarget;
  steered: boolean;
  entry?: ConversationWireEntry | ClearedEntryReference;
  turn: ConversationWireTurn | null;
  epoch: string;
}

/** An image a user message carried. Metadata only: the bytes come from `conversations.attachment`. */
export interface ConversationAttachmentWire {
  id: string;
  mime_type: string;
  byte_size: number;
}

/** `conversations.attachment` result: one image's bytes as standard base64, with its metadata. */
export interface ConversationAttachmentResult extends ConversationAttachmentWire {
  data: string;
}

/** A `{code, message}` error or warning on a skill or a staged copy. Codes stay strings so a new one degrades. */
export interface SkillDiagnosticWire {
  code: string;
  message: string;
}

/** One harness and the permission levels at which it loads a skill. Only Auto and Full are observed today. */
export interface SkillLoadedByWire {
  agent: string;
  levels: string[];
}

/** A copy that decides a skill's name for one harness. `effect` is `hidden` or `renamed`; other values stay strings. */
export interface SkillShadowWire {
  agent: string;
  root_id: string;
  path: string;
  effect: string;
}

/** One install or uninstall, as the audit history records it. */
export interface SkillHistoryWire {
  event: string;
  name: string;
  root_id: string;
  path: string;
  source_kind: string;
  source: string;
  commit: string | null;
  digest: string;
  replaced: boolean;
  at_ms: number;
}

/** A hidden entry a root did not read, and why. `path` is the entry's full path. */
export interface SkillSkippedWire {
  path: string;
  reason: string;
}

/** Whether a root loads for one harness at one level. A pair missing from the list was not observed. */
export interface SkillRootLoadWire {
  agent: string;
  level: string;
  loaded: boolean;
}

/** A folder skills load from. `install_target` roots are the only ones MCAO installs into and removes from. */
export interface SkillRootWire {
  id: string;
  label: string;
  path: string;
  scope: string;
  project_id: string | null;
  exists: boolean;
  install_target: boolean;
  loads: SkillRootLoadWire[];
  skill_count: number;
  error_count: number;
  skipped: SkillSkippedWire[];
}

/** One skill folder. A malformed one is still listed with its errors; `description` is null without a readable one. */
export interface SkillWire {
  name: string;
  description: string | null;
  root_id: string;
  path: string;
  loaded_by: SkillLoadedByWire[];
  shadowed_by: SkillShadowWire[];
  description_tokens: number;
  errors: SkillDiagnosticWire[];
  warnings: SkillDiagnosticWire[];
  installed: SkillHistoryWire | null;
}

/** `skills.list` result (capability `skills`, read-only). */
export interface SkillsListWire {
  roots: SkillRootWire[];
  skills: SkillWire[];
  history: SkillHistoryWire[];
}

/** Where a skill to stage comes from: a local folder, copied, or a git URL pinned to the commit it resolves to. */
export type SkillSourceWire = { kind: "folder"; path: string } | { kind: "git"; url: string; ref?: string; subpath?: string };

/** A skill location: one root and the folder path inside it. */
export interface SkillRootRefWire {
  root_id: string;
  path: string;
}

/** One file of a staged copy. `text` is null when the file is not UTF-8 or is over 64 KiB. */
export interface SkillStagedFileWire {
  path: string;
  bytes: number;
  executable: boolean;
  text: string | null;
}

/** `skills.stage` result (user-only). `expires_at_ms` is when the staged copy expires if it is neither installed nor discarded. */
export interface SkillStageWire {
  stage_id: string;
  name: string | null;
  description: string | null;
  commit: string | null;
  digest: string;
  files: SkillStagedFileWire[];
  errors: SkillDiagnosticWire[];
  warnings: SkillDiagnosticWire[];
  conflicts: SkillRootRefWire[];
  expires_at_ms: number;
}

/** `skills.install` result: every location the staged copy was written to. */
export interface SkillInstallWire {
  installed: SkillRootRefWire[];
}

/** `skills.uninstall` result: the one folder that was removed. */
export interface SkillUninstallWire {
  removed: SkillRootRefWire;
}

/** `workflows.jira.projects` item. */
export interface WorkflowsJiraProjectWire {
  id: string;
  key: string;
  name: string;
  project_type: string | null;
}

/** `workflows.jira.projects` result (capability `workflows`, user-only). */
export interface WorkflowsJiraProjectsWire {
  site: string;
  projects: WorkflowsJiraProjectWire[];
}

export interface WorkflowsJiraIssueTypeWire {
  id: string;
  name: string;
  subtask: boolean;
  hierarchy_level: number | null;
}

export interface WorkflowsJiraFieldWire {
  id: string;
  key: string;
  name: string;
  required: boolean;
}

/** `workflows.jira.project_metadata` result. */
export interface WorkflowsJiraProjectMetadataWire {
  site: string;
  project_key: string;
  issue_types: WorkflowsJiraIssueTypeWire[];
  required_fields: WorkflowsJiraFieldWire[];
}

export interface WorkflowsJiraCodeFileWire {
  path: string;
  content: string;
  url: string;
  truncated: boolean;
}

/** `workflows.jira.code_context` result. */
export interface WorkflowsJiraCodeContextWire {
  repo: string;
  default_branch: string;
  commit_sha: string;
  files: WorkflowsJiraCodeFileWire[];
}

export type WorkflowsJiraReadiness = "implementation_ready" | "blocked_pending_clarification";

export interface WorkflowsJiraPublishItemWire {
  issue_type: string;
  summary: string;
  description: string;
  parent_key?: string | null;
  priority?: string | null;
  labels?: string[];
  readiness: WorkflowsJiraReadiness;
  open_questions: string[];
}

/** `workflows.jira.publish` params. */
export interface WorkflowsJiraPublishParams {
  idempotency_key: string;
  project_key: string;
  site?: string;
  items: WorkflowsJiraPublishItemWire[];
}

export interface WorkflowsJiraPublishItemResultWire {
  index: number;
  summary: string;
  status: "created" | "uncertain" | "failed" | "not_attempted";
  key: string | null;
  url: string | null;
  error: string | null;
}

/** `workflows.jira.publish` result. */
export interface WorkflowsJiraPublishResultWire {
  site: string;
  project_key: string;
  results: WorkflowsJiraPublishItemResultWire[];
}

export interface WorkflowsSweptScopeWire {
  scope: string;
  label: string;
  since_ms: number;
}

export interface WorkflowsSkippedScopeWire {
  scope: string;
  label: string;
  reason: string;
}

/** `workflows.capture_lessons.run` result. */
export interface WorkflowsCaptureLessonsResultWire {
  turn_id: string | null;
  swept_scopes: WorkflowsSweptScopeWire[];
  skipped_scopes: WorkflowsSkippedScopeWire[];
}

export type LessonAuditFinding = "still_valid" | "outdated_or_replaced" | "unverified";
export type LessonAuditDecisionKind = "keep" | "verify" | "replace" | "archive";

export interface LessonAuditItemWire {
  scope: string;
  scope_label: string;
  key: string;
  text: string;
  confirmed_at_ms: number;
  stale: boolean;
  finding: LessonAuditFinding;
  has_evidence: boolean;
  evidence: string;
  recommended_decision: LessonAuditDecisionKind;
  proposed_text: string | null;
}

/** `workflows.lessons_audit.start` result and `workflows.lessons_audit.pending` payload. */
export interface LessonAuditBatchWire {
  id: string;
  state: "pending" | "applied" | "dismissed";
  created_at_ms: number;
  applied_at_ms: number | null;
  items: LessonAuditItemWire[];
}

export interface WorkflowsLessonsAuditPendingWire {
  batch: LessonAuditBatchWire | null;
}

export interface LessonAuditDecisionWire {
  scope: string;
  key: string;
  decision: LessonAuditDecisionKind;
  replacement_text?: string | null;
  expected_confirmed_at_ms: number;
  expected_text: string;
}

/** `workflows.lessons_audit.apply` params. */
export interface LessonAuditApplyParams {
  idempotency_key: string;
  batch_id: string;
  decisions: LessonAuditDecisionWire[];
}

export interface LessonAuditApplyItemResultWire {
  scope: string;
  key: string;
  decision: LessonAuditDecisionKind;
  status: "kept" | "verified" | "replaced" | "archived" | "skipped_changed" | "over_budget" | "error";
  reason: string | null;
}

/** `workflows.lessons_audit.apply` result. */
export interface LessonAuditApplyResultWire {
  batch_id: string;
  results: LessonAuditApplyItemResultWire[];
}

export type ForceStopUnconfirmedReason =
  | "identity_unverifiable"
  | "kill_survivors"
  | "local_stop_unverified"
  | "owner_not_live"
  | "cloud_stop_pending"
  | "cloud_unreachable";

/** Only `cloud_cancelled` proves termination; an unconfirmed outcome may still change task state. */
export type ForceStopOutcome =
  | { proof: "cloud_cancelled" }
  | { proof: "unconfirmed"; reason: ForceStopUnconfirmedReason; detail?: string };

/** `tasks.force_stop` result: current task state, stop proof, and whether the outcome was journaled. */
export interface ForceStopResult {
  task: TaskRecord;
  outcome: ForceStopOutcome;
  audit_recorded: boolean;
}
