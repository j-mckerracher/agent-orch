import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";
import type { ConversationWireEntry, ConversationWireTurn, MonitoringWire, WakeRecordWire } from "../../../daemon/types";
import { createFixtureSources } from "../../../sources/fixtures";
import { populate } from "../../../sources/surfaces/testkit";
import { FakeDaemon } from "../../../test/fakeDaemon";
import { stubConversation } from "../../../test/m724Stubs";
import { createServices } from "../../createServices";
import { ServicesProvider, type Services } from "../../services";
import { WorkspaceView } from "./WorkspaceView";

const AT = "2026-11-16T10:00:00Z";
const created: Services[] = [];
afterEach(() => {
  cleanup();
  for (const services of created.splice(0)) services.connection.stop();
});

const entry = (sequence: number, turn: string, kind: ConversationWireEntry["kind"], author: ConversationWireEntry["author"], body: string, origin?: string): ConversationWireEntry => ({
  sequence,
  id: `${turn}:${kind}:${sequence}`,
  turn_id: turn,
  kind,
  author,
  body,
  error_code: null,
  created_at: AT,
  ...(origin ? { origin } : {}),
});

const turn = (id: string, trigger: string): ConversationWireTurn => ({
  id,
  state: "running",
  error_code: null,
  runtime: { name: "codex", version: "1" },
  reply_bytes: 0,
  created_at: AT,
  updated_at: AT,
  trigger,
});

const wakeRecord = (id: string, extra: Partial<WakeRecordWire> = {}): WakeRecordWire => ({
  id,
  event: "task_failed",
  subject: "t-1",
  notice: `Task ${id} failed.`,
  state: "handled",
  outcome: "replied",
  skip_reason: null,
  turn_id: null,
  anchor_sequence: 1,
  notify: true,
  seen: false,
  created_at: AT,
  ...extra,
});

interface Scenario {
  entries: ConversationWireEntry[];
  turn: ConversationWireTurn | null;
  wake: WakeRecordWire[];
  monitoring: MonitoringWire;
}

const MONITORING: MonitoringWire = { authority: "none", mode: "on", paused: [], unseen: [], epoch: "e1" };

/** A live daemon whose Global conversation and monitoring answers come from `scenario`, which a test may change. */
function daemon(scenario: Partial<Scenario> = {}) {
  const state: Scenario = { entries: [], turn: null, wake: [], monitoring: MONITORING, ...scenario };
  const fake = populate(new FakeDaemon());
  stubConversation(fake, "completed");
  fake.stub("conversations.get", () => ({
    authority: "none",
    target: { kind: "global" },
    entries: state.entries,
    more: false,
    next_after_sequence: state.entries.at(-1)?.sequence ?? 0,
    latest_sequence: state.entries.at(-1)?.sequence ?? 0,
    clear_generation: 0,
    turn: state.turn,
    epoch: "epoch-1",
    wake_records: state.wake,
    wake_records_more: false,
  }));
  fake.stub("monitoring.get", () => state.monitoring);
  fake.stub("monitoring.ack", { authority: "none", acked: 1 });
  return { fake, state };
}

async function mount(fake: FakeDaemon, target: RegExp | null = /Global orchestrator/) {
  const services = createServices({
    connector: fake,
    connection: { backoffMs: [5], requestTimeoutMs: 250 },
    data: { coalesceMs: 10 },
    sources: createFixtureSources(),
  });
  created.push(services);
  const user = userEvent.setup();
  render(
    <ServicesProvider services={services}>
      <WorkspaceView />
    </ServicesProvider>,
  );
  services.connection.start();
  await waitFor(() => expect(services.connection.getSnapshot().status).toBe("connected"));
  if (target) {
    const button = await screen.findByRole("button", { name: /Choose conversation target/ });
    await user.click(button);
    await user.click(screen.getByRole("radio", { name: target }));
  }
  return user;
}

const composer = () => screen.findByRole("textbox", { name: "Message Global orchestrator" });
const send = () => screen.getByRole("button", { name: "Send message to Global orchestrator" });

