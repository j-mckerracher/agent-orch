import { cleanup, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";
import { APPROVER_REQUIRED_NOTICE } from "../../../daemon/errors";
import type { SettingsWire } from "../../../daemon/types";
import { createFixtureSurfaces } from "../../../sources/surfaces/fixtures";
import { FakeDaemon, until } from "../../../test/fakeDaemon";
import { renderSettingsPage } from "../../../test/settingsPage";
import { createServices } from "../../createServices";
import { AUTO_PR_LABEL, AUTONOMOUS_LABEL, AUTONOMOUS_OFF_SAVED_TEXT, CHAT_PR_LABEL, DEFAULT_PERMISSION_LABEL, MCP_LABEL, QUESTION_STANCE_LABEL, UNATTENDED_FULL_LABEL, UNATTENDED_PR_LABEL } from "./AutonomySection";

const BASE: SettingsWire = {
  load: { cpu_percent: 80, memory_percent: 85, disk_percent: 90 },
  gate: { state: "open", hold: null, meters: [] },
  feed: "sampler",
};
const ALL: SettingsWire = {
  ...BASE,
  autonomous_actions: true,
  chat_pr_delivery: false,
  mcp: { enabled: false },
  unattended_pr_tasks: false,
  unattended_full_permission: false,
  auto_create_pull_requests: false,
  default_task_permission: "auto",
};

const stops: Array<() => void> = [];
afterEach(() => {
  cleanup();
  while (stops.length) stops.pop()!();
});

async function connected(wire: SettingsWire, approver: boolean | null = true) {
  const fake = new FakeDaemon();
  fake.approver = approver;
  let current = wire;
  fake.stub("settings.get", () => current);
  fake.stub("settings.set", (params: Record<string, unknown>) => {
    if (typeof params.autonomous_actions === "boolean") current = { ...current, autonomous_actions: params.autonomous_actions };
    if (typeof params.chat_pr_delivery === "boolean") current = { ...current, chat_pr_delivery: params.chat_pr_delivery };
    if (typeof params.unattended_pr_tasks === "boolean") current = { ...current, unattended_pr_tasks: params.unattended_pr_tasks };
    if (typeof params.unattended_full_permission === "boolean") current = { ...current, unattended_full_permission: params.unattended_full_permission };
    if (typeof params.auto_create_pull_requests === "boolean") current = { ...current, auto_create_pull_requests: params.auto_create_pull_requests };
    if (typeof params.default_task_permission === "string") current = { ...current, default_task_permission: params.default_task_permission as SettingsWire["default_task_permission"] };
    if (typeof params.question_stance === "string") current = { ...current, question_stance: params.question_stance as SettingsWire["question_stance"] };
    const mcp = params.mcp as { enabled?: unknown } | undefined;
    if (typeof mcp?.enabled === "boolean") current = { ...current, mcp: { enabled: mcp.enabled } };
    return current;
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

const toggle = (name: string) => screen.findByRole("switch", { name });

describe("Autonomy switches", () => {
  it("autonomy_shows_three_labelled_switches_with_a_one_line_hint_and_the_long_text_under_details", async () => {
    const { services } = await connected(ALL);
    renderSettingsPage(services, "permissions");
    expect(await toggle(AUTONOMOUS_LABEL)).toBeChecked();
    expect(screen.getByRole("switch", { name: CHAT_PR_LABEL })).not.toBeChecked();
    expect(screen.getByRole("switch", { name: MCP_LABEL })).not.toBeChecked();
    expect(screen.getByText("Starts, retries and cancels tasks without asking.")).toBeInTheDocument();
    expect(screen.getByText("You still approve each one.")).toBeInTheDocument();
    for (const details of document.querySelectorAll("details")) expect(details).not.toHaveAttribute("open");
    expect(screen.getByText(/are never done on its own\. When this is off, every action waits for your approval/)).toBeInTheDocument();
  });

  it("autonomy_has_no_save_button_of_its_own", async () => {
    const { services } = await connected(ALL);
    renderSettingsPage(services, "permissions");
    await toggle(AUTONOMOUS_LABEL);
    expect(screen.queryByRole("button", { name: /^Save/ })).not.toBeInTheDocument();
    expect(screen.queryByTestId("settings-savebar")).not.toBeInTheDocument();
  });

  it("autonomy_leaves_out_a_switch_the_daemon_does_not_send", async () => {
    const { services } = await connected({ ...BASE, autonomous_actions: true });
    renderSettingsPage(services, "permissions");
    await toggle(AUTONOMOUS_LABEL);
    expect(screen.queryByRole("switch", { name: CHAT_PR_LABEL })).not.toBeInTheDocument();
    expect(screen.queryByRole("switch", { name: MCP_LABEL })).not.toBeInTheDocument();
    for (const label of [UNATTENDED_PR_LABEL, UNATTENDED_FULL_LABEL, AUTO_PR_LABEL]) expect(screen.queryByRole("switch", { name: label })).not.toBeInTheDocument();
    expect(screen.queryByRole("combobox", { name: DEFAULT_PERMISSION_LABEL })).not.toBeInTheDocument();
  });

  it.each([
    [AUTONOMOUS_LABEL, { autonomous_actions: false }],
    [CHAT_PR_LABEL, { chat_pr_delivery: true }],
    [MCP_LABEL, { mcp: { enabled: true } }],
    [UNATTENDED_PR_LABEL, { unattended_pr_tasks: true }],
    [UNATTENDED_FULL_LABEL, { unattended_full_permission: true }],
    [AUTO_PR_LABEL, { auto_create_pull_requests: true }],
  ])("autonomy_saves_%s_the_moment_it_is_clicked, sending only that setting", async (label, sent) => {
    const user = userEvent.setup();
    const { fake, services } = await connected(ALL);
    renderSettingsPage(services, "permissions");
    const box = await toggle(label);
    const row = box.closest<HTMLElement>(".settings-switch")!;
    const was = (box as HTMLInputElement).checked;
    await user.click(box);
    await waitFor(() => expect(within(row).getByRole("status")).toHaveTextContent("Saved"));
    const calls = fake.callsTo("settings.set");
    expect(calls).toHaveLength(1);
    expect(calls[0]!.params).toEqual({ idempotency_key: expect.any(String), ...sent });
    expect(screen.getByRole("switch", { name: label })).toHaveProperty("checked", !was);
  });

  it("autonomy_auto_pr_says_turning_it_on_also_publishes_the_backlog", async () => {
    const user = userEvent.setup();
    const { services } = await connected(ALL);
    renderSettingsPage(services, "permissions");
    const box = await toggle(AUTO_PR_LABEL);
    const row = box.closest<HTMLElement>(".settings-switch")!;
    expect(within(row).getByText("Opens pull requests for new tasks and for completed tasks already waiting in the backlog.")).toBeInTheDocument();
    expect(within(row).getByText(/Turning this on also publishes eligible completed local pull-request tasks already waiting in the backlog/)).toBeInTheDocument();
    await user.click(box);
    await waitFor(() => expect(within(row).getByRole("status")).toHaveTextContent("Saved. New local tasks follow this setting, and eligible completed local pull-request tasks already waiting in the backlog are published too."));
    await user.click(box);
    await waitFor(() => expect(within(row).getByRole("status")).toHaveTextContent("Saved. New local tasks follow this setting."));
  });

  it("autonomy_puts_a_refused_switch_back_in_an_alert_and_retries", async () => {
    const user = userEvent.setup();
    const { fake, services } = await connected(ALL);
    fake.failNext("settings.set", { code: -32602, message: "invalid params" });
    renderSettingsPage(services, "permissions");
    const row = (await toggle(AUTONOMOUS_LABEL)).closest<HTMLElement>(".settings-switch")!;
    await user.click(within(row).getByRole("switch"));
    const alert = await within(row).findByRole("alert");
    expect(alert).toHaveTextContent("The daemon refused these values.");
    expect(screen.getByRole("switch", { name: AUTONOMOUS_LABEL })).toBeChecked();
    await user.click(within(alert).getByRole("button", { name: "Retry" }));
    await waitFor(() => expect(within(row).getByRole("status")).toHaveTextContent(AUTONOMOUS_OFF_SAVED_TEXT));
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(screen.getByRole("switch", { name: AUTONOMOUS_LABEL })).not.toBeChecked();
  });

  it("autonomy_shows_saving_and_refuses_a_second_flip_with_a_reason_while_the_first_is_saved", async () => {
    const user = userEvent.setup();
    const { fake, services } = await connected(ALL);
    fake.delayNext("settings.set", 200);
    renderSettingsPage(services, "permissions");
    const box = await toggle(AUTONOMOUS_LABEL);
    const row = box.closest<HTMLElement>(".settings-switch")!;
    await user.click(box);
    expect(box).toHaveAttribute("aria-busy", "true");
    expect(within(row).getByText("Saving…")).toBeInTheDocument();
    await user.click(box);
    expect(within(row).getByText("Still saving the last change. Change it again when this finishes.")).toBeInTheDocument();
    expect(fake.callsTo("settings.set")).toHaveLength(1);
    await waitFor(() => expect(within(row).getByRole("status")).toHaveTextContent(AUTONOMOUS_OFF_SAVED_TEXT));
    expect(box).not.toHaveAttribute("aria-busy");
    expect(box).not.toBeChecked();
  });

  it("autonomy_locks_the_switches_for_a_non_approver_and_says_why", async () => {
    const { services } = await connected(ALL, false);
    renderSettingsPage(services, "permissions");
    for (const label of [AUTONOMOUS_LABEL, CHAT_PR_LABEL, MCP_LABEL, UNATTENDED_PR_LABEL, UNATTENDED_FULL_LABEL, AUTO_PR_LABEL]) expect(await toggle(label)).toBeDisabled();
    expect(screen.getByRole("combobox", { name: DEFAULT_PERMISSION_LABEL })).toBeDisabled();
    expect(screen.getAllByText(APPROVER_REQUIRED_NOTICE).length).toBeGreaterThan(0);
  });

  it("autonomy_fixture_switch_says_nothing_was_saved_and_stays_put", async () => {
    const user = userEvent.setup();
    renderSettingsPage(createServices({ surfaces: createFixtureSurfaces() }), "permissions");
    const box = await toggle(AUTONOMOUS_LABEL);
    expect(box).toBeChecked();
    await user.click(box);
    const row = box.closest<HTMLElement>(".settings-switch")!;
    await waitFor(() => expect(within(row).getByText("Fixture data: nothing was saved.")).toBeInTheDocument());
    expect(screen.getByRole("switch", { name: AUTONOMOUS_LABEL })).toBeChecked();
  });

  it("autonomy_permission_selector_lists_the_three_levels_and_shows_the_saved_one", async () => {
    const { services } = await connected(ALL);
    renderSettingsPage(services, "permissions");
    const select = await screen.findByRole("combobox", { name: DEFAULT_PERMISSION_LABEL });
    expect(select).toHaveValue("auto");
    expect(within(select).getAllByRole("option").map((option) => option.textContent)).toEqual(["Restricted", "Auto", "Full"]);
  });

  it("autonomy_default_permission_saves_the_moment_it_is_chosen_and_sends_only_that_setting", async () => {
    const user = userEvent.setup();
    const { fake, services } = await connected(ALL);
    renderSettingsPage(services, "permissions");
    const select = await screen.findByRole("combobox", { name: DEFAULT_PERMISSION_LABEL });
    await user.selectOptions(select, "full");
    await waitFor(() => expect(within(select.closest<HTMLElement>(".settings-row")!).getByRole("status")).toHaveTextContent("Saved."));
    expect(fake.callsTo("settings.set")).toEqual([{ method: "settings.set", params: { idempotency_key: expect.any(String), default_task_permission: "full" } }]);
    expect(screen.getByRole("combobox", { name: DEFAULT_PERMISSION_LABEL })).toHaveValue("full");
  });

  it("autonomy_question_stance_is_left_out_when_the_daemon_does_not_send_it", async () => {
    const { services } = await connected(ALL);
    renderSettingsPage(services, "permissions");
    await toggle(AUTONOMOUS_LABEL);
    expect(screen.queryByRole("radiogroup", { name: QUESTION_STANCE_LABEL })).not.toBeInTheDocument();
  });

  it("autonomy_question_stance_lists_four_choices_with_always_ask_me_first_and_shows_the_saved_one", async () => {
    const { services } = await connected({ ...ALL, question_stance: "always_ask_user" });
    renderSettingsPage(services, "permissions");
    const group = await screen.findByRole("radiogroup", { name: QUESTION_STANCE_LABEL });
    expect(within(group).getAllByRole("radio").map((radio) => radio.parentElement?.textContent)).toEqual([
      "Always ask me",
      "Escalate judgment calls",
      "Decide when confident",
      "Always decide and log",
    ]);
    expect(within(group).getByRole("radio", { name: "Always ask me" })).toBeChecked();
  });

  it("autonomy_question_stance_saves_the_moment_it_is_chosen_and_sends_only_that_setting", async () => {
    const user = userEvent.setup();
    const { fake, services } = await connected({ ...ALL, question_stance: "always_ask_user" });
    renderSettingsPage(services, "permissions");
    const group = await screen.findByRole("radiogroup", { name: QUESTION_STANCE_LABEL });
    const alwaysDecide = within(group).getByRole("radio", { name: "Always decide and log" });
    await user.click(alwaysDecide);
    expect(group.closest<HTMLElement>(".settings-switch")).toHaveTextContent("Actions needing your approval wait in Review & Decisions; other unrun actions are refused back.");
    await waitFor(() => expect(within(group.closest<HTMLElement>(".settings-switch")!).getByRole("status")).toHaveTextContent("Saved."));
    expect(fake.callsTo("settings.set")).toEqual([{ method: "settings.set", params: { idempotency_key: expect.any(String), question_stance: "always_decide" } }]);
    expect(screen.getByRole("radio", { name: "Always decide and log" })).toBeChecked();
  });

  it("autonomy_chat_tools_switch_describes_proposed_actions_and_their_bounds_not_read_only_tools", async () => {
    const { services } = await connected(ALL);
    renderSettingsPage(services, "permissions");
    const row = (await screen.findByRole("switch", { name: MCP_LABEL })).closest<HTMLElement>(".settings-switch");
    expect(row).toHaveTextContent("it can propose actions while it answers");
    expect(row).toHaveTextContent("waits in Review for your approval");
    expect(row).not.toHaveTextContent("cannot change anything");
  });
});
