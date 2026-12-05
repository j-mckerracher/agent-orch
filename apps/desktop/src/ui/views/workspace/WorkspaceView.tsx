import { Fragment, memo, useCallback, useEffect, useId, useMemo, useRef, useState, type ReactNode } from "react";
import { asDaemonError, type DaemonError } from "../../../daemon/errors";
import { isFixtureId } from "../../../daemon/api";
import { IMAGES_REQUIRE_NEWER_DAEMON, PROJECT_CONVERSATIONS_REQUIRED, attachmentRefusalOf } from "../../../sources/surfaces/conversationLive";
import { notOk, observation } from "../../../sources/surfaces/result";
import type { ProjectRow, SkillSummary } from "../../../daemon/types";
import type {
  ActionBlock,
  CliGrantsSnapshot,
  ActionProposal,
  ConversationEntry,
  ConversationTranscript,
  Measured,
  ModelChoice,
  ModelProvider,
  ModeGroup,
  ModeSelection,
  Workstream,
  QuestionItem,
} from "../../../sources/surfaces/types";
import type { Route } from "../../router";
import { useGate, useServices, useStore, useSurface, type SurfaceState } from "../../services";
import { NavLink } from "../../shell/NavLink";
import { formatAge } from "../../shell/ResourceStrip";
import { ChatComposer } from "../../chat/ChatComposer";
import { ChatImages } from "../../chat/ChatImages";
import { CHAT_IMAGE_TYPES, formatBytes, imageTextBudgetFor, usePendingAttachments } from "../../chat/pendingAttachments";
import { ActivityLog } from "../../activity/ActivityLog";
import { ActivityStatus } from "../../activity/ActivityStatus";
import { ChatLog } from "../../chat/ChatLog";
import { Badge, Bubble, Button, CopyButton, EmptyState, Markdown } from "../../theme";
import { PullRequestLinks } from "./PullRequestLinks";
import { ActionStatus } from "../../action";
import { ErrorNotice, Notice } from "../../widgets";
import { reloadWorkstreams, useWorkstreamsVersion } from "../workstreams/model";
import { nameDirectoryOf, nestUnderParents } from "../workstreams/tree";
import { ActionCard } from "./ActionCard";
import { QuestionGroup, type QuestionGroupItem } from "./QuestionCard";
import { useQuestions } from "../review/useQuestions";
import { CliPermissionCard } from "./CliPermissionCard";
import { detectBlockedClisInEntries, GUARDED_CLIS_DEFAULT } from "../settings/cliPermissionsModel";
import { projectCode } from "../settings/projectCode";
import { ConversationActions } from "./ConversationActions";
import { ConversationTargetPicker } from "./ConversationTargetPicker";
import { MonitoringChip } from "./MonitoringChip";
import { ModelPicker } from "./ModelPicker";
import { NEW_UPDATE_TEXT, WAKE_RUNNING_TEXT, notifyingCount, placeWake, quietTurnIds, unseenFor } from "./monitoringModel";
import { ModeDropdown, ModeNotes, type LastReplyMode } from "./ModeDropdown";
import { ReturnBrief } from "./ReturnBrief";
import { RoutedInStrip } from "./RoutedInStrip";
import { CoordinatorStrip } from "./CoordinatorStrip";
import { REMOVE_OPEN_WORK_TEXT, scopeLockReason } from "./coordinatorModel";
import { newerRecord, projectFoldersOf } from "./actionCardModel";
import { DEFAULT_PERMISSION_LEVEL } from "./permissionLevel";
import { effectiveMode, modeLabels, modeOffer, modesDiffer, readSavedMode, saveMode } from "./modeChoice";
import { GLOBAL_TARGET, parseTargetKey, projectLabel, targetId, targetKey, type TargetOption } from "./targets";
import { Timestamp } from "../../chat/Timestamp";
import { useActionDecisions } from "./useActionDecisions";
import { useMonitoring, type MonitoringModel } from "./useMonitoring";
import { useRetained } from "./useRetained";
import { WakeLabel, WakeLines, WakeRecords, type WakeRuntime } from "./WakeNotice";
import "./workspace.css";

const globalOption = (live: boolean): TargetOption => ({
  key: "global",
  target: GLOBAL_TARGET,
  label: "Global orchestrator",
  scope: "All workstreams · Cross-workstream coordination",
  placeholder: !live,
});
// The daemon's "Global tasks" workstream. Its id is sha256 of GLOBAL_TASKS_KEY in
// crates/orchestrator-daemon/src/api_workstreams.rs, stable by design. It is not a target; Global is.
export const GLOBAL_TASKS_WORKSTREAM_ID = "workstream-5818152acb87dfc515296cfdcaf4a3d3e40116e6cdab78c5ed1a0ff0a84d3e80";
const POLL_MS = 1000;
const FLASH_CLASS = "ws-action-card--flash";
const FLASH_MS = 2000;
const ATTACHMENTS_READING = "Attachments are still being read. Send once they appear under the message.";
const isChatImage = (file: File) => CHAT_IMAGE_TYPES.some((type) => type === file.type);
const COMPOSER_PLACEHOLDER = "Ask a question, redirect work, or discuss the plan…";
// MAX_CONVERSATION_MESSAGE_BYTES in crates/orchestrator-store/src/sqlite_conversations.rs; the daemon refuses longer text
// as invalid-params because the prompt must fit a Windows command line.
const MAX_MESSAGE_BYTES = 8 * 1024;
const utf8 = new TextEncoder();

interface SimulatedEntry {
  id: string;
  text: string;
  at: string;
}

