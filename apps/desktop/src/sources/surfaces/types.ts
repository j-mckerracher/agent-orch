/**
 * Frontend boundary interfaces D9-D16 for the operator-experience surfaces
 * (M7-03; registry rules in `docs/ui/wireframe.md`).
 * Architecture: `docs/technical-implementation-plan.md` at the repository root.
 *
 * These are frontend interfaces, not additional daemon methods.
 *
 * Every source has up to three adapters behind one interface:
 * - fixture (`surfaces/fixtures.ts`): PLACEHOLDER DATA, provenance `fixture`,
 *   ids prefixed `fixture:`. Never sends a daemon request. Illustrative
 *   wireframe numbers (20/24 slots, $26.00, CPU 44%) exist only here.
 * - derived (`surfaces/derived.ts`): reads methods the daemon already has,
 *   provenance `daemon` with the methods used by the selected source or target,
 *   including its writes. Missing capabilities are unsupported; unobserved
 *   values are unknown. It never serves fixture data.
 * - local (`surfaces/search.ts`): D15 only; indexes what D9 and D16 returned.
 *
 * Failure semantics (shared by every read):
 * - Reads resolve; they do not reject. A fixture "loading" scenario never resolves.
 * - `ok`: data was obtained; `observedAt`/`ageMs` say when. A known-empty
 *   collection is `ok` with an empty array.
 * - `unavailable`: the answer could not be obtained now (disconnected, timeout,
 *   daemon error). A retry may help. A failed live call is `unavailable` with
 *   daemon provenance and is never replaced by fixture data.
 * - `unsupported`: this daemon or platform has no such source (missing method
 *   or capability, or no daemon concept at all). Retrying will not help.
 * - `unknown`: no value has been observed, or the answer cannot establish it.
 * - Unknown is never zero: absent numbers are an `unknown`/`unsupported`
 *   `Measured`, never `0`. An observed empty collection is `[]`; an unread
 *   collection is unknown. Nullable identifiers and timestamps explicitly mark
 *   missing metadata, not a measured count.
 * - Simulated actions exist on fixture adapters only. Derived adapters reject
 *   them with `DaemonError("method-unavailable")` so no fixture action is
 *   silently inert and none can reach a real mutation.
 * - Every adapter result carries an observation. Non-ok observations date the status
 *   attempt, not a successful data read; they never imply retained data is fresh.
 * - The derived mutations are D10 `send` and `cancel` (`conversations.send`, `conversations.cancel`), D9 `workstreams.*`
 *   writes and D17 `settings.set`. Ids prefixed `fixture:` are refused (`invalid-params`) before any request.
 */
import type {
  ApprovalState,
  CheckSignInResponse,
  CliDurationCode,
  CopilotSignInRecord,
  DeliveryPolicy,
  EffectivePolicyChoice,
  EffectivePolicyResult,
  KnowledgeOwner,
  LessonAuditApplyParams,
  LessonAuditApplyResultWire,
  LessonAuditBatchWire,
  LoadMeterName,
  LoginResponse,
  QuestionStance,
  SkillSummary,
  TaskKind,
  TaskState,
  WorkflowsCaptureLessonsResultWire,
  WorkflowsJiraCodeContextWire,
  WorkflowsJiraProjectMetadataWire,
  WorkflowsJiraProjectsWire,
  WorkflowsJiraPublishParams,
  WorkflowsJiraPublishResultWire,
} from "../../daemon/types";
import type { UsageTokenWarningsWire } from "../../daemon/usageWire";
import type { Placement } from "../../daemon/placement";
import type { ForceStopOutcome } from "../../daemon/types";
import type { Provenance, SimulatedReceipt, SourceId } from "../types";

export type { KnowledgeOwner, Provenance, SimulatedReceipt, SourceId };

export type SurfaceId = Extract<SourceId, "D9" | "D10" | "D11" | "D12" | "D13" | "D14" | "D15" | "D16" | "D17">;

export type SurfaceStatus = "ok" | "unavailable" | "unsupported" | "unknown";

/** When data or a non-ok status was observed. `ageMs` is relative to the adapter's clock at read time. */
export interface Observation {
  observedAt: string;
  ageMs: number;
}

/** Result of one source read; always carries the provenance to label it. */
export type SurfaceResult<T> =
  | ({ status: "ok"; data: T; provenance: Provenance } & Observation)
  | ({ status: Exclude<SurfaceStatus, "ok">; reason: string; provenance: Provenance } & Observation);

/** One value inside a snapshot, with its own state and observation age. */
export type Measured<T> =
  | ({ status: "ok"; value: T } & Observation)
  | { status: Exclude<SurfaceStatus, "ok">; reason: string };

export type SurfaceReceipt = SimulatedReceipt & { id: string };

// D9 -- WorkstreamSource. Derived: workstreams.list / workstreams.get joined with tasks.list (M7-07 methods).
export interface WorkstreamTask {
  id: string;
  /** Owning project of the linked task, as the daemon reports it. */
  projectId: string;
  /** The objective this task is linked under; null when linked to the workstream only. */
  objectiveId: string | null;
  /** Optional short display title from the task contract. */
  title?: string;
  /** Task contract objective text; empty when `tasks.list` no longer returns the linked task. */
  objective: string;
  state: TaskState;
  agent: string;
  dependencies: string[];
  /** Audit correlation ids of the task's attempts (DPES-741), so a search by one names the task. */
  correlationIds?: string[];
}
export type WorkstreamLifecycle = "active" | "suspended" | "archived";
export type GateState = "pending" | "verified" | "failed";
export interface WorkstreamGate {
  id: string;
  label: string;
  state: GateState;
  /** Task whose result evidences the gate, when the daemon recorded one. */
  evidenceTaskId: string | null;
}
export interface WorkstreamObjective {
  id: string;
  title: string;
  description: string;
  revision: number;
  gates: WorkstreamGate[];
}
export interface Workstream {
  /** Derived: the daemon workstream id. Fixture: `fixture:` id. */
  id: string;
  title: string;
  summary: string;
  /** Advisory: the scheduler does not consult it, so suspending does not stop dispatch. */
  state: WorkstreamLifecycle;
  /** Optimistic-concurrency token required by `workstreams.update`. */
  revision: number;
  projectIds: string[];
  /** Declared repositories as project ids, sorted. Linked tasks may touch others, which `projectIds` lists. */
  repositories: string[];
  /** The daemon's workstream id for `conversations.*`. Absent until the workstream lookup (M7-07) supplies it. */
  workstreamId?: string;
  tasks: WorkstreamTask[];
  /** A zero is a real count only when this result is `ok`; unread counts are unknown. */
  counts: Measured<Record<TaskState, number>>;
  /**
   * Set when the daemon listed this workstream but its detail read failed. Title, summary,
   * state and revision come from the list; tasks, counts and objectives are unknown, not empty.
   */
  unreadReason?: string;
  /** A workstream holds any number of objectives; a live workstream with none is `ok` with `[]`. */
  objectives: Measured<WorkstreamObjective[]>;
  /** The parent workstream of a sub-workstream; null for a top-level workstream. Immutable once set. */
  parentId: string | null;
  /** Sub-workstreams that are not archived, as `workstreams.list` counts them. Null when the daemon does not say. */
  activeChildren: number | null;
  /** Times this workstream's own sub-workstream creates were refused by a cap. Unknown when the detail was not read or the daemon predates caps. */
  capHits: Measured<CapHits>;
  /** Sub-workstreams only: open requests and the newest reports to the parent. Null for a top-level workstream, which has none. */
  coordination: Measured<CoordinatorState> | null;
}
/** How often a workstream refused a sub-workstream, by cap. `lastHitAtMs` is null until the first hit. */
export interface CapHits {
  depth: number;
  breadth: number;
  lastHitAtMs: number | null;
}
/** The daemon's acknowledgement of one workstream mutation. */
export interface WorkstreamMutation {
  id: string;
  /** Revision after the change, when the daemon returned one. */
  revision: number | null;
  at: string;
}
/** A plan edit that queued new tasks in place of `replaced` (empty for an added task). `id` is the first created task. */
export interface WorkstreamPlanEdit extends WorkstreamMutation {
  created: string[];
  replaced: string[];
}
/** A removed task; `cancelled` is true when it had not started and the daemon cancelled it first. */
export interface WorkstreamTaskRemoval extends WorkstreamMutation {
  cancelled: boolean;
}
/** The task fields `addTask` sends; the policy defaults are the submit form's. */
export interface WorkstreamNewTask {
  projectId: string;
  objective: string;
  kind: TaskKind;
  agent: string;
  /** The workstream objective to link the task under; omitted links it to the workstream only. */
  objectiveId?: string;
}
/** Execution policy fields of a task; `setTaskPolicy` sends only the ones given, and needs at least one. */
export interface WorkstreamTaskPolicy {
  permission?: PermissionLevel;
  autonomy?: "WorkspaceWrites" | "ApprovalRequired";
  delivery?: DeliveryPolicy;
  maxRetries?: number;
  maxRepairs?: number;
}
export interface WorkstreamSource {
  readonly provenance: Provenance;
  /** Lists daemon workstreams and linked tasks; unread details keep an explicit unknown reason. */
  workstreams(): Promise<SurfaceResult<Workstream[]>>;
  /*
   * Real mutations (`workstreams.*`). Fixture adapters reject them and derived adapters refuse
   * `fixture:` ids before any request. Every mutation carries an idempotency key; writes carry
   * the revision the caller last read, and a stale one is a `conflict` the caller resolves by re-reading.
   */
  create(title: string, summary?: string, repositories?: string[]): Promise<WorkstreamMutation>;
  update(
    target: { id: string; revision: number },
    change: { title?: string; summary?: string; state?: WorkstreamLifecycle },
  ): Promise<WorkstreamMutation>;
  /** Moves a workstream to the top of the daemon's list order. Advisory: the scheduler does not consult it. */
  prioritize(workstreamId: string): Promise<WorkstreamMutation>;
  addObjective(workstreamId: string, objective: { title: string; description?: string; gates?: string[] }): Promise<WorkstreamMutation>;
  reviseObjective(
    target: { id: string; revision: number },
    change: { title?: string; description?: string; addGates?: string[] },
  ): Promise<WorkstreamMutation>;
  setGate(
    target: { id: string; revision: number },
    gateId: string,
    state: GateState,
    evidenceTaskId?: string,
  ): Promise<WorkstreamMutation>;
  linkTask(workstreamId: string, taskId: string, objectiveId?: string): Promise<WorkstreamMutation>;
  unlinkTask(workstreamId: string, taskId: string): Promise<WorkstreamMutation>;
  /** Declares a registered repository on the workstream. A stale revision or an existing declaration is a conflict. */
  addRepository(target: { id: string; revision: number }, projectId: string): Promise<WorkstreamMutation>;
  /** Removes a declared repository. The repository need not still be registered. */
  removeRepository(target: { id: string; revision: number }, projectId: string): Promise<WorkstreamMutation>;
  /*
   * Plan edits (OX-W9). The daemon queues the new tasks, links them under the same objective and
   * cancels a replaced task that had not started; the replaced task stays linked as history.
   */
  addTask(workstreamId: string, task: WorkstreamNewTask): Promise<WorkstreamPlanEdit>;
  splitTask(workstreamId: string, taskId: string, objectives: string[]): Promise<WorkstreamPlanEdit>;
  combineTasks(workstreamId: string, taskIds: string[], objective: string): Promise<WorkstreamPlanEdit>;
  removeTask(workstreamId: string, taskId: string): Promise<WorkstreamTaskRemoval>;
  reassignTask(workstreamId: string, taskId: string, agent: string): Promise<WorkstreamPlanEdit>;
  setTaskPolicy(workstreamId: string, taskId: string, policy: WorkstreamTaskPolicy): Promise<WorkstreamPlanEdit>;
}

