/**
 * Skill inventory the fake daemon starts with: the roots, skills and history `skills.list` reports, and the staged copy
 * `skills.stage` returns unless a test overrides its fields.
 */
import type { SkillHistoryWire, SkillRootLoadWire, SkillRootWire, SkillStageWire, SkillWire } from "../daemon/types";

const INSTALL_AT_MS = 1_700_000_000_000;
const PDF_SKILL_MD = "---\nname: pdf-tools\ndescription: Reads and writes PDF files.\n---\n\nUse pdftotext to read a PDF.\n";
const PDF_SCRIPT = '#!/bin/sh\npdftotext "$1" -\n';

const HARNESSES = ["claude-code", "codex", "github-copilot", "omp"];
const LEVELS = ["auto", "full"];

/** A root's observed cells: each harness at Auto and Full, loaded where `loadsAt` names the level. */
function observedCells(loadsAt: Record<string, string[]>): SkillRootLoadWire[] {
  return HARNESSES.flatMap((agent) =>
    LEVELS.map((level) => ({ agent, level, loaded: (loadsAt[agent] ?? []).includes(level) })),
  );
}

export function fakeSkillRoots(): SkillRootWire[] {
  return [
    {
      id: "root-agents",
      label: "Personal agents",
      path: "/home/test/.agents/skills",
      scope: "user",
      project_id: null,
      exists: true,
      install_target: true,
      loads: observedCells({ codex: LEVELS, "github-copilot": LEVELS, omp: LEVELS }),
      skill_count: 2,
      error_count: 1,
      skipped: [{ path: "/home/test/.agents/skills/.archived", reason: "hidden" }],
    },
    {
      id: "root-claude",
      label: "Personal Claude",
      path: "/home/test/.claude/skills",
      scope: "user",
      project_id: null,
      exists: true,
      install_target: true,
      loads: observedCells({ "claude-code": ["full"] }),
      skill_count: 2,
      error_count: 0,
      skipped: [],
    },
    {
      id: "root-project",
      label: "Project Claude",
      path: "/repo/.claude/skills",
      scope: "project",
      project_id: "/repo",
      exists: true,
      install_target: false,
      loads: observedCells({ "claude-code": ["full"], "github-copilot": LEVELS, omp: LEVELS }),
      skill_count: 2,
      error_count: 0,
      skipped: [],
    },
  ];
}

function pdfInstall(): SkillHistoryWire {
  return {
    event: "install",
    name: "pdf-tools",
    root_id: "root-claude",
    path: "/home/test/.claude/skills/pdf-tools",
    source_kind: "folder",
    source: "/src/pdf-tools",
    commit: null,
    digest: "digest-pdf",
    replaced: false,
    at_ms: INSTALL_AT_MS,
  };
}

function summarizeInstall(): SkillHistoryWire {
  return {
    event: "install",
    name: "summarize-papers",
    root_id: "root-agents",
    path: "/home/test/.agents/skills/summarize-papers",
    source_kind: "git",
    source: "https://github.com/example/skills",
    commit: "0123456789abcdef0123456789abcdef01234567",
    digest: "digest-summarize",
    replaced: false,
    at_ms: INSTALL_AT_MS,
  };
}

export function fakeSkillHistory(): SkillHistoryWire[] {
  return [pdfInstall()];
}

export function fakeSkills(): SkillWire[] {
  return [
    {
      name: "summarize-papers",
      description: "Summarizes research papers into short notes.",
      root_id: "root-agents",
      path: "/home/test/.agents/skills/summarize-papers",
      loaded_by: [
        { agent: "codex", levels: ["auto", "full"] },
        { agent: "github-copilot", levels: ["auto", "full"] },
        { agent: "omp", levels: ["auto", "full"] },
      ],
      shadowed_by: [],
      description_tokens: 12,
      errors: [],
      warnings: [],
      installed: summarizeInstall(),
    },
    {
      name: "broken-notes",
      description: null,
      root_id: "root-agents",
      path: "/home/test/.agents/skills/broken-notes",
      loaded_by: [],
      shadowed_by: [],
      description_tokens: 4,
      errors: [{ code: "missing_name", message: "SKILL.md has no name field." }],
      warnings: [],
      installed: null,
    },
    {
      name: "pdf-tools",
      description: "Reads and writes PDF files.",
      root_id: "root-claude",
      path: "/home/test/.claude/skills/pdf-tools",
      loaded_by: [{ agent: "claude-code", levels: ["full"] }],
      shadowed_by: [],
      description_tokens: 10,
      errors: [],
      warnings: [],
      installed: pdfInstall(),
    },
    {
      name: "research-notes",
      description: "Keeps notes on research threads.",
      root_id: "root-claude",
      path: "/home/test/.claude/skills/research-notes",
      loaded_by: [{ agent: "claude-code", levels: ["full"] }],
      shadowed_by: [],
      description_tokens: 9,
      errors: [],
      warnings: [],
      installed: null,
    },
    {
      name: "research-notes",
      description: "Keeps notes on research threads.",
      root_id: "root-project",
      path: "/repo/.claude/skills/research-notes",
      loaded_by: [
        { agent: "github-copilot", levels: ["auto", "full"] },
        { agent: "omp", levels: ["auto", "full"] },
      ],
      shadowed_by: [
        { agent: "claude-code", root_id: "root-claude", path: "/home/test/.claude/skills/research-notes", effect: "hidden" },
      ],
      description_tokens: 9,
      errors: [],
      warnings: [],
      installed: null,
    },
    {
      name: "repo-helper",
      description: "Explains the build for this repository.",
      root_id: "root-project",
      path: "/repo/.claude/skills/repo-helper",
      loaded_by: [
        { agent: "claude-code", levels: ["full"] },
        { agent: "github-copilot", levels: ["auto", "full"] },
        { agent: "omp", levels: ["auto", "full"] },
      ],
      shadowed_by: [],
      description_tokens: 10,
      errors: [],
      warnings: [],
      installed: null,
    },
  ];
}

/** The staged copy of a valid `pdf-tools` skill with a script, a text file and a binary asset. */
export function fakeSkillStage(stageId: string, overrides: Partial<SkillStageWire> = {}): SkillStageWire {
  return {
    stage_id: stageId,
    name: "pdf-tools",
    description: "Reads and writes PDF files.",
    commit: null,
    digest: "digest-pdf",
    files: [
      { path: "SKILL.md", bytes: PDF_SKILL_MD.length, executable: false, text: PDF_SKILL_MD },
      { path: "scripts/extract.sh", bytes: PDF_SCRIPT.length, executable: true, text: PDF_SCRIPT },
      { path: "assets/icon.bin", bytes: 4096, executable: false, text: null },
    ],
    errors: [],
    warnings: [],
    conflicts: [],
    expires_at_ms: 4_102_444_800_000,
    ...overrides,
  };
}
