import { cleanup, screen, waitFor, within } from "@testing-library/react";
import userEvent, { type UserEvent } from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";
import { APPROVER_REQUIRED_NOTICE } from "../../../daemon/errors";
import type {
  RetentionSettings as RetentionWire,
  SettingsWire,
  StorageCleanupReport,
  StoragePreviewReport,
  StorageUsageReport,
} from "../../../daemon/types";
import { createFixtureSurfaces } from "../../../sources/surfaces/fixtures";
import { FakeDaemon, until } from "../../../test/fakeDaemon";
import { renderSettingsPage } from "../../../test/settingsPage";
import { createServices } from "../../createServices";

const KB = 1024;
const MB = KB * 1024;
const GB = MB * 1024;
const NOW = Date.UTC(2026, 10, 25);

const RETENTION: RetentionWire = {
  transcript_days: 90,
  activity_days: 14,
  decision_log_days: 180,
  session_handoffs_keep: 5,
  brief_versions_keep: 10,
  finished_task_days: 90,
  idle_deps_days: 7,
  idle_worktree_days: 30,
  database_cap_mb: 250,
  max_live_sessions: 4,
  session_idle_minutes: 30,
};

const OPEN: SettingsWire = {
  load: { cpu_percent: 80, memory_percent: 85, disk_percent: 90 },
  gate: { state: "open", hold: null, meters: [] },
  feed: "sampler",
  retention: RETENTION,
};

const USAGE: StorageUsageReport = {
  measured_at_ms: NOW,
  database_bytes: 4 * MB,
  task_status_bytes: Math.round(6.4 * MB),
  worktrees_bytes: Math.round(3.7 * GB),
  by_kind: [{ kind: "conversation_entries", label: "Conversation messages", bytes: MB, rows: 3120 }],
  by_orchestrator: [{ target_kind: "global", target_id: null, label: "Global orchestrator", bytes: 900 * KB, entries: 1400 }],
  worktrees_by_repo: [
    { project_id: "/work/alpha", project_name: "alpha", total_bytes: Math.round(3.7 * GB), deps_bytes: Math.round(3.4 * GB), slot_count: 6, idle_slot_count: 4 },
  ],
  cap_mb: 250,
  cap_exceeded_protected_only: false,
};

const PREVIEW: StoragePreviewReport = {
  total_estimated_bytes: 2 * MB,
  items: [
    {
      kind: "conversation_entries",
      label: "Conversation messages",
      rows_to_remove: 900,
      estimated_bytes: 2 * MB,
      summary: "This removes about 2 MB of messages older than 30 days.",
    },
  ],
};

const CLEANUP: StorageCleanupReport = {
  ran_at_ms: NOW,
  freed_database_bytes: 0,
  freed_task_status_bytes: 0,
  freed_worktree_bytes: Math.round(1.5 * GB),
  transcript_rows_removed: 340,
  activity_rows_removed: 0,
  decision_rows_removed: 0,
  handoffs_removed: 0,
  brief_versions_removed: 0,
  knowledge_versions_removed: 0,
  tasks_pruned: 0,
  deps_dirs_removed: 4,
  worktree_slots_removed: 2,
  vacuumed: false,
};

const stops: Array<() => void> = [];
afterEach(() => {
  cleanup();
  while (stops.length) stops.pop()!();
});

interface Options {
  approver?: boolean;
  /** False answers `settings.get` without a retention group, as an older daemon does. */
  retention?: boolean;
  usage?: StorageUsageReport;
}

/** The Storage page on a connected daemon whose settings and storage methods answer like the real one. */
async function storagePage({ approver = true, retention = true, usage = USAGE }: Options = {}) {
  const fake = new FakeDaemon();
  fake.approver = approver;
  let settings: SettingsWire = retention ? OPEN : { ...OPEN, retention: undefined };
  fake.stub("settings.get", () => settings);
  fake.stub("settings.set", (params: Record<string, unknown>) => {
    settings = { ...settings, retention: params.retention as RetentionWire };
    return settings;
  });
  fake.stub("storage.usage", usage);
  fake.stub("storage.usage.refresh", usage);
  fake.stub("storage.preview", PREVIEW);
  fake.stub("storage.cleanup", CLEANUP);
  const services = createServices({ connector: fake, connection: { backoffMs: [5], requestTimeoutMs: 250 }, data: { coalesceMs: 10 } });
  stops.push(() => {
    services.connection.stop();
    services.data.dispose();
  });
  services.connection.start();
  await until(() => services.connection.getSnapshot().status === "connected", "connected");
  renderSettingsPage(services, "storage");
  return { fake, user: userEvent.setup() };
}