// D10 -- ConversationSource. Global and workstream turns use conversations.get/send/cancel.
export type ConversationTarget =
  | { kind: "global" }
  /** A daemon workstream or sub-workstream (`conversations.*`). */
  | { kind: "workstream"; workstreamId: string };
export interface ConversationEntry {
  id: string;
  /**
   * `status` is a daemon-recorded turn outcome (failed, canceled, empty) and never a reply. `activity` is one run of a
   * turn's agent reasoning and tool calls between two replies; its `items` hold them in order and its `text` is empty.
   */
  kind: "message" | "proposal" | "status" | "activity";
  role: "user" | "coordinator" | "system";
  text: string;
  at: string;
  /** Live Global and workstream targets only. */
  turnId?: string;
  /** Stable machine code of a failed turn, e.g. `runtime_unavailable`. */
  errorCode?: string;
  /** The thinking and tool calls of an `activity` entry, in order. */
  items?: ActivityItem[];
  /** True while the daemon has not recorded the end of this reply, or while its activity run can still grow. */
  streaming?: boolean;
  /** `wake` on the opening entry of an automatic turn: it is event lines, not something the user wrote (DPES-1105). */
  origin?: "wake";
  /** The daemon's transcript sequence (a reply: its last chunk). A wake record is placed by it. Live targets only. */
  sequence?: number;
  /** The recorded pull requests of the tasks this turn acted on or reported (DPES-1108), on its reply or status. */
  pullRequests?: PullRequestLink[];
  /** The images a user message carried, in the order sent. Each is read with `ConversationSource.attachment`. */
  attachments?: { id: string; mimeType: string; byteSize: number }[];
}

/** One tool call of an agent. `result` is the daemon's redacted, bounded preview; empty until the call finishes. */
export interface ToolItem {
  kind: "tool";
  key: string;
  /** The agent's own id for the call; it joins the start to its finish. */
  id: string;
  name: string;
  summary: string;
  state: "running" | "ok" | "failed";
  result: string;
}

/** What an agent did, in the order it did it. A `cap` item marks where the daemon stopped recording tool calls. */
export type ActivityItem = { kind: "thinking"; key: string; text: string } | ToolItem | { kind: "cap"; key: string };

/** What the agent is doing now. `receivedAt` is when this app got it, so elapsed time never depends on the daemon's clock. */
export interface LiveActivity {
  phase: string;
  tool: { id: string; name: string; summary: string } | null;
  phaseMs: number;
  idleMs: number;
  receivedAt: number;
}

/** A pull request the daemon recorded for a task. The URL is the daemon's, checked again before it is shown. */
export interface PullRequestLink {
  taskId: string;
  number: number;
  url: string;
}
/** The permission level a chat message runs at (DPES-1105). The daemon sets the level it ran with on each turn. */
export type PermissionLevel = "restricted" | "extended" | "auto" | "full";

/** The decision a person makes on a proposed action (DPES-1105). */
export type Decision = "approve" | "reject";

/** What the orchestrator's action block in one reply became (DPES-1105). */
export type ActionBlock = "accepted" | "rejected" | "stripped";

/** What became of one action of a reply's block (DPES-1359), as the daemon's ledger records it. */
export type ActionDisposition = "executed" | "pending_approval" | "approved" | "refused" | "failed" | "parse_failed";

/** One entry of a reply's action outcome ledger, in block order (DPES-1359). `reason` is the daemon's exact reason. */
export interface ActionOutcome {
  disposition: ActionDisposition;
  /** Where the action stood in the block as written. Absent for a line about the whole block. */
  position?: number;
  kind?: string;
  reason?: string;
  proposalId?: string;
  resultRef?: string;
}

/**
 * One proposed action (DPES-1105). `kind` and `state` stay strings so an unknown value renders as unknown, never coerced.
 * `params` is the daemon's canonical parameters with the `kind` key removed.
 */
export interface ActionProposal {
  id: string;
  turnId: string;
  index: number;
  kind: string;
  params: Readonly<Record<string, unknown>>;
  /** The daemon's digest of the proposal's canonical parameters. A decision must send it back (DPES-1105). */
  digest: string;
  /** The parent proposal this one needs executed first; null when it stands alone. */
  dependsOn: string | null;
  state: string;
  /** The record the executed action created or changed; null until it runs. */
  resultRef: string | null;
  errorCode: string | null;
  /** The envelope's reason when `errorCode` is "action_denied"; null otherwise. */
  denial: string | null;
  /** Bounded text explaining a failure, shown under the card's failure message. Absent from older daemons and null when there is none. */
  errorDetail?: string | null;
  /** The orchestrator's one-line reason for the person, shown above the card's details. Absent when the agent gave none, and from older daemons. */
  why?: string;
  /** Who approved it: a user, or a standing approval by id. Absent from older daemons and null until approved. */
  approvedBy?: { kind: "user" } | { kind: "grant"; grantId: string } | null;
  /** Set only when the orchestrator approved and ran it itself after the user's message. Absent reads as false. */
  autonomous?: boolean;
  /** Set only when the turn that made the card started a web fetch or search, so the card says why it waits. Absent reads as false. */
  afterWeb?: boolean;
  /** The daemon's reason a pending card waits on, when one applies: `undeclared_repository` for a repository its workstream does not declare. Absent from older daemons; null when none applies. */
  cardReasonCode?: string | null;
  /** Set when a pending card touches a repository its workstream does not declare: the card offers to declare it. Absent when none does. */
  undeclaredRepository?: UndeclaredRepository | null;
  /** Set only when the task departs from its project's default for this one task. Absent reads as none. */
  overrides?: ProposalOverride[];
  /** Display facts the daemon read live; null for kinds that need none. No paths. */
  target: ProposalTarget | null;
  updatedAt: string;
}

/** One field a task sets differently from its project's default, for that task only. */
export interface ProposalOverride {
  field: string;
  projectDefault: string;
  chosen: string;
}

/** What the daemon read when it listed a task proposal: the project's folder name, or the task's title and state now. */
export interface ProposalTarget {
  projectName?: string | null;
  taskTitle?: string;
  taskState?: string;
  /** True when the task asks for less than the project's default delivery (DPES-1105). */
  belowProjectDefault?: boolean;
  /** The project's mode string; sent with `belowProjectDefault`. */
  projectMode?: string;
  /** Only on a `project.remove` card: the tasks kept in history, and how many of them are running now. */
  taskCount?: number;
  runningTasks?: number;
  /** Only on a `delivery.merge` card: the pull request as the daemon last read it. */
  pull?: PullFacts;
  /** Only on a `coordinator.route` card (DPES-1108): the routed workstream's id and title now. The target is null when it is not created yet or is gone. */
  workstreamId?: string;
  workstreamTitle?: string;
  /** Only on a `coordinator.route` card (DPES-1108): false when the routed workstream is archived, so it cannot take the work. */
  workstreamActive?: boolean;
  /** Only on a `coordinator.report` card that names a routed request: its work and whether it is answered. */
  requestWork?: string;
  requestAnswered?: boolean;
  /** Only on a `workstream.create` card that declares repositories: each one's folder name, in the order of the card's codes. */
  repositoryNames?: string[] | null;
  /** Only on a `project.register` card: whether the repository it names is in the repository list now. */
  registered?: boolean;
}

/** A repository a pending proposal touches that its workstream does not declare. The card offers to declare it. */
export interface UndeclaredRepository {
  workstreamId: string;
  workstreamTitle: string;
  workstreamRevision: number;
  projectCode: string;
  projectName: string;
}

/** A pending proposal and the conversation that holds its card (DPES-1105). */
export interface ProposalItem {
  proposal: ActionProposal;
  scope: { kind: "global" } | { kind: "workstream"; workstreamId: string } | { kind: "project"; projectId: string };
}

/** Outcome of approve or reject. `simulated` receipts changed nothing; `proposal` is what the daemon confirmed. */
export interface ResolveReceipt {
  simulated: boolean;
  provenance: Provenance;
  notice: string | null;
  proposal: ActionProposal | null;
}

/** The latest turn the daemon recorded for a live target. */
export interface ConversationTurnInfo {
  id: string;
  state: "running" | "completed" | "failed" | "cancelled";
  errorCode: string | null;
  runtime: { name: string; version: string };
  /** The level the daemon reports the agent ran with. Null when none was recorded (DPES-1105). */
  permissionLevel?: PermissionLevel | null;
  /** The chat mode each group ran with (DPES-1105). Null when none was recorded. */
  mode?: ModeSelection | null;
  /** False when the turn ran a version the daemon has not verified (DPES-1106). */
  verified: boolean;
  /** The action block outcome of this turn's reply (DPES-1105). Absent when the daemon did not send it. */
  actionBlock?: ActionBlock | null;
  /** Stored rejection details for the action block, if any. */
  actionRejections?: string | null;
  /** `wake` for an automatic turn the user did not ask for. Absent from an older daemon (DPES-1105). */
  trigger?: "user" | "wake";
}
export interface ConversationTranscript {
  target: ConversationTarget;
  entries: ConversationEntry[];
  clearGeneration?: number;
  /** True when paging stopped before the end of the log. */
  truncated: boolean;
  /** Latest runtime turn; null when nothing was sent yet. */
  turn?: ConversationTurnInfo | null;
  /** What the latest turn is doing now. Absent when it is not running and from older daemons. */
  activity?: LiveActivity;
  /** The scope's proposed actions, newest first (DPES-1105). Absent when the daemon did not send them. */
  proposals?: ActionProposal[];
  /** The action block outcome of each turn in the window, by turn id (DPES-1105). Absent when the daemon did not send it. */
  actionBlocks?: Readonly<Record<string, ActionBlock>>;
  /** Stored rejection details for action blocks in the window, by turn id. */
  actionRejections?: Readonly<Record<string, string>>;
  /** The action outcome ledger of each reply in the window, by turn id, in block order (DPES-1359). Absent when the daemon did not send it. */
  actionOutcomes?: Readonly<Record<string, readonly ActionOutcome[]>>;
  /**
   * True when the daemon held more decided proposals than it sent. Every pending proposal is always sent, so no
   * pending card is missing; only older executed, rejected or failed ones may be (DPES-1105).
   */
  proposalsMore: boolean;
  /** The scope's wake records, oldest first (DPES-1105). Absent when the daemon did not send them. */
  wake?: WakeRecord[];
  /** True when the daemon held older wake records than it sent. */
  wakeMore?: boolean;
  /** Workstream targets only: tasks the global conversation routed here, newest first (DPES-1105). Absent when none. */
  routedIn?: RoutedIn[];
  /** Workstream targets only: the coordinator's open work and parent channel (DPES-1108). Absent from older daemons. */
  coordinator?: CoordinatorState;
  /** Messages queued behind a running turn, oldest first (DPES-1133). Absent when none. */
  queued?: QueuedConversationMessage[];
  /** Set only when retention removed some of this conversation's older messages (DPES-1220). Absent otherwise. */
  retentionNotice?: RetentionNotice | null;
}
/** A workstream's coordinator state (DPES-1108). Lists are newest first. Ids, verbs and counts only, plus agent notes. */
export interface CoordinatorState {
  scopeSentence: string | null;
  openTasks: number;
  openRequests: number;
  routedRequests: RoutedRequest[];
  reports: CoordinatorReport[];
}
/** Work the global orchestrator routed to a workstream. `id` is the correlation id (`r-…`). */
export interface RoutedRequest {
  id: string;
  work: string;
  answered: boolean;
  createdAt: string;
}
/** One parent-channel entry. A `daemon` row is an app fact; a `coordinator` note is agent text, shown as plain text. */
export interface CoordinatorReport {
  id: string;
  author: string;
  verb: string;
  requestId: string | null;
  taskId: string | null;
  key: string | null;
  note: string | null;
  createdAt: string;
}
/** A task routed to a workstream by the global conversation (DPES-1105). Titles only: no path, token or output. */
export interface RoutedIn {
  taskId: string;
  title: string;
  routedAt: string;
  state: string;
}
/** A user message queued behind a running conversation turn (DPES-1133). */
export interface QueuedConversationMessage {
  id: string;
  text: string;
  createdAt: string;
}
export type ConversationDelivery = "send" | "queue" | "steer";
export interface SendReceipt {
  /** True for fixture receipts: nothing was recorded anywhere. */
  simulated: boolean;
  provenance: Provenance;
  notice: string;
  at: string;
  /** Daemon entry id when recorded; `fixture:` id when simulated. */
  entryId: string;
  /** Live Global and workstream targets: the turn this message opened. */
  turn?: ConversationTurnInfo;
  /**
   * Informational only, never a block: the turn ran a version the daemon has not verified. Set once per agent and
   * version per app session (DPES-1106).
   */
  warning?: string;
  /** True when queued behind a running turn instead of starting a new turn immediately (DPES-1133). */
  queued?: boolean;
  /** True when the message steered the active turn (DPES-1133). */
  steered?: boolean;
}

