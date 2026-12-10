import { afterEach, describe, expect, it } from "vitest";
import { ConnectionManager } from "../../daemon/connection";
import { IdempotencyTracker } from "../../daemon/idempotency";
import { DaemonError } from "../../daemon/errors";
import { ALL_CAPABILITIES, type ProjectDefaultsWire } from "../../daemon/types";
import { FakeDaemon, until } from "../../test/fakeDaemon";
import { FIXTURE_PROJECT_DEFAULTS, createFixtureSurfaces } from "./fixtures";
import {
  MAX_RULES_BYTES,
  NO_CHECKS_ERROR,
  PREFIX_ERROR,
  RULES_CONTROL_CHAR_ERROR,
  RULES_TOO_LONG_ERROR,
  commandsOf,
  createLiveProjectDefaults,
  defaultsOf,
  draftOf,
  isSafeBranchName,
  isSafePrefix,
  isUsingSuggestedChecks,
  saveFailureText,
  splitCommand,
  validateDraft,
  type DefaultsDraft,
} from "./projectDefaults";
import type { ProjectDefaults } from "./types";

const PROJECT = "/work/repo";
const WIRE: ProjectDefaultsWire = {
  mode: "direct-pr",
  base_branch: "main",
  branch_prefix: "moa/",
  checks: [["cargo", "test"]],
  merge_method: "squash",
  agent: null,
};
const DRAFT: DefaultsDraft = { mode: "direct-pr", baseBranch: "", branchPrefix: "", checks: ["cargo test"], mergeMethod: "squash", agent: "", rules: "" };
const SAVED_EMPTY: ProjectDefaults = { mode: "local-only", baseBranch: null, branchPrefix: null, checks: [], mergeMethod: "squash", agent: null, rules: null };

const stops: Array<() => void> = [];
afterEach(() => {
  while (stops.length) stops.pop()!();
});

async function liveSource(fake: FakeDaemon, start = true) {
  const connection = new ConnectionManager({ connector: fake, backoffMs: [5], requestTimeoutMs: 100 });
  stops.push(() => connection.stop());
  if (start) {
    connection.start();
    await until(() => connection.getSnapshot().status === "connected", "connected");
  }
  return createLiveProjectDefaults(connection, { kind: "daemon", id: "D2", methods: ["projects.get_defaults"] }, new IdempotencyTracker(), () => 0);
}

