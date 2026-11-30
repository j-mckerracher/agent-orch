import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";
import type { WorkClassesWire, WorkClassInput } from "../../../daemon/types";
import { FakeDaemon, until } from "../../../test/fakeDaemon";
import { CLAUDE_CATALOG, CODEX_CATALOG } from "../../../test/m724Stubs";
import { createServices } from "../../createServices";
import { ServicesProvider, type Services } from "../../services";
import { WorkClassesSection } from "./WorkClassesSection";

const CAPABILITY = {
  streaming: true,
  interactive_input: false,
  structured_output: true,
  cancellation: true,
  session_resumption: false,
  approvals: false,
  model_selection: true,
};
const CAPABILITIES = ["codex", "claude-code"].map((agent) => ({ agent, installed: true, launchable: true, capabilities: CAPABILITY }));

const stops: Array<() => void> = [];
afterEach(() => {
  cleanup();
  while (stops.length) stops.pop()!();
});

const WIRE = (classes: WorkClassesWire["classes"], state: WorkClassesWire["state"] = "ok"): WorkClassesWire => ({
  schema_version: 1,
  state,
  classes,
  max_classes: 16,
});

function page(services: Services) {
  return render(
    <ServicesProvider services={services}>
      <WorkClassesSection />
    </ServicesProvider>,
  );
}

/** A daemon that answers `get` with `wire` (or not at all, for an older daemon) and saves whatever it is sent. */
async function connected(wire: WorkClassesWire | null) {
  const fake = new FakeDaemon();
  let current = wire;
  if (wire) fake.stub("settings.workClasses.get", () => current);
  fake.stub("agents.capabilities", CAPABILITIES);
  fake.stub("agents.catalog", [CODEX_CATALOG, CLAUDE_CATALOG]);
  fake.stub("settings.workClasses.set", (params: Record<string, unknown>) => {
    const sent = params.classes as WorkClassInput[];
    current = WIRE(sent.map((item) => ({ name: item.name, agent: item.agent ?? null, model: item.model ?? null, effort: item.effort ?? null })));
    return { saved: true, ...current };
  });
  const services = createServices({ connector: fake, connection: { backoffMs: [5], requestTimeoutMs: 250 }, data: { coalesceMs: 10 } });
  stops.push(() => {
    services.connection.stop();
    services.data.dispose();
  });
  services.connection.start();
  await until(() => services.connection.getSnapshot().status === "connected", "connected");
  return { fake, services };
}

const group = (n: number) => screen.getByRole("group", { name: `Work class ${n}` });
const SAVE = "Save work classes";

describe("Work classes section", () => {
  it("lists the classes the daemon returns, with their agent", async () => {
    const { services } = await connected(WIRE([{ name: "review", agent: "codex", model: "gpt-a", effort: "high" }]));
    page(services);
    expect(await screen.findByRole("heading", { level: 2, name: "Work classes" })).toBeInTheDocument();
    expect(await screen.findByDisplayValue("review")).toBeInTheDocument();
    expect(within(group(1)).getByLabelText("Agent")).toHaveValue("codex");
  });

  it("adds a class with agent, model and effort, and saves it without the unset fields", async () => {
    const user = userEvent.setup();
    const { fake, services } = await connected(WIRE([]));
    page(services);
    await user.click(await screen.findByRole("button", { name: "Add work class" }));
    await user.type(within(group(1)).getByLabelText("Name"), "review");
    await within(group(1)).findByRole("option", { name: "Codex (retired)" });
    await user.selectOptions(within(group(1)).getByLabelText("Agent"), "codex");
    await user.selectOptions(within(group(1)).getByLabelText("Model"), "gpt-a");
    await user.selectOptions(within(group(1)).getByLabelText("Effort"), "high");
    await user.click(screen.getByRole("button", { name: SAVE }));
    await waitFor(() => expect(screen.getByRole("status", { name: "Work classes save result" })).toHaveTextContent("Saved."));
    const calls = fake.callsTo("settings.workClasses.set");
    expect(calls).toHaveLength(1);
    expect(calls[0]!.params).toEqual({ classes: [{ name: "review", agent: "codex", model: "gpt-a", effort: "high" }] });
  });

  it("shows a refused set by naming the class, and keeps the typed name", async () => {
    const user = userEvent.setup();
    const { fake, services } = await connected(WIRE([{ name: "review", agent: "codex", model: "gpt-a", effort: null }]));
    fake.stub("settings.workClasses.set", () => ({
      saved: false,
      error: { code: "invalid_work_class", class: "review", field: "model", reason: "unknown_model", detail: "model gpt-a is not offered by codex" },
    }));
    page(services);
    await user.click(await screen.findByRole("button", { name: SAVE }));
    expect(await screen.findByText('Not saved. Work class "review": model gpt-a is not offered by codex')).toBeInTheDocument();
    expect(within(group(1)).getByLabelText("Name")).toHaveValue("review");
  });

  it("blocks a save with a duplicate name without calling the daemon", async () => {
    const user = userEvent.setup();
    const { fake, services } = await connected(WIRE([{ name: "review", agent: null, model: null, effort: null }]));
    page(services);
    await user.click(await screen.findByRole("button", { name: "Add work class" }));
    await user.type(within(group(2)).getByLabelText("Name"), "review");
    await user.click(screen.getByRole("button", { name: SAVE }));
    expect(await screen.findByText('Work class name "review" is used more than once.')).toBeInTheDocument();
    expect(fake.callsTo("settings.workClasses.set")).toHaveLength(0);
  });

  it("removes a class and saves the set without it", async () => {
    const user = userEvent.setup();
    const { fake, services } = await connected(
      WIRE([
        { name: "review", agent: "codex", model: null, effort: null },
        { name: "docs", agent: "claude-code", model: null, effort: null },
      ]),
    );
    page(services);
    await user.click(await screen.findByRole("button", { name: "Remove work class 1" }));
    await user.click(screen.getByRole("button", { name: SAVE }));
    await waitFor(() => expect(fake.callsTo("settings.workClasses.set")).toHaveLength(1));
    expect(fake.callsTo("settings.workClasses.set")[0]!.params).toEqual({ classes: [{ name: "docs", agent: "claude-code" }] });
    expect(screen.queryByDisplayValue("review")).not.toBeInTheDocument();
  });

  it("shows the unreadable warning with no rows, and a save still writes a new set", async () => {
    const user = userEvent.setup();
    const { fake, services } = await connected(WIRE([], "invalid_configuration"));
    page(services);
    expect(await screen.findByText(/cannot be read, so no class applies/)).toBeInTheDocument();
    expect(screen.queryByRole("group", { name: /^Work class \d+$/ })).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Add work class" }));
    await user.type(within(group(1)).getByLabelText("Name"), "docs");
    await user.click(screen.getByRole("button", { name: SAVE }));
    await waitFor(() => expect(fake.callsTo("settings.workClasses.set")).toHaveLength(1));
    expect(fake.callsTo("settings.workClasses.set")[0]!.params).toEqual({ classes: [{ name: "docs" }] });
  });

  it("shows the unsupported empty state when the daemon has no work class method", async () => {
    const { services } = await connected(null);
    page(services);
    expect(await screen.findByText("Work classes are not available on this daemon.")).toBeInTheDocument();
  });
});