/** A picture a message carries (J2-01). `data` is standard base64 without a `data:` prefix; `id` names it for the retry key. */
export interface SendImage {
  id: string;
  mimeType: string;
  data: string;
}

/** A file a message carries. The agent reads it from its own folder, and the transcript keeps only the typed words. `data` is standard base64 without a `data:` prefix; `id` names it for the retry key. */
export interface SendFile {
  id: string;
  name: string;
  data: string;
}

export interface ConversationSource {
  readonly provenance: Provenance;
  /** Reads the target log. Project logs keep the oldest 50 pages and mark truncation. */
  transcript(target: ConversationTarget, signal?: AbortSignal): Promise<SurfaceResult<ConversationTranscript>>;
  /**
   * Derived: all targets send through `conversations.send`.
   * Rejects for `fixture:` ids. Fixture: simulated. `selection` is the model choice for this message (DPES-1105).
   * `permission` is the level the message runs at. It is sent only when the daemon advertises `permission_levels`.
   * `mode` is the chat mode it runs in, sent only when the daemon advertises `chat_modes`. Never sent with `permission`.
   * `images` and `files` are sent with the message. Attachments go only with a message that starts a turn: the daemon refuses them with `queue` or `steer`.
   */
  send(
    target: ConversationTarget,
    text: string,
    selection?: ModelChoice,
    permission?: PermissionLevel,
    mode?: ModeSelection,
    delivery?: ConversationDelivery,
    images?: readonly SendImage[],
    files?: readonly SendFile[],
  ): Promise<SendReceipt>;
  /**
   * Reads the bytes of one picture a message carries, as standard base64 (`conversations.attachment`). Rejects for
   * `fixture:` ids. Fixture: a placeholder picture, since fixture messages carry none.
   */
  attachment(id: string): Promise<string>;
  /** `conversations.cancel` for a running turn. */
  cancel?(target: ConversationTarget, turnId: string): Promise<{ applied: boolean }>;
  /** `conversations.interrupt` for a running turn (DPES-1133). */
  interrupt?(target: ConversationTarget, turnId: string): Promise<{ applied: boolean }>;
  /** `conversations.steer` for a running turn (DPES-1133). */
  steer?(
    target: ConversationTarget,
    turnId: string,
    text: string,
    selection?: ModelChoice,
    permission?: PermissionLevel,
    mode?: ModeSelection,
  ): Promise<SendReceipt>;
  /**
   * Stores the composer selection this conversation's automatic replies run at. Derived: `conversations.set_composer`.
   * Rejects for `fixture:` ids. Fixture adapters omit it.
   */
  setComposer?(target: ConversationTarget, selection?: ModelChoice, permission?: PermissionLevel, mode?: ModeSelection): Promise<void>;
  /** The skills a message can invoke by starting with `/name` (`conversations.skills`). Fixture adapters omit it. */
  skills?(target: ConversationTarget): Promise<readonly SkillSummary[]>;
  /**
   * DPES-1105. Approves or rejects one proposed action through `actions.resolve`. `digest` is the proposal's
   * `digest` from the transcript. Fixture: simulated, nothing sent. The receipt's `proposal` is the state the
   * daemon confirmed; the caller reloads before showing a decided card.
   */
  resolve(proposalId: string, decision: Decision, digest: string): Promise<ResolveReceipt>;
  /**
   * DPES-1105. Permanently deletes one conversation's history: Global or a workstream's log. Fixture targets are
   * simulated. Refused while a reply runs (`conversation-busy`).
   */
  clear?(target: ConversationTarget): Promise<ClearReceipt>;
}

/** Outcome of a history clear. `simulated` receipts deleted nothing. */
export interface ClearReceipt {
  simulated: boolean;
  provenance: Provenance;
  /** False when there was nothing to clear. */
  cleared: boolean;
  notice: string;
}

// D11 -- ActivitySource. queue.snapshot is primary; tasks.list and approvals.list enrich it or provide a limited fallback.
export type WaitingReason = "dependency" | "capacity" | "approval" | "paused" | "unknown";
/** Why a queued task has not started. */
export interface QueueWait {
  reason: WaitingReason;
  /** Short phrase for task list rows, for example "Waiting for disk space (89% used)". */
  summary: string;
  /** Full sentence for the task page and the activity panel. */
  detail: string;
  nextStep?: string;
}
/** The daemon's stall view of a running attempt. `forMs` is the figure the daemon reported. */
export interface TaskStall {
  forMs: number;
}
export interface QueueEntry {
  taskId: string;
  projectId: string;
  objective: string;
  agent: string;
  state: TaskState;
  /** Null for entries that are not waiting (running). `unknown` means the daemon reports no reason. */
  waiting: QueueWait | null;
  /** Absent or null when the task is not stalled. */
  stalled?: TaskStall | null;
  /** Where the entry runs. Absent means local; a cloud entry holds no local worker slot. */
  placement?: Placement;
  /** The daemon reported a running local task or a placed run that has already started. */
  forceStopAvailable?: boolean;
}
export type AttentionPriority = "P1" | "P2" | "unknown";
export interface AttentionItem {
  approvalId: string;
  taskId: string;
  projectId: string | null;
  kind: string;
  priority: AttentionPriority;
}
export interface SlotUsage {
  used: number;
  limit: number;
}
export interface ActivitySnapshot {
  running: QueueEntry[];
  queued: QueueEntry[];
  /** Pending approvals only. */
  attention: AttentionItem[];
  /**
   * Queue limits require `queue.snapshot`; task-list fallback reports `unsupported`.
   * Updated: 2026-11-11 03:46:08 -0700 MST.
   */
  slots: Measured<SlotUsage>;
  upNext: Measured<string>;
  dispatchPaused: Measured<boolean>;
  /**
   * Partial reads remain unknown, not empty. After `queue.snapshot` succeeds, `tasks` marks missing
   * task details and Verifying rows; `approvals` marks unknown attention. The task-list fallback
   * requires `tasks.list`, so that failure fails the result. Its `approvals.list` read can degrade
   * attention. Updated: 2026-11-11 04:34:06 -0700 MST.
   */
  degraded?: { tasks?: string; approvals?: string };
  cloud?: { running: number; queued: number; maxConcurrentRuns: number | null; waitReason: string | null };
}
export interface ActivitySource {
  readonly provenance: Provenance;
  /** Reads queue and attention; missing queue support limits dispatch metadata, never invents slots. */
  activity(): Promise<SurfaceResult<ActivitySnapshot>>;
  /** Fixture only. Real stopping is `tasks.cancel` on the task screen; no global pause exists. */
  simulatePauseDispatch(): Promise<SurfaceReceipt>;
  simulateStop(taskId: string): Promise<SurfaceReceipt>;
  simulateForceStop(taskId: string, proof: ForceStopOutcome["proof"]): Promise<SurfaceReceipt>;
}

// D12 -- UsageSource. The live adapter (`surfaces/usageLive.ts`) reads `usage.summary`.
export interface UsageCoverage {
  provider: string;
  /**
   * How a provider's cost was reported: `partial` means only some of its sessions reported a
   * cost; `tokens-only` means tokens were reported but no cost. Both are live-adapter values.
   */
  reporting: "provider-reported" | "estimated" | "partial" | "tokens-only" | "none";
}
/** How many of the window's sessions reported a cost. Anything short of `complete` makes the headline a lower bound. */
export interface UsageCostCoverage {
  status: "unknown" | "partial" | "complete";
  sessions: number;
  sessionsWithCost: number;
}
/** Of the sessions that have tokens but no reported cost, how many the price table could price. Live adapter only. */
export interface UsageEstimateCoverage {
  status: "unknown" | "partial" | "complete";
  sessionsNeedingEstimate: number;
  sessionsEstimated: number;
}
/** Sessions with a reported or an estimated cost; the rest are unknown. Live adapter only. */
export interface UsageKnownCostCoverage {
  status: "unknown" | "partial" | "complete";
  sessions: number;
  sessionsWithKnownCost: number;
}
/** The native price table behind `estimated`; absent when the daemon predates it. */
export interface UsagePriceTable {
  version: string;
  basis: string;
  source?: string;
}
export interface UsageSummary {
  windowStart: string;
  timezone: string;
  currency: string;
  /** Live adapter only; fixtures omit it. */
  costCoverage?: UsageCostCoverage;
  /** Live adapter only, and only from a daemon with the price table. */
  estimateCoverage?: UsageEstimateCoverage;
  knownCostCoverage?: UsageKnownCostCoverage;
  priceTable?: UsagePriceTable;
  tokenWarnings?: UsageTokenWarningsWire;
  reported: Measured<number>;
  estimated: Measured<number>;
  budget: Measured<number>;
  coverage: UsageCoverage[];
}
export interface UsageSource {
  readonly provenance: Provenance;
  usage(): Promise<SurfaceResult<UsageSummary>>;
}

// D12 -- LocalToolsSource. Other AI tools' usage, read from their local session files and opt-in.
// Live: `usage.localTools*` (localToolsLive.ts). Fixture: PLACEHOLDER figures. These are estimates from
// list prices; they are never added to UsageSummary.
export type LocalToolsReaderState =
  | "off"
  | "not_started"
  | "ok"
  | "not_installed"
  | "node_missing"
  | "node_too_old"
  | "unsupported_version"
  | "integrity_mismatch"
  | "timeout"
  | "failed"
  | "bad_output"
  | "output_too_large"
  | "wrong_day"
  | "not_bundled";
