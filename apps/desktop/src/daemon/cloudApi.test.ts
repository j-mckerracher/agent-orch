import { describe, expect, it } from "vitest";
import { DaemonApi } from "./api";
import { DaemonSession } from "./session";
import { ALL_CAPABILITIES } from "./types";
import { FakeDaemon } from "../test/fakeDaemon";

const RUN = "run_0123456789abcdef0123456789abcdef";
const SUBMIT = { task_id: "task-1" };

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
      api.cloudSourceExport({ repo: "/repo", commit: "0".repeat(40), task_file: "task.md", out_dir: "/out" }),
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
    ["cloud.submit", (api: DaemonApi) => api.cloudSubmit(SUBMIT)],
    ["cloud.fetch", (api: DaemonApi) => api.cloudFetch(RUN, "/out")],
    ["cloud.result_import", (api: DaemonApi) => api.cloudResultImport(RUN, "/repo")],
  ] as const)("waits for a %s answer past the session's default request timeout", async (method, call) => {
    const fake = new FakeDaemon();
    fake.stub(method, { ok: true });
    fake.delayNext(method, 50);
    const api = new DaemonApi(new DaemonSession(await fake.open(ALL_CAPABILITIES), { requestTimeoutMs: 10 }));
    await expect(call(api)).resolves.toEqual({ ok: true });
  });

  it("rejects a cloud call on a closed session as disconnected, sending nothing", async () => {
    const fake = new FakeDaemon();
    const session = new DaemonSession(await fake.open(ALL_CAPABILITIES), { requestTimeoutMs: 1000 });
    const api = new DaemonApi(session);
    session.close();
    await expect(api.cloudCancel(RUN)).rejects.toMatchObject({ kind: "disconnected" });
    expect(fake.callsTo("cloud.cancel")).toEqual([]);
  });

  it("sends the GitHub authorization calls with their params and returns the daemon's answers", async () => {
    const fake = new FakeDaemon();
    fake.stub("cloud.github.connect", {
      flow_id: "flow_abc",
      app_slug: "mcao-cloud-agent-dev",
      user_code: "WDJB-MJHT",
      verification_uri: "https://github.com/login/device",
      expires_in: 900,
      interval: 5,
    });
    fake.stub("cloud.github.poll", { status: "pending", interval: 10 });
    fake.stub("cloud.github.status", { available: true, reason: null, connected: false, login: null, refresh_expires_at: null });
    fake.stub("cloud.github.disconnect", { connected: false, revoked_at_github: true });
    const api = await apiFor(fake);

    await expect(api.cloudGithubConnect()).resolves.toMatchObject({ user_code: "WDJB-MJHT", interval: 5 });
    await expect(api.cloudGithubPoll("flow_abc")).resolves.toEqual({ status: "pending", interval: 10 });
    await expect(api.cloudGithubStatus()).resolves.toMatchObject({ available: true, connected: false });
    await expect(api.cloudGithubDisconnect()).resolves.toEqual({ connected: false, revoked_at_github: true });

    expect(fake.callsTo("cloud.github.connect")).toEqual([{ method: "cloud.github.connect", params: {} }]);
    expect(fake.callsTo("cloud.github.poll")).toEqual([{ method: "cloud.github.poll", params: { flow_id: "flow_abc" } }]);
    expect(fake.callsTo("cloud.github.status")).toEqual([{ method: "cloud.github.status", params: {} }]);
    expect(fake.callsTo("cloud.github.disconnect")).toEqual([{ method: "cloud.github.disconnect", params: {} }]);
  });

  it("calls cloud.check_sign_in with empty params and returns the daemon's answer", async () => {
    const fake = new FakeDaemon();
    fake.stub("cloud.check_sign_in", { status: "sign_in_required", command: "gcloud auth login" });
    const api = await apiFor(fake);

    await expect(api.cloudCheckSignIn()).resolves.toEqual({
      status: "sign_in_required",
      command: "gcloud auth login",
    });
    expect(fake.callsTo("cloud.check_sign_in")).toEqual([{ method: "cloud.check_sign_in", params: {} }]);
  });
});
