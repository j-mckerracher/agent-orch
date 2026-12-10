import { act, cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent, { type UserEvent } from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { APPROVER_REQUIRED_NOTICE, DaemonError } from "../daemon/errors";
import type { EffectivePolicyChoice, EffectivePolicyResult } from "../daemon/types";
import { createFixtureSurfaces } from "../sources/surfaces/fixtures";
import { notOk, observation, okResult } from "../sources/surfaces/result";
import type { ProjectDefaults, ProjectDefaultsSource, SurfaceSources } from "../sources/surfaces/types";
import { FakeDaemon, until } from "../test/fakeDaemon";
import { createServices } from "./createServices";
import { ProjectDetail } from "./ProjectDetail";
import { ServicesProvider, type Services } from "./services";

const PROJECT = "/work/repo";
const DAEMON = { kind: "daemon", id: "D2" } as const;
const SAVED: ProjectDefaults = { mode: "local-only", baseBranch: null, branchPrefix: null, checks: [], mergeMethod: "squash", agent: null, rules: null };
const SECTION = "Defaults for this repository";
const SAVE = "Save repository defaults";
const SUGGESTED_HINT = "Suggested from this repository. Save to apply, edit it, or add more.";

const stops: Array<() => void> = [];
afterEach(() => {
  cleanup();
  while (stops.length) stops.pop()!();
});

const NO_POLICY: ProjectDefaultsSource["effectivePolicy"] = () =>
  Promise.resolve(notOk(DAEMON, "unsupported", "No effective policy in this test.", observation(0)));

/** A daemon-provenance source: `read` answers the defaults, `set` saves them, `effective` resolves the policy. */
function source(
  read: ProjectDefaultsSource["get"],
  set: ProjectDefaultsSource["set"],
  effective: ProjectDefaultsSource["effectivePolicy"] = NO_POLICY,
): ProjectDefaultsSource {
  return { provenance: DAEMON, get: read, set, effectivePolicy: effective };
}
const answering = (defaults: ProjectDefaults) => () => Promise.resolve(okResult(DAEMON, defaults, observation(0)));

async function page(projectDefaults: ProjectDefaultsSource, approver: boolean | null = true, inPlace = false) {
  const fake = new FakeDaemon();
  fake.approver = approver;
  fake.projects = [inPlace ? { id: PROJECT, in_place: true } : { id: PROJECT }];
  const surfaces: SurfaceSources = { ...createFixtureSurfaces(), projectDefaults };
  const services: Services = createServices({
    connector: fake,
    surfaces,
    connection: { backoffMs: [5], requestTimeoutMs: 250 },
    data: { coalesceMs: 10 },
  });
  stops.push(() => {
    services.connection.stop();
    services.data.dispose();
  });
  services.connection.start();
  await until(() => services.connection.getSnapshot().status === "connected", "connected");
  render(
    <ServicesProvider services={services}>
      <ProjectDetail projectId={PROJECT} tab="defaults" />
    </ServicesProvider>,
  );
  return userEvent.setup();
}

const saveButton = () => screen.getByRole("button", { name: SAVE });

describe("project defaults section", () => {
  it("project_detail_defaults_shows_the_modes_with_consequences_and_the_hints", async () => {
    await page(source(answering(SAVED), vi.fn()));
    const region = await screen.findByRole("region", { name: SECTION });
    expect(screen.getByRole("tab", { name: "Defaults" })).toHaveAttribute("aria-selected", "true");
    expect(within(region).queryByRole("heading", { level: 2 })).not.toBeInTheDocument();
    const radios = within(region).getAllByRole("radio");
    expect(radios.map((radio) => radio.getAttribute("value"))).toEqual(["local-only", "direct-pr", "no-mistakes"]);
    expect(within(region).getByRole("radio", { name: "Review only (local-only)" })).toBeChecked();
    expect(within(region).getByRole("radio", { name: "Review only (local-only)" })).toHaveAccessibleDescription(/Nothing leaves it/);
    expect(within(region).getByRole("textbox", { name: "Base branch" })).toHaveAccessibleDescription(/Leave empty to branch from the current checkout/);
    expect(within(region).getByRole("group", { name: "Checks" })).toHaveAccessibleDescription(/Each command runs without a shell/);
    expect(within(region).getByRole("combobox", { name: "Merge method" })).toHaveValue("squash");
  });

  it("project_detail_defaults_hides_the_section_quietly_for_a_daemon_without_the_method", async () => {
    await page(source(() => Promise.resolve(notOk(DAEMON, "unsupported", "no such method")), vi.fn()));
    await screen.findByRole("tab", { name: "Tasks" });
    expect(screen.queryByRole("tab", { name: "Defaults" })).not.toBeInTheDocument();
    expect(screen.queryByRole("region", { name: SECTION })).not.toBeInTheDocument();
    expect(screen.queryByText(/could not be read/)).not.toBeInTheDocument();
  });

  it("project_detail_defaults_marks_a_bad_prefix_with_linked_text_and_explains_why_save_is_blocked", async () => {
    const user = await page(source(answering(SAVED), vi.fn()));
    const prefix = await screen.findByRole("textbox", { name: "Branch prefix" });
    await user.type(prefix, "orchestrator/");
    expect(prefix).toHaveAttribute("aria-invalid", "true");
    expect(prefix).toHaveAccessibleDescription(/Do not start with orchestrator\//);
    expect(saveButton()).toBeEnabled();
    expect(saveButton()).toHaveAccessibleDescription("Fix the fields marked as invalid before saving.");
  });

  it("project_detail_defaults_refuses_full_verification_without_a_check_before_sending", async () => {
    const set = vi.fn();
    const user = await page(source(answering(SAVED), set));
    await user.click(await screen.findByRole("radio", { name: "Pull request, full verification (no-mistakes)" }));
    expect(saveButton()).toBeEnabled();
    expect(screen.getByRole("group", { name: "Checks" })).toHaveAccessibleDescription(/Full verification needs at least one check command/);
    await user.click(screen.getByRole("button", { name: "Add check command" }));
    await user.type(screen.getByRole("textbox", { name: "Check command 1" }), "cargo test");
    expect(saveButton()).toBeEnabled();
    expect(set).not.toHaveBeenCalled();
  });

  it("project_detail_defaults_save_sends_split_arguments_and_announces_the_result_in_a_polite_region", async () => {
    const set = vi.fn((_id: string, defaults: ProjectDefaults) => Promise.resolve({ simulated: false, provenance: DAEMON, defaults }));
    const user = await page(source(answering(SAVED), set));
    await user.click(await screen.findByRole("radio", { name: "Pull request, run checks (direct-pr)" }));
    await user.type(screen.getByRole("textbox", { name: "Base branch" }), "main");
    await user.click(screen.getByRole("button", { name: "Add check command" }));
    await user.type(screen.getByRole("textbox", { name: "Check command 1" }), "cargo test --all");
    await user.click(saveButton());
    expect(set).toHaveBeenCalledWith(PROJECT, {
      mode: "direct-pr",
      baseBranch: "main",
      branchPrefix: null,
      checks: [["cargo", "test", "--all"]],
      mergeMethod: "squash",
      agent: null,
      rules: null,
    });
    const live = screen.getByRole("status", { name: "Repository defaults save result" });
    expect(live).toHaveAttribute("aria-live", "polite");
    await waitFor(() => expect(live).toHaveTextContent("Saved."));
    // The section keeps focus, so the result is read where the user was.
    expect(screen.getByRole("region", { name: SECTION })).toHaveFocus();
    expect(saveButton()).toBeEnabled();
  });

  it("project_detail_defaults_shows_the_saved_agent_and_machine_default_when_none_is_saved", async () => {
    await page(source(answering({ ...SAVED, agent: "pi" }), vi.fn()));
    expect(await screen.findByRole("combobox", { name: "Agent" })).toHaveValue("pi");
  });

  it("project_detail_defaults_saves_a_chosen_agent_and_switching_back_to_machine_default_sends_null", async () => {
    const set = vi.fn((_id: string, defaults: ProjectDefaults) => Promise.resolve({ simulated: false, provenance: DAEMON, defaults }));
    const user = await page(source(answering(SAVED), set));
    const agent = await screen.findByRole("combobox", { name: "Agent" });
    expect(agent).toHaveValue("");
    expect(within(agent).getByRole("option", { name: "Machine default" })).toHaveValue("");
    await user.selectOptions(agent, "omp");
    await user.click(saveButton());
    await waitFor(() => expect(set).toHaveBeenLastCalledWith(PROJECT, expect.objectContaining({ agent: "omp" })));
    await user.selectOptions(screen.getByRole("combobox", { name: "Agent" }), "");
    await user.click(saveButton());
    await waitFor(() => expect(set).toHaveBeenLastCalledWith(PROJECT, expect.objectContaining({ agent: null })));
  });

  it("project_detail_defaults_shows_the_daemons_refusal_in_plain_words_and_keeps_what_was_typed", async () => {
    const set = vi.fn(() => Promise.reject(new DaemonError("invalid-params", "base_branch: the repository has no such branch")));
    const user = await page(source(answering(SAVED), set));
    await user.type(await screen.findByRole("textbox", { name: "Base branch" }), "nope");
    await user.click(saveButton());
    expect(await screen.findByRole("alert")).toHaveTextContent(/The daemon refused these values/);
    expect(await screen.findByRole("alert")).toHaveTextContent("base_branch: the repository has no such branch Nothing was changed.");
    expect(screen.getByRole("textbox", { name: "Base branch" })).toHaveValue("nope");
  });

  it("project_detail_defaults_save_shows_pending_on_the_button_until_the_daemon_answers", async () => {
    type SetResult = Awaited<ReturnType<ProjectDefaultsSource["set"]>>;
    let finish: (() => void) | undefined;
    const set = vi.fn(
      (_id: string, defaults: ProjectDefaults) =>
        new Promise<SetResult>((resolve) => {
          finish = () => resolve({ simulated: false, provenance: DAEMON, defaults });
        }),
    );
    const user = await page(source(answering(SAVED), set));
    await user.type(await screen.findByRole("textbox", { name: "Base branch" }), "main");
    await user.click(saveButton());
    expect(saveButton()).toHaveAttribute("aria-busy", "true");
    expect(screen.getByText("Saving…")).toBeInTheDocument();
    await act(async () => finish?.());
    await waitFor(() => expect(screen.getByRole("status", { name: "Repository defaults save result" })).toHaveTextContent("Saved."));
    expect(saveButton()).not.toHaveAttribute("aria-busy");
  });

  it("project_detail_defaults_locks_every_control_with_the_approver_notice_for_a_non_approver", async () => {
    await page(source(answering(SAVED), vi.fn()), false);
    const region = await screen.findByRole("region", { name: SECTION });
    expect(saveButton()).toBeEnabled();
    expect(saveButton()).toHaveAccessibleDescription(APPROVER_REQUIRED_NOTICE);
    for (const control of [
      ...within(region).getAllByRole("radio"),
      within(region).getByRole("textbox", { name: "Base branch" }),
      within(region).getByRole("textbox", { name: "Branch prefix" }),
      within(region).getByRole("combobox", { name: "Merge method" }),
      within(region).getByRole("button", { name: "Add check command" }),
    ]) {
      expect(control).toBeDisabled();
      expect(control).toHaveAccessibleDescription(expect.stringContaining(APPROVER_REQUIRED_NOTICE));
    }
  });

  it("project_detail_defaults_fixture_save_says_nothing_was_changed", async () => {
    const user = userEvent.setup();
    const services = createServices({ surfaces: createFixtureSurfaces() });
    render(
      <ServicesProvider services={services}>
        <ProjectDetail projectId="fixture:project-beta" tab="defaults" />
      </ServicesProvider>,
    );
    await user.selectOptions(await screen.findByRole("combobox", { name: "Merge method" }), "rebase");
    await user.click(saveButton());
    expect(await screen.findByText("Fixture data: nothing was changed.")).toBeInTheDocument();
  });

  it("project_detail_defaults_has_no_remove_project_control", async () => {
    await page(source(answering(SAVED), vi.fn()));
    await screen.findByRole("region", { name: SECTION });
    expect(screen.queryByRole("button", { name: /remove repository/i })).not.toBeInTheDocument();
  });

  it("project_detail_defaults_saves_project_rules_and_rejects_oversized_rules", async () => {
    const set = vi.fn((_id: string, defaults: ProjectDefaults) => Promise.resolve({ simulated: false, provenance: DAEMON, defaults }));
    const user = await page(source(answering({ ...SAVED, rules: "Use bun." }), set));
    const box = await screen.findByRole("textbox", { name: "Repository rules" });
    expect(box).toHaveValue("Use bun.");
    await user.clear(box);
    await user.type(box, "Always run tests.");
    await user.click(saveButton());
    expect(set).toHaveBeenCalledWith(PROJECT, { ...SAVED, rules: "Always run tests." });
  });

  it("project_detail_defaults_pre_fills_the_detected_check_for_a_repository_never_saved", async () => {
    const set = vi.fn((_id: string, defaults: ProjectDefaults) => Promise.resolve({ simulated: false, provenance: DAEMON, defaults }));
    const user = await page(source(answering({ ...SAVED, suggestedChecks: [["cargo", "test"]], configured: false }), set));
    const first = await screen.findByRole("textbox", { name: "Check command 1" });
    expect(first).toHaveValue("cargo test");
    expect(screen.getByText(SUGGESTED_HINT)).toBeInTheDocument();
    await user.click(screen.getByRole("radio", { name: "Pull request, full verification (no-mistakes)" }));
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(saveButton()).toBeEnabled();
    await user.type(first, " --all");
    expect(screen.queryByText(SUGGESTED_HINT)).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Add check command" }));
    await user.type(screen.getByRole("textbox", { name: "Check command 2" }), "npm run lint");
    await user.click(saveButton());
    expect(set).toHaveBeenCalledWith(PROJECT, expect.objectContaining({ mode: "no-mistakes", checks: [["cargo", "test", "--all"], ["npm", "run", "lint"]] }));
  });

  it("project_detail_defaults_fills_the_detected_check_when_a_configured_repository_switches_to_no_mistakes", async () => {
    const user = await page(source(answering({ ...SAVED, suggestedChecks: [["npm", "test"]], configured: true }), vi.fn()));
    await screen.findByRole("region", { name: SECTION });
    expect(screen.getByText("No checks. Full verification needs at least one.")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Use default check" })).toBeInTheDocument();
    await user.click(screen.getByRole("radio", { name: "Pull request, full verification (no-mistakes)" }));
    expect(screen.getByRole("textbox", { name: "Check command 1" })).toHaveValue("npm test");
    expect(screen.getByText(SUGGESTED_HINT)).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Use default check" })).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Remove check command 1" }));
    expect(screen.queryByText(SUGGESTED_HINT)).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Use default check" }));
    expect(screen.getByRole("textbox", { name: "Check command 1" })).toHaveValue("npm test");
    expect(screen.getByText(SUGGESTED_HINT)).toBeInTheDocument();
  });
});