export type LocalToolsProviderId = "claude-code" | "codex" | "github-copilot";
export interface LocalToolsProvider {
  id: LocalToolsProviderId;
  label: string;
  state: "ok" | "no_calls" | "not_run";
  sessions: number | null;
  calls: number | null;
  tokens: { input: number | null; output: number | null; cacheRead: number | null; cacheWrite: number | null };
  /** List-price estimate in USD. Null means no call had a price: unknown, never zero. */
  estimatedUsd: number | null;
  /** Models with tokens but no price. Their tokens are not in `estimatedUsd`. */
  unpricedModels: number;
  unpricedTokens: number;
  /** True only when every call had a price. */
  costComplete: boolean;
}
export interface LocalToolsWindow {
  startMs: number;
  endMs: number;
  timezone: string;
}
export interface LocalToolsReader {
  state: LocalToolsReaderState;
  version: string | null;
  pinnedVersion: string;
  nodeVersion: string | null;
  exitStatus: number | null;
  /** Where the reader came from: the app's bundle, an override variable, or PATH. Null when none was used. */
  source: "bundled" | "override" | "path" | null;
}
export interface LocalToolsSnapshot {
  enabled: boolean;
  /** The local day the request asked for. */
  window: LocalToolsWindow;
  /** The window the provider figures cover; null when there are none. */
  figures: LocalToolsWindow | null;
  reader: LocalToolsReader;
  refreshing: boolean;
  /** When the figures were last read; null when there are none. */
  observedAtMs: number | null;
  /** Figures older than the daemon's limit, or covering another window. Reader problems also make them stale in the view. */
  stale: boolean;
  /** Always three, in the order Claude Code, Codex, GitHub Copilot. */
  providers: LocalToolsProvider[];
}
export interface LocalToolsSource {
  readonly provenance: Provenance;
  /** The cached snapshot. The daemon never runs a reader on this read. */
  local(): Promise<SurfaceResult<LocalToolsSnapshot>>;
  /** Opt in or out. Turning it off hides every figure at once. */
  setEnabled(enabled: boolean): Promise<SurfaceResult<LocalToolsSnapshot>>;
  /** Asks the collector to refresh now; rate limited by the daemon. */
  refresh(): Promise<SurfaceResult<LocalToolsSnapshot>>;
}

// D13 -- SystemMetricsSource. Live: `host.metrics` (liveMetrics.ts). Fixture: wireframe numbers.
export interface MeterValue {
  value: number;
  unit: string;
  kind: "utilization" | "capacity";
  label: string;
}
export interface SystemMetrics {
  cpu: Measured<MeterValue>;
  memory: Measured<MeterValue>;
  disk: Measured<MeterValue>;
  /** No cross-platform source: expect `unsupported`, never zero. */
  gpu: Measured<MeterValue>;
  /** Absent when the daemon predates the start gate; then no deferral is shown. */
  admission?: LaunchAdmission;
}

/** The host's start gate: queued tasks it holds back, and the check that held them. */
export interface LaunchAdmission {
  /** Queued tasks the last start pass held back; 0 when none wait. */
  deferredTasks: number;
  /** `null` when no decision was recorded or the daemon sent a code this app does not know. */
  reason: AdmissionReason | null;
}

/** `reason_code` of a start-gate decision; mirrors `ReasonCode` in `crates/orchestrator-host-metrics/src/admission.rs`. */
export type AdmissionReason =
  | "admitted"
  | "admitted_metric_unknown"
  | "running_agents_at_limit"
  | "cpu_over_threshold"
  | "memory_over_threshold"
  | "disk_over_threshold";

export interface SystemMetricsSource {
  readonly provenance: Provenance;
  metrics(): Promise<SurfaceResult<SystemMetrics>>;
  /**
   * Live adapter only: delivers a fresh result now and then at the source's own sample interval,
   * and sends no request while the window is hidden. Returns the stop function. Sources without
   * it (fixtures) are read once through `metrics()`.
   */
  watch?(onResult: (result: SurfaceResult<SystemMetrics>) => void): () => void;
}

// D14 -- ModelCatalogSource. agents.catalog plus agents.capabilities; agents.validate_selection checks choices.
export interface ModelOption {
  id: string;
  label: string;
  /** M7-24: efforts this model supports (`agents.catalog`); empty when the agent reports adapter-wide efforts. */
  efforts?: string[];
  defaultEffort?: string | null;
}
export interface ModelProvider {
  /** Keyed by mode option id: why a mode cannot run with this agent yet (DPES-1105). */
  modeCompatibility?: Partial<Record<string, { retryable: boolean; reason: string }>>;
  /** Derived: the daemon agent id. */
  id: string;
  name: string;
  installed: boolean;
  launchable: boolean;
  /** True when the daemon's cold version probe is still running in the background. */
  probePending?: boolean;
  modelSelection: "supported" | "unsupported" | "unknown";
  models: Measured<ModelOption[]>;
  /** Where the model list comes from, as the daemon states it (for example, documented aliases). Present with an `ok` list. */
  modelsNote?: string;
  /** The daemon's reason this agent is not available, from its catalog row. Present when the row is not available. */
  detail?: string;
  /** Adapter-wide efforts; per-model efforts are on each `ModelOption`. */
  efforts: Measured<string[]>;
  /** The chat modes this agent offers (DPES-1105). Unsupported when the daemon predates `chat_modes`. */
  modes: Measured<ModeGroup[]>;
}

/** One group of chat modes, such as permission or work. The daemon names it; the UI picks one option per group. */
export interface ModeGroup {
  id: string;
  label: string;
  options: ModeOption[];
}
export interface ModeOption {
  id: string;
  label: string;
  description: string;
  available: boolean;
  unavailableReason: string | null;
  /** Full access: the user confirms it before it applies, and it is never remembered (design O4). */
  needsConfirmation: boolean;
  isDefault: boolean;
  /** Whether replies in this mode can propose actions. */
  allowsActions: boolean;
}
/** The option chosen in each group, by group id. A group left out means the agent's default (DPES-1105). */
export type ModeSelection = Record<string, string>;

export interface ModelCatalog {
  providers: ModelProvider[];
}
/** The model choice a message is sent with (DPES-1105). An absent model or effort means the agent's default. */
export interface ModelChoice {
  agent: string;
  model?: string;
  effort?: string;
}
/** `agents.validate_selection` outcome: the daemon's own reason, never a guess. */
export type ModelSelectionCheck = { valid: true } | { valid: false; reason: string; detail: string };
export interface ModelCatalogSource {
  readonly provenance: Provenance;
  catalog(): Promise<SurfaceResult<ModelCatalog>>;
  /** Derived (M7-24): `agents.validate_selection`. Absent on fixture adapters. */
  validate?(agent: string, selection: { model?: string; effort?: string }): Promise<SurfaceResult<ModelSelectionCheck>>;
  /**
   * DPES-1105. The explicit, billable GitHub Copilot sign-in check. Only ever called from a user action,
   * with its cost shown first. Absent on fixture adapters, which never spend a call.
   */
  checkCopilotSignIn?(force: boolean): Promise<SurfaceResult<CopilotSignInRecord>>;
  /** DPES-1105. Zero-cost read of the sign-in record (from `agents.capabilities`); used while a check runs. */
  copilotSignInStatus?(): Promise<SurfaceResult<CopilotSignInRecord>>;
  /** DPES-1234. Read OMP provider sign-in statuses (`agents.check_sign_in`). */
  checkSignIn?(provider?: string): Promise<CheckSignInResponse>;
  /** DPES-1234. Start OMP interactive provider login flow (`agents.login`). */
  loginProvider?(provider: string): Promise<LoginResponse>;
}

// D15 -- SearchSource. A local index over what D9 and D16 loaded; there is no fixture of its own.
export interface SearchHit {
  kind: "workstream" | "task" | "decision";
  id: string;
  title: string;
  detail: string;
  origin: "real" | "fixture";
}
export interface SearchResults {
  query: string;
  hits: SearchHit[];
  truncated: boolean;
  /** Inputs that could not be indexed; their records are NOT searched, so absence is not evidence. */
  skipped: Array<{ source: SurfaceId; status: Exclude<SurfaceStatus, "ok">; reason: string }>;
}
export interface SearchSource {
  readonly provenance: Provenance;
  search(query: string): Promise<SurfaceResult<SearchResults>>;
}

// D16 -- DecisionQueueSource. Derived: approvals.list (+ tasks.list for the project join).
export interface DecisionItem {
  id: string;
  taskId: string;
  projectId: string | null;
  kind: string;
  candidateCommit: string;
  state: ApprovalState["state"];
  priority: AttentionPriority;
  /** Null when no response time was observed; the derived approval API supplies none. */
  latestResponseAt: string | null;
}
export interface ActionSupport {
  available: boolean;
  reason: string;
}
export interface DecisionQueue {
  items: DecisionItem[];
  /** Pending proposed actions (DPES-1105). The user decides on the card in the conversation; the queue only links to it. */
  proposals: ProposalItem[];
  /** Approve and reject belong to the review screen; these extra actions have no daemon decision type. */
  actions: Record<"postpone" | "dismiss" | "escalate", ActionSupport>;
}
export interface DecisionQueueSource {
  readonly provenance: Provenance;
  queue(): Promise<SurfaceResult<DecisionQueue>>;
  /** Fixture only; derived adapters reject. */
  simulatePostpone(id: string): Promise<SurfaceReceipt>;
  simulateDismiss(id: string): Promise<SurfaceReceipt>;
}

// D17 -- SettingsSource. Derived: settings.get / settings.set (capability `settings`), the machine load limits and the gate they feed; settings.workClasses.get / set (capability `agents`), the named work classes.
/** The three limits as whole percents from 50 to 100; 100 turns that meter's check off. */
export type LoadLimits = Record<LoadMeterName, number>;
/** What the gate knows of one meter: a 60 second mean, nothing yet, or a check that is off. */
export type LoadReading =
  | { state: "mean"; meanPercent: number }
  | { state: "unknown"; reason: "warming_up" | "unavailable" }
  | { state: "off" };
/** The meter that holds new task starts back, and the mean at which it lets them go again. */
export interface LoadHold {
  meter: LoadMeterName;
  meanPercent: number;
  limitPercent: number;
  reopenPercent: number;
}
/** Phase 3 stall-check settings and the global check intervals (DPES-1108). Absent from a daemon that cannot change them. */
export interface SupervisionSettings {
  baseIntervalSecs: number;
  minIntervalSecs: number;
  attemptWallMinutes: number;
  /** Present when the daemon supports global heartbeat intervals; omitted on older daemons. */
  openWorkCheckMinutes?: number;
  idleCheckMinutes?: number;
}
/** Phase 3 limits on automatic replies per conversation. `null` is no limit. */
export interface WakeLimitSettings {
  hourlyCap: number | null;
  dailyCap: number | null;
  dailyTokenBudget: number | null;
}
/** The level a task starts at when none is chosen. Extended is never offered here. */
export type DefaultTaskPermission = Exclude<PermissionLevel, "extended">;
/** The most worker agents that run at once, in all and in any one project. Whole numbers from 1 to 64, sent as a pair. */
export interface WorkerLimits {
  maxConcurrentWorkers: number;
  maxWorkersPerProject: number;
}

