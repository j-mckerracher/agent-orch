/**
 * Workflows surface (`workflows.jira.*`, `workflows.capture_lessons.*`, `workflows.lessons_audit.*`).
 *
 * - Live source delegates directly to `DaemonApi` and never falls back to fixtures.
 * - Fixture source serves realistic placeholder data for `?fixture=1` and never contacts a daemon.
 */
import type { ConnectionManager } from "../../daemon/connection";
import { asDaemonError } from "../../daemon/errors";
import { IdempotencyTracker } from "../../daemon/idempotency";
import type {
  LessonAuditApplyParams,
  LessonAuditApplyResultWire,
  LessonAuditBatchWire,
  WorkflowsCaptureLessonsResultWire,
  WorkflowsJiraCodeContextWire,
  WorkflowsJiraProjectMetadataWire,
  WorkflowsJiraProjectsWire,
  WorkflowsJiraPublishParams,
  WorkflowsJiraPublishResultWire,
} from "../../daemon/types";
import type { SurfaceFixtureScenario } from "./fixtures";
import { liveRead } from "./liveSupport";
import { notOk, observation, okResult } from "./result";
import type { Provenance, SurfaceResult, WorkflowsSource } from "./types";

export const WORKFLOWS_METHODS = [
  "workflows.jira.projects",
  "workflows.jira.project_metadata",
  "workflows.jira.code_context",
  "workflows.jira.publish",
  "workflows.capture_lessons.run",
  "workflows.lessons_audit.start",
  "workflows.lessons_audit.pending",
  "workflows.lessons_audit.apply",
] as const;

async function runIdempotent<T>(
  keys: IdempotencyTracker,
  scope: string,
  fingerprint: string,
  call: (idempotencyKey: string) => Promise<T>,
  shouldSettle: (result: T) => boolean = () => true,
): Promise<T> {
  const key = keys.keyFor(scope, fingerprint);
  try {
    const result = await call(key);
    if (shouldSettle(result)) {
      keys.settleKey(scope, key);
    }
    return result;
  } catch (error) {
    keys.settle(scope, asDaemonError(error));
    throw error;
  }
}

export function createLiveWorkflows(
  connection: ConnectionManager,
  provenance: Provenance,
  keys: IdempotencyTracker = new IdempotencyTracker(),
  now: () => number = Date.now,
): WorkflowsSource {
  return {
    provenance,
    // All CLI-backed Jira/GitHub calls run on a separate connection so slow subprocesses never
    // stall the main IPC connection's fleet updates or unrelated controls.
    jiraProjects: () =>
      liveRead(provenance, now, () => connection.onSeparateConnection((api) => api.workflowsJiraProjects())),
    jiraProjectMetadata: (projectKey, issueType) =>
      liveRead(provenance, now, () =>
        connection.onSeparateConnection((api) => api.workflowsJiraProjectMetadata(projectKey, issueType)),
      ),
    jiraCodeContext: (repo, paths) =>
      liveRead(provenance, now, () =>
        connection.onSeparateConnection((api) => api.workflowsJiraCodeContext(repo, paths)),
      ),
    jiraPublish: (params) =>
      runIdempotent(
        keys,
        "workflows.jira.publish",
        JSON.stringify(params),
        (idempotencyKey) =>
          connection.onSeparateConnection((api) =>
            api.workflowsJiraPublish({
              ...params,
              idempotency_key: idempotencyKey,
            }),
          ),
        // Retain the idempotency key when any item timed out with uncertain outcome so an
        // unchanged retry reuses the same key and `mcao-ref:` marker instead of double-creating.
        (result) => !result.results.some((entry) => entry.status === "uncertain"),
      ),
    captureLessonsRun: () =>
      runIdempotent(keys, "workflows.capture_lessons.run", "fleet", (idempotencyKey) =>
        connection.api().workflowsCaptureLessonsRun(idempotencyKey),
      ),
    lessonsAuditStart: () =>
      runIdempotent(keys, "workflows.lessons_audit.start", "fleet", (idempotencyKey) =>
        connection.api().workflowsLessonsAuditStart(idempotencyKey),
      ),
    lessonsAuditPending: () =>
      liveRead(provenance, now, async () => (await connection.api().workflowsLessonsAuditPending()).batch),
    lessonsAuditApply: (params) =>
      runIdempotent(keys, `workflows.lessons_audit.apply:${params.batch_id}`, JSON.stringify(params), (idempotencyKey) =>
        connection.api().workflowsLessonsAuditApply({
          ...params,
          idempotency_key: idempotencyKey,
        }),
      ),
  };
}

const FIXTURE_SITE = "mccdh.atlassian.net";

const FIXTURE_PROJECTS: WorkflowsJiraProjectsWire = {
  site: FIXTURE_SITE,
  projects: [
    { id: "10001", key: "DPES", name: "Digital Platform Engineering Services", project_type: "software" },
    { id: "10002", key: "MCAO", name: "Motif Cloud Agent Orchestrator", project_type: "software" },
  ],
};

function fixtureMetadata(projectKey: string): WorkflowsJiraProjectMetadataWire {
  return {
    site: FIXTURE_SITE,
    project_key: projectKey,
    issue_types: [
      { id: "10001", name: "Story", subtask: false, hierarchy_level: 0 },
      { id: "10002", name: "Task", subtask: false, hierarchy_level: 0 },
      { id: "10003", name: "Bug", subtask: false, hierarchy_level: 0 },
      { id: "10004", name: "Epic", subtask: false, hierarchy_level: 1 },
    ],
    required_fields: [
      { id: "project", key: "project", name: "Project", required: true },
      { id: "issuetype", key: "issuetype", name: "Issue Type", required: true },
      { id: "summary", key: "summary", name: "Summary", required: true },
    ],
  };
}

