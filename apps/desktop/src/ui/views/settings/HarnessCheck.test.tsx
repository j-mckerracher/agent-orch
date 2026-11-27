import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { DaemonApi } from "../../../daemon/api";
import { DaemonSession } from "../../../daemon/session";
import { ALL_CAPABILITIES, type HarnessCheckRecord } from "../../../daemon/types";
import { FakeDaemon } from "../../../test/fakeDaemon";
import { HarnessCheck } from "./HarnessCheck";

const record = (state: HarnessCheckRecord["state"], reason: string | null = null): HarnessCheckRecord => ({
  agent: "codex",
  state,
  reason,
  checked_at_ms: null,
});

async function mount(fake: FakeDaemon) {
  const daemon = new DaemonApi(new DaemonSession(await fake.open(ALL_CAPABILITIES), { requestTimeoutMs: 1000 }));
  render(
    <HarnessCheck
      agent="codex"
      check={() => daemon.agentsHarnessCheck("codex")}
      status={() => daemon.agentsHarnessCheckStatus("codex")}
      pollIntervalMs={20}
    />,
  );
  return userEvent.setup();
}

describe("HarnessCheck (DPES-696)", () => {
  it("reads the status on mount and never starts a run", async () => {
    const fake = new FakeDaemon();
    fake.stub("agents.harness_check_status", record("idle"));
    await mount(fake);
    expect(await screen.findByText("Not tested")).toBeInTheDocument();
    expect(fake.callsTo("agents.harness_check_status")).toHaveLength(1);
    expect(fake.callsTo("agents.harness_check")).toHaveLength(0);
  });

  it("a press starts one run, shows Testing with the button disabled, then shows Passed", async () => {
    const fake = new FakeDaemon();
    let started = false;
    let settled = false;
    fake.stub("agents.harness_check_status", () => record(!started ? "idle" : settled ? "passed" : "running"));
    fake.stub("agents.harness_check", () => {
      started = true;
      return record("running");
    });
    const user = await mount(fake);
    await screen.findByText("Not tested");
    await user.click(screen.getByRole("button", { name: "Test harness" }));
    expect(await screen.findByText("Testing…")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Test harness" })).toHaveAttribute("aria-disabled", "true");
    settled = true;
    expect(await screen.findByText("Passed: the harness committed in a scratch repository.")).toBeInTheDocument();
    expect(fake.callsTo("agents.harness_check")).toHaveLength(1);
  });

  it("a failed run shows Failed with the daemon's reason verbatim", async () => {
    const fake = new FakeDaemon();
    const reason = 'The run ended without a commit: codex exited 2 ("login required").';
    fake.stub("agents.harness_check_status", record("idle"));
    fake.stub("agents.harness_check", record("failed", reason));
    const user = await mount(fake);
    await screen.findByText("Not tested");
    await user.click(screen.getByRole("button", { name: "Test harness" }));
    expect(await screen.findByText(`Failed: ${reason}`)).toBeInTheDocument();
  });

  it("a status read error shows the error notice and starts no run", async () => {
    const fake = new FakeDaemon();
    fake.stub("agents.harness_check_status", record("idle"));
    fake.failNext("agents.harness_check_status", { code: -32603, message: "probe failed" });
    await mount(fake);
    expect(await screen.findByRole("alert")).toHaveTextContent("Reading harness status failed.");
    expect(fake.callsTo("agents.harness_check")).toHaveLength(0);
  });

  it("an RPC error when pressing shows the error notice and re-enables the button", async () => {
    const fake = new FakeDaemon();
    fake.stub("agents.harness_check_status", record("idle"));
    fake.failNext("agents.harness_check", { code: -32603, message: "probe failed" });
    const user = await mount(fake);
    await screen.findByText("Not tested");
    await user.click(screen.getByRole("button", { name: "Test harness" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Starting the harness test failed.");
    expect(screen.getByRole("button", { name: "Test harness" })).not.toHaveAttribute("aria-disabled");
  });
});