/** Overflow to cloud (DPES-1296): the daemon-wide switch, the wait before a task moves, and the standing names the consent holds (read-only). */
export interface CloudOverflowSettings {
  enabled: boolean;
  afterSeconds: number;
  /** `null` where the daemon sent no name. */
  agent: string | null;
  model: string | null;
  thinking: string | null;
}
/** What `settings.set` sends for overflow. A key left out is unchanged. */
export interface CloudOverflowPatch {
  enabled?: boolean;
  afterSeconds?: number;
}
/** What `settings.set` sends for the two Phase 3 groups. A key left out is unchanged; `null` clears a wake limit. */
export interface GroupsPatch {
  supervision?: Partial<SupervisionSettings>;
  wakeLimits?: Partial<WakeLimitSettings>;
  /** Whether chat may propose tasks that end in a pull request. */
  chatPrDelivery?: boolean;
  /** Whether the orchestrator may run some actions itself after the user's messages. */
  autonomousActions?: boolean;
  /** Whether the orchestrator chat gets the read-only task tools. */
  mcpEnabled?: boolean;
  /** The folder a task runs in when no project is clear. `null` clears it; a key left out leaves it alone. */
  homeDirectory?: string | null;
  /** Shared by new tasks across projects: the defaults to save, with the values last read so a cleared backup is sent as null. */
  dispatchDefaults?: DispatchDefaultsPatch;
  /** Global standing rules for every orchestrator turn. `null` clears them; omitted leaves them unchanged. */
  orchestratorRules?: string | null;
  /** Record retention, sent whole (DPES-1220). */
  retention?: RetentionSettings;
  /** How orchestrators handle worker questions. */
  questionStance?: QuestionStance;
  /** Whether the orchestrator may start a pull-request task without an approval card. */
  unattendedPrTasks?: boolean;
  /** Whether the orchestrator may start a Full-permission task without an approval card. */
  unattendedFullPermission?: boolean;
  /** The level a task starts at when none is chosen. */
  defaultTaskPermission?: DefaultTaskPermission;
  /** The most worker agents that run at once, sent whole. */
  workerLimits?: WorkerLimits;
  /** Overflow to cloud. A key left out is unchanged. */
  cloudOverflow?: CloudOverflowPatch;
  /** Cloud agent default model and effort. `null` clears to protocol default; omitted is unchanged. */
  cloudDefaults?: CloudDefaultsPatch;
  cloudFirst?: boolean;
  /** Whether a local pull-request task that succeeds gets its branch pushed and a pull request opened. */
  autoCreatePullRequests?: boolean;
  /** Whether all orchestrators are paused from assigning work to agents. */
  workPaused?: boolean;
  /** The battery percent below which new dispatch pauses on battery power. `null` turns the pause off; omitted leaves it alone. */
  lowBatteryThresholdPercent?: number | null;
}
/** One provider and the model and effort it runs with. An empty `selection` means the provider's own defaults. */
export interface AgentChoice {
  agent: string;
  selection: { model?: string; effort?: string };
}
/** A role's primary and backup. A `null` primary means the role's fallback; a `null` backup means none. */
export interface RoleChoices {
  primary: AgentChoice | null;
  backup: AgentChoice | null;
}
export interface DispatchDefaults {
  defaultAgent: string | null;
  providers: Record<string, { model?: string; effort?: string }>;
  implementationBackup: AgentChoice | null;
  scout: RoleChoices;
  subOrchestrator: RoleChoices;
}
/** The defaults to save, and the values last read from the daemon (decides whether a cleared backup is sent as null). */
export interface DispatchDefaultsPatch {
  value: DispatchDefaults;
  lastRead: DispatchDefaults;
}
export interface CloudDefaultsSettings {
  harness: string;
  model: string | null;
  effort: string | null;
  defaultModel: string;
  defaultEffort: string;
  models: string[];
  efforts: string[];
}
export interface CloudDefaultsPatch {
  model?: string | null;
  effort?: string | null;
}
/** The automatic low-battery pause (DPES-1273): whether the battery can be read, whether the pause holds, and the reading behind it. */
export interface LowBatteryStatus {
  supported: boolean;
  paused: boolean;
  percent: number | null;
  onAcPower: boolean | null;
}
export interface SettingsSnapshot {
  limits: LoadLimits;
  supervision?: SupervisionSettings;
  wakeLimits?: WakeLimitSettings;
  /** Absent from a daemon that cannot change it. */
  chatPrDelivery?: boolean;
  /** Absent from a daemon that cannot change it. */
  autonomousActions?: boolean;
  /** Absent from a daemon that cannot change it. */
  mcpEnabled?: boolean;
  /** The folder a task runs in when no project is clear; `null` while none is set. Absent from a daemon that cannot change it. */
  homeDirectory?: string | null;
  /** Absent from older daemons. Shared by new tasks across projects. */
  dispatchDefaults?: DispatchDefaults;
  /** Global standing rules for every orchestrator turn; `null` while none are set. Absent from an older daemon. */
  orchestratorRules?: string | null;
  /** How long each kind of record is kept (DPES-1220). Absent from a daemon that cannot change it. */
  retention?: RetentionSettings;
  /** How orchestrators handle worker questions. Absent from an older daemon. */
  questionStance?: QuestionStance;
  /** Absent from a daemon that cannot change it. */
  unattendedPrTasks?: boolean;
  /** Absent from a daemon that cannot change it. */
  unattendedFullPermission?: boolean;
  /** The level a task starts at when none is chosen. Absent from a daemon that cannot change it. */
  defaultTaskPermission?: DefaultTaskPermission;
  /** The most worker agents that run at once. Absent from a daemon that cannot change it. */
  workerLimits?: WorkerLimits;
  /** Overflow to cloud. Absent from a daemon that cannot change it. */
  cloudOverflow?: CloudOverflowSettings;
  /** Cloud agent default model and effort. Absent from an older daemon. */
  cloudDefaults?: CloudDefaultsSettings;
  cloudFirst?: boolean;
  /** Whether a local pull-request task that succeeds gets its branch pushed and a pull request opened. Absent from a daemon that cannot change it. */
  autoCreatePullRequests?: boolean;
  /** Whether all orchestrators are paused from assigning work to agents. Absent from a daemon that cannot change it. */
  workPaused?: boolean;
  /** Absent from a daemon that cannot change it. `null` while the pause is off. */
  lowBatteryThresholdPercent?: number | null;
  /** Absent from an older daemon. */
  lowBattery?: LowBatteryStatus;
  gate: { state: "open" | "closed"; hold: LoadHold | null; readings: Record<LoadMeterName, LoadReading> };
  /** `disabled_by_environment` only on a test daemon: no load check runs there, so tasks start whatever the load. */
  feed: "sampler" | "disabled_by_environment";
}
export interface SettingsReceipt {
  /** True for fixture data: nothing was sent and nothing was saved. */
  simulated: boolean;
  provenance: Provenance;
  /** What the daemon holds after the change; for a simulated receipt, the fixture as it was. */
  snapshot: SettingsSnapshot;
}
/** DPES-677. One named work class. A `null` field is unset: the task's own choice or the agent's default applies. */
export interface WorkClass {
  name: string;
  agent: string | null;
  model: string | null;
  effort: string | null;
}
/** DPES-677. `off`: no classes file yet. `invalid_configuration` and `unavailable`: no class applies. */
export type WorkClassesState = "off" | "ok" | "invalid_configuration" | "unavailable";
export interface WorkClassesSnapshot {
  state: WorkClassesState;
  classes: WorkClass[];
  /** The most classes one set may hold. */
  maxClasses: number;
}
/** DPES-677. A refused set, which writes nothing. `class` is null when the set as a whole is at fault. */
export interface WorkClassRefusal {
  class: string | null;
  field: "classes" | "name" | "agent" | "model" | "effort";
  /** The daemon's reason code, such as `unknown_model`. */
  reason: string;
  /** The daemon's sentence about the refused value. */
  detail: string;
}
export type WorkClassesReceipt =
  | { kind: "fixture" }
  | { kind: "saved"; snapshot: WorkClassesSnapshot }
  | { kind: "refused"; refusal: WorkClassRefusal };
export interface SettingsSource {
  readonly provenance: Provenance;
  get(): Promise<SurfaceResult<SettingsSnapshot>>;
  /** Sends only the fields in `patch`. Derived: `settings.set`, a user-only method; it rejects on failure. Fixture: saves nothing. */
  set(patch: Partial<LoadLimits>): Promise<SettingsReceipt>;
  /** Phase 3: sends only the supervision and wake-limit fields in `patch`. Same rules as `set`. */
  setGroups(patch: GroupsPatch): Promise<SettingsReceipt>;
  /** DPES-677. `settings.workClasses.get` (capability `agents`). A failed read is `unsupported` or `unavailable`, never fixture data. */
  workClasses(): Promise<SurfaceResult<WorkClassesSnapshot>>;
  /** DPES-677. `settings.workClasses.set` replaces the whole set. A refusal comes back as `refused`, not thrown. Fixture: saves nothing. */
  setWorkClasses(classes: WorkClass[]): Promise<WorkClassesReceipt>;
}

// Monitoring (DPES-1105 Phase 3). Derived: monitoring.get / monitoring.set / monitoring.ack (capability `monitoring`).
/** The modes the user can choose. The daemon's own word stays a string in `MonitoringState`. */
export type MonitoringMode = "on" | "quiet" | "off" | "away";
export interface WakeRecord {
  id: string;
  /**
   * The daemon's event word: `task_failed`, `task_stalled`, `delivery_waiting`, `sign_in_needed`, `proposal_waiting`,
   * `scout_report_ready`, `candidate_ready`, `worker_needs_decision`, `worker_blocked`, `work_check`, `daemon_start`,
   * `routed_request` or `coordinator_report` (DPES-1108). An unknown word is kept.
   */
  event: string;
  /** The task id for a task event; the request or report id for `routed_request` and `coordinator_report`. */
  subject: string;
  /** The task the notice is about, as the daemon sent it; null when it names none. Absent from an older daemon. */
  taskId?: string | null;
  notice: string;
  /** `noticed`, `pending`, `running`, `handled`, `skipped` or `failed`; kept as the daemon's string. */
  state: string;
  /**
   * `replied`, `quiet` or `unanswered`; null until handled. `unanswered` is a quiet reply that did not cover an outcome
   * event, so its notice stays visible.
   */
  outcome: string | null;
  /** `mode_off`, `limit_hourly`, `limit_daily`, `limit_tokens`, `agent_failing` or `agent_unavailable`; null unless skipped. */
  skipReason: string | null;
  turnId: string | null;
  anchorSequence: number;
  /** True when the record counts toward the badge. */
  notify: boolean;
  seen: boolean;
  createdAt: string;
}
export interface PausedTarget {
  target: ConversationTarget;
  /** `hourly`, `daily` or `tokens`; an unknown word is kept. */
  reason: string;
  /** RFC 3339 instant the pause is expected to end; null for a token budget. */
  until: string | null;
}
export interface UnseenTarget {
  target: ConversationTarget;
  count: number;
}
/** The composer selection a target keeps and the authority its automatic replies act with. `level` and `modeLabel` are the daemon's words. */
export interface MonitoringComposer {
  target: ConversationTarget;
  agent: string | null;
  model: string | null;
  effort: string | null;
  level: string;
  modeLabel: string;
}
export interface MonitoringState {
  /** The daemon's word. Anything but on, quiet or off is shown as unknown. */
  mode: string;
  paused: PausedTarget[];
  unseen: UnseenTarget[];
  /** The next scheduled global check as an RFC 3339 instant; null while none is scheduled. Absent from an older daemon. */
  nextCheckAt?: string | null;
  /** The stored composer selection and wake authority of each Global and workstream target. Absent from an older daemon. */
  composers?: ReadonlyArray<MonitoringComposer>;
}
export interface MonitoringReceipt {
  /** True for fixture data: nothing was sent and nothing was saved. */
  simulated: boolean;
  provenance: Provenance;
  state: MonitoringState;
}
export interface MonitoringSource {
  readonly provenance: Provenance;
  get(): Promise<SurfaceResult<MonitoringState>>;
  /** Derived: `monitoring.set`, a user-only method; it rejects on failure. Fixture: changes the in-memory mode only. */
  set(mode: MonitoringMode): Promise<MonitoringReceipt>;
  /** Derived: `monitoring.ack`. Fixture: nothing. */
  ack(target: ConversationTarget): Promise<void>;
  /** Derived: `monitoring.brief` (capability `standing_approvals`). Null data: no brief is due. Fixture: one brief. */
  brief(): Promise<SurfaceResult<Brief | null>>;
  /** Derived: `monitoring.brief_ack`, which only marks the brief seen. Fixture: nothing is saved and `simulated` is true. */
  briefAck(): Promise<{ simulated: boolean }>;
}

