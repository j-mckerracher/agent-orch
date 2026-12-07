/**
 * The GitHub account card's model (DPES-1292 S7). The daemon answers each call with the controller's typed answer, and
 * this module turns those answers into what the card shows. No token reaches this side: the daemon sends none, and the
 * wire types carry none.
 */
import type { ConnectionManager } from "../daemon/connection";
import { asDaemonError } from "../daemon/errors";
import type {
  CloudGithubAuthorizationWire,
  CloudGithubPollWire,
  CloudGithubRevocationWire,
  CloudGithubStatusWire,
} from "../daemon/types";

/** The daemon calls the card makes. Each runs on a connection of its own, so a poll never waits behind the main one. */
export interface GithubAccountClient {
  status(): Promise<CloudGithubStatusWire>;
  connect(): Promise<CloudGithubAuthorizationWire>;
  poll(flowId: string): Promise<CloudGithubPollWire>;
  disconnect(): Promise<CloudGithubRevocationWire>;
}

/** The daemon's client, over the connection manager. */
export function createGithubAccountClient(connection: ConnectionManager): GithubAccountClient {
  return {
    status: () => connection.onSeparateConnection((api) => api.cloudGithubStatus()),
    connect: () => connection.onSeparateConnection((api) => api.cloudGithubConnect()),
    poll: (flowId) => connection.onSeparateConnection((api) => api.cloudGithubPoll(flowId)),
    disconnect: () => connection.onSeparateConnection((api) => api.cloudGithubDisconnect()),
  };
}

/** Demo mode has no daemon, so no GitHub is called. A sign-in shows its code and then waits, so the card's states show. */
export function createFixtureGithubAccount(): GithubAccountClient {
  return {
    status: async () => ({ available: true, reason: null, connected: false, login: null, refresh_expires_at: null }),
    connect: async () => ({
      flow_id: "fixture-flow",
      app_slug: "fixture",
      user_code: "FIXT-0000",
      verification_uri: "https://github.com/login/device",
      expires_in: 900,
      interval: 5,
    }),
    poll: async () => ({ status: "pending", interval: 5 }),
    disconnect: async () => ({ connected: false, revoked_at_github: true }),
  };
}

/** Why the controller's GitHub sign-in is unavailable here. */
export type UnavailableReason = "source_off" | "cloud_not_configured";

/** What the card shows for the owner's GitHub account. */
export type Availability =
  | { kind: "unavailable"; reason: UnavailableReason }
  | { kind: "disconnected" }
  | { kind: "connected"; login: string };

export function availabilityOf(status: CloudGithubStatusWire): Availability {
  if (!status.available) return { kind: "unavailable", reason: status.reason };
  if (status.connected) return { kind: "connected", login: status.login };
  return { kind: "disconnected" };
}

/** How a sign-in ended: GitHub connected the account, or the flow expired, was declined, or the owner stopped waiting. */
export type FlowResult =
  | { kind: "connected"; login: string }
  | { kind: "expired" }
  | { kind: "denied" }
  | { kind: "cancelled" };

/** Timing and stop signals for the poll loop. The card waits on a timer; a test resolves each wait at once. */
export interface FlowControl {
  wait(ms: number): Promise<void>;
  stopped(): boolean;
  now(): number;
}

/**
 * Polls a pending authorization until it ends. Each poll waits the interval the last answer named. The loop also ends at
 * the flow's own expiry, so a controller that stopped answering `expired` cannot hold it open. A daemon failure rejects.
 */
export async function awaitApproval(
  client: GithubAccountClient,
  authorization: CloudGithubAuthorizationWire,
  control: FlowControl,
): Promise<FlowResult> {
  const deadline = control.now() + authorization.expires_in * 1000;
  let intervalSeconds = authorization.interval;
  for (;;) {
    if (control.stopped()) return { kind: "cancelled" };
    await control.wait(intervalSeconds * 1000);
    if (control.stopped()) return { kind: "cancelled" };
    if (control.now() >= deadline) return { kind: "expired" };
    const poll = await client.poll(authorization.flow_id);
    if (poll.status === "connected") return { kind: "connected", login: poll.login };
    if (poll.status === "expired") return { kind: "expired" };
    if (poll.status === "denied") return { kind: "denied" };
    intervalSeconds = poll.interval;
  }
}

/** The daemon's typed code for a refusal, which travels as the detail of an invalid-params answer. Null otherwise. */
export function refusalCode(error: unknown): string | null {
  const daemonError = asDaemonError(error);
  return daemonError.kind === "invalid-params" ? daemonError.message : null;
}

/** The refusal the daemon gives when the controller has GitHub sign-in switched off. */
export const SOURCE_OFF_CODE = "github_source_off";