describe("project defaults checks", () => {
  it("project_defaults_split_a_command_on_white_space_only_without_shell_parsing", () => {
    expect(splitCommand("  cargo   test --all ")).toEqual(["cargo", "test", "--all"]);
    expect(splitCommand(`sh -c "echo $HOME; rm x"`)).toEqual(["sh", "-c", `"echo`, "$HOME;", "rm", `x"`]);
    expect(commandsOf({ ...DRAFT, checks: ["cargo test", "   ", "npm run lint"] })).toEqual([["cargo", "test"], ["npm", "run", "lint"]]);
  });

  it("project_defaults_branch_and_prefix_rules_match_the_daemon", () => {
    for (const name of ["main", "release/1.2", "feat/a_b-c.d"]) expect(isSafeBranchName(name)).toBe(true);
    for (const name of ["", "HEAD", "a..b", "a/", "/a", "a//b", "-x", ".x", "x.lock", "a b", "x."]) expect(isSafeBranchName(name)).toBe(false);
    expect(isSafeBranchName("a".repeat(101))).toBe(false);
    expect(isSafePrefix("moa/")).toBe(true);
    for (const prefix of ["moa", "orchestrator/", "orchestrator/x/", "/", "a//", "a b/"]) expect(isSafePrefix(prefix)).toBe(false);
    expect(isSafePrefix(`${"a".repeat(64)}/`)).toBe(false);
  });

  it("project_defaults_validate_the_draft_before_sending", () => {
    expect(validateDraft(DRAFT)).toEqual({ baseBranch: null, branchPrefix: null, checks: null, rules: null });
    expect(validateDraft({ ...DRAFT, branchPrefix: "orchestrator/" }).branchPrefix).toBe(PREFIX_ERROR);
    expect(validateDraft({ ...DRAFT, mode: "no-mistakes", checks: [" "] }).checks).toBe(NO_CHECKS_ERROR);
    expect(validateDraft({ ...DRAFT, mode: "direct-pr", checks: [] }).checks).toBeNull();
    expect(validateDraft({ ...DRAFT, checks: Array.from({ length: 9 }, () => "x") }).checks).toMatch(/at most 8/);
    expect(validateDraft({ ...DRAFT, checks: [Array.from({ length: 17 }, () => "x").join(" ")] }).checks).toMatch(/more than 16/);
    expect(validateDraft({ ...DRAFT, checks: ["x".repeat(257)] }).checks).toMatch(/256 bytes/);
    expect(validateDraft({ ...DRAFT, rules: "a".repeat(MAX_RULES_BYTES) }).rules).toBeNull();
    expect(validateDraft({ ...DRAFT, rules: "a".repeat(MAX_RULES_BYTES + 1) }).rules).toBe(RULES_TOO_LONG_ERROR);
    expect(validateDraft({ ...DRAFT, rules: "ok\twith\nlines" }).rules).toBeNull();
    expect(validateDraft({ ...DRAFT, rules: "bad\u0007bell" }).rules).toBe(RULES_CONTROL_CHAR_ERROR);
    expect(validateDraft({ ...DRAFT, rules: "bad\u0000nul" }).rules).toBe(RULES_CONTROL_CHAR_ERROR);
  });

  it("project_defaults_send_empty_text_as_null_and_round_trip_a_saved_value", () => {
    expect(defaultsOf({ ...DRAFT, baseBranch: "  ", branchPrefix: " ", rules: "  \r\n  " })).toEqual({
      mode: "direct-pr",
      baseBranch: null,
      branchPrefix: null,
      checks: [["cargo", "test"]],
      mergeMethod: "squash",
      agent: null,
      rules: null,
    });
    expect(defaultsOf({ ...DRAFT, rules: "  line 1\r\nline 2  " }).rules).toBe("line 1\nline 2");
    const saved = FIXTURE_PROJECT_DEFAULTS["fixture:project-gamma"]!;
    expect(defaultsOf(draftOf(saved))).toEqual(saved);
  });

  it("project_defaults_draft_pre_fills_detected_checks_only_before_the_repository_is_configured", () => {
    const detected: ProjectDefaults = { ...SAVED_EMPTY, suggestedChecks: [["cargo", "test"]] };
    expect(draftOf({ ...detected, configured: false }).checks).toEqual(["cargo test"]);
    expect(draftOf(detected).checks).toEqual(["cargo test"]);
    expect(draftOf({ ...detected, configured: true }).checks).toEqual([]);
    expect(draftOf({ ...detected, checks: [["npm", "run", "lint"]], configured: false }).checks).toEqual(["npm run lint"]);
  });

  it("project_defaults_detected_checks_count_as_unsaved_until_edited_or_saved", () => {
    const detected: ProjectDefaults = { ...SAVED_EMPTY, suggestedChecks: [["cargo", "test"]] };
    const draft = draftOf(detected);
    expect(isUsingSuggestedChecks(detected, draft)).toBe(true);
    expect(isUsingSuggestedChecks(detected, { ...draft, checks: ["cargo test --all"] })).toBe(false);
    expect(isUsingSuggestedChecks(detected, { ...draft, checks: [] })).toBe(false);
    expect(isUsingSuggestedChecks({ ...detected, checks: [["cargo", "test"]] }, draft)).toBe(false);
  });

  it("project_defaults_saving_a_detected_draft_sends_its_checks_and_none_of_the_detected_fields", () => {
    const saved = defaultsOf(draftOf({ ...SAVED_EMPTY, suggestedChecks: [["cargo", "test"]], configured: false }));
    expect(saved.checks).toEqual([["cargo", "test"]]);
    expect(saved).not.toHaveProperty("suggestedChecks");
    expect(saved).not.toHaveProperty("configured");
  });
});

