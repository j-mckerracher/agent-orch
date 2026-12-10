import { describe, expect, it } from "vitest";
import { DaemonError } from "../../../daemon/errors";
import { countStates } from "../../../sources/surfaces/result";
import { setIds } from "../../SelectionBar";
import { BULK_OPS, chosenRows, eligibleFor, runBulk, shownRows, workstreamCount } from "./bulk";
import type { WsGroup } from "./model";

const OBSERVED = { observedAt: "2026-01-01T00:00:00.000Z", ageMs: 0 };

const group = (id: string, over: Partial<WsGroup> = {}): WsGroup => ({
  id,
  title: id,
  summary: "",
  state: "active",
  revision: 1,
  projectIds: [],
  repositories: [],
  tasks: [],
  counts: { status: "ok", value: countStates([]), ...OBSERVED },
  objectives: { status: "ok", value: [], ...OBSERVED },
  unreadReason: null,
  parentId: null,
  activeChildren: 0,
  capHits: { status: "ok", value: { depth: 0, breadth: 0, lastHitAtMs: null }, ...OBSERVED },
  coordination: null,
  ...over,
});

const suspend = BULK_OPS.active[0];

describe("bulk op table", () => {
  it("moves rows out of the tab that offers the change, and offers nothing on Archived", () => {
    for (const [tab, ops] of Object.entries(BULK_OPS)) {
      for (const op of ops) expect(op.target).not.toBe(tab);
    }
    expect(BULK_OPS.archived).toEqual([]);
  });

  it("asks for confirmation before archiving, and only then", () => {
    const confirmed = Object.values(BULK_OPS)
      .flat()
      .filter((op) => op.confirm)
      .map((op) => op.target);
    expect(confirmed).toEqual(["archived", "archived"]);
  });
});

describe("runBulk", () => {
  it("sends each row once with its latest revision, and reports what settled, was skipped or was refused", async () => {
    const model = [
      group("a", { revision: 4 }),
      group("b", { revision: 2, state: "suspended" }),
      group("c", { revision: 1 }),
      group("e", { state: "archived" }),
    ];
    const sent: Array<{ id: string; revision: number; state: string }> = [];
    const update = async ({ id, revision }: { id: string; revision: number }, change: { state: string }) => {
      sent.push({ id, revision, state: change.state });
      if (id === "c") throw new DaemonError("invalid-params", "refused");
    };

    const run = await runBulk(suspend, ["a", "b", "c", "e", "gone"], () => model, update);

    expect(sent).toEqual([
      { id: "a", revision: 4, state: "suspended" },
      { id: "c", revision: 1, state: "suspended" },
    ]);
    expect(run.settled).toEqual(["a", "b"]);
    expect(run.skipped).toEqual(["e", "gone"]);
    expect(run.failed.map((row) => [row.id, row.title])).toEqual([["c", "c"]]);
  });

  it("a retry after a partial failure sends only the row that was refused", async () => {
    let model = [group("a", { revision: 1 }), group("c", { revision: 1 })];
    let refuse = true;
    const sent: string[] = [];
    const update = async ({ id, revision }: { id: string; revision: number }) => {
      sent.push(id);
      if (id === "c" && refuse) throw new DaemonError("invalid-params", "refused");
      model = model.map((item) => (item.id === id ? { ...item, state: "suspended", revision: revision + 1 } : item));
    };

    await runBulk(suspend, ["a", "c"], () => model, update);
    refuse = false;
    const retry = await runBulk(suspend, ["a", "c"], () => model, update);

    expect(sent).toEqual(["a", "c", "c"]);
    expect(retry.settled).toEqual(["a", "c"]);
    expect(retry.failed).toEqual([]);
  });

  it("archives a sub-workstream before its parent, whatever order the rows were chosen in", async () => {
    const model = [group("parent"), group("child", { parentId: "parent" }), group("grandchild", { parentId: "child" })];
    const sent: string[] = [];
    const update = async ({ id }: { id: string }) => {
      sent.push(id);
    };

    await runBulk(BULK_OPS.active[1], ["parent", "child", "grandchild"], () => model, update);

    expect(sent).toEqual(["grandchild", "child", "parent"]);
  });
});

describe("selection helpers", () => {
  it("shows only rows that take part in bulk changes, and counts only the chosen ones the tab shows", () => {
    const model = [group("a"), group("b", { unreadReason: "could not be read" }), group("c", { state: "suspended" })];
    const shown = shownRows(model, "active", "");
    expect(shown.map((row) => row.id)).toEqual(["a"]);
    expect(chosenRows(shown, new Set(["a", "b", "c"])).map((row) => row.id)).toEqual(["a"]);
    expect(chosenRows(shown, null)).toEqual([]);
  });

  it("leaves out a chosen row already in the op's target state", () => {
    const chosen = [group("a"), group("b", { state: "suspended" })];
    expect(eligibleFor(suspend, chosen).map((row) => row.id)).toEqual(["a"]);
  });

  it("adds and removes ids, and keeps select mode off as null", () => {
    expect([...(setIds(new Set(["a"]), ["b"], true) ?? [])]).toEqual(["a", "b"]);
    expect([...(setIds(new Set(["a", "b"]), ["a"], false) ?? [])]).toEqual(["b"]);
    expect(setIds(null, ["a"], true)).toBeNull();
  });

  it("pluralizes the count", () => {
    expect(workstreamCount(1)).toBe("1 workstream");
    expect(workstreamCount(3)).toBe("3 workstreams");
  });
});