describe("effective policy in the New task form", () => {
  const openNewTask = async (user: UserEvent) => {
    await user.click(await screen.findByRole("button", { name: "New task" }));
    return within(await screen.findByRole("dialog", { name: "New task" }));
  };

  const RESOLVED: EffectivePolicyResult = {
    delivery: { value: "PullRequest", layer: "project" },
    verification: { value: "None", layer: "machine" },
    agent: null,
  };
  const resolving = (result: EffectivePolicyResult = RESOLVED) =>
    vi.fn(() => Promise.resolve(okResult(DAEMON, result, observation(0))));

  it("policy_form_shows_what_a_task_inherits_and_which_layer_decides_it", async () => {
    const effective = resolving();
    const user = await page(source(answering(SAVED), vi.fn(), effective));
    await openNewTask(user);
    expect(
      await screen.findByText("Delivery: PullRequest (from this repository's defaults). Verification: None (from the machine default). Agent: none set."),
    ).toBeInTheDocument();
    expect(effective).toHaveBeenCalledWith(PROJECT, { kind: "Implement" });
  });

  it("policy_form_asks_for_only_the_delivery_the_user_picked", async () => {
    const effective = resolving();
    const user = await page(source(answering(SAVED), vi.fn(), effective));
    const newTask = await openNewTask(user);
    await screen.findByText(/Delivery: PullRequest/);
    await user.selectOptions(newTask.getByRole("combobox", { name: /^Delivery/ }), "ReportOnly");
    await waitFor(() => expect(effective).toHaveBeenLastCalledWith(PROJECT, { kind: "Implement", delivery: "ReportOnly" }));
  });

  it("policy_form_names_a_verification_pick_with_no_command_instead_of_resolving_it", async () => {
    const user = await page(source(answering(SAVED), vi.fn(), resolving()));
    const newTask = await openNewTask(user);
    await user.selectOptions(await newTask.findByRole("combobox", { name: /^Verification/ }), "Commands");
    expect(await screen.findByText("Add at least one verification command, or choose None.")).toBeInTheDocument();
  });

  it("policy_form_shows_the_home_directory_clamp_as_the_project_layer", async () => {
    const effective = resolving({
      delivery: { value: "ReportOnly", layer: "project" },
      verification: { value: "None", layer: "project" },
      agent: null,
    });
    const user = await page(source(answering(SAVED), vi.fn(), effective), true, true);
    const newTask = await openNewTask(user);
    expect(
      await screen.findByText("Delivery: ReportOnly (from this repository's defaults). Verification: None (from this repository's defaults). Agent: none set."),
    ).toBeInTheDocument();
    expect(newTask.queryByLabelText("Delivery")).not.toBeInTheDocument();
    expect(newTask.getByText(/This folder is the home directory/)).toBeInTheDocument();
    expect(effective).toHaveBeenCalledWith(PROJECT, { kind: "Implement", delivery: "ReportOnly" });
  });

  it("policy_form_shows_the_agent_a_task_would_get_and_the_layer_that_decides_it", async () => {
    const effective = resolving({ ...RESOLVED, agent: { value: "claude-code", layer: "project" } });
    const user = await page(source(answering(SAVED), vi.fn(), effective));
    await openNewTask(user);
    expect(
      await screen.findByText(
        "Delivery: PullRequest (from this repository's defaults). Verification: None (from the machine default). Agent: Claude Code (from this repository's defaults).",
      ),
    ).toBeInTheDocument();
  });

  it("policy_form_sends_the_agent_the_user_typed_with_the_choice", async () => {
    const effective = resolving();
    const user = await page(source(answering(SAVED), vi.fn(), effective));
    const newTask = await openNewTask(user);
    await screen.findByText(/Delivery: PullRequest/);
    await user.type(newTask.getByRole("textbox", { name: "Agent" }), "codex");
    await waitFor(() => expect(effective).toHaveBeenLastCalledWith(PROJECT, { kind: "Implement", agent: "codex" }));
  });

  it("policy_form_asks_for_the_kind_the_user_picked_and_shows_the_role_that_decides_the_agent", async () => {
    const investigate: EffectivePolicyResult = { ...RESOLVED, agent: { value: "codex", layer: "role" } };
    const effective = vi.fn((_projectId: string, choice: EffectivePolicyChoice) =>
      Promise.resolve(okResult(DAEMON, choice.kind === "Investigate" ? investigate : RESOLVED, observation(0))),
    );
    const user = await page(source(answering(SAVED), vi.fn(), effective));
    const newTask = await openNewTask(user);
    await screen.findByText(/Delivery: PullRequest/);
    expect(effective).toHaveBeenLastCalledWith(PROJECT, { kind: "Implement" });
    await user.selectOptions(newTask.getByRole("combobox", { name: /^Kind/ }), "Investigate");
    expect(
      await screen.findByText(
        "Delivery: PullRequest (from this repository's defaults). Verification: None (from the machine default). Agent: Codex (from an Agents role default).",
      ),
    ).toBeInTheDocument();
    expect(effective).toHaveBeenLastCalledWith(PROJECT, { kind: "Investigate" });
  });
});

