/** Workflows (`#/workflows`): built-in multi-step workflows (Create Jira work items, Capture lessons, Audit saved lessons). */
import { useEffect, useMemo, useState } from "react";
import { APPROVER_REQUIRED_NOTICE, asDaemonError, presentError } from "../../../daemon/errors";
import type {
  LessonAuditBatchWire,
  WorkflowsCaptureLessonsResultWire,
  WorkflowsJiraCodeContextWire,
  WorkflowsJiraProjectMetadataWire,
  WorkflowsJiraProjectsWire,
  WorkflowsJiraPublishResultWire,
  WorkflowsJiraReadiness,
} from "../../../daemon/types";
import { notOk, observation } from "../../../sources/surfaces/result";
import type { SendFile } from "../../../sources/surfaces/types";
import { ActionStatus, useAction } from "../../action";
import { useGate, useServices, useSurface } from "../../services";
import { Badge, Button, Pill } from "../../theme";
import { Notice, PlaceholderBadge } from "../../widgets";
import { GLOBAL_TARGET } from "../workspace/targets";
import "../workstreams/workstreams.css";
import "./workflows.css";

const WORKFLOWS_UNSUPPORTED_REASON = "This daemon does not advertise the workflows capability.";

interface DraftJiraItem {
  localId: string;
  issueType: string;
  summary: string;
  parentKey: string;
  priority: string;
  labelsText: string;
  description: string;
  readiness: WorkflowsJiraReadiness;
  openQuestionsText: string;
}

function emptyDraftItem(id: number, issueType = "Task"): DraftJiraItem {
  return {
    localId: `draft-${id}`,
    issueType,
    summary: "",
    parentKey: "",
    priority: "High",
    labelsText: "",
    description: "",
    readiness: "implementation_ready",
    openQuestionsText: "",
  };
}

interface PersistedJiraWorkflowState {
  selectedProject: string;
  repoInput: string;
  pathsInput: string;
  codeContext: WorkflowsJiraCodeContextWire | null;
  notes: string;
  nextItemId: number;
  items: DraftJiraItem[];
  approved: boolean;
  publishResult: WorkflowsJiraPublishResultWire | null;
}

function defaultPersistedJiraState(): PersistedJiraWorkflowState {
  return {
    selectedProject: "",
    repoInput: "",
    pathsInput: "",
    codeContext: null,
    notes: "",
    nextItemId: 2,
    items: [emptyDraftItem(1)],
    approved: false,
    publishResult: null,
  };
}

// Survives unmounting WorkflowsView when navigating to Workspace and returning.
let persistedJiraState: PersistedJiraWorkflowState = defaultPersistedJiraState();

/** Resets in-memory WorkflowsView draft state between isolated tests. */
export function resetWorkflowsViewStateForTests(): void {
  persistedJiraState = defaultPersistedJiraState();
}

function encodeUtf8Base64(text: string): string {
  const bytes = new TextEncoder().encode(text);
  let binary = "";
  for (let i = 0; i < bytes.length; i += 1) {
    binary += String.fromCharCode(bytes[i]!);
  }
  return btoa(binary);
}

function buildCodeContextAttachments(context: WorkflowsJiraCodeContextWire | null): SendFile[] {
  if (!context) return [];
  return context.files.map((file) => ({
    id: `${context.commit_sha.slice(0, 12)}:${file.path}`,
    name: file.path.replace(/\//g, "__"),
    data: encodeUtf8Base64(file.content),
  }));
}

function parseLines(text: string): string[] {
  return text
    .split(/\r?\n/)
    .map((line) => line.replace(/^\s*(?:[-*]|\d+[.)])\s*/, "").trim())
    .filter((line) => line.length > 0);
}

function parseCsv(text: string): string[] {
  return text
    .split(",")
    .map((part) => part.trim())
    .filter((part) => part.length > 0);
}

