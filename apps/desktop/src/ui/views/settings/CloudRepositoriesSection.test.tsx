import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";
import { APPROVER_REQUIRED_NOTICE } from "../../../daemon/errors";
import type { ProjectRow } from "../../../daemon/types";
import { FakeDaemon, until } from "../../../test/fakeDaemon";
import { createServices } from "../../createServices";
import { ServicesProvider, type Services } from "../../services";
import { CloudRepositoriesSection } from "./CloudRepositoriesSection";

const stops: Array<() => void> = [];
afterEach(() => {
  cleanup();
  while (stops.length) stops.pop()!();
});

/** The defaults the daemon holds for a repository: its mode and cloud grant come from the row; the rest are fixed. */
function storedDefaults(rows: ProjectRow[], id: string) {
  const row = rows.find((candidate) => candidate.id === id);
  return {
    mode: row?.mode ?? "local-only",
    base_branch: "main",
    branch_prefix: null,
    checks: [["cargo", "test"]],
    merge_method: "squash",
    agent: null,
    rules: null,
    cloud_overflow: false,
    cloud_execution: row?.cloud_execution === true,
  };
}

/** A connected daemon whose list is `rows`. A save changes the row it names, as the daemon does. */
async function connected(rows: ProjectRow[], approver: boolean | null = true) {
  const fake = new FakeDaemon();
  fake.approver = approver;
  fake.projects = rows;
  fake.stub("projects.get_defaults", (params: Record<string, unknown>) => ({ defaults: storedDefaults(fake.projects, String(params.project_id)) }));
  fake.stub("projects.set_defaults", (params: Record<string, unknown>) => {
    const id = String(params.project_id);
    const granted = params.cloud_execution === true;
    fake.projects = fake.projects.map((row) => (row.id === id ? { ...row, cloud_execution: granted ? true : undefined } : row));
    return { defaults: storedDefaults(fake.projects, id) };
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

function renderSection(services: Services) {
  render(
    <ServicesProvider services={services}>
      <CloudRepositoriesSection />
    </ServicesProvider>,
  );
}

const shownNames = () =>
  within(screen.getByRole("list", { name: "Cloud repositories" }))
    .getAllByRole("listitem")
    .map((item) => item.querySelector("strong")?.textContent);

describe("Cloud repositories section", () => {
  it("lists the cloud-enabled repositories first and says how many allow cloud tasks", async () => {
    const { services } = await connected([
      { id: "/work/zeta", mode: "direct-pr", cloud_execution: true },
      { id: "/work/alpha", mode: "direct-pr" },
      { id: "/work/mid", mode: "local-only" },
    ]);
    renderSection(services);
    expect(await screen.findByText("1 of 3 repositories allow cloud tasks")).toBeInTheDocument();
    expect(shownNames()).toEqual(["zeta", "alpha", "mid"]);
  });

  it("filters by folder name, path or repository code, ignoring case", async () => {
    const user = userEvent.setup();
    const { services } = await connected([
      { id: "/work/alpha", code: "p-aaaa1111", mode: "direct-pr" },
      { id: "/home/dev/Beta-tools", mode: "direct-pr" },
      { id: "/work/gamma", code: "p-cccc3333", mode: "direct-pr" },
    ]);
    renderSection(services);
    const filter = await screen.findByRole("searchbox", { name: "Filter repositories" });
    await user.type(filter, "BETA");
    expect(shownNames()).toEqual(["Beta-tools"]);
    await user.clear(filter);
    await user.type(filter, "/home/dev");
    expect(shownNames()).toEqual(["Beta-tools"]);
    await user.clear(filter);
    await user.type(filter, "P-CCCC");
    expect(shownNames()).toEqual(["gamma"]);
    await user.clear(filter);
    await user.type(filter, "no such repository");
    expect(screen.getByText("No repository matches the filter.")).toBeInTheDocument();
  });

  it("disables the switch of a repository that cannot run cloud tasks, says why, and opens its Defaults", async () => {
    const user = userEvent.setup();
    const { services } = await connected([
      { id: "/work/local", mode: "local-only" },
      { id: "/work/home", mode: "direct-pr", in_place: true },
      { id: "/work/gone", mode: "direct-pr", root_state: "missing" },
    ]);
    renderSection(services);
    const local = await screen.findByRole("switch", { name: "Allow cloud tasks for local" });
    expect(local).toBeDisabled();
    expect(local).toHaveAccessibleDescription("Set delivery mode to direct-pr or no-mistakes in Defaults first.");
    expect(screen.getByRole("switch", { name: "Allow cloud tasks for home" })).toBeDisabled();
    expect(screen.getByRole("switch", { name: "Allow cloud tasks for home" })).toHaveAccessibleDescription(/home directory/);
    expect(screen.getByRole("switch", { name: "Allow cloud tasks for gone" })).toBeDisabled();
    expect(screen.getByRole("switch", { name: "Allow cloud tasks for gone" })).toHaveAccessibleDescription(/folder is missing/);
    await user.click(screen.getByRole("button", { name: "Defaults for local" }));
    expect(services.router.getSnapshot()).toEqual({ name: "defaults", projectId: "/work/local" });
  });

  it("locks every switch and says why when this app is not the approver", async () => {
    const { services } = await connected([{ id: "/work/app", mode: "direct-pr" }], false);
    renderSection(services);
    const toggle = await screen.findByRole("switch", { name: "Allow cloud tasks for app" });
    expect(toggle).toBeDisabled();
    expect(toggle).toHaveAccessibleDescription(APPROVER_REQUIRED_NOTICE);
  });

  it("turns cloud tasks on and off for a direct-pr repository through the daemon, then shows the reloaded list", async () => {
    const user = userEvent.setup();
    const { fake, services } = await connected([{ id: "/work/app", mode: "direct-pr" }]);
    renderSection(services);
    const name = "Allow cloud tasks for app";
    await user.click(await screen.findByRole("switch", { name }));
    expect(await screen.findByText("Cloud tasks allowed.")).toBeInTheDocument();
    await waitFor(() => expect(screen.getByRole("switch", { name })).toBeChecked());
    expect(await screen.findByText("1 of 1 repositories allow cloud tasks")).toBeInTheDocument();
    expect(fake.callsTo("projects.set_defaults")[0]?.params).toMatchObject({
      project_id: "/work/app",
      mode: "direct-pr",
      base_branch: "main",
      cloud_overflow: false,
      cloud_execution: true,
    });

    await user.click(screen.getByRole("switch", { name }));
    expect(await screen.findByText("Cloud tasks turned off.")).toBeInTheDocument();
    await waitFor(() => expect(screen.getByRole("switch", { name })).not.toBeChecked());
    expect(await screen.findByText("0 of 1 repositories allow cloud tasks")).toBeInTheDocument();
    expect(fake.callsTo("projects.set_defaults")[1]?.params).toMatchObject({ project_id: "/work/app", cloud_execution: false });
  });

  it("reloads the project list on open so mode and grant changes from Defaults appear", async () => {
    const { fake, services } = await connected([{ id: "/work/app", mode: "local-only" }]);
    await until(() => services.data.getSnapshot().projects.data?.length === 1, "initial projects");
    // Simulate saving direct-pr in the Defaults route while Cloud is unmounted.
    fake.projects = [{ id: "/work/app", mode: "direct-pr", cloud_execution: true }];
    renderSection(services);
    const toggle = await screen.findByRole("switch", { name: "Allow cloud tasks for app" });
    await waitFor(() => expect(toggle).toBeEnabled());
    expect(toggle).toBeChecked();
    expect(await screen.findByText("1 of 1 repositories allow cloud tasks")).toBeInTheDocument();
  });

  it("lets the user turn off an existing cloud grant on an ineligible repository, then keeps it disabled", async () => {
    const user = userEvent.setup();
    const { fake, services } = await connected([{ id: "/work/gone", mode: "direct-pr", root_state: "missing", cloud_execution: true }]);
    renderSection(services);
    const name = "Allow cloud tasks for gone";
    const toggle = await screen.findByRole("switch", { name });
    expect(toggle).toBeChecked();
    expect(toggle).toBeEnabled();
    await user.click(toggle);
    expect(await screen.findByText("Cloud tasks turned off.")).toBeInTheDocument();
    await waitFor(() => expect(screen.getByRole("switch", { name })).not.toBeChecked());
    expect(screen.getByRole("switch", { name })).toBeDisabled();
    expect(fake.callsTo("projects.set_defaults")[0]?.params).toMatchObject({ project_id: "/work/gone", cloud_execution: false });
  });
});
