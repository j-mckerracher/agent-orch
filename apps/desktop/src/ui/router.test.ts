import { describe, expect, it } from "vitest";
import { DEFAULT_ROUTE, GLOBAL_VIEWS, RouterStore, formatRoute, parseRoute, syncRouterToHash, type Route } from "./router";

const legacy: Route[] = [
  { name: "projects" },
  { name: "project", projectId: "/a b/repo" },
  { name: "tasks", projectId: "/repo", filter: "open" },
  { name: "tasks", projectId: "/repo", filter: "review" },
  { name: "tasks", projectId: "/repo", filter: "done" },
  { name: "task", projectId: "/repo", taskId: "task-1" },
  { name: "fixture-task", projectId: "/repo", id: "fixture:task-queued" },
  { name: "defaults", projectId: "/repo" },
  { name: "knowledge", projectId: "/repo" },
];

describe("global routes", () => {
  it("formats the seven global views as #/<view>", () => {
    expect(GLOBAL_VIEWS.map((view) => formatRoute({ name: "global", view }))).toEqual([
      "#/workspace",
      "#/workstreams",
      "#/agents",
      "#/skills",
      "#/review",
      "#/mcp",
      "#/settings",
    ]);
  });

  it.each(GLOBAL_VIEWS)("round-trips %s", (view) => {
    const route: Route = { name: "global", view };
    expect(parseRoute(formatRoute(route))).toEqual(route);
  });

  it("lands on the workspace for an empty, bare or unknown hash", () => {
    for (const hash of ["", "#", "#/", "#/nonsense", "#/workspace/extra"]) {
      expect(parseRoute(hash), hash).toEqual(DEFAULT_ROUTE);
    }
    expect(DEFAULT_ROUTE).toEqual({ name: "global", view: "workspace" });
  });

  it("opens one candidate or one project on the review view", () => {
    const task: Route = { name: "global", view: "review", taskId: "t 1" };
    expect(formatRoute(task)).toBe("#/review?task=t%201");
    expect(parseRoute(formatRoute(task))).toEqual(task);
    const project: Route = { name: "global", view: "review", projectId: "/repo" };
    expect(formatRoute(project)).toBe("#/review?project=%2Frepo");
    expect(parseRoute(formatRoute(project))).toEqual(project);
    expect(parseRoute("#/review")).toEqual({ name: "global", view: "review" });
    expect(formatRoute({ name: "global", view: "workspace", taskId: "t" })).toBe("#/workspace");
  });

  it("redirects the old project-scoped review hashes to the review view", () => {
    expect(parseRoute("#/project/p/review/t1")).toEqual({ name: "global", view: "review", taskId: "t1" });
    expect(parseRoute("#/project/p/review/t1?fixture=1&evidence=missing")).toEqual({ name: "global", view: "review", taskId: "t1" });
    expect(parseRoute("#/project/p/review")).toEqual({ name: "global", view: "review", projectId: "p" });
    expect(parseRoute("#/project/p/review/")).toEqual({ name: "global", view: "review", projectId: "p" });
  });

  it("formats and parses a selected workstream on the workstreams view", () => {
    const route: Route = { name: "global", view: "workstreams", workstreamId: "ws-1 a" };
    expect(formatRoute(route)).toBe("#/workstreams?workstream=ws-1%20a");
    expect(parseRoute(formatRoute(route))).toEqual(route);
    expect(parseRoute("#/workstreams")).toEqual({ name: "global", view: "workstreams" });
    expect(formatRoute({ name: "global", view: "workspace", workstreamId: "ws-1" })).toBe("#/workspace");
  });

  it("formats and parses the tab of a workstream's detail, and drops a tab that is not one of the six", () => {
    const route: Route = { name: "global", view: "workstreams", workstreamId: "ws-1", tab: "knowledge" };
    expect(formatRoute(route)).toBe("#/workstreams?workstream=ws-1&tab=knowledge");
    expect(parseRoute(formatRoute(route))).toEqual(route);
    const unknown = parseRoute("#/workstreams?workstream=ws-1&tab=nonsense");
    expect(unknown).toEqual({ name: "global", view: "workstreams", workstreamId: "ws-1" });
    expect(unknown).not.toHaveProperty("tab");
  });

  it("drops a tab that names no workstream, both when parsed and when formatted", () => {
    expect(parseRoute("#/workstreams?tab=tasks")).toEqual({ name: "global", view: "workstreams" });
    expect(formatRoute({ name: "global", view: "workstreams", tab: "tasks" })).toBe("#/workstreams");
  });

  it("formats and parses a settings page, and keeps the old bare link opening the first page", () => {
    const route: Route = { name: "global", view: "settings", settingsPage: "limits" };
    expect(formatRoute(route)).toBe("#/settings?page=limits");
    expect(parseRoute(formatRoute(route))).toEqual(route);
    expect(parseRoute("#/settings")).toEqual({ name: "global", view: "settings" });
    expect(parseRoute("#/settings?page=")).toEqual({ name: "global", view: "settings" });
    expect(formatRoute({ name: "global", view: "agents", settingsPage: "limits" })).toBe("#/agents");
  });

  it("formats and parses a selected task on the agents view, and keeps the old bare link", () => {
    const route: Route = { name: "global", view: "agents", taskId: "t 1" };
    expect(formatRoute(route)).toBe("#/agents?task=t%201");
    expect(parseRoute(formatRoute(route))).toEqual(route);
    expect(parseRoute("#/agents")).toEqual({ name: "global", view: "agents" });
    expect(formatRoute({ name: "global", view: "workspace", taskId: "t" })).toBe("#/workspace");
  });
});