// Return brief (DPES-1105 Phase 5b). Counts, ids, short titles and state words only; never text an agent wrote.
export interface BriefCounts {
  tasksSucceeded: number;
  tasksFailed: number;
  tasksStalled: number;
  tasksRunning: number;
  proposalsApprovedByUser: number;
  proposalsApprovedByGrant: number;
  executedByGrant: number;
  failedUnderGrant: number;
  proposalsWaiting: number;
  deliveriesWaiting: number;
  decisionsHeld: number;
  grantUses: number;
  grantsExpired: number;
  grantsRevoked: number;
  quietUpdates: number;
  repliesPausedByLimit: number;
}

export interface BriefGrant {
  id: string;
  scopeKind: string;
  /** A project code or a cut workstream title. */
  scopeLabel: string;
  usesInWindow: number;
  usesUsed: number;
  maxUses: number;
  status: string;
}

export interface BriefItem {
  /** `proposal_waiting`, `delivery_waiting`, `task_failed`, `task_stalled` or `sign_in_needed`; an unknown word is kept. */
  kind: string;
  id: string;
  title: string;
  state: string;
  project: string | null;
  atMs: number;
}

export interface Brief {
  fromMs: number;
  toMs: number;
  /** True while the user is still away: the window ends now. */
  open: boolean;
  counts: BriefCounts;
  grants: BriefGrant[];
  waiting: BriefItem[];
  attention: BriefItem[];
}

// Holds (DPES-1105 Phase 4d). Derived: holds.list / holds.set / holds.release (capability `holds`).
/** What a hold hides: all pending approvals of a task (`approval`, the subject id is the task id) or one action card (`proposal`). */
export type HoldSubjectKind = "approval" | "proposal";

/** One hold in force. The kind and state stay the daemon's strings so an unknown value is never coerced. */
export interface HoldItem {
  id: string;
  subjectKind: string;
  subjectId: string;
  /** `YYYY-MM-DD`: the day the decision comes back. */
  untilDate: string;
  state: string;
}

export interface HoldReceipt {
  /** True fixture data: nothing was sent and nothing was saved. */
  simulated: boolean;
  provenance: Provenance;
  /** "Fixture data: nothing was changed." for a simulated receipt; null from the daemon. */
  notice: string | null;
  hold: HoldItem;
}

// Pull requests (DPES-1105 Phase 4c). Derived: pulls.list / pulls.refresh (capability `landing`), read only.
/** One check of a pull request. `name` is remote text: show it as plain text only. */
export interface PullCheck {
  name: string;
  /** The host's word for the outcome, as sent. */
  result: string;
}

/** The facts a merge card and a list row share. */
export interface PullFacts {
  mergeMethod: string;
  requiredTotal: number;
  requiredPassed: number;
  requiredFailed: number;
  checks: PullCheck[];
  observedAgeSecs: number;
  /** The refusal code a merge would meet now (for example `checks_red`); null when it would be allowed. */
  refusal: string | null;
}

/** One watched pull request. `title`, `branch` and `baseBranch` are remote text: show them as plain text only. */
export interface PullItem {
  taskId: string;
  number: number;
  /** open, merged or closed; kept as the daemon's string so an unknown value is never coerced. */
  state: string;
  /** The full 40 character commit. */
  headSha: string;
  baseBranch: string;
  branch: string;
  mergeable: "yes" | "no" | "unknown";
  requiredTotal: number;
  requiredPassed: number;
  requiredFailed: number;
  checks: PullCheck[];
  title: string;
  observedAgeSecs: number;
  /** The task's merge request, when one was made; null otherwise. */
  merge: { state: string; refusal: string | null } | null;
}

export interface PullsSource {
  readonly provenance: Provenance;
  /** The watched pull requests. Derived: `pulls.list`. Fixture: sample rows. */
  list(): Promise<SurfaceResult<PullItem[]>>;
  /** Derived: `pulls.refresh`, a read the daemon rate limits per task; it rejects on failure. Fixture: the row as it was. */
  refresh(taskId: string): Promise<PullItem>;
  /** Derived: `pulls.feedback`, a read the daemon answers from its last reads; the daemon runs `gh`. Fixture: sample items. */
  feedback(): Promise<SurfaceResult<PullFeedbackItem[]>>;
}

/** A feedback item's fault: why `gh` could not read the pull request. `message` is `gh`'s text: plain text only. */
export type PullFeedbackFault =
  | { kind: "not_installed" }
  | { kind: "not_authenticated" }
  | { kind: "forbidden" }
  | { kind: "rate_limited"; resetAtMs: number | null }
  | { kind: "other"; message: string };

/** A review. `reviewer`, `body` and `path` are remote text: plain text only. */
export interface PullFeedbackReview {
  id: string;
  reviewer: string | null;
  state: "changes_requested" | "commented";
  body: string;
  url: string;
  submittedAt: string | null;
}

/** A conversation comment, or a comment in a review thread. `author` and `body` are remote text: plain text only. */
export interface PullFeedbackComment {
  id: string;
  author: string | null;
  body: string;
  url: string;
  createdAt: string;
}

/** An unresolved review thread (the daemon drops resolved ones). */
export interface PullFeedbackThread {
  id: string;
  path: string;
  line: number | null;
  isOutdated: boolean;
  url: string;
  comments: PullFeedbackComment[];
}

/** The last successful read. `complete: false` means a limit was reached, or nothing was read yet: the lists are partial. */
export interface PullFeedbackView {
  reviews: PullFeedbackReview[];
  comments: PullFeedbackComment[];
  threads: PullFeedbackThread[];
  complete: boolean;
}

/** One watched pull request's feedback. `newKeys` are the keys first seen on the latest successful read. */
export interface PullFeedbackItem {
  taskId: string;
  projectId: string;
  number: number;
  url: string | null;
  fault: PullFeedbackFault | null;
  feedback: PullFeedbackView;
  newKeys: string[];
}

export interface HoldsSource {
  readonly provenance: Provenance;
  /** The holds in force now. Derived: `holds.list`. Fixture: one held decision. */
  list(): Promise<SurfaceResult<HoldItem[]>>;
  /** Derived: `holds.set`, a user-only method; it rejects on failure. Fixture: changes in-memory holds only. */
  set(subjectKind: HoldSubjectKind, subjectId: string, until: string): Promise<HoldReceipt>;
  /** Derived: `holds.release`, user-only. Fixture: changes in-memory holds only. */
  release(holdId: string): Promise<HoldReceipt>;
}

// Questions for the user (DPES-1108). Derived: decisions.list / decisions.answer / decisions.defer (capability `holds`).
/** One suggested choice for a decision question. */
export interface QuestionOptionItem {
  label: string;
  description: string | null;
}

/** One open question bound to a task or conversation. Only the user answers it. */
export interface QuestionItem {
  id: string;
  taskId: string | null;
  taskTitle: string;
  scope: string | null;
  turnId: string | null;
  question: string;
  options: QuestionOptionItem[];
  recommended: number | null;
  /** `YYYY-MM-DD` while a deferral is in the future, else null. A deferred question stays open. */
  deferredUntil: string | null;
  state: string;
  /** When the daemon recorded the question (ISO instant). */
  askedAt: string;
}

export interface AnsweredQuestion extends QuestionItem {
  state: "answered";
  answer: string;
  amended: boolean;
  amendable: boolean;
  retractable: boolean;
}

export interface QuestionReceipt {
  /** True for fixture data: nothing was sent and nothing was saved. */
  simulated: boolean;
  provenance: Provenance;
  question: QuestionItem;
  historyOnly?: boolean;
}

export interface QuestionsSource {
  readonly provenance: Provenance;
  /** Every open question, oldest first. Derived: `decisions.list`. Fixture: one question. */
  list(): Promise<SurfaceResult<QuestionItem[]>>;
  recent(): Promise<SurfaceResult<AnsweredQuestion[]>>;
  /** Derived: `decisions.answer`, user-only; the answer is sent exactly as given. It rejects on failure. */
  answer(questionId: string, answer: string): Promise<QuestionReceipt>;
  amend(questionId: string, answer: string): Promise<QuestionReceipt>;
  retract(questionId: string): Promise<QuestionReceipt>;
  /** Derived: `decisions.defer`, user-only (`until` is `YYYY-MM-DD`). It rejects on failure. */
  defer(questionId: string, until: string): Promise<QuestionReceipt>;
}

// Project defaults (DPES-1105 Phase 4). Derived: projects.get_defaults / projects.set_defaults (capability `projects`).
/** A project's delivery defaults. The mode and merge method stay the daemon's strings; the form offers the known ones. */
export interface ProjectDefaults {
  /** `local-only`, `direct-pr` or `no-mistakes`. */
  mode: string;
  baseBranch: string | null;
  branchPrefix: string | null;
  /** Argument arrays; a command never reaches a shell. */
  checks: string[][];
  /** `merge`, `squash` or `rebase`. */
  mergeMethod: string;
  /** Canonical agent id; null means the machine default agent. */
  agent: string | null;
  /** Per-project standing rules injected into orchestrator turns; `null` when none are set. */
  rules: string | null;
  /** Whether cloud execution is on for the project. Absent from a daemon that does not send it. */
  cloudExecution?: boolean;
  /** Whether the project's tasks may overflow to the cloud. Absent from a daemon that cannot change it. */
  cloudOverflow?: boolean;
  /** Check commands the repository's root manifests suggest. Read-only: never sent back. Absent from a daemon that does not send them. */
  suggestedChecks?: string[][];
  /** Whether defaults are saved for this repository. Read-only: never sent back. Absent from a daemon that does not send it. */
  configured?: boolean;
}
export interface ProjectDefaultsReceipt {
  /** True for fixture data: nothing was sent and nothing was saved. */
  simulated: boolean;
  provenance: Provenance;
  /** What the daemon holds after the change; for a simulated receipt, what was typed. */
  defaults: ProjectDefaults;
}
export interface ProjectDefaultsSource {
  readonly provenance: Provenance;
  get(projectId: string): Promise<SurfaceResult<ProjectDefaults>>;
  /** Derived: `projects.set_defaults`, a user-only method; it rejects on failure. Fixture: saves nothing. */
  set(projectId: string, defaults: ProjectDefaults): Promise<ProjectDefaultsReceipt>;
  /** Derived: `projects.effective_policy`, read-only. Fixture: unsupported, since fixture data cannot resolve the layers. */
  effectivePolicy(projectId: string, choice: EffectivePolicyChoice): Promise<SurfaceResult<EffectivePolicyResult>>;
}

// Standing approvals (DPES-1105 Phase 5). Derived: grants.list / grants.create / grants.revoke (capability `standing_approvals`).
/** One standing approval. The status stays the daemon's string so a newer state is shown as unknown, never coerced. */
export interface GrantItem {
  id: string;
  /** `project` (the id is a short code) or `workstream`. */
  scopeKind: string;
  scopeId: string;
  /** A project's folder name or a workstream's title; never a path. Null when the daemon sent none. */
  scopeLabel: string | null;
  kinds: string[];
  createdAtMs: number;
  expiresAtMs: number;
  maxUses: number;
  usesUsed: number;
  tokenBudget: number;
  /** Tokens reported so far by the tasks the grant started; tasks that report none count zero. */
  tokensSpent: number;
  /** `active`, `expired`, `revoked`, `exhausted` or `budget_exhausted`. */
  status: string;
  revokedAtMs: number | null;
  /** Merge grant only: the head branch must start with this. Null on any other grant. */
  branchPrefix?: string | null;
}

/** The limits of an unattended merge grant (N8). A limit the daemon did not send is undefined and the form falls back to the core's. */
export interface MergePolicy {
  defaultUses?: number;
  maxUses?: number;
  maxExpiryHours?: number;
}