const save = (user: UserEvent) => user.click(screen.getByRole("button", { name: "Save storage settings" }));

describe("Storage section", () => {
  it("shows_use_now_by_record_kind_by_orchestrator_and_by_repository_with_dependency_folders_apart", async () => {
    await storagePage();
    expect(await screen.findByText("Database: 4.0 MB. Size limit 250 MB.")).toBeInTheDocument();
    expect(screen.getByText("Task status files: 6.4 MB.")).toBeInTheDocument();
    expect(screen.getByText("Worktrees: 3.7 GB.")).toBeInTheDocument();
    expect(within(screen.getByRole("list", { name: "Use by record kind" })).getByText("Conversation messages: 1.0 MB, 3120 rows.")).toBeInTheDocument();
    expect(within(screen.getByRole("list", { name: "Use by orchestrator" })).getByText("Global orchestrator: 900 KB, 1400 entries.")).toBeInTheDocument();
    expect(
      within(screen.getByRole("list", { name: "Worktrees by repository" })).getByText("alpha: 3.7 GB in 6 slots, 4 idle. Dependency and build folders: 3.4 GB."),
    ).toBeInTheDocument();
  });

  it("says_when_the_database_is_over_its_limit_only_because_of_protected_rows", async () => {
    await storagePage({ usage: { ...USAGE, cap_exceeded_protected_only: true } });
    expect(
      await screen.findByText("Over the size limit, but only decisions and handoffs are left, so nothing more was removed."),
    ).toBeInTheDocument();
  });

  it("refresh_reads_the_figures_again_through_storage_usage_refresh", async () => {
    const { fake, user } = await storagePage();
    await user.click(await screen.findByRole("button", { name: "Refresh figures" }));
    await waitFor(() => expect(fake.callsTo("storage.usage.refresh")).toHaveLength(1));
  });

  it("a_longer_period_saves_without_a_preview", async () => {
    const { fake, user } = await storagePage();
    await user.selectOptions(await screen.findByRole("combobox", { name: "Agent activity kept" }), "30 days");
    await save(user);
    await waitFor(() => expect(fake.callsTo("settings.set")).toHaveLength(1));
    expect(fake.callsTo("settings.set")[0]!.params).toMatchObject({ retention: { ...RETENTION, activity_days: 30 } });
    expect(fake.callsTo("storage.preview")).toHaveLength(0);
    expect(await screen.findByText("Saved. Removal follows these settings from the next cleanup pass.")).toBeInTheDocument();
  });

  it("a_shorter_period_shows_the_preview_and_saves_only_after_confirmation", async () => {
    const { fake, user } = await storagePage();
    await user.selectOptions(await screen.findByRole("combobox", { name: "Conversation messages kept" }), "30 days");
    await save(user);
    await waitFor(() => expect(fake.callsTo("storage.preview")).toHaveLength(1));
    expect(fake.callsTo("storage.preview")[0]!.params).toEqual({ retention: { ...RETENTION, transcript_days: 30 } });
    expect(await screen.findByText("This removes about 2 MB of messages older than 30 days.")).toBeInTheDocument();
    expect(fake.callsTo("settings.set")).toHaveLength(0);
    await user.click(screen.getByRole("button", { name: "Confirm and save" }));
    await waitFor(() => expect(fake.callsTo("settings.set")).toHaveLength(1));
    expect(fake.callsTo("settings.set")[0]!.params).toMatchObject({ retention: { transcript_days: 30 } });
  });

  it("cancelling_the_preview_saves_nothing_and_keeps_the_saved_period", async () => {
    const { fake, user } = await storagePage();
    await user.selectOptions(await screen.findByRole("combobox", { name: "Conversation messages kept" }), "30 days");
    await save(user);
    expect(await screen.findByText("This removes about 2 MB of messages older than 30 days.")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Cancel" }));
    expect(screen.queryByText("This removes about 2 MB of messages older than 30 days.")).not.toBeInTheDocument();
    expect(fake.callsTo("settings.set")).toHaveLength(0);
  });

  it("clean_up_now_runs_storage_cleanup_and_reports_what_was_freed", async () => {
    const { fake, user } = await storagePage();
    await user.click(await screen.findByRole("button", { name: "Clean up now" }));
    await waitFor(() => expect(fake.callsTo("storage.cleanup")).toHaveLength(1));
    expect(fake.callsTo("storage.cleanup")[0]!.params).toEqual({});
    expect(await screen.findByText("Freed 1.5 GB. Removed 340 messages, 4 dependency folders, 2 worktree slots.")).toBeInTheDocument();
  });

  it("a_clean_up_that_removed_only_replaced_document_versions_says_so", async () => {
    const { fake, user } = await storagePage();
    fake.stub("storage.cleanup", {
      ...CLEANUP,
      freed_worktree_bytes: 0,
      transcript_rows_removed: 0,
      deps_dirs_removed: 0,
      worktree_slots_removed: 0,
      knowledge_versions_removed: 2,
    });
    await user.click(await screen.findByRole("button", { name: "Clean up now" }));
    expect(await screen.findByText("Freed 0 bytes. Removed 2 replaced document versions.")).toBeInTheDocument();
  });

  it("a_person_who_is_not_the_approver_can_neither_save_nor_clean_up", async () => {
    const { fake, user } = await storagePage({ approver: false });
    expect(await screen.findByRole("button", { name: "Clean up now" })).toBeDisabled();
    await save(user);
    expect(await screen.findByText(APPROVER_REQUIRED_NOTICE)).toBeInTheDocument();
    expect(fake.callsTo("settings.set")).toHaveLength(0);
  });

  it("enter_in_a_number_box_saves_the_retention_like_the_save_button", async () => {
    const { fake, user } = await storagePage();
    const input = await screen.findByRole("spinbutton", { name: "Stop an idle session after (minutes)" });
    await user.clear(input);
    await user.type(input, "10{Enter}");
    await waitFor(() => expect(fake.callsTo("settings.set")).toHaveLength(1));
    expect(fake.callsTo("settings.set")[0]!.params).toMatchObject({ retention: { session_idle_minutes: 10 } });
  });

  it("a_number_outside_its_limit_is_refused_before_saving", async () => {
    const { fake, user } = await storagePage();
    const input = await screen.findByRole("spinbutton", { name: "Live orchestrator sessions at most" });
    await user.clear(input);
    await user.type(input, "17");
    await save(user);
    expect(await screen.findByText("Enter a whole number from 1 to 16.")).toBeInTheDocument();
    expect(fake.callsTo("settings.set")).toHaveLength(0);
  });

  it("an_older_daemon_without_retention_says_so_and_offers_no_retention_controls", async () => {
    await storagePage({ retention: false });
    expect(await screen.findByText("The daemon does not send storage settings, so they cannot be changed here.")).toBeInTheDocument();
    expect(screen.queryByRole("combobox", { name: "Conversation messages kept" })).not.toBeInTheDocument();
  });

  it("the_fixture_previews_then_says_nothing_was_saved_and_cleans_up_nothing", async () => {
    const user = userEvent.setup();
    const services = createServices({ surfaces: createFixtureSurfaces() });
    renderSettingsPage(services, "storage");
    await user.click(await screen.findByRole("button", { name: "Clean up now" }));
    expect(await screen.findByText("Fixture data: nothing was removed.")).toBeInTheDocument();
    await user.selectOptions(screen.getByRole("combobox", { name: "Conversation messages kept" }), "30 days");
    await save(user);
    await user.click(await screen.findByRole("button", { name: "Confirm and save" }));
    expect(await screen.findByText("Fixture data: nothing was saved.")).toBeInTheDocument();
  });
});
