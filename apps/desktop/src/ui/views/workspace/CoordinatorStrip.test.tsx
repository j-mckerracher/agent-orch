import { cleanup, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import type { CoordinatorState } from "../../../sources/surfaces/types";
import { CoordinatorStrip } from "./CoordinatorStrip";
import { COORDINATOR_HEADING, NO_SCOPE_TEXT, REPORTS_HEADING, REQUESTS_HEADING } from "./coordinatorModel";

afterEach(cleanup);

const state = (extra: Partial<CoordinatorState> = {}): CoordinatorState => ({
  scopeSentence: "Owns the user documentation.",
  openTasks: 1,
  openRequests: 1,
  routedRequests: [{ id: "r-0123456789abcdef", work: "Write the troubleshooting page.", answered: false, createdAt: "2026-11-16T21:04:11Z" }],
  reports: [
    {
      id: "rep-2",
      author: "coordinator",
      verb: "caveat",
      requestId: "r-0123456789abcdef",
      taskId: null,
      key: null,
      note: "**Screens** may go stale.",
      createdAt: "2026-11-16T21:05:11Z",
    },
    { id: "rep-1", author: "daemon", verb: "task_done", requestId: null, taskId: "t-12ab", key: null, note: null, createdAt: "2026-11-16T21:04:11Z" },
  ],
  ...extra,
});

describe("CoordinatorStrip", () => {
  it("coordinator_strip_is_hidden_when_the_field_is_absent", () => {
    render(<CoordinatorStrip snapshot={{}} />);
    expect(screen.queryByRole("region", { name: COORDINATOR_HEADING })).toBeNull();
    render(<CoordinatorStrip snapshot={null} />);
    expect(screen.queryByRole("region", { name: COORDINATOR_HEADING })).toBeNull();
  });

  it("coordinator_strip_with_nothing_routed_shows_no_scope_and_hides_the_empty_lists", () => {
    render(<CoordinatorStrip snapshot={{ coordinator: state({ scopeSentence: null, routedRequests: [], reports: [], openTasks: 0, openRequests: 0 }) }} />);
    const region = screen.getByRole("region", { name: COORDINATOR_HEADING });
    expect(region.textContent).toContain(`Scope: ${NO_SCOPE_TEXT}`);
    expect(region.textContent).toContain("Open tasks: 0. Open routed requests: 0.");
    expect(within(region).queryByRole("list", { name: REQUESTS_HEADING })).toBeNull();
    expect(within(region).queryByRole("list", { name: REPORTS_HEADING })).toBeNull();
  });

  it("coordinator_strip_lists_open_requests_and_reports_with_the_note_as_plain_text", () => {
    render(<CoordinatorStrip snapshot={{ coordinator: state() }} />);
    const region = screen.getByRole("region", { name: COORDINATOR_HEADING });
    expect(region.textContent).toContain("Scope: Owns the user documentation.");
    expect(within(region).getByRole("list", { name: REQUESTS_HEADING }).textContent).toContain(
      "r-0123456789abcdef: Write the troubleshooting page.",
    );
    const reports = within(within(region).getByRole("list", { name: REPORTS_HEADING })).getAllByRole("listitem");
    expect(reports[0]!.textContent).toContain("Coordinator: Caveat, request r-0123456789abcdef");
    expect(reports[0]!.textContent).toContain("**Screens** may go stale.");
    expect(reports[0]!.querySelector("strong")).toBeNull();
    expect(reports[1]!.textContent).toContain("App: Task done, task t-12ab");
  });
});