describe("legacy routes are unchanged", () => {
  it.each(legacy)("round-trips %j", (route) => {
    expect(parseRoute(formatRoute(route))).toEqual(route);
  });

  it("keeps the exact legacy hash formats", () => {
    expect(formatRoute({ name: "projects" })).toBe("#/projects");
    expect(formatRoute({ name: "project", projectId: "/a b/repo" })).toBe("#/project/%2Fa%20b%2Frepo");
    expect(formatRoute({ name: "tasks", projectId: "/repo", filter: "done" })).toBe("#/project/%2Frepo/tasks/done");
    expect(formatRoute({ name: "task", projectId: "/repo", taskId: "t" })).toBe("#/project/%2Frepo/task/t");
    expect(formatRoute({ name: "fixture-task", projectId: "/repo", id: "fixture:x" })).toBe(
      "#/project/%2Frepo/preview/fixture%3Ax",
    );
  });

  it("still resolves the project list, incomplete project hashes and malformed escapes", () => {
    expect(parseRoute("#/projects")).toEqual({ name: "projects" });
    expect(parseRoute("#/project")).toEqual({ name: "projects" });
    expect(parseRoute("#/project/")).toEqual({ name: "projects" });
    expect(parseRoute("#/project/%E0%A4%A")).toEqual({ name: "projects" });
    expect(parseRoute("#/project/p/task")).toEqual({ name: "project", projectId: "p" });
    expect(parseRoute("#/project/p/unknown")).toEqual({ name: "project", projectId: "p" });
  });

  it("reads an old coordinator hash as the project page, and writes that page's hash", () => {
    expect(parseRoute("#/project/%2Frepo/coordinator")).toEqual({ name: "project", projectId: "/repo" });
    expect(formatRoute(parseRoute("#/project/%2Frepo/coordinator"))).toBe("#/project/%2Frepo");
  });

  it("keeps RouterStore's own default as the project list", () => {
    expect(new RouterStore().getSnapshot()).toEqual({ name: "projects" });
  });
});