describe("live project defaults source", () => {
  it("project_defaults_live_reads_the_wire_into_defaults", async () => {
    const fake = new FakeDaemon();
    fake.stub("projects.get_defaults", { defaults: WIRE });
    const result = await (await liveSource(fake)).get(PROJECT);
    expect(result.status === "ok" && result.data).toEqual({
      mode: "direct-pr",
      baseBranch: "main",
      branchPrefix: "moa/",
      checks: [["cargo", "test"]],
      mergeMethod: "squash",
      agent: null,
      rules: null,
    });
    expect(fake.callsTo("projects.get_defaults")).toEqual([{ method: "projects.get_defaults", params: { project_id: PROJECT } }]);
  });

  it("project_defaults_live_read_maps_the_detected_checks_and_the_configured_flag", async () => {
    const fake = new FakeDaemon();
    fake.stub("projects.get_defaults", { defaults: { ...WIRE, checks: [], suggested_checks: [["cargo", "test"]], configured: false } });
    const result = await (await liveSource(fake)).get(PROJECT);
    expect(result).toMatchObject({ status: "ok", data: { checks: [], suggestedChecks: [["cargo", "test"]], configured: false } });
  });

  it("project_defaults_live_reads_a_daemon_without_the_method_as_unsupported", async () => {
    const fake = new FakeDaemon();
    fake.capabilitiesOverride = ALL_CAPABILITIES.filter((capability) => capability !== "projects");
    const result = await (await liveSource(fake)).get(PROJECT);
    expect(result.status).toBe("unsupported");
    expect(fake.callsTo("projects.get_defaults")).toEqual([]);
  });

  it("project_defaults_live_refuses_a_fixture_id_by_rejection_not_a_synchronous_throw", async () => {
    const fake = new FakeDaemon();
    const source = await liveSource(fake);
    const result = await source.get("fixture:project-alpha");
    expect(result.status).toBe("unavailable");
    await expect(source.set("fixture:project-alpha", defaultsOf(DRAFT))).rejects.toMatchObject({ kind: "invalid-params" });
    expect(fake.callsTo("projects.get_defaults")).toEqual([]);
    expect(fake.callsTo("projects.set_defaults")).toEqual([]);
  });

  it("project_defaults_live_effective_policy_sends_only_the_task_picks_and_returns_each_layer", async () => {
    const fake = new FakeDaemon();
    fake.stub("projects.effective_policy", {
      delivery: { value: "PullRequest", layer: "project" },
      verification: { value: "None", layer: "task" },
    });
    const result = await (await liveSource(fake)).effectivePolicy(PROJECT, { verification: "None" });
    expect(result).toMatchObject({ status: "ok", data: { delivery: { value: "PullRequest", layer: "project" }, verification: { layer: "task" } } });
    expect(fake.callsTo("projects.effective_policy")).toEqual([
      { method: "projects.effective_policy", params: { project_id: PROJECT, verification: "None" } },
    ]);
  });

  it("project_defaults_live_effective_policy_sends_the_task_kind", async () => {
    const fake = new FakeDaemon();
    fake.stub("projects.effective_policy", {
      delivery: { value: "PullRequest", layer: "project" },
      verification: { value: "None", layer: "machine" },
      agent: { value: "codex", layer: "role" },
    });
    await (await liveSource(fake)).effectivePolicy(PROJECT, { kind: "Investigate" });
    expect(fake.callsTo("projects.effective_policy")).toEqual([
      { method: "projects.effective_policy", params: { project_id: PROJECT, kind: "Investigate" } },
    ]);
  });

  it("project_defaults_live_effective_policy_on_a_daemon_without_projects_is_unsupported", async () => {
    const fake = new FakeDaemon();
    fake.capabilitiesOverride = ALL_CAPABILITIES.filter((capability) => capability !== "projects");
    const result = await (await liveSource(fake)).effectivePolicy(PROJECT, {});
    expect(result.status).toBe("unsupported");
    expect(fake.callsTo("projects.effective_policy")).toEqual([]);
  });

  it("project_defaults_live_read_maps_the_agent_and_save_sends_null_for_machine_default", async () => {
    const fake = new FakeDaemon();
    fake.stub("projects.get_defaults", { defaults: { ...WIRE, agent: "codex" } });
    fake.stub("projects.set_defaults", { defaults: { ...WIRE, agent: null } });
    const source = await liveSource(fake);
    expect(await source.get(PROJECT)).toMatchObject({ status: "ok", data: { agent: "codex" } });
    await source.set(PROJECT, defaultsOf({ ...DRAFT, agent: "" }));
    expect(fake.callsTo("projects.set_defaults")[0].params).toMatchObject({ agent: null });
  });

  it("project_defaults_live_effective_policy_passes_the_agent_and_work_class_and_maps_the_agent_layer", async () => {
    const fake = new FakeDaemon();
    fake.stub("projects.effective_policy", {
      delivery: { value: "PullRequest", layer: "project" },
      verification: { value: "None", layer: "task" },
      agent: { value: "codex", layer: "task" },
    });
    const result = await (await liveSource(fake)).effectivePolicy(PROJECT, { agent: "codex", work_class: "review" });
    expect(result).toMatchObject({ status: "ok", data: { agent: { value: "codex", layer: "task" } } });
    expect(fake.callsTo("projects.effective_policy")).toEqual([
      { method: "projects.effective_policy", params: { project_id: PROJECT, agent: "codex", work_class: "review" } },
    ]);
  });

  it("project_defaults_live_save_sends_the_full_wire_with_a_key_and_returns_what_the_daemon_holds", async () => {
    const fake = new FakeDaemon();
    fake.stub("projects.set_defaults", { defaults: { ...WIRE, merge_method: "rebase" } });
    const receipt = await (await liveSource(fake)).set(PROJECT, defaultsOf(DRAFT));
    expect(receipt).toMatchObject({ simulated: false, defaults: { mergeMethod: "rebase" } });
    expect(fake.callsTo("projects.set_defaults")).toEqual([
      {
        method: "projects.set_defaults",
        params: {
          project_id: PROJECT,
          mode: "direct-pr",
          base_branch: null,
          branch_prefix: null,
          checks: [["cargo", "test"]],
          merge_method: "squash",
          agent: null,
          rules: null,
          idempotency_key: expect.any(String),
        },
      },
    ]);
  });

  it("project_defaults_live_save_rejects_a_refusal_and_mints_a_new_key_for_the_next_try", async () => {
    const fake = new FakeDaemon();
    fake.failNext("projects.set_defaults", { code: -32602, message: "base branch not found" });
    fake.stub("projects.set_defaults", { defaults: WIRE });
    const source = await liveSource(fake);
    await expect(source.set(PROJECT, defaultsOf(DRAFT))).rejects.toMatchObject({ kind: "invalid-params" });
    await source.set(PROJECT, defaultsOf(DRAFT));
    const keys = fake.callsTo("projects.set_defaults").map((call) => (call.params as { idempotency_key: string }).idempotency_key);
    expect(keys[0]).not.toBe(keys[1]);
  });

  it("project_defaults_detected_checks_and_configured_flag_never_reach_the_daemon", async () => {
    const fake = new FakeDaemon();
    fake.stub("projects.set_defaults", { defaults: WIRE });
    await (await liveSource(fake)).set(PROJECT, { ...defaultsOf(DRAFT), suggestedChecks: [["cargo", "test"]], configured: true });
    const params = fake.callsTo("projects.set_defaults")[0]?.params;
    expect(params).not.toHaveProperty("suggested_checks");
    expect(params).not.toHaveProperty("configured");
  });
});

