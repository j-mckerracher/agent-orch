import { screen, within } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import type { OutputLine } from "../daemon/types";
import { FakeDaemon, mkSession, mkTask } from "../test/fakeDaemon";
import { REPO, mount } from "../test/render";

const taskRoute = (taskId: string) => ({ name: "task", projectId: REPO, taskId }) as const;

function daemonWithOutput(lines: OutputLine[]) {
  const fake = new FakeDaemon();
  fake.projects = [{ id: REPO }];
  fake.tasks = [mkTask("t-md", REPO, { state: "Running", sessions: [mkSession("s1", { state: "Running" })] })];
  fake.outputs.set("s1", { lines });
  return fake;
}

const thread = async () => within(await screen.findByRole("log", { name: /^Conversation with/ }));

describe("task conversation markdown output", () => {
  it("renders GFM tables, bold text, and lists from consecutive stdout lines", async () => {
    const fake = daemonWithOutput([
      { sequence: 1, stream: "stdout", text: "| Col A | Col B |", line_truncated: false },
      { sequence: 2, stream: "stdout", text: "| --- | --- |", line_truncated: false },
      { sequence: 3, stream: "stdout", text: "| 1 | 2 |", line_truncated: false },
      { sequence: 4, stream: "stdout", text: "", line_truncated: false },
      { sequence: 5, stream: "stdout", text: "**Summary**", line_truncated: false },
      { sequence: 6, stream: "stdout", text: "- first item", line_truncated: false },
      { sequence: 7, stream: "stdout", text: "- second item", line_truncated: false },
    ]);
    await mount(fake, { route: taskRoute("t-md") });
    const log = await thread();
    const table = await log.findByRole("table");
    expect(within(table).getAllByRole("columnheader").map((el) => el.textContent)).toEqual(["Col A", "Col B"]);
    expect(within(table).getAllByRole("cell").map((el) => el.textContent)).toEqual(["1", "2"]);
    expect(log.getByText("Summary").tagName).toBe("STRONG");
    expect(log.getAllByRole("listitem").map((el) => el.textContent)).toEqual(["first item", "second item"]);
  });

  it("keeps raw HTML in stdout literal while still rendering markdown", async () => {
    const fake = daemonWithOutput([
      { sequence: 1, stream: "stdout", text: "<b>raw</b> <img src='x' alt='y'> **bold**", line_truncated: false },
    ]);
    await mount(fake, { route: taskRoute("t-md") });
    const log = await thread();
    expect(await log.findByText("bold")).toBeInTheDocument();
    expect(log.getByText("bold").tagName).toBe("STRONG");
    expect(log.getByText(/<b>raw<\/b>/)).toBeInTheDocument();
    const md = screen.getByRole("log", { name: /^Conversation with/ }).querySelector(".ui-md");
    expect(md?.querySelector("b")).toBeNull();
    expect(md?.querySelector("img")).toBeNull();
  });

  it("keeps stderr lines literal with the stderr label", async () => {
    const fake = daemonWithOutput([
      { sequence: 1, stream: "stderr", text: "**err** _plain_", line_truncated: false },
    ]);
    await mount(fake, { route: taskRoute("t-md") });
    const log = await thread();
    expect(await log.findByText("stderr")).toBeInTheDocument();
    expect(log.getByText("**err** _plain_")).toBeInTheDocument();
    expect(screen.getByRole("log", { name: /^Conversation with/ }).querySelector("strong")).toBeNull();
  });

  it("interleaves stdout, stderr, and stdout in order without collapsing across stderr", async () => {
    const fake = daemonWithOutput([
      { sequence: 1, stream: "stdout", text: "**before**", line_truncated: false },
      { sequence: 2, stream: "stderr", text: "warning line", line_truncated: false },
      { sequence: 3, stream: "stdout", text: "**after**", line_truncated: false },
    ]);
    await mount(fake, { route: taskRoute("t-md") });
    const log = await thread();
    const before = await log.findByText("before");
    const warning = log.getByText("warning line");
    const after = log.getByText("after");
    expect(before.tagName).toBe("STRONG");
    expect(after.tagName).toBe("STRONG");
    expect(before.compareDocumentPosition(warning) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(warning.compareDocumentPosition(after) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  it("copies raw markdown source lines when clicking Copy output", async () => {
    const fake = daemonWithOutput([
      { sequence: 1, stream: "stdout", text: "| Col A | Col B |", line_truncated: false },
      { sequence: 2, stream: "stdout", text: "| --- | --- |", line_truncated: false },
      { sequence: 3, stream: "stdout", text: "| 1 | 2 |", line_truncated: false },
      { sequence: 4, stream: "stderr", text: "warn", line_truncated: false },
    ]);
    const { user } = await mount(fake, { route: taskRoute("t-md") });
    const log = await thread();
    await log.findByRole("table");
    await user.click(log.getByRole("button", { name: "Copy output" }));
    expect(await navigator.clipboard.readText()).toBe("| Col A | Col B |\n| --- | --- |\n| 1 | 2 |\nwarn");
  });
});
