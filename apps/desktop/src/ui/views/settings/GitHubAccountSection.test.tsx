import { cleanup, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { DaemonError } from "../../../daemon/errors";
import type {
  CloudGithubAuthorizationWire,
  CloudGithubPollWire,
  CloudGithubRevocationWire,
  CloudGithubStatusWire,
} from "../../../daemon/types";
import type { GithubAccountClient } from "../../githubAccount";
import {
  CODE_COPIED_TEXT,
  COPY_FAILED_TEXT,
  CONNECT_LABEL,
  CONNECTED_OUTCOME_TEXT,
  connectedText,
  DISCONNECT_LABEL,
  endedText,
  LINK_COPY_HINT_TEXT,
  OPEN_FAILED_TEXT,
  NOT_CONNECTED_TEXT,
  refusalText,
  REVOKE_NOT_CONFIRMED_TEXT,
  STOP_WAITING_LABEL,
  unavailableText,
} from "../../githubAccountCopy";
import { GitHubAccountSection } from "./GitHubAccountSection";

afterEach(() => cleanup());

const AUTHORIZATION: CloudGithubAuthorizationWire = {
  flow_id: "flow_abc",
  app_slug: "mcao-cloud-agent-dev",
  user_code: "WDJB-MJHT",
  verification_uri: "https://github.com/login/device",
  expires_in: 900,
  interval: 0,
};
const DISCONNECTED: CloudGithubStatusWire = {
  available: true,
  reason: null,
  connected: false,
  login: null,
  refresh_expires_at: null,
};
const CONNECTED: CloudGithubStatusWire = {
  available: true,
  reason: null,
  connected: true,
  login: "octo",
  refresh_expires_at: "2027-06-07T00:00:00+00:00",
};
const PENDING: CloudGithubPollWire = { status: "pending", interval: 0 };

interface Script {
  status: CloudGithubStatusWire;
  connect?: CloudGithubAuthorizationWire | DaemonError;
  /** Read on every poll, so a test changes it to end the wait. */
  poll?: { current: CloudGithubPollWire | DaemonError };
  disconnect?: CloudGithubRevocationWire;
}

/** The fake daemon. A refusal is thrown, as the daemon's typed error would be. */
function clientFor(script: Script): GithubAccountClient {
  const poll = script.poll ?? { current: PENDING };
  return {
    status: async () => script.status,
    connect: async () => {
      const connect = script.connect ?? AUTHORIZATION;
      if (connect instanceof DaemonError) throw connect;
      return connect;
    },
    poll: async () => {
      if (poll.current instanceof DaemonError) throw poll.current;
      return poll.current;
    },
    disconnect: async () => script.disconnect ?? { connected: false, revoked_at_github: true },
  };
}

describe("GitHub account card", () => {
  it("shows the feature as unavailable, not as an error, while the controller has GitHub sign-in off", async () => {
    render(
      <GitHubAccountSection
        client={clientFor({
          status: { available: false, reason: "source_off", connected: false, login: null, refresh_expires_at: null },
        })}
      />,
    );

    expect(await screen.findByText(unavailableText("source_off"))).toBeTruthy();
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.queryByRole("button", { name: CONNECT_LABEL })).toBeNull();
  });

  it("shows the code and where to enter it, then the connected login once GitHub approves", async () => {
    const user = userEvent.setup();
    const poll: { current: CloudGithubPollWire | DaemonError } = { current: PENDING };
    render(<GitHubAccountSection client={clientFor({ status: DISCONNECTED, poll })} />);

    await user.click(await screen.findByRole("button", { name: CONNECT_LABEL }));

    expect(await screen.findByText("WDJB-MJHT")).toBeTruthy();
    expect(screen.getByRole("link", { name: AUTHORIZATION.verification_uri }).getAttribute("href")).toBe(
      AUTHORIZATION.verification_uri,
    );
    expect(screen.getByText(LINK_COPY_HINT_TEXT)).toBeTruthy();

    poll.current = { status: "connected", login: "octo", github_user_id: 295986266 };
    expect(await screen.findByText(connectedText("octo"))).toBeTruthy();
    expect(screen.queryByText("WDJB-MJHT")).toBeNull();
    expect(await screen.findByText(CONNECTED_OUTCOME_TEXT)).toBeTruthy();
  });

  it("says in plain words why GitHub refused the account", async () => {
    const user = userEvent.setup();
    const poll = { current: new DaemonError("invalid-params", "github_account_mismatch", -32602) };
    render(<GitHubAccountSection client={clientFor({ status: DISCONNECTED, poll })} />);

    await user.click(await screen.findByRole("button", { name: CONNECT_LABEL }));

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain(refusalText("github_account_mismatch"));
    expect(alert.textContent).not.toContain("github_account_mismatch");
  });

  it("turns the card unavailable when the controller reports its GitHub source off at connect time", async () => {
    const user = userEvent.setup();
    const connect = new DaemonError("invalid-params", "github_source_off", -32602);
    render(<GitHubAccountSection client={clientFor({ status: DISCONNECTED, connect })} />);

    await user.click(await screen.findByRole("button", { name: CONNECT_LABEL }));

    expect(await screen.findByText(unavailableText("source_off"))).toBeTruthy();
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.queryByRole("button", { name: CONNECT_LABEL })).toBeNull();
  });

  it("stops waiting when the owner asks, and says so", async () => {
    const user = userEvent.setup();
    render(<GitHubAccountSection client={clientFor({ status: DISCONNECTED })} />);

    await user.click(await screen.findByRole("button", { name: CONNECT_LABEL }));
    await user.click(await screen.findByRole("button", { name: STOP_WAITING_LABEL }));

    expect((await screen.findByRole("alert")).textContent).toContain(endedText("cancelled"));
    expect(screen.queryByText("WDJB-MJHT")).toBeNull();
  });

  it("says when GitHub did not confirm the revoke, and keeps that warning once the card is disconnected", async () => {
    const user = userEvent.setup();
    render(
      <GitHubAccountSection
        client={clientFor({ status: CONNECTED, disconnect: { connected: false, revoked_at_github: false } })}
      />,
    );

    await user.click(await screen.findByRole("button", { name: DISCONNECT_LABEL }));

    expect(await screen.findByText(NOT_CONNECTED_TEXT)).toBeTruthy();
    expect(await screen.findByText(REVOKE_NOT_CONFIRMED_TEXT)).toBeTruthy();
  });

  it("copies the code to the clipboard and opens the link in the default browser when clicked", async () => {
    const user = userEvent.setup();
    const openUrl = vi.fn(async () => undefined);
    render(<GitHubAccountSection client={clientFor({ status: DISCONNECTED })} openUrl={openUrl} />);

    await user.click(await screen.findByRole("button", { name: CONNECT_LABEL }));
    expect(await screen.findByText(LINK_COPY_HINT_TEXT)).toBeTruthy();

    await user.click(screen.getByRole("link", { name: AUTHORIZATION.verification_uri }));

    expect(openUrl).toHaveBeenCalledWith(AUTHORIZATION.verification_uri);
    expect(await navigator.clipboard.readText()).toBe(AUTHORIZATION.user_code);
    expect(await screen.findByText(CODE_COPIED_TEXT)).toBeTruthy();
  });

  it("still opens the link and warns when copying the code fails", async () => {
    const user = userEvent.setup();
    const writeSpy = vi.spyOn(navigator.clipboard, "writeText").mockRejectedValueOnce(new Error("denied"));
    const openUrl = vi.fn(async () => undefined);
    render(<GitHubAccountSection client={clientFor({ status: DISCONNECTED })} openUrl={openUrl} />);

    await user.click(await screen.findByRole("button", { name: CONNECT_LABEL }));
    await user.click(screen.getByRole("link", { name: AUTHORIZATION.verification_uri }));

    expect(openUrl).toHaveBeenCalledWith(AUTHORIZATION.verification_uri);
    expect((await screen.findByRole("alert")).textContent).toContain(COPY_FAILED_TEXT);
    writeSpy.mockRestore();
  });

  it("still copies the code and warns when opening the browser fails", async () => {
    const user = userEvent.setup();
    const openUrl = vi.fn(async () => {
      throw new Error("no browser");
    });
    render(<GitHubAccountSection client={clientFor({ status: DISCONNECTED })} openUrl={openUrl} />);

    await user.click(await screen.findByRole("button", { name: CONNECT_LABEL }));
    await user.click(screen.getByRole("link", { name: AUTHORIZATION.verification_uri }));

    expect(await navigator.clipboard.readText()).toBe(AUTHORIZATION.user_code);
    expect((await screen.findByRole("alert")).textContent).toContain(OPEN_FAILED_TEXT);
  });

  it("ignores a stale link click that settles after stopping and reconnecting", async () => {
    const user = userEvent.setup();
    let resolveOpen: (() => void) | null = null;
    const openUrl = vi.fn(
      () =>
        new Promise<void>((resolve) => {
          resolveOpen = resolve;
        }),
    );
    render(<GitHubAccountSection client={clientFor({ status: DISCONNECTED })} openUrl={openUrl} />);

    await user.click(await screen.findByRole("button", { name: CONNECT_LABEL }));
    await user.click(screen.getByRole("link", { name: AUTHORIZATION.verification_uri }));

    await user.click(screen.getByRole("button", { name: STOP_WAITING_LABEL }));
    await screen.findByRole("alert");
    await user.click(await screen.findByRole("button", { name: CONNECT_LABEL }));
    expect(await screen.findByText(LINK_COPY_HINT_TEXT)).toBeTruthy();

    resolveOpen!();
    await Promise.resolve();
    await Promise.resolve();

    expect(screen.queryByText(CODE_COPIED_TEXT)).toBeNull();
  });
});