function makeFixtureBatch(nowMs: number): LessonAuditBatchWire {
  return {
    id: "fixture:lesson-audit-1",
    state: "pending",
    created_at_ms: nowMs - 120_000,
    applied_at_ms: null,
    items: [
      {
        scope: "global",
        scope_label: "Global",
        key: "ci-pins",
        text: "Recompute scripts/ci/expected.mjs after merging main before pushing desktop test changes.",
        confirmed_at_ms: nowMs - 10 * 86_400_000,
        stale: false,
        finding: "still_valid",
        has_evidence: true,
        evidence: "Verified in scripts/ci/expected.mjs on current main; desktop CI gate checks test name pins.",
        recommended_decision: "verify",
        proposed_text: null,
      },
      {
        scope: "workstream:fixture:ws-1",
        scope_label: "Workstream · Auth hardening",
        key: "vite-port",
        text: "Desktop Vite dev server runs on port 5173.",
        confirmed_at_ms: nowMs - 45 * 86_400_000,
        stale: true,
        finding: "outdated_or_replaced",
        has_evidence: true,
        evidence: "apps/desktop/vite.config.ts now pins port 1420 for Tauri compatibility.",
        recommended_decision: "replace",
        proposed_text: "Desktop Vite dev server runs on port 1420 (apps/desktop/vite.config.ts).",
      },
      {
        scope: "project:fixture:project-alpha",
        scope_label: "Project · project-alpha",
        key: "staging-window",
        text: "Run live cloud checks only inside the Tuesday maintenance window.",
        confirmed_at_ms: nowMs - 60 * 86_400_000,
        stale: true,
        finding: "unverified",
        has_evidence: false,
        evidence: "No recent repository files or run transcripts referenced this schedule.",
        recommended_decision: "keep",
        proposed_text: null,
      },
    ],
  };
}

export function createFixtureWorkflows(scenario: SurfaceFixtureScenario, now: () => number): WorkflowsSource {
  const provenance: Provenance = { kind: "fixture", id: "D17", fixture: "workflows" };
  let pendingBatch: LessonAuditBatchWire | null = scenario === "empty" ? null : makeFixtureBatch(now());

  function read<T>(value: () => T): Promise<SurfaceResult<T>> {
    if (scenario === "loading") return new Promise(() => undefined);
    if (scenario === "unavailable" || scenario === "unsupported" || scenario === "unknown") {
      return Promise.resolve(notOk(provenance, scenario, `Fixture scenario: workflows are ${scenario}.`, observation(now())));
    }
    return Promise.resolve(okResult(provenance, value(), observation(now())));
  }

  return {
    provenance,
    jiraProjects: () => read(() => (scenario === "empty" ? { site: FIXTURE_SITE, projects: [] } : FIXTURE_PROJECTS)),
    jiraProjectMetadata: (projectKey) => read(() => fixtureMetadata(projectKey)),
    jiraCodeContext: (repo, paths) =>
      read<WorkflowsJiraCodeContextWire>(() => {
        const sha = "4a8f12c9d0e3b7a1f2c4e6d8a0b2c4d6e8f0a1b2";
        const filePaths = paths && paths.length > 0 ? paths : ["README.md"];
        return {
          repo,
          default_branch: "main",
          commit_sha: sha,
          files: filePaths.map((path) => ({
            path,
            content: `// Fixture preview of ${repo}/${path} @ ${sha.slice(0, 7)}`,
            url: `https://github.com/${repo}/blob/${sha}/${path}`,
            truncated: false,
          })),
        };
      }),
    jiraPublish: async (params: Omit<WorkflowsJiraPublishParams, "idempotency_key">): Promise<WorkflowsJiraPublishResultWire> => {
      const site = params.site ?? FIXTURE_SITE;
      return {
        site,
        project_key: params.project_key,
        results: params.items.map((item, index) => {
          const key = `${params.project_key}-${900 + index + 1}`;
          return {
            index,
            summary: item.summary,
            status: "created",
            key,
            url: `https://${site}/browse/${key}`,
            error: null,
          };
        }),
      };
    },
    captureLessonsRun: async (): Promise<WorkflowsCaptureLessonsResultWire> => ({
      turn_id: "fixture:capture-turn-1",
      swept_scopes: [
        { scope: "global", label: "Global", since_ms: now() - 3_600_000 },
        { scope: "workstream:fixture:ws-1", label: "Workstream · Auth hardening", since_ms: now() - 7_200_000 },
      ],
      skipped_scopes: [{ scope: "project:fixture:project-beta", label: "Project · project-beta", reason: "No new activity since last checkpoint" }],
    }),
    lessonsAuditStart: async (): Promise<LessonAuditBatchWire> => {
      pendingBatch = makeFixtureBatch(now());
      return pendingBatch;
    },
    lessonsAuditPending: () => read(() => (pendingBatch?.state === "pending" ? pendingBatch : null)),
    lessonsAuditApply: async (params: Omit<LessonAuditApplyParams, "idempotency_key">): Promise<LessonAuditApplyResultWire> => {
      if (pendingBatch && pendingBatch.id === params.batch_id) {
        pendingBatch = { ...pendingBatch, state: "applied", applied_at_ms: now() };
      }
      const statusMap = {
        keep: "kept",
        verify: "verified",
        replace: "replaced",
        archive: "archived",
      } as const;
      return {
        batch_id: params.batch_id,
        results: params.decisions.map((decision) => ({
          scope: decision.scope,
          key: decision.key,
          decision: decision.decision,
          status: statusMap[decision.decision],
          reason: null,
        })),
      };
    },
  };
}