/** The kinds and limits the daemon allows; the form offers nothing else. */
export interface GrantPolicy {
  mergePolicy?: MergePolicy | null;
  grantableKinds: string[];
  defaultExpiresInSecs: number;
  maxExpiresInSecs: number;
  minExpiresInSecs: number;
  defaultMaxUses: number;
  maxMaxUses: number;
  maxTokenBudget: number;
}

export interface GrantsSnapshot {
  grants: GrantItem[];
  policy: GrantPolicy;
}

/** What the form sends. The scope id is a project code or a workstream id. */
export interface GrantTerms {
  scopeKind: "project" | "workstream";
  scopeId: string;
  kinds: string[];
  expiresInSecs: number;
  maxUses: number;
  tokenBudget: number;
  /** Merge grant only: the person ticked the danger confirmation. */
  confirmUnattendedMerge?: boolean;
  /** Merge grant only: empty text is not sent. */
  branchPrefix?: string | null;
}

export interface GrantReceipt {
  /** True for fixture data: nothing was sent and nothing was saved. */
  simulated: boolean;
  provenance: Provenance;
  /** "Fixture data: nothing was saved." for a simulated receipt; null from the daemon. */
  notice: string | null;
  grant: GrantItem;
  /** Revoke only: approved actions that had not started and were stopped. */
  stopped: number;
}

export interface GrantDeleteReceipt {
  /** True for fixture data: nothing was sent and nothing was saved. */
  simulated: boolean;
  provenance: Provenance;
  /** "Fixture data: nothing was saved." for a simulated receipt; null from the daemon. */
  notice: string | null;
  deleted: boolean;
  /** Active-grant delete only: approved actions that had not started and were stopped. */
  stopped: number;
}

export interface GrantsSource {
  readonly provenance: Provenance;
  /** The grants (ended ones included) and the policy. Derived: `grants.list`. Fixture: one fixture grant and the daemon's limits. */
  list(): Promise<SurfaceResult<GrantsSnapshot>>;
  /** Derived: `grants.create`, a user-only method; it rejects on failure. Fixture: saves nothing. */
  create(terms: GrantTerms): Promise<GrantReceipt>;
  /** Derived: `grants.revoke`, user-only. Fixture: saves nothing. */
  revoke(grantId: string): Promise<GrantReceipt>;
  /** Derived: `grants.delete`, user-only. Fixture: saves nothing. */
  delete(grantId: string): Promise<GrantDeleteReceipt>;
}

// Time-bound CLI permissions (capability `cli_permissions`). Derived: cli_permissions.list / grant / revoke.
export type CliGrantScope =
  | { kind: "machine" }
  | { kind: "project"; id: string; label: string | null };

export interface CliGrant {
  id: string;
  cli: string;
  scope: CliGrantScope;
  duration: CliDurationCode | string;
  createdAtMs: number;
  expiresAtMs: number | null;
  revokedAtMs: number | null;
  status: string;
}

export interface CliGrantPolicy {
  guardedClis: string[];
  durations: CliDurationCode[];
}

export interface CliGrantsSnapshot {
  grants: CliGrant[];
  more: boolean;
  policy: CliGrantPolicy;
}

export interface CliGrantInput {
  cli: string;
  scope: { kind: "machine" } | { kind: "project"; id: string };
  duration: CliDurationCode;
}

export interface CliGrantReceipt {
  simulated: boolean;
  provenance: Provenance;
  notice: string | null;
  grant: CliGrant;
}

export interface CliPermissionsSurface {
  readonly provenance: Provenance;
  list(includeEnded?: boolean): Promise<SurfaceResult<CliGrantsSnapshot>>;
  grant(input: CliGrantInput): Promise<CliGrantReceipt>;
  revoke(grantId: string): Promise<CliGrantReceipt>;
}

// MCP servers (capability `mcp_servers`): mcp_servers.list, add, set_enabled, remove, and discover.
export type McpServerScope = { kind: "machine" } | { kind: "project"; id: string };

export type McpServerTransport =
  | { kind: "http"; url: string; headerNames: string[] }
  | { kind: "sse"; url: string; headerNames: string[] }
  | { kind: "stdio"; command: string; args: string[]; envNames: string[] };

export interface McpServer {
  id: string;
  name: string;
  transport: McpServerTransport;
  scope: McpServerScope;
  enabled: boolean;
  createdAtMs: number;
  updatedAtMs: number;
}

export interface McpServersSnapshot {
  servers: McpServer[];
}

/** A header or variable. Its value is a secret: sent once on add, never read back. */
export interface McpNameValue {
  name: string;
  value: string;
}

/** What a new server runs with. Secret values travel only in this input. */
export type McpServerTransportInput =
  | { kind: "http"; url: string; headers: McpNameValue[] }
  | { kind: "sse"; url: string; headers: McpNameValue[] }
  | { kind: "stdio"; command: string; args: string[]; env: McpNameValue[] };

export interface McpServerInput {
  name: string;
  transport: McpServerTransportInput;
  scope: McpServerScope;
  enabled: boolean;
}

export interface McpServerReceipt {
  simulated: boolean;
  provenance: Provenance;
  notice: string | null;
  server: McpServer;
}

export interface McpServerRemovalReceipt {
  simulated: boolean;
  provenance: Provenance;
  notice: string | null;
  serverId: string;
  removed: boolean;
}

/** An MCP server another AI tool on this computer configures. Names only: no header or variable value. */
export interface DiscoveredMcpServer {
  name: string;
  source: string;
  sourceLabel: string;
  sourcePath: string;
  transport: McpServerTransport;
}

/** A place `discover` looked. `found` is false when its file is missing or unreadable. */
export interface McpDiscoverySource {
  source: string;
  label: string;
  path: string;
  found: boolean;
  serverCount: number;
}

export interface McpDiscoverySnapshot {
  servers: DiscoveredMcpServer[];
  scannedSources: McpDiscoverySource[];
}

export interface McpServersSurface {
  readonly provenance: Provenance;
  list(): Promise<SurfaceResult<McpServersSnapshot>>;
  discover(): Promise<SurfaceResult<McpDiscoverySnapshot>>;
  add(input: McpServerInput): Promise<McpServerReceipt>;
  setEnabled(serverId: string, enabled: boolean): Promise<McpServerReceipt>;
  remove(serverId: string): Promise<McpServerRemovalReceipt>;
}

// Preferences and learnings (DPES-1108 phase 6). Derived: memory.list / set / remove / restore (capability `standing_approvals`).
export type MemoryKind = "preference" | "learning" | "brief" | "commitment";
export type MemoryAuthor = "user" | "orchestrator";

export interface MemoryEntry {
  key: string;
  text: string;
  writtenBy: MemoryAuthor;
  createdAtMs: number;
  confirmedAtMs: number;
  /** The daemon's: not confirmed for longer than `staleAfterDays`. */
  stale: boolean;
}

export interface MemoryArchived {
  id: number;
  key: string;
  text: string;
  writtenBy: MemoryAuthor;
  archivedAtMs: number;
  reason: "removed" | "replaced";
  restored: boolean;
}

/** One document: a kind at a scope (`global`, `workstream:` plus an id, or `project:` plus a project id). */
export interface MemorySnapshot {
  kind: MemoryKind;
  scope: string;
  /** Most recently confirmed first. */
  entries: MemoryEntry[];
  bytes: number;
  budget: number;
  /** Newest first, at most 50. */
  archived: MemoryArchived[];
  maxKeyBytes: number;
  maxTextBytes: number;
  staleAfterDays: number | null;
}

export interface MemorySetResult {
  /** `over_budget` wrote nothing: `bytes` is what the document would have been. */
  outcome: "created" | "updated" | "confirmed" | "over_budget";
  bytes: number;
  budget: number;
}

export interface MemoryRemoveResult {
  removed: boolean;
}

export interface MemoryRestoreResult {
  outcome: "restored" | "over_budget";
  bytes: number | null;
  budget: number | null;
}

/** A change's answer. A fixture receipt sent nothing and saved nothing, and says so. */
export type MemoryReceipt<T> =
  | { simulated: true; provenance: Provenance; notice: string }
  | { simulated: false; provenance: Provenance; notice: null; result: T };

export interface MemorySource {
  readonly provenance: Provenance;
  /** Derived: `memory.list`. Fixture: sample entries, or none for the `empty` scenario. */
  list(kind: MemoryKind, scope: string): Promise<SurfaceResult<MemorySnapshot>>;
  /** Derived: `memory.set`, user-only; it rejects on failure. Fixture: saves nothing. */
  set(kind: MemoryKind, scope: string, key: string, text: string): Promise<MemoryReceipt<MemorySetResult>>;
  /** Derived: `memory.remove`, user-only. The entry moves to the archive. Fixture: saves nothing. */
  remove(kind: MemoryKind, scope: string, key: string): Promise<MemoryReceipt<MemoryRemoveResult>>;
  /** Derived: `memory.restore`, user-only. Fixture: saves nothing. */
  restore(archiveId: number): Promise<MemoryReceipt<MemoryRestoreResult>>;
}

// Workstream and repository knowledge (DPES-1108). Derived: knowledge.list / get / set / confirm / remove / restore (capability `standing_approvals`).
export type KnowledgeKind = "reference" | "instructions";
export type KnowledgeAuthor = "user" | "orchestrator";
/** A refusal's stable code, as the core names it. The app words it; no text comes from the daemon. */
export type KnowledgeRefusalCode =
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
export type KnowledgeField = "key" | "title" | "summary" | "body";

/** One document in the index. No body. `stale` is the daemon's: listed as stale, never deleted. */
export interface KnowledgeEntry {
  key: string;
  kind: KnowledgeKind;
  title: string;
  summary: string;
  writtenBy: KnowledgeAuthor;
  createdAtMs: number;
  confirmedAtMs: number;
  stale: boolean;
  bytes: number;
}

/** A replaced or removed document. Nothing is deleted: a row can be restored once. No body. */
export interface KnowledgeArchived {
  id: number;
  key: string;
  kind: KnowledgeKind;
  title: string;
  summary: string;
  writtenBy: KnowledgeAuthor;
  archivedAtMs: number;
  reason: "removed" | "replaced";
  archivedBy: KnowledgeAuthor;
  restored: boolean;
  bytes: number;
}

export interface KnowledgeLimits {
  maxKeyBytes: number;
  maxTitleChars: number;
  maxSummaryBytes: number;
  maxBodyBytes: number;
  maxInstructionsBytes: number;
  staleAfterDays: number;
}

/** One owner's knowledge: a workstream's index (instructions first) or a repository's (reference documents only), its archive and its limits. */
export interface KnowledgeSnapshot {
  owner: KnowledgeOwner;
  ownerArchived: boolean;
  documents: KnowledgeEntry[];
  bytes: number;
  budget: number;
  count: number;
  maxDocuments: number;
  archived: KnowledgeArchived[];
  /** True when older removed rows exist below the last row of `archived`; list again with that row's id to read them. */
  archiveHasMore: boolean;
  limits: KnowledgeLimits;
}

/** One document with its body. */
export interface KnowledgeDocument {
  owner: KnowledgeOwner;
  key: string;
  kind: KnowledgeKind;
  title: string;
  summary: string;
  body: string;
  writtenBy: KnowledgeAuthor;
  createdAtMs: number;
  confirmedAtMs: number;
  stale: boolean;
}

export interface KnowledgeInput {
  key: string;
  kind: KnowledgeKind;
  title: string;
  summary: string;
  body: string;
}

