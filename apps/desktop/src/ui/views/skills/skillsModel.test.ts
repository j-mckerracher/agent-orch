import { describe, expect, it } from "vitest";
import type {
  SkillDiagnostic,
  SkillEntry,
  SkillHistoryRow,
  SkillRoot,
  SkillRootLoad,
  SkillStage,
  SkillsSnapshot,
  StagedSkillFile,
} from "../../../sources/surfaces/types";
import {
  blockingErrors,
  buildSource,
  countText,
  fileOrder,
  folderName,
  groupByRoot,
  historyText,
  installBlockReason,
  isDefaultInstallTarget,
  levelLabel,
  loadLines,
  loadsText,
  matchesSearch,
  shadowText,
  sourceLabel,
  targetReach,
} from "./skillsModel";

const root = (overrides: Partial<SkillRoot>): SkillRoot => ({
  id: "root",
  label: "Root",
  path: "/home/test/.agents/skills",
  exists: true,
  installTarget: false,
  loads: [],
  skillCount: 0,
  errorCount: 0,
  skipped: [],
  ...overrides,
});

const skill = (overrides: Partial<SkillEntry>): SkillEntry => ({
  name: "skill",
  description: "A skill.",
  rootId: "root",
  path: "/home/test/.agents/skills/skill",
  loadedBy: [],
  shadowedBy: [],
  descriptionTokens: 3,
  errors: [],
  warnings: [],
  installed: null,
  ...overrides,
});

const error = (code: string): SkillDiagnostic => ({ code, message: `${code} happened.` });

const stage = (overrides: Partial<SkillStage>): SkillStage => ({
  stageId: "stage-1",
  name: "pdf-tools",
  description: "Reads PDFs.",
  commit: null,
  files: [],
  errors: [],
  warnings: [],
  conflicts: [],
  ...overrides,
});

const file = (path: string): StagedSkillFile => ({ path, bytes: 1, executable: false, text: "" });

const cell = (agent: string, level: string, loaded: boolean): SkillRootLoad => ({ agent, level, loaded });
/** Every Auto and Full cell of a root, for all four harnesses, set to `loaded`. */
const cellsAll = (loaded: boolean): SkillRootLoad[] =>
  ["claude-code", "codex", "github-copilot", "omp"].flatMap((agent) =>
    ["auto", "full"].map((level) => cell(agent, level, loaded)),
  );

describe("buildSource", () => {
  it("builds a folder source from a trimmed path", () => {
    expect(buildSource({ kind: "folder", folder: "  /work/skill  ", url: "", ref: "", subpath: "" })).toStrictEqual({
      kind: "folder",
      path: "/work/skill",
    });
  });

  it("builds no source while the path or URL is blank", () => {
    expect(buildSource({ kind: "folder", folder: "   ", url: "", ref: "", subpath: "" })).toBeNull();
    expect(buildSource({ kind: "git", folder: "", url: " ", ref: "", subpath: "" })).toBeNull();
  });

  it("leaves a blank ref and subfolder out of a git source", () => {
    expect(
      buildSource({ kind: "git", folder: "", url: " https://example.test/skills.git ", ref: " ", subpath: "" }),
    ).toStrictEqual({ kind: "git", url: "https://example.test/skills.git" });
  });

  it("keeps the ref and subfolder of a git source", () => {
    expect(
      buildSource({ kind: "git", folder: "", url: "https://example.test/skills.git", ref: "v1", subpath: "pdf" }),
    ).toStrictEqual({ kind: "git", url: "https://example.test/skills.git", ref: "v1", subpath: "pdf" });
  });
});

describe("installBlockReason", () => {
  it("blocks an install on any error except unexpected_fields", () => {
    expect(installBlockReason(stage({ errors: [error("missing_name")] }), false)).toBe(
      "Fix the errors above before installing.",
    );
  });

  it("lets an unexpected_fields error through", () => {
    expect(installBlockReason(stage({ errors: [error("unexpected_fields")] }), false)).toBeNull();
    expect(blockingErrors([error("unexpected_fields"), error("missing_name")])).toEqual([error("missing_name")]);
  });

  it("asks for the replacement while a same-named skill exists", () => {
    const conflicts = [{ rootId: "root", path: "/home/test/.agents/skills/pdf-tools" }];
    expect(installBlockReason(stage({ conflicts }), false)).toBe("Confirm the replacement before installing.");
    expect(installBlockReason(stage({ conflicts }), true)).toBeNull();
  });
});

describe("search and grouping", () => {
  it("matches a name or a description without regard to case, and any skill for a blank query", () => {
    const item = skill({ name: "pdf-tools", description: "Reads PDF files." });
    expect(matchesSearch(item, "PDF")).toBe(true);
    expect(matchesSearch(item, "reads pdf")).toBe(true);
    expect(matchesSearch(item, "zebra")).toBe(false);
    expect(matchesSearch(skill({ description: null }), "  ")).toBe(true);
  });

  it("drops roots with no match only while a query is set", () => {
    const snapshot: SkillsSnapshot = {
      roots: [root({ id: "a", label: "A" }), root({ id: "b", label: "B" })],
      skills: [skill({ name: "alpha", rootId: "a" }), skill({ name: "beta", rootId: "b" })],
      history: [],
    };
    expect(groupByRoot(snapshot, "").map((group) => group.root.label)).toEqual(["A", "B"]);
    expect(groupByRoot(snapshot, "alpha").map((group) => group.root.label)).toEqual(["A"]);
  });
});