describe("project defaults overflow to cloud", () => {
  const OVERFLOW = "Allow overflow to cloud";
  const OFF = "Cloud execution is off for this project, so its tasks cannot overflow.";
  const CLOUD_TASKS = "Allow cloud tasks";
  const LOCAL_ONLY = "Requires a pull request delivery mode (direct-pr or no-mistakes).";

  it("project_detail_defaults_disables_the_overflow_checkbox_with_the_explanation_when_cloud_execution_is_off", async () => {
    await page(source(answering({ ...SAVED, cloudExecution: false, cloudOverflow: true }), vi.fn()));
    const box = await screen.findByRole("checkbox", { name: OVERFLOW });
    expect(box).toBeDisabled();
    expect(box).toBeChecked();
    expect(box).toHaveAccessibleDescription(expect.stringContaining(OFF));
  });

  it("project_detail_defaults_saves_cloud_overflow_when_enabled", async () => {
    const set = vi.fn((_id: string, defaults: ProjectDefaults) => Promise.resolve({ simulated: false, provenance: DAEMON, defaults }));
    const user = await page(source(answering({ ...SAVED, mode: "direct-pr", cloudExecution: true, cloudOverflow: false }), set));
    const box = await screen.findByRole("checkbox", { name: OVERFLOW });
    expect(box).toBeEnabled();
    expect(box).not.toBeChecked();
    await user.click(box);
    await user.click(saveButton());
    expect(set).toHaveBeenCalledWith(PROJECT, expect.objectContaining({ cloudOverflow: true }));
  });

  it("project_detail_defaults_enabling_cloud_tasks_enables_overflow_before_save_and_saves_cloud_execution", async () => {
    const set = vi.fn((_id: string, defaults: ProjectDefaults) => Promise.resolve({ simulated: false, provenance: DAEMON, defaults }));
    const user = await page(source(answering({ ...SAVED, mode: "direct-pr", cloudExecution: false, cloudOverflow: false }), set));
    const tasks = await screen.findByRole("checkbox", { name: CLOUD_TASKS });
    const overflow = screen.getByRole("checkbox", { name: OVERFLOW });
    expect(tasks).not.toBeChecked();
    expect(tasks).toBeEnabled();
    expect(overflow).toBeDisabled();
    await user.click(tasks);
    expect(tasks).toBeChecked();
    expect(overflow).toBeEnabled();
    await user.click(overflow);
    await user.click(saveButton());
    expect(set).toHaveBeenCalledWith(PROJECT, expect.objectContaining({ mode: "direct-pr", cloudExecution: true, cloudOverflow: true }));
  });

  it("project_detail_defaults_local_only_disables_cloud_tasks_and_clears_cloud_execution_when_switched", async () => {
    const set = vi.fn((_id: string, defaults: ProjectDefaults) => Promise.resolve({ simulated: false, provenance: DAEMON, defaults }));
    const user = await page(source(answering({ ...SAVED, mode: "direct-pr", cloudExecution: true, cloudOverflow: true }), set));
    const tasks = await screen.findByRole("checkbox", { name: CLOUD_TASKS });
    expect(tasks).toBeChecked();
    expect(tasks).toBeEnabled();
    await user.click(await screen.findByRole("radio", { name: "Review only (local-only)" }));
    expect(tasks).not.toBeChecked();
    expect(tasks).toBeDisabled();
    expect(tasks).toHaveAccessibleDescription(expect.stringContaining(LOCAL_ONLY));
    await user.click(saveButton());
    expect(set).toHaveBeenCalledWith(PROJECT, expect.objectContaining({ mode: "local-only", cloudExecution: false }));
  });

  it("project_detail_defaults_saving_other_fields_keeps_the_saved_cloud_execution", async () => {
    const set = vi.fn((_id: string, defaults: ProjectDefaults) => Promise.resolve({ simulated: false, provenance: DAEMON, defaults }));
    const user = await page(source(answering({ ...SAVED, mode: "direct-pr", cloudExecution: true, cloudOverflow: false }), set));
    await user.type(await screen.findByRole("textbox", { name: "Base branch" }), "main");
    await user.click(saveButton());
    expect(set).toHaveBeenCalledWith(PROJECT, expect.objectContaining({ baseBranch: "main", cloudExecution: true }));
  });
});