describe("fixture project defaults source", () => {
  it("project_defaults_fixture_has_one_project_per_mode_and_never_saves", async () => {
    const source = createFixtureSurfaces().projectDefaults;
    const modes = await Promise.all(
      ["fixture:project-alpha", "fixture:project-beta", "fixture:project-gamma"].map(async (id) => {
        const result = await source.get(id);
        return result.status === "ok" ? result.data.mode : result.status;
      }),
    );
    expect(modes).toEqual(["local-only", "direct-pr", "no-mistakes"]);
    const other = await source.get("fixture:project-unknown");
    expect(other.status === "ok" && other.data.mode).toBe("local-only");
    const receipt = await source.set("fixture:project-alpha", defaultsOf(DRAFT));
    expect(receipt).toMatchObject({ simulated: true, provenance: { kind: "fixture" } });
  });
});

describe("project defaults refusal text", () => {
  it("project_defaults_refusal_with_a_detail_shows_the_detail_and_that_nothing_changed", () => {
    expect(saveFailureText(new DaemonError("invalid-params", "base_branch: the repository has no such branch"))).toContain(
      "base_branch: the repository has no such branch Nothing was changed.",
    );
  });

  it("project_defaults_refusal_without_a_detail_keeps_the_generic_text", () => {
    expect(saveFailureText(new DaemonError("invalid-params", ""))).toMatch(/^The daemon refused these values\./);
  });
});

describe("live project defaults cloud overflow (DPES-1296)", () => {
  it("project_defaults_live_reads_cloud_execution_and_cloud_overflow", async () => {
    const fake = new FakeDaemon();
    fake.stub("projects.get_defaults", { defaults: { ...WIRE, cloud_execution: true, cloud_overflow: false } });
    const result = await (await liveSource(fake)).get(PROJECT);
    expect(result.status === "ok" && result.data).toMatchObject({ cloudExecution: true, cloudOverflow: false });
  });

  it("project_defaults_live_save_sends_cloud_overflow_when_the_card_sets_it", async () => {
    const fake = new FakeDaemon();
    fake.stub("projects.set_defaults", { defaults: { ...WIRE, cloud_overflow: true } });
    await (await liveSource(fake)).set(PROJECT, { ...defaultsOf(DRAFT), cloudOverflow: true });
    expect(fake.callsTo("projects.set_defaults")[0]?.params).toMatchObject({ cloud_overflow: true });
  });

  it("project_defaults_cloud_execution_round_trips_through_the_draft_and_a_save_sends_it", async () => {
    const saved = { ...defaultsOf(DRAFT), cloudExecution: true };
    expect(draftOf(saved).cloudExecution).toBe(true);
    expect(defaultsOf(draftOf(saved)).cloudExecution).toBe(true);
    const fake = new FakeDaemon();
    fake.stub("projects.set_defaults", { defaults: { ...WIRE, cloud_execution: true } });
    const receipt = await (await liveSource(fake)).set(PROJECT, defaultsOf(draftOf(saved)));
    expect(receipt.defaults.cloudExecution).toBe(true);
    expect(fake.callsTo("projects.set_defaults")[0]?.params).toMatchObject({ cloud_execution: true });
  });
});