export function WorkspaceView() {
  const { surfaces, drafts, data, router } = useServices();
  const snapshot = useStore(drafts);
  const route = useStore(router);
  const proposalId = route.name === "global" && route.view === "workspace" ? route.proposalId : undefined;
  const { projects: projectList, tasks: taskList } = useStore(data);
  const projectFolders = useMemo(() => projectFoldersOf(projectList.data ?? []), [projectList.data]);
  const gate = useGate();
  const monitoring = useMonitoring();
  const live = surfaces.conversation.provenance.kind === "daemon";
  // Live targets are workstreams and repository coordinators that are still active (none is added, DPES-1108).
  // Fixtures derive project targets from the placeholder workstreams.
  // A workstream created on the Workstreams view becomes a target here as soon as it lands (DPES-1105).
  const workstreamsVersion = useWorkstreamsVersion();
  const workstreams = useSurface(
    () => surfaces.workstreams.workstreams(),
    `workspace-targets#${workstreamsVersion}`,
    surfaces.workstreams.provenance,
  );
  const [simulated, setSimulated] = useState<Record<string, SimulatedEntry[]>>({});
  // Coordinators removed in this session's fixture mode (DPES-1105). Live state comes from the daemon.
  const [fixtureRemoved, setFixtureRemoved] = useState<readonly string[]>([]);
  const [actionNote, setActionNote] = useState<{
    notice: string | null;
    error: DaemonError | null;
    action: string;
    /** A refusal said in plain words instead of the generic failure. */
    refusal?: string;
    /** Runs the same request again; set for a failure that a second try can fix. */
    retry?: () => void;
  } | null>(
    null,
  );
  const removedIds = useMemo(
    () =>
      new Set(
        live
          ? (projectList.data ?? []).filter((project) => project.coordinator_active === false).map((project) => project.id)
          : fixtureRemoved,
      ),
    [live, projectList.data, fixtureRemoved],
  );
  const options = useMemo(
    () => buildOptions(workstreams, live, live ? projectList.data : null, removedIds),
    [workstreams, live, projectList.data, removedIds],
  );
  // Workstream and objective titles by daemon id, so an approval card can name what its action changes (DPES-1105).
  const workstreamNames = useMemo(
    () => (workstreams.status === "ok" ? nameDirectoryOf(workstreams.data).names : new Map<string, string>()),
    [workstreams],
  );
  // A proposal names a task by id only; its page needs the task's project, which the tasks list holds (DPES-1105).
  const taskRoute = useCallback(
    (taskId: string): Route | null => {
      const task = (taskList.data ?? []).find((item) => item.contract.id === taskId);
      return task ? { name: "task", projectId: task.contract.project_id, taskId } : null;
    },
    [taskList.data],
  );

  const removeCoordinator = async (projectId: string) => {
    setActionNote(null);
    try {
      const receipt = await surfaces.conversation.removeCoordinator!(projectId);
      if (live) void data.refreshAll();
      else setFixtureRemoved((ids) => [...ids, projectId]);
      // The removed coordinator's unsent draft has no target any more; discard it. Switch to Global.
      drafts.setWorkspaceDraft(targetKey({ kind: "project", projectId }), "");
      drafts.setWorkspaceTarget("global");
      setActionNote({ notice: receipt.notice, error: null, action: "" });
    } catch (thrown) {
      const failed = asDaemonError(thrown);
      // DPES-1108: the daemon keeps a coordinator that still owns unfinished tasks or an unanswered routed request.
      if (failed.kind === "conflict") setActionNote({ notice: null, error: null, action: "", refusal: REMOVE_OPEN_WORK_TEXT });
      else setActionNote({ notice: null, error: failed, action: "Removing the coordinator", retry: () => void removeCoordinator(projectId) });
    }
  };

  const coordinatorControls = Boolean(surfaces.conversation.removeCoordinator);
  const stored = snapshot.workspace?.target ?? null;
  const known = stored !== null && options.some((option) => option.key === stored);
  const workstreamsLoading = workstreams.status === "loading";
  // Unread projects are loading only while a daemon answer can still arrive; disconnected, they are unavailable.
  const projectsPending = projectList.data === null && projectList.status !== "error" && (gate.connected || gate.settling);
  const listLoading = live ? workstreamsLoading || projectsPending : workstreamsLoading;
  const workstreamsFailure = workstreams.status !== "ok" && workstreams.status !== "loading" ? workstreams : null;
  const workstreamsReason = workstreamsFailure?.reason ?? null;
  const listError = live ? (projectList.error?.message ?? workstreamsReason) : workstreamsReason;
  const listErrorObservation = projectList.error ? null : workstreamsFailure;
  const resolved = resolveKey(stored, known, options, listLoading, live);

  if (resolved === null) {
    return (
      <div className="ws-root">
        <h1 className="ws-visually-hidden">Orchestrator Workspace</h1>
        <p role="status">Loading conversations…</p>
      </div>
    );
  }

  const option = options.find((item) => item.key === resolved) ?? fallbackOption(resolved, live);

  return (
    <div className="ws-root">
      <h1 className="ws-visually-hidden">Orchestrator Workspace</h1>
      {listError !== null && (
        <p role="status" className="ws-note">
          Repository conversations could not be listed: {listError}
          {listErrorObservation && (
            <>
              {" "}· observed <time dateTime={listErrorObservation.observedAt}>{formatAge(listErrorObservation.observedAt, listErrorObservation.ageMs, Date.now())}</time>
            </>
          )}
        </p>
      )}
      {actionNote?.error && (
        <>
          <ErrorNotice error={actionNote.error} action={actionNote.action} />
          {actionNote.retry && (
            <Button variant="quiet" onClick={actionNote.retry}>
              Retry
            </Button>
          )}
        </>
      )}
      {actionNote?.refusal && (
        <Notice tone="bad" role="alert">
          {actionNote.refusal}
        </Notice>
      )}
      {/* Always mounted, so a result that appears is announced. It stays until the next coordinator action. */}
      <div role="status">{actionNote?.notice && <Notice tone="ok">{actionNote.notice}</Notice>}</div>
      <Conversation
        option={option}
        options={options}
        workstreamNames={workstreamNames}
        projectFolders={projectFolders}
        taskRoute={taskRoute}
        live={live}
        monitoring={monitoring}
        draft={drafts.workspaceDraft(resolved)}
        simulated={simulated[resolved] ?? []}
        onSelect={(next) => drafts.setWorkspaceTarget(next.key)}
        onDraft={(text) => drafts.setWorkspaceDraft(resolved, text)}
        onSimulated={(entry) => setSimulated((all) => ({ ...all, [resolved]: [...(all[resolved] ?? []), entry] }))}
        onSimulatedCleared={() =>
          setSimulated((all) => {
            const { [resolved]: _cleared, ...rest } = all;
            return rest;
          })
        }
        onRemoveCoordinator={coordinatorControls ? removeCoordinator : undefined}
        proposalId={proposalId}
      />
    </div>
  );
}

/**
 * The active workstreams as targets, each sub-workstream directly under its parent. A workstream is a sub-workstream when
 * it has a parent. One whose parent is not offered (suspended, or archived) is listed on its own, still named as a
 * sub-workstream and still carrying its parent's title.
 */
function daemonWorkstreamOptions(list: readonly Workstream[]): TargetOption[] {
  const titles = new Map(list.map((ws) => [ws.workstreamId ?? ws.id, ws.title]));
  // A live workstream's `id` is the daemon's workstream id; fixture ids never become targets.
  const offered = list.flatMap((ws) => {
    const id = ws.workstreamId ?? ws.id;
    // Only active workstreams are interactive orchestrator targets; suspended and archived ones stay hidden.
    return isFixtureId(id) || id === GLOBAL_TASKS_WORKSTREAM_ID || ws.state !== "active" ? [] : [{ ws, id }];
  });
  return nestUnderParents(offered, (entry) => entry.id, (entry) => entry.ws.parentId).map(({ item: { ws, id }, nested }) => {
    const option: TargetOption = {
      key: targetKey({ kind: "workstream", workstreamId: id }),
      target: { kind: "workstream", workstreamId: id },
      label: ws.parentId === null ? `${ws.title} orchestrator` : `${ws.title} (sub-workstream)`,
      scope: id,
      placeholder: false,
    };
    if (ws.parentId === null) return option;
    const withParent = { ...option, parentTitle: titles.get(ws.parentId) ?? null };
    return nested ? { ...withParent, depth: 1, parentKey: targetKey({ kind: "workstream", workstreamId: ws.parentId }) } : withParent;
  });
}

/** The chats the Workspace offers. Review reads it too, so Ask about this only opens a chat the Workspace would show. */
export function buildOptions(
  workstreams: SurfaceState<Workstream[]>,
  live: boolean,
  liveProjects: readonly ProjectRow[] | null,
  removedIds: ReadonlySet<string>,
): TargetOption[] {
  const global = globalOption(live);
  // A live workstream's `id` is the daemon's workstream id; fixture ids never become targets.
  const daemonWorkstreams: TargetOption[] = live && workstreams.status === "ok" ? daemonWorkstreamOptions(workstreams.data) : [];
  if (live) {
    // A removed coordinator is not a target again: a repository coordinator cannot be added back (DPES-1108).
    const projects = (liveProjects ?? []).filter((project) => !removedIds.has(project.id)).map<TargetOption>((project) => ({
      key: targetKey({ kind: "project", projectId: project.id }),
      target: { kind: "project", projectId: project.id },
      label: projectLabel(project.id),
      scope: project.id,
      placeholder: false,
    }));
    return [global, ...daemonWorkstreams, ...projects];
  }
  const projects: TargetOption[] =
    workstreams.status === "ok"
      ? workstreams.data.filter((ws) => !removedIds.has(ws.id)).map((ws) => ({
          key: targetKey({ kind: "project", projectId: ws.id }),
          target: { kind: "project", projectId: ws.id },
          label: `${ws.title} coordinator`,
          scope: isFixtureId(ws.id) ? "Placeholder workstream" : ws.id,
          placeholder: false,
        }))
      : [];
  return [global, ...projects];
}

function fallbackOption(key: string, live: boolean): TargetOption {
  const target = parseTargetKey(key) ?? GLOBAL_TARGET;
  if (target.kind === "global") return globalOption(live);
  const id = targetId(target) ?? key;
  return {
    key,
    target,
    label: target.kind === "project" ? projectLabel(id) : `${id} orchestrator`,
    scope: id,
    placeholder: false,
  };
}

/**
 * The target to show. A stored choice wins while the list is still loading or once it is
 * confirmed; otherwise the default is Global in fixture mode and the first project live,
 * to open the registered project's coordinator. `null` means "wait for the list".
 */
function resolveKey(
  stored: string | null,
  known: boolean,
  options: readonly TargetOption[],
  loading: boolean,
  live: boolean,
): string | null {
  // A selection saved while the Global tasks workstream was offered lands on Global.
  if (stored === targetKey({ kind: "workstream", workstreamId: GLOBAL_TASKS_WORKSTREAM_ID })) return "global";
  if (stored !== null && parseTargetKey(stored) !== null && (known || loading)) return stored;
  if (loading && live) return null;
  if (live) return options.find((item) => item.target.kind === "project")?.key ?? "global";
  return "global";
}