export interface KnowledgeSetResult {
  key: string;
  outcome: "created" | "updated" | "confirmed" | "refused";
  /** Set when `outcome` is `refused`. */
  refusal: KnowledgeRefusalCode | null;
  /** Set for a refusal about the content of one field. */
  field: KnowledgeField | null;
  /** The workstream's total after the write, or the size it would have had for `over_budget`. */
  bytes: number;
  budget: number;
}

export interface KnowledgeConfirmResult {
  key: string;
  outcome: "confirmed" | "refused";
  refusal: KnowledgeRefusalCode | null;
}

export interface KnowledgeRemoveResult {
  key: string;
  outcome: "removed" | "refused";
  refusal: KnowledgeRefusalCode | null;
}

export interface KnowledgeRestoreResult {
  archiveId: number;
  outcome: "restored" | "refused";
  refusal: KnowledgeRefusalCode | null;
  bytes: number | null;
  budget: number | null;
}

/** A change's answer. A fixture receipt sent nothing and saved nothing, and says so. */
export type KnowledgeReceipt<T> =
  | { simulated: true; provenance: Provenance; notice: string }
  | { simulated: false; provenance: Provenance; notice: null; result: T };

export interface KnowledgeSource {
  readonly provenance: Provenance;
  /** Derived: `knowledge.list`. Fixture: sample documents, or none for the `empty` scenario. `archiveBeforeId` reads the removed rows below it. */
  list(owner: KnowledgeOwner, archiveBeforeId?: number): Promise<SurfaceResult<KnowledgeSnapshot>>;
  /** Derived: `knowledge.get`, one document with its body. */
  get(owner: KnowledgeOwner, key: string): Promise<SurfaceResult<KnowledgeDocument>>;
  /** Derived: `knowledge.set`, user-only. A refusal is an outcome; the call rejects only on failure. Fixture: saves nothing. */
  set(owner: KnowledgeOwner, input: KnowledgeInput): Promise<KnowledgeReceipt<KnowledgeSetResult>>;
  /** Derived: `knowledge.confirm`, user-only. Fixture: saves nothing. */
  confirm(owner: KnowledgeOwner, key: string): Promise<KnowledgeReceipt<KnowledgeConfirmResult>>;
  /** Derived: `knowledge.remove`, user-only. The document moves to the archive. Fixture: saves nothing. */
  remove(owner: KnowledgeOwner, key: string): Promise<KnowledgeReceipt<KnowledgeRemoveResult>>;
  /** Derived: `knowledge.restore`, user-only. `owner` names the archive the row is in. Fixture: saves nothing. */
  restore(owner: KnowledgeOwner, archiveId: number): Promise<KnowledgeReceipt<KnowledgeRestoreResult>>;
}

// Storage and record retention (DPES-1220). Derived: storage.usage, storage.usage.refresh, storage.preview and storage.cleanup (capability `settings`).
/** How long each kind of record is kept. `null` is Forever, Off or Never, as each control's choices say. */
export interface RetentionSettings {
  transcriptDays: number | null;
  activityDays: number;
  decisionLogDays: number | null;
  sessionHandoffsKeep: number;
  briefVersionsKeep: number;
  finishedTaskDays: number | null;
  idleDepsDays: number | null;
  idleWorktreeDays: number | null;
  databaseCapMb: number | null;
  maxLiveSessions: number;
  sessionIdleMinutes: number;
}
/** A conversation's notice that retention removed some of its older messages. */
export interface RetentionNotice {
  prunedCount: number;
  retentionDays: number | null;
}
export interface StorageKindUsage {
  kind: string;
  label: string;
  bytes: number;
  rows: number;
}
export interface StorageOrchestratorUsage {
  targetKind: string;
  targetId: string | null;
  label: string;
  bytes: number;
  entries: number;
}
export interface StorageRepoUsage {
  projectId: string;
  projectName: string;
  totalBytes: number;
  depsBytes: number;
  slotCount: number;
  idleSlotCount: number;
}
/** What Motif keeps on this machine. Sizes are bytes. */
export interface StorageUsage {
  measuredAtMs: number;
  databaseBytes: number;
  taskStatusBytes: number;
  worktreesBytes: number;
  byKind: StorageKindUsage[];
  byOrchestrator: StorageOrchestratorUsage[];
  worktreesByRepo: StorageRepoUsage[];
  /** Megabytes, or null when the database has no size limit. */
  capMb: number | null;
  /** True when decisions and handoffs alone exceed the limit, so the daemon removes nothing more. */
  capExceededProtectedOnly: boolean;
}
export interface StoragePreviewItem {
  kind: string;
  label: string;
  rowsToRemove: number;
  estimatedBytes: number;
  summary: string;
}
/** What the proposed retention would remove now. Changes nothing. */
export interface StoragePreview {
  totalEstimatedBytes: number;
  items: StoragePreviewItem[];
}
/** What one pruning pass removed. */
export interface StorageCleanup {
  ranAtMs: number;
  freedDatabaseBytes: number;
  freedTaskStatusBytes: number;
  freedWorktreeBytes: number;
  transcriptRowsRemoved: number;
  activityRowsRemoved: number;
  decisionRowsRemoved: number;
  handoffsRemoved: number;
  briefVersionsRemoved: number;
  knowledgeVersionsRemoved: number;
  tasksPruned: number;
  depsDirsRemoved: number;
  worktreeSlotsRemoved: number;
  vacuumed: boolean;
}
/** A cleanup's answer. A fixture receipt removed nothing, and says so. */
export type StorageReceipt<T> =
  | { simulated: true; provenance: Provenance; notice: string }
  | { simulated: false; provenance: Provenance; notice: null; result: T };
export interface StorageSource {
  readonly provenance: Provenance;
  /** Derived: `storage.usage`. Fixture: sample figures. */
  usage(): Promise<SurfaceResult<StorageUsage>>;
  /** Derived: `storage.usage.refresh`, which measures again before it answers. */
  refresh(): Promise<SurfaceResult<StorageUsage>>;
  /** Derived: `storage.preview`. Changes nothing. */
  preview(retention: RetentionSettings): Promise<SurfaceResult<StoragePreview>>;
  /** Derived: `storage.cleanup`, one pass with the saved settings. It rejects on failure. Fixture: removes nothing. */
  cleanup(): Promise<StorageReceipt<StorageCleanup>>;
}

// D17 -- SkillsSource. Derived: skills.list (capability `skills`) is open. skills.stage, skills.install, skills.uninstall and skills.discard are user-only and need the approver secret.

/** A `{code, message}` error or warning. Every error except `unexpected_fields` blocks an install. */
export interface SkillDiagnostic {
  code: string;
  message: string;
}

/** A skill location: one root and the folder path inside it. */
export interface SkillRootRef {
  rootId: string;
  path: string;
}

/** One install or uninstall in the audit history. */
export interface SkillHistoryRow {
  event: string;
  name: string;
  rootId: string;
  path: string;
  sourceKind: string;
  source: string;
  commit: string | null;
  replaced: boolean;
  atMs: number;
}

/** Whether a root loads for one harness at one level. The daemon lists only the pairs it observed. */
export interface SkillRootLoad {
  agent: string;
  level: string;
  loaded: boolean;
}

export interface SkillRoot {
  id: string;
  label: string;
  path: string;
  exists: boolean;
  /** MCAO installs into and removes from a root only when this is true. */
  installTarget: boolean;
  /** The observed cells. A harness and level missing here were not observed, which is neither loaded nor not loaded. */
  loads: SkillRootLoad[];
  skillCount: number;
  errorCount: number;
  skipped: Array<{ path: string; reason: string }>;
}

export interface SkillLoadedBy {
  agent: string;
  levels: string[];
}

export interface SkillShadow {
  agent: string;
  rootId: string;
  path: string;
  /** `hidden` or `renamed`; other values stay strings. */
  effect: string;
}

export interface SkillEntry {
  name: string;
  description: string | null;
  rootId: string;
  path: string;
  loadedBy: SkillLoadedBy[];
  shadowedBy: SkillShadow[];
  descriptionTokens: number;
  errors: SkillDiagnostic[];
  warnings: SkillDiagnostic[];
  installed: SkillHistoryRow | null;
}

export interface SkillsSnapshot {
  roots: SkillRoot[];
  skills: SkillEntry[];
  history: SkillHistoryRow[];
}

/** A local folder, copied into MCAO's data folder, or a git URL with an optional ref and subfolder. */
export type SkillSource = { kind: "folder"; path: string } | { kind: "git"; url: string; ref?: string; subpath?: string };

export interface StagedSkillFile {
  path: string;
  bytes: number;
  executable: boolean;
  /** Null for a file that is not UTF-8 or is over 64 KiB. */
  text: string | null;
}

export interface SkillStage {
  stageId: string;
  name: string | null;
  description: string | null;
  /** The full commit SHA of a git source; null for a local folder. */
  commit: string | null;
  files: StagedSkillFile[];
  errors: SkillDiagnostic[];
  warnings: SkillDiagnostic[];
  conflicts: SkillRootRef[];
}

export interface SkillStageReceipt {
  simulated: boolean;
  provenance: Provenance;
  notice: string | null;
  stage: SkillStage;
}

export interface SkillInstallReceipt {
  simulated: boolean;
  provenance: Provenance;
  notice: string | null;
  installed: SkillRootRef[];
}

export interface SkillUninstallReceipt {
  simulated: boolean;
  provenance: Provenance;
  notice: string | null;
  removed: SkillRootRef;
}

export interface SkillsSource {
  readonly provenance: Provenance;
  list(): Promise<SurfaceResult<SkillsSnapshot>>;
  stage(source: SkillSource, targets: string[]): Promise<SkillStageReceipt>;
  install(stageId: string, overwrite: boolean): Promise<SkillInstallReceipt>;
  uninstall(rootId: string, name: string): Promise<SkillUninstallReceipt>;
  discard(stageId: string): Promise<void>;
}

export interface WorkflowsSource {
  readonly provenance: Provenance;
  jiraProjects(): Promise<SurfaceResult<WorkflowsJiraProjectsWire>>;
  jiraProjectMetadata(projectKey: string, issueType?: string): Promise<SurfaceResult<WorkflowsJiraProjectMetadataWire>>;
  jiraCodeContext(repo: string, paths?: string[]): Promise<SurfaceResult<WorkflowsJiraCodeContextWire>>;
  jiraPublish(params: Omit<WorkflowsJiraPublishParams, "idempotency_key">): Promise<WorkflowsJiraPublishResultWire>;
  captureLessonsRun(): Promise<WorkflowsCaptureLessonsResultWire>;
  lessonsAuditStart(): Promise<LessonAuditBatchWire>;
  lessonsAuditPending(): Promise<SurfaceResult<LessonAuditBatchWire | null>>;
  lessonsAuditApply(params: Omit<LessonAuditApplyParams, "idempotency_key">): Promise<LessonAuditApplyResultWire>;
}

export interface SurfaceSources {
  workstreams: WorkstreamSource;
  conversation: ConversationSource;
  activity: ActivitySource;
  usage: UsageSource;
  localTools: LocalToolsSource;
  metrics: SystemMetricsSource;
  models: ModelCatalogSource;
  search: SearchSource;
  decisions: DecisionQueueSource;
  settings: SettingsSource;
  monitoring: MonitoringSource;
  holds: HoldsSource;
  questions: QuestionsSource;
  pulls: PullsSource;
  projectDefaults: ProjectDefaultsSource;
  grants: GrantsSource;
  cliPermissions: CliPermissionsSurface;
  mcpServers: McpServersSurface;
  memory: MemorySource;
  knowledge: KnowledgeSource;
  storage: StorageSource;
  skills: SkillsSource;
  workflows: WorkflowsSource;
}