describe("labels", () => {
  it("names the levels a harness loads at", () => {
    expect(loadsText({ agent: "codex", levels: ["auto", "full"] })).toBe("Codex: Auto, Full");
  });

  it("keeps a level it does not know as the daemon wrote it", () => {
    expect(levelLabel("preview")).toBe("preview");
    expect(levelLabel("restricted")).toBe("Restricted");
  });

  it("names the copy that wins, and what happens to the shadowed one", () => {
    expect(shadowText({ agent: "claude-code", rootId: "p", path: "/repo/.claude/skills/x", effect: "hidden" })).toBe(
      "Claude Code: hidden, because the copy at /repo/.claude/skills/x wins.",
    );
    expect(shadowText({ agent: "omp", rootId: "p", path: "/repo/.omp/skills/x", effect: "renamed" })).toBe(
      "OMP: renamed, because the copy at /repo/.omp/skills/x keeps the name.",
    );
  });

  it("counts skills with the root's error count and in the singular for one", () => {
    expect(countText(root({ skillCount: 2, errorCount: 1 }))).toBe("2 skills, 1 with errors");
    expect(countText(root({ skillCount: 1 }))).toBe("1 skill");
  });

  it("makes the agents folder the default install target, and only when it is one", () => {
    expect(isDefaultInstallTarget(root({ path: "/home/test/.agents/skills", installTarget: true }))).toBe(true);
    expect(isDefaultInstallTarget(root({ path: "/home/test/.claude/skills", installTarget: true }))).toBe(false);
    expect(isDefaultInstallTarget(root({ path: "/home/test/.agents/skills", installTarget: false }))).toBe(false);
  });

  it("states what Claude reads from its folder", () => {
    expect(targetReach(root({ path: "/home/test/.claude/skills", installTarget: true }))).toBe(
      "Claude Code reads this folder only at Full.",
    );
  });

  it("names the replacement and the uninstall in the history", () => {
    const install: SkillHistoryRow = {
      event: "install",
      name: "pdf-tools",
      rootId: "root",
      path: "/home/test/.agents/skills/pdf-tools",
      sourceKind: "git",
      source: "https://example.test/skills.git",
      commit: "9f8e7d6c5b4a39281706f5e4d3c2",
      replaced: true,
      atMs: 0,
    };
    expect(historyText(install)).toBe(
      "Installed pdf-tools from https://example.test/skills.git at 9f8e7d6c5b4a, replacing the copy that was there.",
    );
    expect(historyText({ ...install, event: "uninstall", path: "/home/test/.agents/skills/pdf-tools" })).toBe(
      "Uninstalled pdf-tools from /home/test/.agents/skills/pdf-tools.",
    );
  });

  it("lists SKILL.md first and keeps the other files in the daemon's order", () => {
    expect(fileOrder([file("scripts/run.sh"), file("SKILL.md"), file("assets/a.png")]).map((item) => item.path)).toEqual([
      "SKILL.md",
      "scripts/run.sh",
      "assets/a.png",
    ]);
  });
});

describe("where a skill loads", () => {
  it("says a harness the root did not observe is not observed, and never that it does not load the skill", () => {
    const pluginRoot = root({
      id: "plugin",
      loads: [cell("claude-code", "auto", true), cell("claude-code", "full", true)],
    });
    expect(loadLines(skill({ loadedBy: [{ agent: "claude-code", levels: ["auto", "full"] }] }), pluginRoot)).toEqual([
      "Claude Code: Auto, Full",
      "Codex: not observed at Auto, Full.",
      "GitHub Copilot: not observed at Auto, Full.",
      "OMP: not observed at Auto, Full.",
    ]);
  });

  it("says no harness loads it only when every Auto and Full cell of the root was observed false", () => {
    expect(loadLines(skill({}), root({ loads: cellsAll(false) }))).toEqual(["No harness loads it at Auto or Full."]);
    const ompMissing = cellsAll(false).filter((item) => item.agent !== "omp");
    expect(loadLines(skill({}), root({ loads: ompMissing }))).toEqual(["OMP: not observed at Auto, Full."]);
  });

  it("claims nothing about loading when the root observed a harness loading it and the copy is hidden", () => {
    const loads = cellsAll(false).map((item) =>
      item.agent === "claude-code" && item.level === "full" ? { ...item, loaded: true } : item,
    );
    expect(loadLines(skill({ loadedBy: [] }), root({ loads }))).toEqual([]);
  });
});

describe("folders and sources", () => {
  it("names a skill's folder by the last segment of its install path, POSIX or Windows", () => {
    expect(folderName("/home/test/.claude/skills/pdf-tools")).toBe("pdf-tools");
    expect(folderName("C:\\Users\\test\\.agents\\skills\\pdf-tools")).toBe("pdf-tools");
  });

  it("names the ref and the subfolder that were staged, and leaves out the ones not given", () => {
    expect(sourceLabel({ kind: "git", url: "https://example.test/skills.git", ref: "v1", subpath: "skills/pdf" })).toBe(
      "https://example.test/skills.git at v1, subfolder skills/pdf",
    );
    expect(sourceLabel({ kind: "git", url: "https://example.test/skills.git", subpath: "skills/pdf" })).toBe(
      "https://example.test/skills.git, subfolder skills/pdf",
    );
    expect(sourceLabel({ kind: "git", url: "https://example.test/skills.git" })).toBe(
      "https://example.test/skills.git",
    );
    expect(sourceLabel({ kind: "folder", path: "/work/pdf-tools" })).toBe("/work/pdf-tools");
  });
});
