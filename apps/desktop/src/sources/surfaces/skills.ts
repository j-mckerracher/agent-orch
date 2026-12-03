/**
 * Skills inventory (`skills.list`, `skills.stage`, `skills.install`, `skills.uninstall` and `skills.discard`).
 *
 * Rules:
 * - the live source never imports fixtures. A failed read is `unavailable`, and `unsupported` when the daemon has no
 *   `skills` capability or method.
 * - every install, uninstall and discard is one user action, so it sends a fresh idempotency key.
 * - the fixture source never calls the daemon and never changes anything. Its receipts say so.
 */
import type { ConnectionManager } from "../../daemon/connection";
import type { SkillHistoryWire, SkillRootRefWire, SkillStageWire, SkillsListWire } from "../../daemon/types";
import type { SurfaceFixtureScenario } from "./fixtures";
import { liveRead } from "./liveSupport";
import { notOk, observation, okResult } from "./result";
import type {
  Provenance,
  SkillEntry,
  SkillHistoryRow,
  SkillRootRef,
  SkillRoot,
  SkillRootLoad,
  SkillSource,
  SkillStage,
  SkillsSnapshot,
  SkillsSource,
  SurfaceResult,
} from "./types";

export const SKILLS_METHODS = ["skills.list", "skills.stage", "skills.install", "skills.uninstall", "skills.discard"] as const;

export const FIXTURE_SKILLS_NOTICE = "Fixture data: nothing was installed or removed.";

const mapRef = (ref: SkillRootRefWire): SkillRootRef => ({ rootId: ref.root_id, path: ref.path });

function mapHistory(row: SkillHistoryWire): SkillHistoryRow {
  return {
    event: row.event,
    name: row.name,
    rootId: row.root_id,
    path: row.path,
    sourceKind: row.source_kind,
    source: row.source,
    commit: row.commit,
    replaced: row.replaced,
    atMs: row.at_ms,
  };
}

export function mapSkillsList(wire: SkillsListWire): SkillsSnapshot {
  return {
    roots: wire.roots.map<SkillRoot>((root) => ({
      id: root.id,
      label: root.label,
      path: root.path,
      exists: root.exists,
      installTarget: root.install_target,
      loads: root.loads,
      skillCount: root.skill_count,
      errorCount: root.error_count,
      skipped: root.skipped,
    })),
    skills: wire.skills.map<SkillEntry>((skill) => ({
      name: skill.name,
      description: skill.description,
      rootId: skill.root_id,
      path: skill.path,
      loadedBy: skill.loaded_by,
      shadowedBy: skill.shadowed_by.map((shadow) => ({
        agent: shadow.agent,
        rootId: shadow.root_id,
        path: shadow.path,
        effect: shadow.effect,
      })),
      descriptionTokens: skill.description_tokens,
      errors: skill.errors,
      warnings: skill.warnings,
      installed: skill.installed ? mapHistory(skill.installed) : null,
    })),
    history: wire.history.map(mapHistory),
  };
}

function mapStage(wire: SkillStageWire): SkillStage {
  return {
    stageId: wire.stage_id,
    name: wire.name,
    description: wire.description,
    commit: wire.commit,
    files: wire.files,
    errors: wire.errors,
    warnings: wire.warnings,
    conflicts: wire.conflicts.map(mapRef),
  };
}

export function createLiveSkills(connection: ConnectionManager, provenance: Provenance, now: () => number): SkillsSource {
  return {
    provenance,
    list: () => liveRead(provenance, now, async () => mapSkillsList(await connection.api().skillsList())),
    async stage(source, targets) {
      // A git fetch can take minutes; it runs on its own connection so the main one keeps its events.
      const wire = await connection.onSeparateConnection((api) => api.skillsStage(source, targets));
      return { simulated: false, provenance, notice: null, stage: mapStage(wire) };
    },
    async install(stageId, overwrite) {
      const wire = await connection.api().skillsInstall(stageId, overwrite, crypto.randomUUID());
      return { simulated: false, provenance, notice: null, installed: wire.installed.map(mapRef) };
    },
    async uninstall(rootId, name) {
      const wire = await connection.api().skillsUninstall(rootId, name, crypto.randomUUID());
      return { simulated: false, provenance, notice: null, removed: mapRef(wire.removed) };
    },
    discard: async (stageId) => {
      await connection.api().skillsDiscard(stageId);
    },
  };
}

const DAY_MS = 86_400_000;
const FIXTURE_HOME = "/fixture/home";
const FIXTURE_REPO = "/fixture/repo";
const FIXTURE_SKILL_MD = "---\nname: release-checklist\ndescription: Walks through the release checklist before a tag.\n---\n\nRun the checklist in order.\n";
const FIXTURE_SCRIPT = "#!/bin/sh\necho checking the release\n";

const HARNESSES = ["claude-code", "codex", "github-copilot", "omp"];
const LEVELS = ["auto", "full"];

/** A root's observed cells: each harness at Auto and Full, loaded where `loadsAt` names the level. */
function observedCells(loadsAt: Record<string, string[]>): SkillRootLoad[] {
  return HARNESSES.flatMap((agent) =>
    LEVELS.map((level) => ({ agent, level, loaded: (loadsAt[agent] ?? []).includes(level) })),
  );
}

