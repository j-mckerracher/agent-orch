import { describe, expect, it } from "vitest";
import { DaemonApi } from "./api";
import { DaemonSession } from "./session";
import { ALL_CAPABILITIES } from "./types";
import { FakeDaemon, StubRpcError } from "../test/fakeDaemon";

const RUN = "run_0123456789abcdef0123456789abcdef";
const SUBMIT = {
  repo: "/repo",
  commit: "0".repeat(40),
  task_file: "task.md",
  target: "target",
  harness: "codex",
  model: "model",
  thinking: "high",
  toolchain_profile: "standard",
  max_runtime_seconds: 600,
  task_id: "task-1",
  workflow_correlation: "corr",
  origin_repository: "origin",
};

async function apiFor(fake: FakeDaemon): Promise<DaemonApi> {
  return new DaemonApi(new DaemonSession(await fake.open(ALL_CAPABILITIES), { requestTimeoutMs: 1000 }));
}

describe("DaemonApi cloud client (DPES-881)", () => {
  it("sends each cloud call with its params and returns the daemon's answer", async () => {
    const fake = new FakeDaemon();
    fake.stub("cloud.submit", { run_id: RUN, request_uuid: "req-1", status: "queued" });
    fake.stub("cloud.status", { run_id: RUN, state: "running", failure: null });
    fake.stub("cloud.logs", { attempt: 1, entries: [{ seq: 1, lines: ["a"] }], gaps: [], next_cursor: "c2", caught_up: true, watermark: 1 });
    fake.stub("cloud.cancel", { run_id: RUN, state: "cancel_requested", failure: null });
    fake.stub("cloud.source_export", { base_sha: "b", source_digest: "s", task_digest: "t", archive_path: "/a", archive_sha256: "h", archive_size: 3 });
    fake.stub("cloud.fetch", { run_id: RUN, attempt: 1, base_sha: "b", final_sha: "f", bundle: "/bundle", result: { ok: true } });
    fake.stub("cloud.result_import", { branch: "cloud-review/x", sha: "f", base_sha: "b" });
    const api = await apiFor(fake);

    await expect(api.cloudSubmit(SUBMIT)).resolves.toEqual({ run_id: RUN, request_uuid: "req-1", status: "queued" });
    await expect(api.cloudStatus(RUN)).resolves.toMatchObject({ state: "running" });
    await expect(api.cloudLogs(RUN, "c1", 50)).resolves.toMatchObject({ caught_up: true, next_cursor: "c2" });
    await expect(api.cloudCancel(RUN)).resolves.toMatchObject({ state: "cancel_requested" });
    await expect(
      api.cloudSourceExport({ repo: "/repo", commit: SUBMIT.commit, task_file: "task.md", out_dir: "/out" }),
    ).resolves.toMatchObject({ archive_size: 3 });
    await expect(api.cloudFetch(RUN, "/out")).resolves.toMatchObject({ final_sha: "f" });
    await expect(api.cloudResultImport(RUN, "/repo")).resolves.toEqual({ branch: "cloud-review/x", sha: "f", base_sha: "b" });

    expect(fake.callsTo("cloud.submit")).toEqual([{ method: "cloud.submit", params: SUBMIT }]);
    expect(fake.callsTo("cloud.status")).toEqual([{ method: "cloud.status", params: { run_id: RUN } }]);
    expect(fake.callsTo("cloud.logs")).toEqual([{ method: "cloud.logs", params: { run_id: RUN, cursor: "c1", limit: 50 } }]);
    expect(fake.callsTo("cloud.fetch")).toEqual([{ method: "cloud.fetch", params: { run_id: RUN, out_dir: "/out" } }]);
    expect(fake.callsTo("cloud.result_import")).toEqual([
      { method: "cloud.result_import", params: { run_id: RUN, repo: "/repo" } },
    ]);
  });

  it("refuses a cloud call locally when the daemon did not negotiate cloud", async () => {
    const fake = new FakeDaemon();
    fake.capabilitiesOverride = ALL_CAPABILITIES.filter((capability) => capability !== "cloud");
    const api = await apiFor(fake);
    await expect(api.cloudStatus(RUN)).rejects.toMatchObject({ kind: "capability-not-negotiated", code: -32004 });
    expect(fake.callsTo("cloud.status")).toEqual([]);
  });

  it.each([
    "no cloud origin and invoker are configured for this daemon",
    "no storage bucket is configured, so no signed transfer is made",
  ])("maps the daemon's missing-configuration refusal %j to cloud-not-configured", async (message) => {
    const fake = new FakeDaemon();
    fake.stub("cloud.submit", () => {
      throw new StubRpcError(-32602, message);
    });
    const api = await apiFor(fake);
    await expect(api.cloudSubmit(SUBMIT)).rejects.toMatchObject({
      kind: "cloud-not-configured",
      code: -32602,
      message,
    });
  });

  it("leaves other invalid-params refusals as invalid-params", async () => {
    const fake = new FakeDaemon();
    fake.stub("cloud.status", () => {
      throw new StubRpcError(-32602, "run_id is not a valid run");
    });
    const api = await apiFor(fake);
    await expect(api.cloudStatus(RUN)).rejects.toMatchObject({ kind: "invalid-params" });
  });

  it("rejects a cloud call on a closed session as disconnected, sending nothing", async () => {
    const fake = new FakeDaemon();
    const session = new DaemonSession(await fake.open(ALL_CAPABILITIES), { requestTimeoutMs: 1000 });
    const api = new DaemonApi(session);
    session.close();
    await expect(api.cloudCancel(RUN)).rejects.toMatchObject({ kind: "disconnected" });
    expect(fake.callsTo("cloud.cancel")).toEqual([]);
  });
});