interface ConversationProps {
  option: TargetOption;
  options: readonly TargetOption[];
  workstreamNames: ReadonlyMap<string, string>;
  projectFolders: ReadonlyMap<string, string>;
  taskRoute: (taskId: string) => Route | null;
  live: boolean;
  /** Monitoring mode and counts, read by the Workspace view (DPES-1105 Phase 3). */
  monitoring: MonitoringModel;
  draft: string;
  simulated: readonly SimulatedEntry[];
  onSelect: (option: TargetOption) => void;
  onDraft: (text: string) => void;
  onSimulated: (entry: SimulatedEntry) => void;
  /** A clear emptied this conversation: drop what the fixture window had simulated for it. */
  onSimulatedCleared: () => void;
  /** Project coordinators only; absent when the surface cannot remove coordinators. */
  /** Resolves when the removal ends; its dialog shows pending until then. */
  onRemoveCoordinator?: (projectId: string) => Promise<void>;
  /** The proposal an "Ask about this" opened the chat for; undefined on an ordinary visit. */
  proposalId?: string;
}

/** The loaded card for one proposal. Matched by attribute value, so an id with quotes cannot make the lookup throw. */
function proposalCardIn(root: HTMLElement | null, proposalId: string): HTMLElement | null {
  const cards = root?.querySelectorAll<HTMLElement>("[data-proposal-id]") ?? [];
  return Array.from(cards).find((card) => card.dataset.proposalId === proposalId) ?? null;
}

interface Flash {
  card: HTMLElement;
  timer: ReturnType<typeof setTimeout>;
}

/** Ends a flash now, so the card it marked never keeps the ring after its own timer is gone. */
function endFlash(flash: Flash | null): void {
  if (!flash) return;
  clearTimeout(flash.timer);
  flash.card.classList.remove(FLASH_CLASS);
}

function prefersReducedMotion(): boolean {
  return window.matchMedia?.("(prefers-reduced-motion: reduce)").matches ?? false;
}