function buildJiraDraftPrompt(params: {
  site: string;
  projectKey: string;
  metadata: WorkflowsJiraProjectMetadataWire | null;
  codeContext: WorkflowsJiraCodeContextWire | null;
  notes: string;
}): string {
  const issueTypes = params.metadata?.issue_types.map((t) => t.name).join(", ") || "Story, Task, Bug";
  const requiredFields = params.metadata?.required_fields.filter((f) => f.required).map((f) => f.name).join(", ") || "Summary, Issue Type, Project";
  const contextBlock = params.codeContext
    ? [
        `Pinned code context: ${params.codeContext.repo} (${params.codeContext.default_branch} @ ${params.codeContext.commit_sha.slice(0, 7)})`,
        ...params.codeContext.files.map((file) => `- ${file.path}: ${file.url}`),
      ].join("\n")
    : "No repository code context attached.";

  return [
    `Draft Jira work item(s) for project ${params.projectKey} on ${params.site}.`,
    `Available issue types: ${issueTypes}. Required fields: ${requiredFields}.`,
    "",
    "Classification rules:",
    "- Story: user-visible capability or behavior delivering end-user value.",
    "- Task: engineering, infrastructure, refactor, or operational work item.",
    "- Bug: defect where current behavior diverges from expected contract.",
    "",
    "Use the 10-section Task specification template for each item:",
    "1. Summary & Goal",
    "2. Context & Motivation",
    "3. Scope & Non-Goals",
    "4. Affected Components & Files",
    "5. Technical Design & Contract",
    "6. Acceptance Criteria (Given / When / Then)",
    "7. Verification & Test Plan",
    "8. Risks & Edge Cases",
    "9. Dependencies & Sequencing",
    "10. Readiness & Open Questions",
    "",
    "Readiness rule: If key requirements or contracts are still unresolved, mark readiness as `Blocked pending clarification` and list numbered unanswered questions clearly. Do not fabricate answers.",
    "",
    contextBlock,
    "",
    "Rough notes:",
    params.notes.trim(),
  ].join("\n");
}

function formatError(error: unknown, fallback: string): string {
  const { reason, nextStep } = presentError(asDaemonError(error));
  return `${fallback} ${reason} ${nextStep}`.trim();
}

