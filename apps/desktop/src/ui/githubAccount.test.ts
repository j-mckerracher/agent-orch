import { describe, expect, it } from "vitest";
import { DaemonError } from "../daemon/errors";
import type { CloudGithubAuthorizationWire, CloudGithubPollWire, CloudGithubStatusWire } from "../daemon/types";
import { availabilityOf, awaitApproval, refusalCode, type FlowControl, type GithubAccountClient } from "./githubAccount";
import { connectedText, endedText, refusalText, unavailableText } from "./githubAccountCopy";

const AUTHORIZATION: CloudGithubAuthorizationWire = {
  flow_id: "flow_abc",
  app_slug: "mcao-cloud-agent-dev",
  user_code: "WDJB-MJHT",
  verification_uri: "https://github.com/login/device",
  expires_in: 900,
  interval: 5,
};

/** A client whose polls are scripted in order. A poll past the script fails the test. */
function scripted(polls: Array<CloudGithubPollWire | DaemonError>) {
  const asked: string[] = [];
  const queue = [...polls];
  const client: GithubAccountClient = {
    status: () => Promise.reject(new Error("not used")),
    connect: () => Promise.reject(new Error("not used")),
    poll: async (flowId) => {
      asked.push(flowId);
      const next = queue.shift();
      if (next === undefined) throw new Error("the test made more polls than it scripted");
      if (next instanceof DaemonError) throw next;
      return next;
    },
    disconnect: () => Promise.reject(new Error("not used")),
  };
  return { client, asked };
}

/** A clock the test moves by hand: each wait advances it by the time asked for. */
function clock(now = 0) {
  const waits: number[] = [];
  const state = { now, stopped: false };
  const control: FlowControl = {
    wait: async (ms) => {
      waits.push(ms);
      state.now += ms;
    },
    stopped: () => state.stopped,
    now: () => state.now,
  };
  return { control, waits, state };
}

describe("availabilityOf", () => {
  it("reads a feature the controller has off as unavailable, with its reason", () => {
    const status: CloudGithubStatusWire = {
      available: false,
      reason: "source_off",
      connected: false,
      login: null,
      refresh_expires_at: null,
    };
    expect(availabilityOf(status)).toEqual({ kind: "unavailable", reason: "source_off" });
  });

  it("reads an available feature with no grant as disconnected", () => {
    expect(
      availabilityOf({ available: true, reason: null, connected: false, login: null, refresh_expires_at: null }),
    ).toEqual({ kind: "disconnected" });
  });

  it("reads a connected grant under its login", () => {
    expect(
      availabilityOf({
        available: true,
        reason: null,
        connected: true,
        login: "octo",
        refresh_expires_at: "2027-06-07T00:00:00+00:00",
      }),
    ).toEqual({ kind: "connected", login: "octo" });
  });
});

describe("awaitApproval", () => {
  it("waits the interval each answer names, and ends at the connected answer", async () => {
    const { client, asked } = scripted([
      { status: "pending", interval: 10 },
      { status: "connected", login: "octo", github_user_id: 295986266 },
    ]);
    const { control, waits } = clock();

    await expect(awaitApproval(client, AUTHORIZATION, control)).resolves.toEqual({ kind: "connected", login: "octo" });
    expect(waits).toEqual([5000, 10000]);
    expect(asked).toEqual(["flow_abc", "flow_abc"]);
  });

  it.each([
    ["expired", { status: "expired" }, { kind: "expired" }],
    ["denied", { status: "denied" }, { kind: "denied" }],
  ] as const)("ends when GitHub answers %s", async (_name, poll, result) => {
    const { client } = scripted([poll]);
    const { control } = clock();

    await expect(awaitApproval(client, AUTHORIZATION, control)).resolves.toEqual(result);
  });

  it("stops without polling once the owner has stopped waiting", async () => {
    const { client, asked } = scripted([]);
    const { control, state } = clock();
    state.stopped = true;

    await expect(awaitApproval(client, AUTHORIZATION, control)).resolves.toEqual({ kind: "cancelled" });
    expect(asked).toEqual([]);
  });

  it("ends at the flow's own expiry, without polling past it", async () => {
    const { client, asked } = scripted([{ status: "pending", interval: 1000 }]);
    const { control } = clock();

    await expect(awaitApproval(client, AUTHORIZATION, control)).resolves.toEqual({ kind: "expired" });
    expect(asked).toEqual(["flow_abc"]);
  });

  it("passes a daemon refusal on, so the card can say why", async () => {
    const { client } = scripted([new DaemonError("invalid-params", "github_account_mismatch", -32602)]);
    const { control } = clock();

    await expect(awaitApproval(client, AUTHORIZATION, control)).rejects.toMatchObject({
      kind: "invalid-params",
      message: "github_account_mismatch",
    });
  });
});

describe("refusalCode", () => {
  it("reads the typed code from an invalid-params refusal", () => {
    expect(refusalCode(new DaemonError("invalid-params", "github_rate_limited", -32602))).toBe("github_rate_limited");
  });

  it("reads no code from a failure that is not a refusal", () => {
    expect(refusalCode(new DaemonError("disconnected", "not connected to the daemon"))).toBeNull();
  });
});

describe("plain-language copy", () => {
  const CODES = [
    "github_source_off",
    "cloud_not_configured",
    "github_not_connected",
    "github_authorization_expired",
    "github_account_mismatch",
    "github_app_not_installed",
    "github_rate_limited",
    "github_unreachable",
    "github_unexpected_response",
    "github_not_mapped",
    "github_flow_unknown",
    "github_grant_busy",
    "unavailable",
  ];

  it.each(CODES)("reads %s as its own sentence, never as the raw code", (code) => {
    expect(refusalText(code)).not.toBe(refusalText("a_code_with_no_sentence"));
    expect(refusalText(code)).not.toContain(code);
  });

  it("names the wrong account in plain words", () => {
    expect(refusalText("github_account_mismatch")).toContain("different account");
  });

  it("tells the owner to sign in again when this machine's cloud sign-in is missing or expired", () => {
    expect(refusalText("cloud_sign_in_required")).toBe(
      "The cloud sign-in on this machine is missing or expired. Run gcloud auth login, then try again.",
    );
  });

  it("reads a code with no sentence as the generic failure", () => {
    expect(refusalText("source_budget_exhausted")).toBe("GitHub did not complete the request. Try again.");
  });

  it("says why the feature is unavailable for each reason", () => {
    expect(unavailableText("source_off")).toContain("turned off");
    expect(unavailableText("cloud_not_configured")).toContain("no cloud configuration");
  });

  it("names the login once connected, and reads each ended sign-in as its own sentence", () => {
    expect(connectedText("octo")).toBe("Connected as octo.");
    expect(endedText("expired")).not.toBe(endedText("denied"));
    expect(endedText("cancelled")).toContain("Stopped waiting");
  });
});
