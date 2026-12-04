import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { countStates, okResult, observation } from "../../../sources/surfaces/result";
import type { Workstream } from "../../../sources/surfaces/types";
import { ConversationTargetPicker } from "./ConversationTargetPicker";
import { buildOptions } from "./WorkspaceView";

const OBSERVED = { observedAt: "2026-01-01T00:00:00.000Z", ageMs: 0 };

const stream = (id: string, title: string, over: Partial<Workstream> = {}): Workstream => ({
  id,
  title,
  summary: "",
  state: "active",
  revision: 1,
  projectIds: [],
  repositories: [],
  tasks: [],
  counts: { status: "ok", value: countStates([]), ...OBSERVED },
  objectives: { status: "ok", value: [], ...OBSERVED },
  parentId: null,
  activeChildren: 0,
  capHits: { status: "unsupported", reason: "Not under test." },
  coordination: null,
  ...over,
});

const optionsFor = (list: Workstream[]) =>
  buildOptions(
    okResult({ kind: "daemon", id: "D9", methods: [] }, list, observation(Date.parse("2026-01-01T00:00:00.000Z"))),
    true,
    [],
    new Set(),
  );

describe("workstream targets", () => {
  it("lists each active sub-workstream directly under its parent, indented and labelled as a sub-workstream", () => {
    const options = optionsFor([
      stream("ws-p", "Platform"),
      stream("ws-t", "Solo"),
      stream("ws-c1", "Export fixes", { parentId: "ws-p" }),
      stream("ws-c2", "Docs sweep", { parentId: "ws-p" }),
    ]);
    expect(options.map((option) => [option.label, option.depth ?? 0])).toEqual([
      ["Global orchestrator", 0],
      ["Platform orchestrator", 0],
      ["Export fixes (sub-workstream)", 1],
      ["Docs sweep (sub-workstream)", 1],
      ["Solo orchestrator", 0],
    ]);
    const child = options.find((option) => option.key === "workstream:ws-c1");
    expect(child).toMatchObject({ parentKey: "workstream:ws-p", parentTitle: "Platform", target: { kind: "workstream", workstreamId: "ws-c1" } });
    expect(options.find((option) => option.key === "workstream:ws-p")).not.toHaveProperty("parentKey");
    expect(options.find((option) => option.key === "workstream:ws-p")).not.toHaveProperty("parentTitle");
  });

  it("lists a sub-workstream whose parent is suspended on its own, still named a sub-workstream with its parent's title", () => {
    const options = optionsFor([
      stream("ws-p", "Platform", { state: "suspended" }),
      stream("ws-c1", "Export fixes", { parentId: "ws-p" }),
    ]);
    expect(options.map((option) => option.label)).toEqual(["Global orchestrator", "Export fixes (sub-workstream)"]);
    expect(options[1]).toMatchObject({ parentTitle: "Platform" });
    expect(options[1]).not.toHaveProperty("depth");
    expect(options[1]).not.toHaveProperty("parentKey");
  });

  it("indents a nested option in the picker and keeps its parent first", async () => {
    const options = optionsFor([stream("ws-p", "Platform"), stream("ws-c1", "Export fixes", { parentId: "ws-p" })]);
    render(<ConversationTargetPicker options={options} selectedKey="global" onSelect={() => undefined} />);
    await userEvent.setup().click(screen.getByRole("button", { name: /Choose conversation target/ }));
    const radios = screen.getAllByRole("radio");
    expect(radios.map((radio) => radio.closest("label")?.textContent)).toEqual([
      "Global orchestrator",
      "Platform orchestrator",
      "Export fixes (sub-workstream)",
    ]);
    expect(radios.map((radio) => radio.closest("label")?.getAttribute("data-depth"))).toEqual(["0", "0", "1"]);
  });
});