function fixtureRoots(counted: boolean): SkillRoot[] {
  const count = (n: number) => (counted ? n : 0);
  return [
    {
      id: "fixture:root-agents",
      label: "Personal agents",
      path: `${FIXTURE_HOME}/.agents/skills`,
      exists: true,
      installTarget: true,
      loads: observedCells({ codex: LEVELS, "github-copilot": LEVELS, omp: LEVELS }),
      skillCount: count(3),
      errorCount: count(1),
      skipped: counted ? [{ path: `${FIXTURE_HOME}/.agents/skills/.archived`, reason: "hidden" }] : [],
    },
    {
      id: "fixture:root-claude",
      label: "Personal Claude",
      path: `${FIXTURE_HOME}/.claude/skills`,
      exists: true,
      installTarget: true,
      loads: observedCells({ "claude-code": ["full"] }),
      skillCount: count(1),
      errorCount: 0,
      skipped: [],
    },
    {
      id: "fixture:root-project",
      label: "Project Claude",
      path: `${FIXTURE_REPO}/.claude/skills`,
      exists: true,
      installTarget: false,
      loads: observedCells({ "claude-code": ["full"], "github-copilot": LEVELS, omp: LEVELS }),
      skillCount: count(1),
      errorCount: 0,
      skipped: [],
    },
  ];
}

function fixtureSnapshot(scenario: SurfaceFixtureScenario, nowMs: number): SkillsSnapshot {
  if (scenario === "empty") return { roots: fixtureRoots(false), skills: [], history: [] };
  const install: SkillHistoryRow = {
    event: "install",
    name: "release-checklist",
    rootId: "fixture:root-claude",
    path: `${FIXTURE_HOME}/.claude/skills/release-checklist`,
    sourceKind: "folder",
    source: "/fixture/src/release-checklist",
    commit: null,
    replaced: false,
    atMs: nowMs - DAY_MS,
  };
  const skills: SkillEntry[] = [
    {
      name: "research-notes",
      description: "Turns research papers into short reading notes.",
      rootId: "fixture:root-agents",
      path: `${FIXTURE_HOME}/.agents/skills/research-notes`,
      loadedBy: [
        { agent: "codex", levels: ["auto", "full"] },
        { agent: "omp", levels: ["auto", "full"] },
      ],
      shadowedBy: [
        {
          agent: "github-copilot",
          rootId: "fixture:root-project",
          path: `${FIXTURE_REPO}/.claude/skills/research-notes`,
          effect: "hidden",
        },
      ],
      descriptionTokens: 12,
      errors: [],
      warnings: [],
      installed: null,
    },
    {
      name: "release-checklist",
      description: "Walks through the release checklist before a tag.",
      rootId: "fixture:root-claude",
      path: install.path,
      loadedBy: [{ agent: "claude-code", levels: ["full"] }],
      shadowedBy: [],
      descriptionTokens: 11,
      errors: [],
      warnings: [],
      installed: install,
    },
    {
      name: "broken-notes",
      description: null,
      rootId: "fixture:root-agents",
      path: `${FIXTURE_HOME}/.agents/skills/broken-notes`,
      loadedBy: [],
      shadowedBy: [],
      descriptionTokens: 4,
      errors: [{ code: "missing_name", message: "SKILL.md has no name field." }],
      warnings: [],
      installed: null,
    },
    {
      name: "repo-helper",
      description: "Explains the build for this repository.",
      rootId: "fixture:root-project",
      path: `${FIXTURE_REPO}/.claude/skills/repo-helper`,
      loadedBy: [
        { agent: "claude-code", levels: ["full"] },
        { agent: "github-copilot", levels: ["auto", "full"] },
        { agent: "omp", levels: ["auto", "full"] },
      ],
      shadowedBy: [],
      descriptionTokens: 10,
      errors: [],
      warnings: [],
      installed: null,
    },
  ];
  return { roots: fixtureRoots(true), skills, history: [install] };
}

function fixtureStage(source: SkillSource): SkillStage {
  return {
    stageId: "fixture:stage-1",
    name: "release-checklist",
    description: "Walks through the release checklist before a tag.",
    commit: source.kind === "git" ? "fixture:commit" : null,
    files: [
      { path: "SKILL.md", bytes: FIXTURE_SKILL_MD.length, executable: false, text: FIXTURE_SKILL_MD },
      { path: "scripts/check.sh", bytes: FIXTURE_SCRIPT.length, executable: true, text: FIXTURE_SCRIPT },
      { path: "assets/diagram.png", bytes: 2048, executable: false, text: null },
    ],
    errors: [],
    warnings: [],
    conflicts: [],
  };
}

export function createFixtureSkills(scenario: SurfaceFixtureScenario, now: () => number): SkillsSource {
  const provenance: Provenance = { kind: "fixture", id: "D17", fixture: "skills" };
  return {
    provenance,
    list() {
      if (scenario === "loading") return new Promise<SurfaceResult<SkillsSnapshot>>(() => undefined);
      if (scenario === "unavailable" || scenario === "unsupported" || scenario === "unknown") {
        return Promise.resolve(notOk(provenance, scenario, `Fixture scenario: skills are ${scenario}.`, observation(now())));
      }
      return Promise.resolve(okResult(provenance, fixtureSnapshot(scenario, now()), observation(now())));
    },
    stage: (source) => Promise.resolve({ simulated: true, provenance, notice: FIXTURE_SKILLS_NOTICE, stage: fixtureStage(source) }),
    install: () =>
      Promise.resolve({
        simulated: true,
        provenance,
        notice: FIXTURE_SKILLS_NOTICE,
        installed: [{ rootId: "fixture:root-agents", path: `${FIXTURE_HOME}/.agents/skills/release-checklist` }],
      }),
    uninstall: (rootId, name) =>
      Promise.resolve({
        simulated: true,
        provenance,
        notice: FIXTURE_SKILLS_NOTICE,
        removed: { rootId, path: `${FIXTURE_HOME}/.agents/skills/${name}` },
      }),
    discard: () => Promise.resolve(),
  };
}