function Conversation({
  option,
  options,
  workstreamNames,
  projectFolders,
  taskRoute,
  live,
  monitoring,
  draft,
  simulated,
  onSelect,
  onDraft,
  onSimulated,
  onSimulatedCleared,
  onRemoveCoordinator,
  proposalId,
}: ConversationProps) {
  const { surfaces, drafts, history, data } = useServices();
  // Attachments are staged for this conversation. The composer stays mounted across targets, so a switch drops them:
  // they must not reach another conversation. A daemon refusal of them shows under the composer until the next change.
  const pendingAttachments = usePendingAttachments();
  const gate = useGate();
  const imagesUnsupported = live && gate.connected && !gate.can("conversation_images");
  const [attachmentRefusal, setAttachmentRefusal] = useState<string | null>(null);
  // Runs on a target switch only: the hook's `clear` is a new function on every render, so it is not a dependency.
  useEffect(() => {
    pendingAttachments.clear();
    setAttachmentRefusal(null);
  }, [option.key]);
  // The model choice each message is sent with; null means the daemon default (DPES-1105).
  const [choice, setChoice] = useState<ModelChoice | null>(null);
  const addAttachments = (files: File[]) => {
    // An older daemon rejects the `images` field, so no image is staged for it and the reason shows under the composer.
    const images = imagesUnsupported ? files.filter(isChatImage) : [];
    setAttachmentRefusal(images.length > 0 ? IMAGES_REQUIRE_NEWER_DAEMON : null);
    const accepted = imagesUnsupported ? files.filter((file) => !isChatImage(file)) : files;
    if (accepted.length > 0) {
      void pendingAttachments.addFiles(accepted, { imageTextBudget: imageTextBudgetFor(choice?.agent) });
    }
  };
  const removeAttachment = (id: string) => {
    setAttachmentRefusal(null);
    pendingAttachments.remove(id);
  };
  const fetchAttachment = useCallback((id: string) => surfaces.conversation.attachment(id), [surfaces]);
  const historyEntries = useStore(history).byTarget[option.key] ?? [];
  const ids = useId();
  const [nonce, setNonce] = useState(0);
  const [modelNonce, setModelNonce] = useState(0);
  const [busy, setBusy] = useState(false);
  const [choiceBlocked, setChoiceBlocked] = useState<string | null>(null);
  // The modes each agent was set to in this session (DPES-1105). Until one is set, the agent's saved choice applies.
  const [modesByAgent, setModesByAgent] = useState<Record<string, ModeSelection>>({});
  // The mode each turn was sent with, by turn id, so a reply can be checked against what the daemon reports.
  const sentModes = useRef(new Map<string, { agent: string | undefined; mode: ModeSelection }>());
  const [feedback, setFeedback] = useState<{
    key: string;
    notice: string | null;
    error: DaemonError | null;
    turnId?: string;
    action?: string;
    /** Runs the failed request again, shown beside the error. */
    retry?: () => void;
  } | null>(null);
  const [cancelling, setCancelling] = useState(false);
  const cancelGuard = useRef(false);
  const [interrupting, setInterrupting] = useState(false);
  const interruptGuard = useRef(false);
  const notice = feedback?.key === option.key ? feedback.notice : null;
  const error = feedback?.key === option.key ? feedback.error : null;
  const { target } = option;
  // Hidden until the tasks are listed, and at 0: no count is better than a made-up one.

  const loaded = useSurface(
    () => surfaces.conversation.transcript(target),
    `${option.key}#${nonce}`,
    surfaces.conversation.provenance,
  );
  // The skills a message can invoke with `/name`, read each time a draft starts with `/` and again when the daemon
  // connects, so a skill added since still shows up. An older daemon or a fixture target has none.
  const [skills, setSkills] = useState<readonly SkillSummary[]>([]);
  const slashDraft = draft.startsWith("/");
  useEffect(() => setSkills([]), [option.key]);
  useEffect(() => {
    if (!slashDraft || !gate.connected) return;
    const found = surfaces.conversation.skills?.(target);
    if (!found) return;
    let current = true;
    found.then(
      (list) => {
        if (current) setSkills(list);
      },
      () => undefined,
    );
    return () => {
      current = false;
    };
    // `target` is derived from `option.key`; re-running on the key is the contract.
  }, [option.key, surfaces, slashDraft, gate.connected]);
  const transcript = useRetained(loaded, option.key);

  // "Ask about this" lands here with a proposal id: scroll to its card, then focus the box. The route object is new on
  // every echo of the same hash, so the handled marker keys on the id string; it resets once the route drops the id,
  // so a later "Ask about this" for the same proposal still scrolls. The route is never rewritten here (that would
  // push another history entry).
  const conversationRef = useRef<HTMLElement>(null);
  const handledProposal = useRef<string | null>(null);
  const flash = useRef<Flash | null>(null);
  const [focusToken, setFocusToken] = useState<string | null>(null);
  useEffect(() => () => endFlash(flash.current), []);
  useEffect(() => {
    if (proposalId === undefined) {
      handledProposal.current = null;
      setFocusToken(null);
      return;
    }
    if (transcript.status !== "ok" || handledProposal.current === proposalId) return;
    handledProposal.current = proposalId;
    const card = proposalCardIn(conversationRef.current, proposalId);
    if (card) {
      card.scrollIntoView({ block: "center", behavior: prefersReducedMotion() ? "auto" : "smooth" });
      endFlash(flash.current);
      card.classList.add(FLASH_CLASS);
      flash.current = { card, timer: setTimeout(() => card.classList.remove(FLASH_CLASS), FLASH_MS) };
    }
    // A card outside the loaded window still hands focus to the box: the person asked to discuss this item.
    setFocusToken(proposalId);
  }, [proposalId, transcript.status]);

  // Approval cards: live ones need the capability and the approver role; fixture ones always show (DPES-1105).
  const actionsShown = live ? gate.connection.capabilities.includes("orchestrator_actions") : true;
  const cliPermissionsSupported = !live || gate.connection.capabilities.includes("cli_permissions");
  const [cliGrantsNonce, setCliGrantsNonce] = useState(0);
  const [dismissedCliCards, setDismissedCliCards] = useState<ReadonlySet<string>>(() => new Set());
  const cliGrantsLoaded = useSurface(
    () =>
      cliPermissionsSupported
        ? surfaces.cliPermissions.list(false)
        : Promise.resolve(
            notOk<CliGrantsSnapshot>(
              surfaces.cliPermissions.provenance,
              "unsupported",
              "This daemon has no CLI permissions.",
              observation(Date.now()),
            ),
          ),
    `ws-cli-grants#${cliGrantsNonce}`,
    surfaces.cliPermissions.provenance,
  );
  const cliGrants = cliGrantsLoaded.status === "ok" ? cliGrantsLoaded.data.grants : [];
  const cliPolicy = cliGrantsLoaded.status === "ok" ? cliGrantsLoaded.data.policy : null;
  const targetProjectCode = target.kind === "project" ? projectCode(target.projectId) : null;
  const targetProjectLabel = target.kind === "project" ? option.label : null;
  const canDecide = !live || (gate.can("orchestrator_actions") && gate.connection.approver);
  const decisions = useActionDecisions({
    scope: option.key,
    resolve: (proposalId, decision, digest) => surfaces.conversation.resolve(proposalId, decision, digest),
    announce: (text) => setFeedback({ key: option.key, notice: text, error: null }),
    reload: () => setNonce((value) => value + 1),
  });
  // A declared repository changes what the card waits on: the workstream names, the transcript and the pending count read again.
  const declareRepository = async (workstreamId: string, revision: number, projectId: string, repoName: string) => {
    try {
      await surfaces.workstreams.addRepository({ id: workstreamId, revision }, projectId);
      setFeedback({ key: option.key, notice: `Declared repository ${repoName}.`, error: null });
    } finally {
      reloadWorkstreams();
      setNonce((value) => value + 1);
      void data.refreshProposals();
    }
  };
  const questions = useQuestions(actionsShown);
  const [answeredQuestions, setAnsweredQuestions] = useState<ReadonlyMap<string, { question: QuestionItem; answer: string }>>(() => new Map());
  const openQuestionById = useMemo(
    () => new Map(questions.items.map((item) => [item.id, item])),
    [questions.items],
  );
  const conversationScope =
    target.kind === "global"
      ? "conversation:global"
      : target.kind === "workstream"
        ? `conversation:workstream:${target.workstreamId}`
        : `conversation:project:${target.projectId}`;
  const onQuestionAnswered = useCallback(
    (questionId: string, answer: string) => {
      const item = openQuestionById.get(questionId);
      if (item) {
        setAnsweredQuestions((current) => {
          const next = new Map(current);
          next.set(questionId, { question: item, answer });
          return next;
        });
      }
      setNonce((value) => value + 1);
    },
    [openQuestionById],
  );
  const listed = actionsShown && transcript.status === "ok" ? (transcript.data.proposals ?? []) : [];
  const shownProposals = listed.map((p) => newerRecord(p, decisions.confirmed.get(p.id)));
  // An approved action runs in the daemon: keep reading until it reports the outcome.
  const awaitingDaemon = shownProposals.some((p) => p.state === "approved");

  const lines = transcript.status === "ok" ? transcript.data.entries.length + simulated.length : simulated.length;
  // The newest line changes as the newest entry grows, which its count does not show.
  const lastSequence = transcript.status === "ok" ? (transcript.data.entries[transcript.data.entries.length - 1]?.sequence ?? 0) : 0;

  // The daemon has no push stream: read again while the latest turn is still running.
  const turn = transcript.status === "ok" ? (transcript.data.turn ?? null) : null;
  const turnStatusInTranscript =
    turn !== null &&
    transcript.status === "ok" &&
    transcript.data.entries.some((entry) => entry.turnId === turn.id && entry.kind === "status");
  const running = live && turn?.state === "running";
  // What the running turn is doing now. An older daemon sends none, so the status line then has only a wait time.
  const activity = running && transcript.status === "ok" ? (transcript.data.activity ?? null) : null;
  const waitingSince = useMemo(() => Date.now(), [turn?.id]);
  // A wake turn is the orchestrator's own: sending is allowed and the daemon cancels it first (DPES-1105 Phase 3).
  const wakeRunning = running && turn?.trigger === "wake";
  const userRunning = running && !wakeRunning;
  const queuedMessages = transcript.status === "ok" ? (transcript.data.queued ?? []) : [];
  useEffect(() => {
    if (turn?.state === "running") return;
    setFeedback((current) => {
      if (
        current?.key !== option.key ||
        current.turnId !== turn?.id ||
        current.notice !== "Recorded by the daemon. Waiting for the orchestrator's reply."
      ) {
        return current;
      }
      // The transcript carries the terminal reply, failure, or cancellation state.
      return { ...current, notice: null };
    });
  }, [option.key, turn?.id, turn?.state]);
  useEffect(() => {
    if (!running && !awaitingDaemon) return;
    const timer = setTimeout(() => setNonce((value) => value + 1), POLL_MS);
    return () => clearTimeout(timer);
  }, [running, awaitingDaemon, nonce]);

  // Mark this conversation's updates seen once it is on screen and rendered (debounced 1 s), then read the counts again.
  const unseenHere = target.kind !== "project" && monitoring.supported ? unseenFor(monitoring.state, target) : 0;
  const transcriptShown = transcript.status === "ok";
  const ackedMark = useRef<string | null>(null);
  const { ack } = monitoring;
  useEffect(() => {
    if (unseenHere === 0) ackedMark.current = null;
    if (unseenHere === 0 || !transcriptShown || target.kind === "project") return;
    const mark = `${option.key}:${unseenHere}`;
    if (ackedMark.current === mark) return;
    const timer = setTimeout(() => {
      ackedMark.current = mark;
      ack(target).catch(() => undefined);
    }, 1_000);
    return () => clearTimeout(timer);
    // `target` is derived from `option.key`; re-running on the key is the contract.
  }, [option.key, unseenHere, transcriptShown, ack]);

  // The daemon pushes nothing: a rise in this conversation's unseen count means a record arrived, so read it now.
  const lastUnseen = useRef(unseenHere);
  useEffect(() => {
    if (unseenHere > lastUnseen.current) setNonce((value) => value + 1);
    lastUnseen.current = unseenHere;
  }, [unseenHere]);

  // Announce a new notifying update, never on first load and never for quiet ones.
  const notifying = transcript.status === "ok" ? notifyingCount(transcript.data.wake ?? []) : null;
  const seenNotifying = useRef<{ key: string; count: number } | null>(null);
  const [announced, setAnnounced] = useState(0);
  useEffect(() => {
    if (notifying === null) return;
    const before = seenNotifying.current;
    if (before?.key === option.key && notifying > before.count) setAnnounced((value) => value + 1);
    seenNotifying.current = { key: option.key, count: notifying };
  }, [notifying, option.key]);

  const modelLoaded = useSurface(
    () => surfaces.models.catalog(),
    `workspace-models#${modelNonce}`,
    surfaces.models.provenance,
  );
  const modelCatalog = useRetained(modelLoaded, "workspace-models");
  const retryModels = useCallback(() => setModelNonce((value) => value + 1), []);
  const providers = modelCatalog.status === "ok" ? modelCatalog.data.providers : [];
  const groupsOf = (modes: Measured<ModeGroup[]> | undefined): ModeGroup[] => (modes?.status === "ok" ? modes.value : []);
  const groupsFor = (agent: string | undefined) => groupsOf(providers.find((item) => item.id === agent)?.modes);
  // A choice made in this session, else the one saved for the agent. Read on each render, so groups that load later apply it.
  const selectionFor = (agent: string, groups: ModeGroup[]): ModeSelection => modesByAgent[agent] ?? readSavedMode(agent, groups);
  // An older daemon has no chat modes: the control says so, and the message sends the level an older desktop sent.
  const olderModes = live && gate.connected && !gate.can("chat_modes");
  const offer = modeOffer(choice?.agent, !olderModes, providers.find((item) => item.id === choice?.agent)?.modes);
  const selection = choice ? selectionFor(choice.agent, offer.groups) : {};
  const effective = effectiveMode(offer.groups, selection);
  const chooseMode = (next: ModeSelection) => {
    if (choice === null) return;
    setModesByAgent((prior) => ({ ...prior, [choice.agent]: next }));
    saveMode(choice.agent, next, offer.groups);
  };
  const modeIdsFor = (provider: ModelProvider) => {
    const groups = groupsOf(provider.modes);
    return Object.values(effectiveMode(groups, selectionFor(provider.id, groups)));
  };
  // A routed message sends no mode, so the daemon runs each agent at its default. Never sent alongside a permission level.
  const modeOnWire = live && gate.can("chat_modes") ? (choice === null ? {} : effective) : undefined;
  const permissionOnWire = live && !gate.can("chat_modes") && gate.can("permission_levels") ? DEFAULT_PERMISSION_LEVEL : undefined;
  const choiceOnWire = choice ?? undefined;
  // The daemon runs this conversation's automatic replies at the composer's selection, so it is told on load for the
  // selected conversation and on each dropdown change. Switching `option.key` keeps `Conversation` mounted (so
  // in-flight decisions and dropdown focus stay intact); each target syncs once on first live load and again whenever
  // the composer changes. Marked as sent only after the RPC succeeds so a transient failure retries on the next change.
  const composerKey = JSON.stringify([choiceOnWire ?? null, permissionOnWire ?? null, modeOnWire ?? null]);
  const lastSentComposer = useRef<Record<string, string>>({});
  const lastComposerKey = useRef<string | null>(null);
  const lastTargetKey = useRef<string>(option.key);
  useEffect(() => {
    if (!live || modelCatalog.status !== "ok" || choiceBlocked !== null) return;
    const targetSwitched = lastTargetKey.current !== option.key;
    lastTargetKey.current = option.key;
    const changed = lastComposerKey.current !== null && lastComposerKey.current !== composerKey;
    lastComposerKey.current = composerKey;
    const alreadySyncedTarget = lastSentComposer.current[option.key] !== undefined;
    if (targetSwitched && !changed && alreadySyncedTarget) return;
    if (lastSentComposer.current[option.key] === composerKey) return;
    let cancelled = false;
    surfaces.conversation
      .setComposer?.(target, choiceOnWire, permissionOnWire, modeOnWire)
      ?.then(() => {
        if (!cancelled) lastSentComposer.current[option.key] = composerKey;
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
    };
    // The wire values are the ones `composerKey` holds, so the effect re-runs when they change.
  }, [live, option.key, composerKey, modelCatalog.status, choiceBlocked]);
  // What the last reply ran in, from the daemon. A wake turn was not sent by the user, so it reports nothing (DPES-1105).
  const reportedMode = live && turn && turn.trigger !== "wake" ? (turn.mode ?? null) : null;
  const sentRecord = turn ? sentModes.current.get(turn.id) : undefined;
  const sentLabels = sentRecord ? modeLabels(groupsFor(sentRecord.agent), sentRecord.mode) : null;
  const reportedLabels = reportedMode ? modeLabels(groupsFor(sentRecord?.agent ?? choice?.agent), reportedMode) : null;
  const lastReply: LastReplyMode | null =
    reportedMode && reportedLabels
      ? {
          reported: reportedLabels,
          sent: sentLabels,
          differs: sentRecord !== undefined && sentLabels !== null && modesDiffer(sentRecord.mode, reportedMode),
        }
      : null;

  const draftBytes = utf8.encode(draft).length;
  const staged = pendingAttachments.attachments;
  // The pictures' text, checked against the budget of the agent the message would go to.
  const pictureBudget = imageTextBudgetFor(choice?.agent);
  const imageText = staged.reduce(
    (sum, attachment) => sum + (attachment.kind === "image" ? attachment.base64.length : 0),
    0,
  );
  let blocked: string | null = null;
  if (live) {
    const id = targetId(target);
    if (id !== null && isFixtureId(id)) blocked = "This is a placeholder target; it has nothing to send to.";
    else if (!gate.can("coordinator")) blocked = "Sending needs a live daemon connection that supports conversations.";
    else if (target.kind === "project" && !gate.can("project_conversations")) blocked = PROJECT_CONVERSATIONS_REQUIRED;
    else if (choiceOnWire !== undefined && !gate.can("conversation_selection"))
      blocked =
        'This daemon cannot use a chosen model or effort. Open model settings and choose "Use the daemon default", or update the daemon.';
    else if (choiceBlocked !== null) blocked = `Your agent choice cannot be used. ${choiceBlocked}`;
    else if (draftBytes > MAX_MESSAGE_BYTES)
      blocked = `This message is ${draftBytes.toLocaleString("en-US")} bytes; the orchestrator accepts at most ${MAX_MESSAGE_BYTES.toLocaleString("en-US")}. Shorten it.`;
    // A send now would leave out the attachments still being read, and they would stage for the next message.
    else if (pendingAttachments.reading) blocked = ATTACHMENTS_READING;
    // An older daemon rejects the `images` and `files` fields as invalid params, so a send that holds any stays blocked.
    else if (staged.length > 0 && !gate.can("conversation_images"))
      blocked = "This daemon cannot receive attachments. Remove them, or update the daemon.";
    // Attachments go only with a message that starts a turn: the daemon refuses them with `queue` or `steer`.
    else if (staged.length > 0 && userRunning)
      blocked = staged.every((attachment) => attachment.kind === "image")
        ? "Images send when this conversation is idle."
        : "Attachments send when this conversation is idle.";
    // The agent that reads the message is the one chosen now, so pictures staged for another may be too large for it.
    else if (pictureBudget !== undefined && imageText > pictureBudget)
      blocked = `The pictures take ${formatBytes(imageText)}, more than the ${formatBytes(pictureBudget)} the chosen agent reads in one message. Remove some, or choose another agent.`;
    // The daemon needs words with files, so a message of files alone waits for some text.
    else if (
      draft.trim() === "" &&
      staged.some((attachment) => attachment.kind === "file") &&
      !staged.some((attachment) => attachment.kind === "image")
    )
      blocked = "Type a message to send with the files.";
  }
  const empty = draft.trim() === "" && staged.length === 0;
  const canSend = blocked === null && !empty && !busy;

  const send = async () => {
    if (!canSend) return;
    const key = option.key;
    const sent = draft;
    const delivery = userRunning ? "queue" : undefined;
    const images = staged.filter((attachment) => attachment.kind === "image");
    const files = staged.filter((attachment) => attachment.kind === "file");
    const sendingImages =
      images.length === 0 ? undefined : images.map((image) => ({ id: image.id, mimeType: image.mimeType, data: image.base64 }));
    const sendingFiles = files.length === 0 ? undefined : files.map((file) => ({ id: file.id, name: file.name, data: file.base64 }));
    setBusy(true);
    setFeedback(null);
    setAttachmentRefusal(null);
    try {
      const receipt = await surfaces.conversation.send(
        target,
        sent,
        choiceOnWire,
        permissionOnWire,
        modeOnWire,
        delivery,
        sendingImages,
        sendingFiles,
      );
      history.push(key, sent);
      if (receipt.simulated) {
        onSimulated({ id: receipt.entryId, text: sent, at: receipt.at });
        setFeedback({ key, notice: "SIMULATED: this message was not sent or recorded anywhere.", error: null });
      } else {
        setFeedback({ key, notice: receipt.notice, error: null, ...(receipt.turn ? { turnId: receipt.turn.id } : {}) });
        if (receipt.turn && modeOnWire) sentModes.current.set(receipt.turn.id, { agent: choice?.agent, mode: modeOnWire });
        setNonce((value) => value + 1);
      }
      // Keep anything typed while the send was in flight.
      if (drafts.workspaceDraft(key) === sent) onDraft("");
      // The attachments went with this message. Any staged since the send began stay. A file whose turn failed stays
      // staged: its bytes are not in the transcript, so the person can send it again.
      const turnFailed = receipt.turn?.state === "failed";
      for (const attachment of staged) {
        if (attachment.kind === "image" || !turnFailed) pendingAttachments.remove(attachment.id);
      }
    } catch (thrown) {
      const failure = asDaemonError(thrown);
      // A refused attachment stays staged. Its reason shows under the composer, where the attachment is.
      const refusal = attachmentRefusalOf(failure);
      if (refusal === null) setFeedback({ key, notice: null, error: failure });
      else setAttachmentRefusal(refusal);
    } finally {
      setBusy(false);
    }
  };

  const steer = async () => {
    if (!canSend || !userRunning || !turn || !surfaces.conversation.steer) return;
    const key = option.key;
    const sent = draft;
    setBusy(true);
    setFeedback(null);
    try {
      const receipt = await surfaces.conversation.steer(target, turn.id, sent, choiceOnWire, permissionOnWire, modeOnWire);
      history.push(key, sent);
      setFeedback({ key, notice: receipt.notice, error: null, ...(receipt.turn ? { turnId: receipt.turn.id } : {}) });
      if (receipt.turn && modeOnWire) sentModes.current.set(receipt.turn.id, { agent: choice?.agent, mode: modeOnWire });
      setNonce((value) => value + 1);
      if (drafts.workspaceDraft(key) === sent) onDraft("");
    } catch (thrown) {
      setFeedback({ key, notice: null, error: asDaemonError(thrown), action: "Steering the reply", retry: () => void steer() });
    } finally {
      setBusy(false);
    }
  };

  const interrupt = async () => {
    if (!turn || !surfaces.conversation.interrupt || interruptGuard.current) return;
    interruptGuard.current = true;
    setInterrupting(true);
    const key = option.key;
    try {
      const result = await surfaces.conversation.interrupt(target, turn.id);
      setFeedback({
        key,
        notice: result.applied ? "Interrupted the reply." : "The reply had already finished; nothing was interrupted.",
        error: null,
      });
      setNonce((value) => value + 1);
    } catch (thrown) {
      setFeedback({ key, notice: null, error: asDaemonError(thrown), action: "Interrupting the reply", retry: () => void interrupt() });
    } finally {
      interruptGuard.current = false;
      setInterrupting(false);
    }
  };

  // Clears this conversation's history (DPES-1105). Drafts are kept: they are unsent text, not history.
  const clearHistory = async () => {
    if (!surfaces.conversation.clear) return;
    const key = option.key;
    setBusy(true);
    setFeedback(null);
    try {
      const receipt = await surfaces.conversation.clear(target);
      onSimulatedCleared();
      setFeedback({ key, notice: receipt.notice, error: null });
      setNonce((value) => value + 1);
    } catch (thrown) {
      setFeedback({ key, notice: null, error: asDaemonError(thrown), action: "Clearing the history", retry: () => void clearHistory() });
    } finally {
      setBusy(false);
    }
  };

  // A second press before the first answers would cancel twice, so the guard is a ref, not only the pending state.
  const cancel = async () => {
    if (!turn || !surfaces.conversation.cancel || cancelGuard.current) return;
    cancelGuard.current = true;
    setCancelling(true);
    const key = option.key;
    try {
      const result = await surfaces.conversation.cancel(target, turn.id);
      setFeedback({
        key,
        notice: result.applied ? "Canceled the reply." : "The reply had already finished; nothing was canceled.",
        error: null,
      });
      setNonce((value) => value + 1);
    } catch (thrown) {
      setFeedback({ key, notice: null, error: asDaemonError(thrown), action: "Canceling the reply", retry: () => void cancel() });
    } finally {
      cancelGuard.current = false;
      setCancelling(false);
    }
  };

  // Enter in the model picker confirms its choice; it never sends the message.
  const onSend = () => {
    if (document.activeElement instanceof HTMLElement && document.activeElement.closest(".ws-model-root")) return;
    void send();
  };
  const onSteer = () => {
    if (document.activeElement instanceof HTMLElement && document.activeElement.closest(".ws-model-root")) return;
    void steer();
  };

  const headingId = `${ids}-heading`;
  const runtimeUnavailable =
    live && turn?.state === "failed" && turn.errorCode === "runtime_unavailable" && !turnStatusInTranscript;

  const parentOf = (p: ActionProposal): ActionProposal | null =>
    shownProposals.find((other) => other.id === p.dependsOn) ?? null;
  const cardOf = (p: ActionProposal) => {
    const parent = parentOf(p);
    return (
      <ActionCard
        key={p.id}
        proposal={p}
        parent={parent}
        names={workstreamNames}
        projectFolders={projectFolders}
        scope={target.kind === "workstream" ? target.workstreamId : null}
        taskRoute={taskRoute}
        live={live}
        canDecide={canDecide}
        connected={!live || gate.connected}
        approver={!live || gate.connection.approver}
        deciding={decisions.inFlight.has(p.id)}
        notice={decisions.notices.get(p.id) ?? null}
        error={decisions.errors.get(p.id) ?? null}
        onDecide={(decision) => void decisions.decide(p, decision, parent, workstreamNames)}
        onDeclareRepository={live ? declareRepository : undefined}
      />
    );
  };
  const loadedTurns = new Set<string>(
    transcript.status === "ok" ? transcript.data.entries.flatMap((entry) => (entry.turnId ? [entry.turnId] : [])) : [],
  );
  // A proposal whose reply is outside the loaded window waits above the transcript (DPES-1105). One decided here
  // stays while the user is looking at it, so its result and focus do not disappear with the pending state.
  const waiting = shownProposals.filter(
    (p) =>
      !loadedTurns.has(p.turnId) &&
      (p.state === "pending" || decisions.confirmed.has(p.id) || decisions.inFlight.has(p.id)),
  );
  const waitingQuestions: QuestionGroupItem[] = questions.items
    .filter(
      (item) =>
        item.scope === conversationScope &&
        item.state === "open" &&
        item.deferredUntil === null &&
        (item.turnId === null || !loadedTurns.has(item.turnId)),
    )
    .map((question) => ({ question, answeredText: null }));
  const leading: ReactNode =
    waiting.length > 0 || waitingQuestions.length > 0 ? (
      <section className="ws-action-group" aria-label="Waiting for your decision">
        <h3>Waiting for your decision</h3>
        {waitingQuestions.length > 0 && (
          <QuestionGroup items={waitingQuestions} questions={questions} onAnswered={onQuestionAnswered} />
        )}
        {waiting.map(cardOf)}
      </section>
    ) : null;
  const blockOf = (turnId: string): ActionBlock | null => {
    if (transcript.status !== "ok") return null;
    const { actionBlocks, turn: latest } = transcript.data;
    return actionBlocks?.[turnId] ?? (latest?.id === turnId ? (latest.actionBlock ?? null) : null);
  };
  // The cards of one turn follow its last entry. A reply the daemon could not read says so, once, above them.
  const sendContinuation = async (cli: string) => {
    if (blocked !== null || busy) return;
    const key = option.key;
    const text = `Retry the previous \`${cli}\` command now that CLI access is allowed.`;
    const delivery = userRunning ? "queue" : undefined;
    setBusy(true);
    setFeedback(null);
    try {
      // A retry is text only: the pictures staged in the composer stay there for the next message.
      const receipt = await surfaces.conversation.send(target, text, choiceOnWire, permissionOnWire, modeOnWire, delivery, undefined);
      if (receipt.simulated) {
        onSimulated({ id: receipt.entryId, text, at: receipt.at });
        setFeedback({ key, notice: "SIMULATED: this message was not sent or recorded anywhere.", error: null });
      } else {
        setFeedback({ key, notice: receipt.notice, error: null, ...(receipt.turn ? { turnId: receipt.turn.id } : {}) });
        setNonce((value) => value + 1);
      }
    } catch (thrown) {
      setFeedback({ key, notice: null, error: asDaemonError(thrown) });
    } finally {
      setBusy(false);
    }
  };
  const afterTurn = (turnId: string): ReactNode => {
    const turnProposals = shownProposals
      .filter((p) => p.turnId === turnId)
      .sort((a, b) => a.index - b.index);
    const turnQuestions: QuestionGroupItem[] = [];
    const seenQuestionIds = new Set<string>();
    const cards: ReactNode[] = [];
    for (const p of turnProposals) {
      const qid =
        p.kind === "decision.ask" && p.state === "executed" && p.resultRef?.startsWith("question:")
          ? p.resultRef.slice("question:".length)
          : null;
      if (qid !== null) {
        const open = openQuestionById.get(qid);
        const answered = answeredQuestions.get(qid);
        if (open) {
          turnQuestions.push({ question: open, answeredText: answered?.answer ?? null });
          seenQuestionIds.add(qid);
          continue;
        }
        if (answered) {
          turnQuestions.push({ question: answered.question, answeredText: answered.answer });
          seenQuestionIds.add(qid);
          continue;
        }
      }
      cards.push(cardOf(p));
    }
    for (const item of questions.items) {
      if (item.turnId === turnId && item.scope === conversationScope && !seenQuestionIds.has(item.id)) {
        const answered = answeredQuestions.get(item.id);
        turnQuestions.push({ question: item, answeredText: answered?.answer ?? null });
        seenQuestionIds.add(item.id);
      }
    }
    const turnEntries =
      cliPermissionsSupported && transcript.status === "ok"
        ? transcript.data.entries.filter((entry) => entry.turnId === turnId)
        : [];
    const blockedClis =
      cliPermissionsSupported && turnEntries.length > 0
        ? detectBlockedClisInEntries(turnEntries, cliGrants, {
            projectId: targetProjectCode,
            guardedClis: cliPolicy?.guardedClis ?? GUARDED_CLIS_DEFAULT,
          }).filter((cli) => !dismissedCliCards.has(`${turnId}:${cli}`))
        : [];
    return (
      <>
        {blockOf(turnId) === "rejected" && (
          <Notice tone="warn">
            The orchestrator&apos;s action block in this reply could not be read. No action was proposed. Nothing was changed.
          </Notice>
        )}
        {turnQuestions.length > 0 && (
          <QuestionGroup items={turnQuestions} questions={questions} onAnswered={onQuestionAnswered} />
        )}
        {cards}
        {blockedClis.map((cli) => (
          <CliPermissionCard
            key={`cli:${turnId}:${cli}`}
            cli={cli}
            projectId={targetProjectCode}
            projectLabel={targetProjectLabel}
            connected={!live || gate.connected}
            approver={!live || gate.connection.approver}
            durations={cliPolicy?.durations}
            onGrant={async (input) => {
              await surfaces.cliPermissions.grant(input);
              setCliGrantsNonce((value) => value + 1);
            }}
            onRetry={blocked === null ? () => sendContinuation(cli) : undefined}
            onDismiss={() =>
              setDismissedCliCards((current) => {
                const next = new Set(current);
                next.add(`${turnId}:${cli}`);
                return next;
              })
            }
          />
        ))}
      </>
    );
  };

  return (
    <section ref={conversationRef} className="ws-conversation" aria-labelledby={headingId}>
      <header className="ws-head">
        <h2 id={headingId} className="ws-visually-hidden">
          Talking to: {option.label}
        </h2>
        <ConversationTargetPicker
          options={options}
          selectedKey={option.key}
          onSelect={onSelect}
          globalUnseen={monitoring.supported ? unseenFor(monitoring.state, GLOBAL_TARGET) : 0}
        />
        {!live && <Badge tone="placeholder">PLACEHOLDER DATA (D10)</Badge>}
        {/* Outside ConversationActions: its children sit in a menu that stays hidden until opened. */}
        {target.kind === "project" && live && (
          <NavLink to={{ name: "defaults", projectId: target.projectId }}>Repository settings</NavLink>
        )}
        <ConversationActions
          option={option}
          live={live}
          connected={gate.connected}
          supported={gate.can("conversation_history")}
          running={userRunning}
          busy={busy}
          history={target.kind !== "workstream"}
          onClear={clearHistory}
          onRemove={
            target.kind === "project" && onRemoveCoordinator ? () => onRemoveCoordinator(target.projectId) : undefined
          }
        >
          <p className="ws-scope">{option.scope}</p>
          {target.kind !== "project" && (
            <MonitoringChip
              model={monitoring}
              target={target}
              canChange={!live || (gate.can("monitoring") && gate.connection.approver)}
            />
          )}
          {/* A workstream shows the work routed to it too; only a repository coordinator has a scope sentence to edit. */}
          {target.kind !== "global" && (
            <CoordinatorStrip
              key={option.key}
              snapshot={transcript.status === "ok" ? transcript.data : null}
              lockReason={scopeLockReason({
                live,
                connected: gate.connected,
                supported: gate.can("conversation_history"),
                approver: gate.connection.approver,
              })}
              onSaveScope={
                target.kind === "project" && surfaces.conversation.setCoordinatorScope
                  ? (sentence) => surfaces.conversation.setCoordinatorScope!(target.projectId, sentence)
                  : undefined
              }
              onSaved={() => setNonce((value) => value + 1)}
            />
          )}
        </ConversationActions>
        {target.kind !== "project" && <ReturnBrief />}
      </header>

      <ChatLog key={`log:${option.key}`} label={`Conversation with ${option.label}`} scrollKey={`${lines}:${transcript.status}:${lastSequence}`}>
        <TranscriptBody
          transcript={transcript}
          label={option.label}
          simulated={simulated}
          onRetry={() => setNonce((value) => value + 1)}
          afterTurn={afterTurn}
          leading={leading}
          taskRoute={taskRoute}
          fetchAttachment={fetchAttachment}
        />
      </ChatLog>

      {runtimeUnavailable && turn && (
        <p role="status" className="ws-note ws-runtime">
          Orchestrator runtime unavailable ({turn.runtime.name} {turn.runtime.version}): the daemon recorded your
          message but cannot produce a reply right now.
        </p>
      )}
      {wakeRunning && (
        <p role="status" className="ws-note ws-runtime">
          {WAKE_RUNNING_TEXT}
        </p>
      )}
      {userRunning && (
        <div className="ws-note ws-runtime act-live">
          <ActivityStatus live={activity} fallback={{ text: "Waiting for the orchestrator's reply…", since: waitingSince }} />
          {surfaces.conversation.cancel && (
            <Button variant="quiet" pending={cancelling} onClick={() => void cancel()}>
              Cancel reply
            </Button>
          )}
        </div>
      )}

      {target.kind === "project" && (
        <div className="ws-chips">
          <NavLink to={{ name: "global", view: "workstreams" }} className="ws-chip-link">
            Show dependency plan
          </NavLink>
          <NavLink to={{ name: "global", view: "review" }} className="ws-chip-link">
            Request review
          </NavLink>
        </div>
      )}

      <RoutedInStrip
        key={option.key}
        snapshot={transcript.status === "ok" ? transcript.data : null}
        workstream={target.kind === "workstream"}
        parent={option.parentTitle === undefined ? null : { title: option.parentTitle }}
      />


      <ChatComposer
        label={`Message ${option.label}`}
        sendLabel={userRunning ? `Queue message to ${option.label}` : `Send message to ${option.label}`}
        value={draft}
        onChange={onDraft}
        onSend={onSend}
        canSend={canSend}
        busy={busy}
        placeholder={userRunning ? "Queue a follow-up (Enter) or steer (Ctrl/Cmd+Shift+Enter)…" : COMPOSER_PLACEHOLDER}
        blocked={blocked}
        history={historyEntries}
        running={userRunning}
        onSteer={surfaces.conversation.steer ? onSteer : undefined}
        onInterrupt={surfaces.conversation.interrupt ? () => void interrupt() : undefined}
        interrupting={interrupting}
        queued={queuedMessages}
        focusToken={focusToken}
        skills={skills}
        attachments={staged}
        onAddAttachments={live && gate.can("conversation_images") ? addAttachments : undefined}
        onRemoveAttachment={removeAttachment}
        attachmentNotice={attachmentRefusal ?? pendingAttachments.notice}
        controls={
          <>
            <ModeDropdown agent={choice?.agent} groups={offer.groups} selection={selection} disabled={offer.disabled} onChange={chooseMode} />
            <ModelPicker
              catalog={modelCatalog}
              provenance={surfaces.models.provenance}
              validate={surfaces.models.validate}
              copilotSignIn={surfaces.models}
              ompSignIn={surfaces.models}
              onRetry={retryModels}
              refreshing={modelLoaded.status === "loading"}
              onChoiceChange={setChoice}
              onChoiceBlocked={setChoiceBlocked}
              selectionSupported={!live || !gate.connected || gate.can("conversation_selection")}
              modeIdsFor={modeIdsFor}
            />
          </>
        }
        notes={
          <>
            {target.kind !== "project" && (
              <ModeNotes last={lastReply} />
            )}
          </>
        }
      />
      {/* A changing trailing space makes a repeat of the same sentence read again. */}
      <p role="status" aria-live="polite" className="ws-visually-hidden">
        {announced > 0 ? `${NEW_UPDATE_TEXT}${announced % 2 === 0 ? "\u00a0" : ""}` : ""}
      </p>
      {questions.action.state.phase !== "idle" && <ActionStatus action={questions.action} />}
      <div aria-live="polite" className="ws-feedback">
        {notice && <p role="status">{notice}</p>}
        {error && (
          <>
            <ErrorNotice error={error} action={feedback?.action ?? "Sending the message"} />
            {feedback?.retry && (
              <Button variant="quiet" onClick={feedback.retry}>
                Retry
              </Button>
            )}
            {error.indeterminate && !feedback?.action && (
              <p className="ws-small">
                The daemon may have recorded it. Your draft is kept; sending again reuses the same request key.
              </p>
            )}
          </>
        )}
      </div>
    </section>
  );
}

function TranscriptBody({
  transcript,
  label,
  simulated,
  onRetry,
  afterTurn,
  leading,
  taskRoute,
  fetchAttachment,
}: {
  transcript: SurfaceState<ConversationTranscript>;
  label: string;
  simulated: readonly SimulatedEntry[];
  onRetry: () => void;
  /** Rendered after the last entry of a turn (DPES-1105). */
  afterTurn?: (turnId: string) => ReactNode;
  /** Rendered before the entries, under the truncation note (DPES-1105). */
  leading?: ReactNode;
  /** Links a task event's notice to its task page (DPES-1106). */
  taskRoute: (taskId: string) => Route | null;
  /** Reads the bytes of one picture a user message carries (one request per picture). */
  fetchAttachment: (id: string) => Promise<string>;
}) {
  if (transcript.status === "loading") return <p role="status">Loading conversation…</p>;
  const sim = simulated.map((entry) => (
    <Bubble
      key={entry.id}
      from="human"
      author="You"
      time={
        <>
          <Timestamp at={entry.at} /> <Badge tone="placeholder">SIMULATED, not recorded</Badge>
        </>
      }
      actions={<CopyButton text={entry.text} />}
    >
      <Markdown text={entry.text} />
    </Bubble>
  ));
  if (transcript.status === "unavailable") {
    return (
      <>
        <div role="alert" className="ws-state">
          <p>
            The conversation is unavailable: {transcript.reason} · observed{" "}
            <time dateTime={transcript.observedAt}>{formatAge(transcript.observedAt, transcript.ageMs, Date.now())}</time>
          </p>
          <Button onClick={onRetry}>Retry</Button>
        </div>
        {sim}
      </>
    );
  }
  if (transcript.status === "unsupported" || transcript.status === "unknown") {
    return (
      <>
        <p role="status" className="ws-state">
          {transcript.status === "unsupported" ? "Not supported" : "Not known"}: {transcript.reason} · observed{" "}
          <time dateTime={transcript.observedAt}>{formatAge(transcript.observedAt, transcript.ageMs, Date.now())}</time>
        </p>
        {sim}
      </>
    );
  }
  if (transcript.status !== "ok") return <>{sim}</>;
  const { truncated, repliesExpected, proposalsMore, retentionNotice } = transcript.data;
  // Only the latest turn carries its runtime, so only its entries can name the agent.
  const latestTurn = transcript.data.turn ?? null;
  const wake = transcript.data.wake ?? [];
  // A quiet record shows one collapsed line, so its turn's own entries are not shown (DPES-1105 Phase 3).
  const quiet = quietTurnIds(wake);
  const entries = transcript.data.entries.filter((entry) => entry.turnId === undefined || !quiet.has(entry.turnId));
  const wakeTurns = new Set(entries.flatMap((entry) => (entry.origin === "wake" && entry.turnId ? [entry.turnId] : [])));
  const placement = placeWake(entries, wake);
  // A removed message is still a notice: say how long the conversation keeps its messages (DPES-1220).
  const retentionLine =
    retentionNotice && retentionNotice.prunedCount > 0 ? (
      <p className="ws-small">
        {retentionNotice.retentionDays === null
          ? "Older messages were removed."
          : `Older messages were removed (kept for ${retentionNotice.retentionDays} days).`}
      </p>
    ) : null;
  if (entries.length === 0 && sim.length === 0 && !leading && wake.length === 0) {
    return (
      <>
        {retentionLine}
        <EmptyState
          title="No messages yet"
          description={`Nothing is recorded for ${label}.${repliesExpected ? "" : " The coordinator does not reply."}`}
        />
      </>
    );
  }
  return (
    <>
      {retentionLine}
      {truncated && <p className="ws-small">Older messages are not shown: the log was cut off.</p>}
      {proposalsMore && <p className="ws-small">Older proposals are not shown.</p>}
      {leading}
      <WakeRecords records={placement.before} taskRoute={taskRoute} />
      {entries.map((entry, index) => (
        <Fragment key={entry.id}>
          <EntryBubble
            entry={entry}
            label={label}
            wakeTurn={entry.turnId !== undefined && wakeTurns.has(entry.turnId)}
            runtime={latestTurn && entry.turnId === latestTurn.id ? latestTurn.runtime : undefined}
            turnRunning={latestTurn?.state === "running" && entry.turnId === latestTurn.id}
            fetchAttachment={fetchAttachment}
          />
          {afterTurn && entry.turnId !== undefined && entries[index + 1]?.turnId !== entry.turnId && afterTurn(entry.turnId)}
          <WakeRecords records={placement.after.get(entry.id) ?? []} taskRoute={taskRoute} />
        </Fragment>
      ))}
      {sim}
    </>
  );
}

/** Re-renders only for an entry that changed: a poll hands back the same entry object when nothing in it moved. */
const EntryBubble = memo(function EntryBubble({
  entry,
  label,
  wakeTurn,
  runtime,
  turnRunning,
  fetchAttachment,
}: {
  entry: ConversationEntry;
  label: string;
  wakeTurn: boolean;
  /** The runtime of this entry's turn, when the transcript has it (the latest turn only). */
  runtime: WakeRuntime | undefined;
  /** The entry's turn is the latest and still running; a tool call of it with no finish yet is in progress. */
  turnRunning: boolean;
  /** Reads the bytes of one picture a user message carries. */
  fetchAttachment: (id: string) => Promise<string>;
}) {
  // The opening entry of an automatic turn is event lines inside an update, not something the user wrote.
  if (entry.origin === "wake") return <WakeLines text={entry.text} at={entry.at} runtime={runtime} />;
  if (entry.kind === "activity") return <ActivityLog items={entry.items ?? []} streaming={entry.streaming === true} active={turnRunning} at={entry.at} />;
  const human = entry.role === "user";
  // A daemon turn outcome is a system line, never a reply from the orchestrator. It is daemon text, so it stays plain.
  if (entry.kind === "status") {
    return (
      <>
        <div className="ws-state ws-turn-status">
          <div className="ws-turn-status-body">
            <Timestamp at={entry.at} />
            <p role="status" className="ws-turn-status-text">
              {entry.text}
            </p>
          </div>
          <CopyButton text={entry.text} label="Copy status" />
        </div>
        <PullRequestLinks links={entry.pullRequests} />
      </>
    );
  }
  const bubble = (
    <Bubble
      from={human ? "human" : "coordinator"}
      author={human ? "You" : label}
      time={
        <>
          <Timestamp at={entry.at} />
          {entry.streaming && (
            <>
              {" "}
              <Badge tone="info">Streaming</Badge>
            </>
          )}
          {entry.kind === "proposal" && (
            <>
              {" "}
              <Badge tone="info">Proposal</Badge>
            </>
          )}
        </>
      }
      actions={<CopyButton text={entry.text} />}
    >
      <Markdown text={entry.text} />
      {human && entry.attachments && entry.attachments.length > 0 && (
        <ChatImages attachments={entry.attachments} fetchAttachment={fetchAttachment} />
      )}
      <PullRequestLinks links={entry.pullRequests} />
    </Bubble>
  );
  // A reply to an automatic turn says it is an update, so it is never read as an answer to the user's last message.
  return wakeTurn && !human ? (
    <div className="ws-wake-reply">
      <WakeLabel runtime={runtime} />
      {bubble}
    </div>
  ) : (
    bubble
  );
},
// `runtime` is a new object on every read, so it is compared by value.
(a, b) =>
  a.entry === b.entry &&
  a.label === b.label &&
  a.wakeTurn === b.wakeTurn &&
  a.turnRunning === b.turnRunning &&
  a.fetchAttachment === b.fetchAttachment &&
  a.runtime?.name === b.runtime?.name &&
  a.runtime?.version === b.runtime?.version);