describe("Workspace monitoring", () => {
  it("workspace_monitoring_composer_is_not_blocked_while_a_wake_turn_runs", async () => {
    const { fake } = daemon({ turn: turn("w1", "wake"), entries: [entry(1, "w1", "user_message", "user", "Task t-1 failed.", "wake")] });
    const user = await mount(fake);
    await user.type(await composer(), "hello");
    expect(send()).toBeEnabled();
    expect(
      screen.getByText("The orchestrator is reviewing your work. Send a message or press Stop to interrupt it. It will check again later."),
    ).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Stop" })).toBeInTheDocument();
    expect(screen.queryByText(/Sending is disabled/)).not.toBeInTheDocument();
  });

  it("workspace_monitoring_stop_button_cancels_the_running_wake_turn", async () => {
    const { fake, state } = daemon({ turn: turn("w1", "wake"), entries: [entry(1, "w1", "user_message", "user", "Task t-1 failed.", "wake")] });
    fake.stub("conversations.cancel", () => {
      state.turn = { ...turn("w1", "wake"), state: "cancelled" };
      state.entries = [...state.entries, entry(2, "w1", "turn_cancelled", "system", "user_stop")];
      return { authority: "none", target: { kind: "global" }, turn: state.turn, cancel_applied: true, epoch: "epoch-2" };
    });
    const user = await mount(fake);
    const stop = await screen.findByRole("button", { name: "Stop" });
    await user.click(stop);
    await waitFor(() => expect(fake.callsTo("conversations.cancel")).toHaveLength(1));
    const params = fake.callsTo("conversations.cancel")[0]!.params as Record<string, unknown>;
    expect(params.turn_id).toBe("w1");
    expect(await screen.findByText("Stopped the background check. It will check again later.")).toBeInTheDocument();
    await waitFor(() =>
      expect(
        screen.queryByText("The orchestrator is reviewing your work. Send a message or press Stop to interrupt it. It will check again later."),
      ).not.toBeInTheDocument(),
    );
  });

  it("workspace_monitoring_banner_hides_stop_without_cancel_surface", async () => {
    const { fake } = daemon({ turn: turn("w1", "wake"), entries: [entry(1, "w1", "user_message", "user", "Task t-1 failed.", "wake")] });
    const services = createServices({
      connector: fake,
      connection: { backoffMs: [5], requestTimeoutMs: 250 },
      data: { coalesceMs: 10 },
      sources: createFixtureSources(),
    });
    created.push(services);
    const surfacesWithoutCancel = {
      ...services.surfaces,
      conversation: { ...services.surfaces.conversation, cancel: undefined },
    };
    const user = userEvent.setup();
    render(
      <ServicesProvider services={{ ...services, surfaces: surfacesWithoutCancel }}>
        <WorkspaceView />
      </ServicesProvider>,
    );
    services.connection.start();
    await waitFor(() => expect(services.connection.getSnapshot().status).toBe("connected"));
    const picker = await screen.findByRole("button", { name: /Choose conversation target/ });
    await user.click(picker);
    await user.click(screen.getByRole("radio", { name: /Global orchestrator/ }));
    expect(
      await screen.findByText("The orchestrator is reviewing your work. Send a message to interrupt it. It will check again later."),
    ).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Stop" })).not.toBeInTheDocument();
  });

  it("workspace_monitoring_composer_queues_while_a_user_turn_runs", async () => {
    const { fake } = daemon({ turn: turn("u1", "user"), entries: [entry(1, "u1", "user_message", "user", "hi")] });
    const user = await mount(fake);
    await user.type(await composer(), "hello");
    expect(screen.getByRole("button", { name: "Queue message to Global orchestrator" })).toBeEnabled();
    expect(screen.getByRole("button", { name: "Steer" })).toBeEnabled();
    expect(screen.getByRole("button", { name: "Interrupt turn" })).toBeInTheDocument();
    expect(screen.queryByText(/Sending is disabled/)).not.toBeInTheDocument();
  });

  it("workspace_monitoring_the_wake_opening_entry_is_event_lines_not_a_you_bubble", async () => {
    const { fake } = daemon({
      entries: [entry(1, "w1", "user_message", "user", "Task t-9 failed.", "wake"), entry(2, "w1", "reply_chunk", "orchestrator", "Retry it."), entry(3, "w1", "turn_completed", "system", "")],
    });
    await mount(fake);
    expect(await screen.findByText("Task t-9 failed.")).toBeInTheDocument();
    expect(screen.queryByText("You")).not.toBeInTheDocument();
    expect(screen.getAllByText("Update, not a reply to you").length).toBeGreaterThanOrEqual(2);
    expect(screen.getByText("Retry it.")).toBeInTheDocument();
  });

  it("workspace_monitoring_names_the_agent_only_on_the_latest_update", async () => {
    const { fake } = daemon({
      turn: { ...turn("w2", "wake"), state: "completed" },
      entries: [
        entry(1, "w1", "user_message", "user", "Task t-8 failed.", "wake"),
        entry(2, "w1", "reply_chunk", "orchestrator", "Older reply."),
        entry(3, "w1", "turn_completed", "system", ""),
        entry(4, "w2", "user_message", "user", "Task t-9 failed.", "wake"),
        entry(5, "w2", "reply_chunk", "orchestrator", "Retry it."),
        entry(6, "w2", "turn_completed", "system", ""),
      ],
    });
    await mount(fake);
    expect(await screen.findByText("Retry it.")).toBeInTheDocument();
    expect(screen.getAllByText("Update, not a reply to you · Codex 1")).toHaveLength(2);
    expect(screen.getAllByText("Update, not a reply to you")).toHaveLength(2);
  });

  it("workspace_monitoring_global_option_shows_the_badge_text_and_the_accessible_name", async () => {
    const { fake } = daemon({ monitoring: { ...MONITORING, unseen: [{ target: { kind: "global" }, count: 2 }] } });
    const user = await mount(fake, null);
    await waitFor(() => expect(fake.callsTo("monitoring.get").length).toBeGreaterThan(0));
    await user.click(await screen.findByRole("button", { name: /Choose conversation target/ }));
    const option = await screen.findByRole("radio", { name: "Global orchestrator, 2 new updates" });
    expect(option.closest("label")).toHaveTextContent("2 updates");
  });

  it("workspace_monitoring_a_new_notifying_record_announces_once_and_not_on_first_load", async () => {
    const { fake, state } = daemon({ wake: [wakeRecord("wake-1")] });
    const user = await mount(fake);
    await screen.findByText("Task wake-1 failed.");
    expect(screen.queryByText("New update from the orchestrator")).not.toBeInTheDocument();
    state.wake = [...state.wake, wakeRecord("wake-2")];
    await user.type(await composer(), "hello");
    await user.click(send());
    expect(await screen.findByText("New update from the orchestrator")).toBeInTheDocument();
    expect(screen.getAllByText("New update from the orchestrator")).toHaveLength(1);
  });

  it("wake_notice_links_a_task_event_to_its_task", async () => {
    const { fake } = daemon({
      wake: [
        wakeRecord("wake-task", { event: "task_failed", subject: "t-run", notice: "Task t-run failed." }),
        wakeRecord("wake-check", { event: "work_check", subject: "t-run", notice: "Checking on 1 active work units.", outcome: "replied" }),
      ],
    });
    await mount(fake);
    const failed = (await screen.findByText("Task t-run failed.")).closest(".ws-wake") as HTMLElement;
    const link = await within(failed).findByRole("link", { name: "Open task" });
    expect(link.getAttribute("href")).toBe("#/project/%2Frepos%2Falpha/task/t-run");
    const check = screen.getByText("Checking on 1 active work units.").closest(".ws-wake") as HTMLElement;
    expect(within(check).queryByRole("link")).toBeNull();
  });

  it("wake_notice_links_a_coordinator_report_to_its_task", async () => {
    const { fake } = daemon({
      wake: [
        wakeRecord("wake-coord", {
          event: "coordinator_report",
          subject: "r-0a1b2c",
          task_id: "t-run",
          notice: "The coordinator's work in alpha (p-3fa9c1d2): task t-run failed (request r-0a1b2c).",
        }),
      ],
    });
    await mount(fake);
    const notice = (await screen.findByText(/The coordinator's work in alpha/)).closest(".ws-wake") as HTMLElement;
    expect(await within(notice).findByRole("link", { name: "Open task" })).toHaveAttribute("href", "#/project/%2Frepos%2Falpha/task/t-run");
  });

  it("workspace_monitoring_acks_once_when_the_conversation_is_visible_with_unseen_updates", async () => {
    const { fake } = daemon({ wake: [wakeRecord("wake-1")], monitoring: { ...MONITORING, unseen: [{ target: { kind: "global" }, count: 1 }] } });
    await mount(fake);
    await screen.findByText("Task wake-1 failed.");
    await waitFor(() => expect(fake.callsTo("monitoring.ack")).toHaveLength(1), { timeout: 3000 });
    expect(fake.callsTo("monitoring.ack")[0]!.params).toMatchObject({ target: { kind: "global" } });
  });

  it("workspace_monitoring_shows_the_chip_for_global_and_for_a_workstream", async () => {
    const { fake } = daemon();
    const user = await mount(fake, null);
    await screen.findByRole("textbox", { name: "Message Global orchestrator" });
    await waitFor(() => expect(fake.callsTo("monitoring.get").length).toBeGreaterThan(0));
    await user.click(screen.getByRole("button", { name: "Conversation actions for Global orchestrator" }));
    expect(await screen.findByRole("button", { name: "Monitoring: on" })).toBeInTheDocument();
    await user.keyboard("{Escape}");
    await user.click(screen.getByRole("button", { name: /Choose conversation target/ }));
    await user.click(await screen.findByRole("radio", { name: /Session hardening orchestrator/ }));
    await user.click(screen.getByRole("button", { name: "Conversation actions for Session hardening orchestrator" }));
    expect(await screen.findByRole("button", { name: "Monitoring: on" })).toBeInTheDocument();
  });
});