describe("hash synchronization", () => {
  it("follows back/forward (hashchange) and writes the hash on navigation", () => {
    const target = new EventTarget() as unknown as Window;
    (target as { location: { hash: string } }).location = { hash: "#/agents" };
    const router = new RouterStore();
    const off = syncRouterToHash(router, target);
    expect(router.getSnapshot()).toEqual({ name: "global", view: "agents" });

    router.navigate({ name: "global", view: "review" });
    expect(target.location.hash).toBe("#/review");

    target.location.hash = "#/project/%2Frepo/tasks/done";
    target.dispatchEvent(new Event("hashchange"));
    expect(router.getSnapshot()).toEqual({ name: "tasks", projectId: "/repo", filter: "done" });

    target.location.hash = "#/workstreams";
    target.dispatchEvent(new Event("hashchange"));
    expect(router.getSnapshot()).toEqual({ name: "global", view: "workstreams" });
    off();
  });
});


describe("workspace proposal route", () => {
  it("round-trips a proposal id through the hash", () => {
    const route: Route = { name: "global", view: "workspace", proposalId: "proposal 1/a" };
    expect(formatRoute(route)).toBe("#/workspace?proposal=proposal%201%2Fa");
    expect(parseRoute(formatRoute(route))).toEqual(route);
  });

  it("ignores a proposal id on every other global view", () => {
    for (const view of GLOBAL_VIEWS.filter((name) => name !== "workspace")) {
      expect(formatRoute({ name: "global", view, proposalId: "proposal-1" }), view).toBe(`#/${view}`);
    }
    expect(parseRoute("#/review?proposal=proposal-1")).toEqual({ name: "global", view: "review" });
  });

  it("opens the plain workspace for an empty proposal parameter", () => {
    expect(parseRoute("#/workspace?proposal=")).toEqual({ name: "global", view: "workspace" });
  });
});

describe("task route question", () => {
  it("round-trips the question a task page answers through the hash", () => {
    const route: Route = { name: "task", projectId: "/work/a", taskId: "t-1", questionId: "q 1/a" };
    expect(formatRoute(route)).toBe("#/project/%2Fwork%2Fa/task/t-1?question=q%201%2Fa");
    expect(parseRoute(formatRoute(route))).toEqual(route);
  });

  it("leaves a task route without a question exactly as it was", () => {
    const route: Route = { name: "task", projectId: "/work/a", taskId: "t-1" };
    expect(formatRoute(route)).toBe("#/project/%2Fwork%2Fa/task/t-1");
    expect(parseRoute(formatRoute(route))).toStrictEqual(route);
  });

  it("opens the plain task page for an empty question parameter", () => {
    expect(parseRoute("#/project/%2Fwork%2Fa/task/t-1?question=")).toStrictEqual({ name: "task", projectId: "/work/a", taskId: "t-1" });
  });
});

describe("non-canonical browser history", () => {
  it.each([
    ["#/project/fixture:project-alpha", "#/project/fixture%3Aproject-alpha"],
    ["#/unknown", "#/workspace"],
  ])("Back and Forward preserve the entry for %s", async (incoming, canonical) => {
    const original = location.href;
    history.replaceState(null, "", "#/agents");
    const router = new RouterStore();
    const off = syncRouterToHash(router);
    try {
      location.hash = incoming;
      await expect.poll(() => location.hash).toBe(canonical);
      expect(router.getSnapshot()).toEqual(parseRoute(canonical));
      history.back();
      await expect.poll(() => location.hash).toBe("#/agents");
      await expect.poll(() => router.getSnapshot()).toEqual({ name: "global", view: "agents" });
      history.forward();
      await expect.poll(() => location.hash).toBe(canonical);
      await expect.poll(() => router.getSnapshot()).toEqual(parseRoute(canonical));
    } finally {
      off();
      history.replaceState(null, "", original);
    }
  });
});

describe("repository knowledge route", () => {
  it("formats and parses the Knowledge tab of a repository", () => {
    expect(formatRoute({ name: "knowledge", projectId: "/a b/repo" })).toBe("#/project/%2Fa%20b%2Frepo/knowledge");
    expect(parseRoute("#/project/%2Fa%20b%2Frepo/knowledge")).toEqual({ name: "knowledge", projectId: "/a b/repo" });
  });
});