export function WorkflowsView() {
  const { surfaces, router } = useServices();
  const gate = useGate();
  const source = surfaces.workflows;
  const live = source.provenance.kind === "daemon";
  const supported = !live || gate.connection.capabilities.includes("workflows");
  const locked = live && (!supported || !(gate.connected && gate.connection.approver));

  // --- Card 1: Create Jira work items ---
  const [projectsReload, setProjectsReload] = useState(0);
  const projectsState = useSurface(
    () =>
      supported
        ? source.jiraProjects()
        : Promise.resolve(notOk<WorkflowsJiraProjectsWire>(source.provenance, "unsupported", WORKFLOWS_UNSUPPORTED_REASON, observation(Date.now()))),
    "workflows-jira-projects",
    source.provenance,
    { reloadOn: projectsReload },
  );

  const [selectedProject, setSelectedProject] = useState(() => persistedJiraState.selectedProject);
  const availableProjects = projectsState.status === "ok" ? projectsState.data.projects : [];
  const jiraSite = projectsState.status === "ok" ? projectsState.data.site : "";

  useEffect(() => {
    if (projectsState.status !== "ok") return;
    if (availableProjects.length === 0) {
      if (selectedProject !== "") {
        setSelectedProject("");
        setApproved(false);
      }
      return;
    }
    if (!availableProjects.some((project) => project.key === selectedProject)) {
      setSelectedProject(availableProjects[0]!.key);
      setApproved(false);
    }
  }, [projectsState.status, availableProjects, selectedProject]);

  const metadataState = useSurface(
    () =>
      supported && selectedProject
        ? source.jiraProjectMetadata(selectedProject)
        : Promise.resolve(notOk<WorkflowsJiraProjectMetadataWire>(source.provenance, "unknown", "Select a Jira project.", observation(Date.now()))),
    `workflows-jira-meta:${selectedProject}`,
    source.provenance,
  );
  const metadata = metadataState.status === "ok" ? metadataState.data : null;

  const [repoInput, setRepoInput] = useState(() => persistedJiraState.repoInput);
  const [pathsInput, setPathsInput] = useState(() => persistedJiraState.pathsInput);
  const [codeContext, setCodeContext] = useState<WorkflowsJiraCodeContextWire | null>(() => persistedJiraState.codeContext);
  const codeContextAction = useAction();

  const [notes, setNotes] = useState(() => persistedJiraState.notes);
  const draftAction = useAction();

  const [nextItemId, setNextItemId] = useState(() => persistedJiraState.nextItemId);
  const [items, setItems] = useState<DraftJiraItem[]>(() => persistedJiraState.items);
  const [approved, setApproved] = useState(() => persistedJiraState.approved);
  const [publishResult, setPublishResult] = useState<WorkflowsJiraPublishResultWire | null>(() => persistedJiraState.publishResult);
  const publishAction = useAction();

  useEffect(() => {
    persistedJiraState = {
      selectedProject,
      repoInput,
      pathsInput,
      codeContext,
      notes,
      nextItemId,
      items,
      approved,
      publishResult,
    };
  }, [selectedProject, repoInput, pathsInput, codeContext, notes, nextItemId, items, approved, publishResult]);

  const issueTypeOptions = useMemo(() => {
    const fromMeta = metadata?.issue_types.map((t) => t.name) ?? [];
    return fromMeta.length > 0 ? fromMeta : ["Task", "Story", "Bug"];
  }, [metadata]);

  const handleProjectChange = (nextKey: string) => {
    // Switching projects keeps the draft text and items, re-fetches metadata via useSurface key, and clears approval.
    setSelectedProject(nextKey);
    setApproved(false);
    setPublishResult(null);
    publishAction.clear();
  };

  const updateItem = (localId: string, patch: Partial<DraftJiraItem>) => {
    setItems((prev) => prev.map((item) => (item.localId === localId ? { ...item, ...patch } : item)));
    setApproved(false);
  };

  const addItem = () => {
    const id = nextItemId;
    setNextItemId((n) => n + 1);
    setItems((prev) => [...prev, emptyDraftItem(id, issueTypeOptions[0] ?? "Task")]);
    setApproved(false);
  };

  const removeItem = (localId: string) => {
    setItems((prev) => (prev.length > 1 ? prev.filter((item) => item.localId !== localId) : prev));
    setApproved(false);
  };

  const loadCodeContext = () =>
    void codeContextAction.run("Loading code context…", async () => {
      const repo = repoInput.trim();
      if (!repo) throw new Error("Enter a repository (owner/repo) or pick a registered repository first.");
      const paths = parseCsv(pathsInput);
      const res = await source.jiraCodeContext(repo, paths.length > 0 ? paths : undefined);
      if (res.status !== "ok") throw new Error(res.reason);
      setCodeContext(res.data);
      return { kind: live ? "saved" : "fixture", text: `Loaded ${res.data.files.length} file(s) from ${res.data.repo}@${res.data.commit_sha.slice(0, 7)}.` };
    });

  const draftWithOrchestrator = () =>
    void draftAction.run("Sending draft prompt to Global orchestrator…", async () => {
      if (!selectedProject) throw new Error("Select a Jira project first.");
      if (!notes.trim()) throw new Error("Add rough notes before drafting with the Global orchestrator.");
      const prompt = buildJiraDraftPrompt({
        site: jiraSite || "Jira",
        projectKey: selectedProject,
        metadata,
        codeContext,
        notes,
      });
      const files = buildCodeContextAttachments(codeContext);
      const receipt = await surfaces.conversation.send(
        GLOBAL_TARGET,
        prompt,
        undefined,
        undefined,
        undefined,
        undefined,
        undefined,
        files.length > 0 ? files : undefined,
      );
      return {
        kind: receipt.simulated ? "fixture" : "saved",
        text: receipt.simulated ? receipt.notice : "Sent draft request to the Global orchestrator.",
      };
    });

  const validItems = items.filter((item) => item.summary.trim().length > 0);
  const invalidIssueTypeIds = useMemo(() => {
    if (!metadata) return new Set<string>();
    const allowed = new Set(metadata.issue_types.map((t) => t.name));
    return new Set(items.filter((item) => !allowed.has(item.issueType)).map((item) => item.localId));
  }, [items, metadata]);
  const hasInvalidIssueTypes = validItems.some((item) => invalidIssueTypeIds.has(item.localId));
  const hasReadinessMismatch = validItems.some((item) => {
    const questions = parseLines(item.openQuestionsText);
    return (
      (item.readiness === "implementation_ready" && questions.length > 0) ||
      (item.readiness === "blocked_pending_clarification" && questions.length === 0)
    );
  });

  const publishToJira = () =>
    void publishAction.run("Creating Jira work items…", async () => {
      if (!selectedProject) throw new Error("Select a Jira project first.");
      if (validItems.length === 0) throw new Error("Add at least one work item with a summary.");
      if (hasInvalidIssueTypes) {
        throw new Error(`Select a valid issue type for ${selectedProject} before publishing.`);
      }
      if (hasReadinessMismatch) {
        throw new Error("Items with open questions must be marked Blocked pending clarification, and blocked items need at least one question.");
      }
      if (!approved) throw new Error("Confirm the approval checkbox before creating work items in Jira.");
      const submittedIds = validItems.map((item) => item.localId);
      try {
        const result = await source.jiraPublish({
          project_key: selectedProject,
          site: jiraSite || undefined,
          items: validItems.map((item) => ({
            issue_type: item.issueType,
            summary: item.summary.trim(),
            description: item.description.trim(),
            parent_key: item.parentKey.trim() || null,
            priority: item.priority.trim() || null,
            labels: parseCsv(item.labelsText),
            readiness: item.readiness,
            open_questions: parseLines(item.openQuestionsText),
          })),
        });
        setPublishResult(result);
        setApproved(false);
        // Drop drafts already created in Jira so retrying failed items never duplicates them.
        const createdIds = new Set(
          result.results
            .filter((entry) => entry.status === "created")
            .map((entry) => submittedIds[entry.index])
            .filter((id): id is string => id !== undefined),
        );
        if (createdIds.size > 0) {
          setItems((prev) => {
            const remaining = prev.filter((item) => !createdIds.has(item.localId));
            return remaining.length > 0 ? remaining : [emptyDraftItem(nextItemId, issueTypeOptions[0] ?? "Task")];
          });
          setNextItemId((n) => n + 1);
        }
        const created = result.results.filter((r) => r.status === "created").length;
        return {
          kind: live ? "saved" : "fixture",
          text: live
            ? `Created ${created} of ${result.results.length} item(s) in ${result.project_key}.`
            : `Fixture data: simulated creating ${created} item(s) in ${result.project_key}.`,
        };
      } catch (error) {
        throw new Error(formatError(error, "Jira publish failed."));
      }
    });

  // --- Card 2: Capture lessons ---
  const [captureResult, setCaptureResult] = useState<WorkflowsCaptureLessonsResultWire | null>(null);
  const captureAction = useAction();

  const runCaptureLessons = () =>
    void captureAction.run("Running fleet-wide lesson sweep…", async () => {
      try {
        const result = await source.captureLessonsRun();
        setCaptureResult(result);
        return {
          kind: live ? "saved" : "fixture",
          text: `Swept ${result.swept_scopes.length} scope(s); skipped ${result.skipped_scopes.length}.`,
        };
      } catch (error) {
        throw new Error(formatError(error, "Lesson capture sweep failed."));
      }
    });

  // --- Card 3: Audit saved lessons ---
  const [auditBatch, setAuditBatch] = useState<LessonAuditBatchWire | null>(null);
  const auditAction = useAction();

  const startLessonAudit = () =>
    void auditAction.run("Starting fleet-wide lesson audit…", async () => {
      try {
        const batch = await source.lessonsAuditStart();
        setAuditBatch(batch);
        return {
          kind: live ? "saved" : "fixture",
          text: `Audit ready with ${batch.items.length} lesson(s) to review.`,
        };
      } catch (error) {
        throw new Error(formatError(error, "Lesson audit failed to start."));
      }
    });

  const auditCounts = useMemo(() => {
    if (!auditBatch) return null;
    return {
      stillValid: auditBatch.items.filter((i) => i.finding === "still_valid").length,
      outdated: auditBatch.items.filter((i) => i.finding === "outdated_or_replaced").length,
      unverified: auditBatch.items.filter((i) => i.finding === "unverified").length,
    };
  }, [auditBatch]);

  return (
    <section className="ws-view workflows-view" aria-label="Workflows" data-testid="workflows-view">
      <header className="ws-head">
        <div className="ws-title-row">
          <h1>Workflows</h1>
          {!live && <PlaceholderBadge provenance={source.provenance} compact />}
        </div>
        <p className="ws-subtle">Built-in multi-step workflows for Jira intake, fleet-wide lesson capture, and saved-lesson audits.</p>
      </header>

      {live && !supported && (
        <Notice tone="warn" role="status">
          {WORKFLOWS_UNSUPPORTED_REASON}
        </Notice>
      )}
      {live && supported && !(gate.connected && gate.connection.approver) && (
        <Notice tone="warn" role="status">
          {APPROVER_REQUIRED_NOTICE}
        </Notice>
      )}

      <div className="wf-cards">
        {/* 1. Create Jira work items */}
        <article className="wf-card" aria-labelledby="wf-jira-title" data-testid="workflow-jira-card">
          <div className="wf-card-head">
            <h2 id="wf-jira-title">Create Jira work items</h2>
            <p>Pick a Jira project, attach optional pinned code context, draft with the Global orchestrator, and publish an approved batch.</p>
          </div>

          {projectsState.status === "loading" && <p role="status">Loading Jira projects…</p>}
          {projectsState.status !== "ok" && projectsState.status !== "loading" && (
            <div className="wf-row">
              <Notice tone="warn" role="status">
                Jira projects could not be loaded. {projectsState.reason}
              </Notice>
              <Button variant="quiet" onClick={() => setProjectsReload((v) => v + 1)}>
                Retry
              </Button>
            </div>
          )}

          <div className="wf-row">
            <label className="wf-field">
              <span>Jira project</span>
              <select
                aria-label="Jira project"
                value={selectedProject}
                onChange={(event) => handleProjectChange(event.target.value)}
                disabled={availableProjects.length === 0}
              >
                {availableProjects.length === 0 && <option value="">No projects loaded</option>}
                {availableProjects.map((project) => (
                  <option key={project.key} value={project.key}>
                    {project.key} — {project.name}
                  </option>
                ))}
              </select>
            </label>
            {jiraSite && <p className="wf-meta">Site: {jiraSite}</p>}
            {metadata && (
              <p className="wf-meta">
                Types: {metadata.issue_types.map((t) => t.name).join(", ")} · Required:{" "}
                {metadata.required_fields
                  .filter((f) => f.required)
                  .map((f) => f.name)
                  .join(", ") || "None"}
              </p>
            )}
          </div>

          <div className="wf-row">
            <label className="wf-field">
              <span>Code context repo (owner/repo)</span>
              <input
                type="text"
                aria-label="Code context repository"
                placeholder="mc-innersource/motif-mcao"
                value={repoInput}
                onChange={(event) => setRepoInput(event.target.value)}
              />
            </label>
            <label className="wf-field">
              <span>Paths (optional, comma-separated)</span>
              <input
                type="text"
                aria-label="Code context paths"
                placeholder="README.md, src/main.rs"
                value={pathsInput}
                onChange={(event) => setPathsInput(event.target.value)}
              />
            </label>
            <Button variant="quiet" pending={codeContextAction.pending} disabled={locked} onClick={loadCodeContext}>
              Load code context
            </Button>
          </div>
          <ActionStatus action={codeContextAction} />

          {codeContext && (
            <div className="wf-preview" data-testid="jira-code-context">
              <p className="wf-meta">
                Pinned to <strong>{codeContext.repo}</strong> · branch <code>{codeContext.default_branch}</code> · commit{" "}
                <code>{codeContext.commit_sha.slice(0, 7)}</code>
              </p>
              <ul className="wf-list">
                {codeContext.files.map((file) => (
                  <li key={file.path}>
                    <a href={file.url} target="_blank" rel="noreferrer">
                      {file.path}
                    </a>
                    {file.truncated && " (truncated)"}
                  </li>
                ))}
              </ul>
            </div>
          )}

          <label className="wf-field">
            <span>Rough notes</span>
            <textarea
              aria-label="Rough notes"
              placeholder="Describe the feature, task, or bug in plain notes…"
              value={notes}
              onChange={(event) => setNotes(event.target.value)}
            />
          </label>
          <div className="wf-row">
            <Button pending={draftAction.pending} disabled={locked || !selectedProject} onClick={draftWithOrchestrator}>
              Draft with Global orchestrator
            </Button>
            <Button variant="quiet" onClick={() => router.navigate({ name: "global", view: "workspace" })}>
              Open in Workspace
            </Button>
          </div>
          <ActionStatus action={draftAction} />

          <div className="wf-list" aria-label="Draft Jira work items">
            {items.map((item, idx) => (
              <div key={item.localId} className="wf-item-card" data-testid={`jira-draft-item-${idx}`}>
                <div className="wf-item-head">
                  <h3>Item {idx + 1}</h3>
                  {items.length > 1 && (
                    <Button variant="quiet" onClick={() => removeItem(item.localId)}>
                      Remove
                    </Button>
                  )}
                </div>
                <div className="wf-grid">
                  <label className="wf-field">
                    <span>Issue type</span>
                    <select
                      aria-label={`Item ${idx + 1} issue type`}
                      value={item.issueType}
                      onChange={(event) => updateItem(item.localId, { issueType: event.target.value })}
                    >
                      {invalidIssueTypeIds.has(item.localId) && (
                        <option value={item.issueType} disabled>
                          {item.issueType} (not offered by {selectedProject})
                        </option>
                      )}
                      {issueTypeOptions.map((typeName) => (
                        <option key={typeName} value={typeName}>
                          {typeName}
                        </option>
                      ))}
                    </select>
                    {invalidIssueTypeIds.has(item.localId) && (
                      <span className="wf-meta" role="alert">
                        Choose an issue type supported by {selectedProject}.
                      </span>
                    )}
                  </label>
                  <label className="wf-field">
                    <span>Summary</span>
                    <input
                      type="text"
                      aria-label={`Item ${idx + 1} summary`}
                      placeholder="Concise work item summary"
                      value={item.summary}
                      onChange={(event) => updateItem(item.localId, { summary: event.target.value })}
                    />
                  </label>
                  <label className="wf-field">
                    <span>Parent key</span>
                    <input
                      type="text"
                      aria-label={`Item ${idx + 1} parent key`}
                      placeholder="e.g. DPES-940"
                      value={item.parentKey}
                      onChange={(event) => updateItem(item.localId, { parentKey: event.target.value })}
                    />
                  </label>
                  <label className="wf-field">
                    <span>Priority</span>
                    <input
                      type="text"
                      aria-label={`Item ${idx + 1} priority`}
                      placeholder="High"
                      value={item.priority}
                      onChange={(event) => updateItem(item.localId, { priority: event.target.value })}
                    />
                  </label>
                  <label className="wf-field">
                    <span>Labels (comma-separated)</span>
                    <input
                      type="text"
                      aria-label={`Item ${idx + 1} labels`}
                      placeholder="MCAO"
                      value={item.labelsText}
                      onChange={(event) => updateItem(item.localId, { labelsText: event.target.value })}
                    />
                  </label>
                  <label className="wf-field">
                    <span>Readiness</span>
                    <select
                      aria-label={`Item ${idx + 1} readiness`}
                      value={item.readiness}
                      onChange={(event) => updateItem(item.localId, { readiness: event.target.value as WorkflowsJiraReadiness })}
                    >
                      <option value="implementation_ready">Implementation-ready</option>
                      <option value="blocked_pending_clarification">Blocked pending clarification</option>
                    </select>
                  </label>
                </div>
                <label className="wf-field">
                  <span>Description</span>
                  <textarea
                    aria-label={`Item ${idx + 1} description`}
                    placeholder="Structured description with acceptance criteria…"
                    value={item.description}
                    onChange={(event) => updateItem(item.localId, { description: event.target.value })}
                  />
                </label>
                <label className="wf-field">
                  <span>Open questions (one per line)</span>
                  <textarea
                    aria-label={`Item ${idx + 1} open questions`}
                    placeholder="List unanswered questions when Blocked pending clarification…"
                    value={item.openQuestionsText}
                    onChange={(event) => updateItem(item.localId, { openQuestionsText: event.target.value })}
                  />
                </label>
              </div>
            ))}
          </div>

          <div className="wf-row">
            <Button variant="quiet" onClick={addItem}>
              Add item
            </Button>
          </div>

          <div className="wf-preview" data-testid="jira-approval-preview">
            <h3>Approval preview</h3>
            <p className="wf-meta">
              Site: <strong>{jiraSite || "—"}</strong> · Project: <strong>{selectedProject || "—"}</strong> · Items:{" "}
              <strong>{validItems.length}</strong>
            </p>
            {validItems.length === 0 ? (
              <p className="wf-hint">Enter at least one item summary to preview the Jira batch.</p>
            ) : (
              <ul className="wf-preview-list">
                {validItems.map((item) => {
                  const questions = parseLines(item.openQuestionsText);
                  const blocked = item.readiness === "blocked_pending_clarification";
                  return (
                    <li key={item.localId} className="wf-preview-item">
                      <div className="wf-row">
                        <Badge>{item.issueType}</Badge>
                        <strong>{item.summary.trim()}</strong>
                        {item.parentKey.trim() && <span className="wf-meta">Parent: {item.parentKey.trim()}</span>}
                        {blocked ? <Pill tone="warn">Blocked pending clarification</Pill> : <Pill tone="ok">Implementation-ready</Pill>}
                      </div>
                      {blocked && (
                        <div className="wf-blocked">
                          <strong>Blocked pending clarification</strong>
                          {questions.length > 0 ? (
                            <ol>
                              {questions.map((q, qIdx) => (
                                <li key={`${item.localId}-q-${qIdx}`}>{q}</li>
                              ))}
                            </ol>
                          ) : (
                            <p className="wf-meta">No unanswered questions listed yet.</p>
                          )}
                        </div>
                      )}
                    </li>
                  );
                })}
              </ul>
            )}
            <label className="wf-choice">
              <input
                type="checkbox"
                checked={approved}
                onChange={(event) => setApproved(event.target.checked)}
                disabled={validItems.length === 0 || !selectedProject || hasInvalidIssueTypes || hasReadinessMismatch}
              />
              <span>Approve creating this exact batch in {selectedProject || "the selected Jira project"}</span>
            </label>
            <div className="wf-row">
              <Button
                variant="primary"
                pending={publishAction.pending}
                disabled={locked || !approved || !selectedProject || validItems.length === 0 || hasInvalidIssueTypes || hasReadinessMismatch}
                onClick={publishToJira}
              >
                Create in Jira
              </Button>
            </div>
            <ActionStatus action={publishAction} />
          </div>

          {publishResult && (
            <ul className="wf-list" data-testid="jira-publish-results">
              {publishResult.results.map((entry) => (
                <li key={`${entry.index}-${entry.summary}`}>
                  {entry.status === "created" && entry.key ? (
                    <>
                      <Pill tone="ok">Created</Pill>{" "}
                      {entry.url ? (
                        <a href={entry.url} target="_blank" rel="noreferrer">
                          {entry.key}
                        </a>
                      ) : (
                        <strong>{entry.key}</strong>
                      )}{" "}
                      — {entry.summary}
                    </>
                  ) : entry.status === "uncertain" ? (
                    <>
                      <Pill tone="warn">Uncertain</Pill> {entry.summary}: {entry.error ?? "Timed out"}
                    </>
                  ) : entry.status === "failed" ? (
                    <>
                      <Pill tone="bad">Failed</Pill> {entry.summary}: {entry.error ?? "Unknown error"}
                    </>
                  ) : (
                    <>
                      <Pill tone="neutral">Not attempted</Pill> {entry.summary}
                    </>
                  )}
                </li>
              ))}
            </ul>
          )}
        </article>

        {/* 2. Capture lessons */}
        <article className="wf-card" aria-labelledby="wf-capture-title" data-testid="workflow-capture-card">
          <div className="wf-card-head">
            <h2 id="wf-capture-title">Capture lessons</h2>
            <p>Runs an incremental fleet-wide sweep across Global and active workstreams, saving verified lessons directly to scoped memory.</p>
          </div>
          <div className="wf-row">
            <Button variant="primary" pending={captureAction.pending} disabled={locked} onClick={runCaptureLessons}>
              Run fleet-wide sweep
            </Button>
            <Button variant="quiet" onClick={() => router.navigate({ name: "global", view: "workspace" })}>
              Open in Workspace
            </Button>
          </div>
          <ActionStatus action={captureAction} />
          {captureResult && (
            <div className="wf-preview" data-testid="capture-lessons-result">
              <p className="wf-meta">
                Swept <strong>{captureResult.swept_scopes.length}</strong> scope(s) · Skipped{" "}
                <strong>{captureResult.skipped_scopes.length}</strong> scope(s)
              </p>
              {captureResult.swept_scopes.length > 0 && (
                <ul className="wf-list">
                  {captureResult.swept_scopes.map((scope) => (
                    <li key={scope.scope}>
                      <Pill tone="ok">Swept</Pill> {scope.label} (since {new Date(scope.since_ms).toLocaleString()})
                    </li>
                  ))}
                </ul>
              )}
              {captureResult.skipped_scopes.length > 0 && (
                <ul className="wf-list">
                  {captureResult.skipped_scopes.map((scope) => (
                    <li key={scope.scope}>
                      <Pill tone="neutral">Skipped</Pill> {scope.label} — {scope.reason}
                    </li>
                  ))}
                </ul>
              )}
            </div>
          )}
        </article>

        {/* 3. Audit saved lessons */}
        <article className="wf-card" aria-labelledby="wf-audit-title" data-testid="workflow-audit-card">
          <div className="wf-card-head">
            <h2 id="wf-audit-title">Audit saved lessons</h2>
            <p>Audits saved lessons across Global, workstreams, and projects (including quiet ones) for click-only choices and one batch approval in Review.</p>
          </div>
          <div className="wf-row">
            <Button variant="primary" pending={auditAction.pending} disabled={locked} onClick={startLessonAudit}>
              Start fleet-wide audit
            </Button>
            <Button variant="quiet" onClick={() => router.navigate({ name: "global", view: "review" })}>
              Open in Review
            </Button>
          </div>
          <ActionStatus action={auditAction} />
          {auditBatch && auditCounts && (
            <div className="wf-preview" data-testid="audit-lessons-result">
              <div className="wf-counts">
                <Pill tone="ok">Still valid: {auditCounts.stillValid}</Pill>
                <Pill tone="warn">Outdated / replaced: {auditCounts.outdated}</Pill>
                <Pill tone="neutral">Unverified: {auditCounts.unverified}</Pill>
              </div>
              <p className="wf-meta">Batch {auditBatch.id} is ready in Review with {auditBatch.items.length} lesson(s).</p>
            </div>
          )}
        </article>
      </div>
    </section>
  );
}
