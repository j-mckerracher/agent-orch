/**
 * Time-bound CLI permissions (`cli_permissions.list`, `cli_permissions.grant`, `cli_permissions.revoke`).
 *
 * Live reads return `unsupported` when the daemon lacks `cli_permissions`; fixture data never calls a daemon or saves.
 */
import type { ConnectionManager } from "../../daemon/connection";
import { DaemonError, asDaemonError } from "../../daemon/errors";
import type { IdempotencyTracker } from "../../daemon/idempotency";
import type { CliDurationCode, CliGrantPolicyWire, CliGrantWire } from "../../daemon/types";
import type { SurfaceFixtureScenario } from "./fixtures";
import { liveRead } from "./liveSupport";
import { notOk, observation, okResult } from "./result";
import type {
  CliGrant,
  CliGrantInput,
  CliGrantPolicy,
  CliGrantsSnapshot,
  CliPermissionsSurface,
  Provenance,
} from "./types";

export const CLI_PERMISSIONS_METHODS = [
  "cli_permissions.list",
  "cli_permissions.grant",
  "cli_permissions.revoke",
] as const;

export const FIXTURE_CLI_PERMISSION_NOTICE = "Fixture data: nothing was saved.";

const FIXTURE_POLICY: CliGrantPolicy = {
  guardedClis: ["gh", "az", "gcloud", "aws", "kubectl", "terraform"],
  durations: ["1h", "1d", "30d", "6m", "1y", "forever"],
};

const DURATION_MS: Record<CliDurationCode, number | null> = {
  "1h": 3600 * 1000,
  "1d": 24 * 3600 * 1000,
  "30d": 30 * 24 * 3600 * 1000,
  "6m": 180 * 24 * 3600 * 1000,
  "1y": 365 * 24 * 3600 * 1000,
  forever: null,
};

export function mapCliGrant(wire: CliGrantWire): CliGrant {
  return {
    id: wire.id,
    cli: wire.cli,
    scope:
      wire.scope.kind === "machine"
        ? { kind: "machine" }
        : { kind: "project", id: wire.scope.id, label: wire.scope.label ?? null },
    duration: wire.duration,
    createdAtMs: wire.created_at_ms,
    expiresAtMs: wire.expires_at_ms,
    revokedAtMs: wire.revoked_at_ms,
    status: wire.status,
  };
}

export function mapCliGrantPolicy(wire: CliGrantPolicyWire): CliGrantPolicy {
  return {
    guardedClis: wire.guarded_clis,
    durations: wire.durations,
  };
}

export function createLiveCliPermissions(
  connection: ConnectionManager,
  provenance: Provenance,
  keys: IdempotencyTracker,
  now: () => number,
): CliPermissionsSurface {
  async function write<T>(scope: string, fingerprint: string, send: (key: string) => Promise<T>): Promise<T> {
    const key = keys.keyFor(scope, fingerprint);
    try {
      const result = await send(key);
      keys.settle(scope, null);
      return result;
    } catch (error) {
      keys.settle(scope, asDaemonError(error));
      throw error;
    }
  }

  return {
    provenance,
    list: (includeEnded = true) =>
      liveRead(provenance, now, async (): Promise<CliGrantsSnapshot> => {
        const result = await connection.api().cliPermissionsList(includeEnded);
        return {
          grants: result.grants.map(mapCliGrant),
          more: result.more,
          policy: mapCliGrantPolicy(result.policy),
        };
      }),
    async grant(input: CliGrantInput) {
      const scopeKey = input.scope.kind === "machine" ? "machine" : `project:${input.scope.id}`;
      const result = await write(
        `cli_permissions:grant:${input.cli}:${scopeKey}`,
        JSON.stringify(input),
        (key) =>
          connection.api().cliPermissionsGrant({
            cli: input.cli,
            scope: input.scope,
            duration: input.duration,
            idempotency_key: key,
          }),
      );
      return { simulated: false, provenance, notice: null, grant: mapCliGrant(result.grant) };
    },
    async revoke(grantId: string) {
      const result = await write(`cli_permissions:revoke:${grantId}`, "revoke", (key) =>
        connection.api().cliPermissionsRevoke(grantId, key),
      );
      return { simulated: false, provenance, notice: null, grant: mapCliGrant(result.grant) };
    },
  };
}

export function createFixtureCliPermissions(scenario: SurfaceFixtureScenario, now: () => number): CliPermissionsSurface {
  const provenance: Provenance = { kind: "fixture", id: "D17", fixture: "cliPermissions" };
  const fixtureGrant = (): CliGrant => ({
    id: "fixture:cli-grant-1",
    cli: "gh",
    scope: { kind: "machine" },
    duration: "30d",
    createdAtMs: now(),
    expiresAtMs: now() + 30 * 24 * 3600 * 1000,
    revokedAtMs: null,
    status: "active",
  });

  return {
    provenance,
    list() {
      if (scenario === "loading") return new Promise(() => undefined);
      if (scenario === "unavailable" || scenario === "unsupported" || scenario === "unknown") {
        return Promise.resolve(
          notOk(provenance, scenario, `Fixture scenario: CLI permissions are ${scenario}.`, observation(now())),
        );
      }
      const grants = scenario === "empty" ? [] : [fixtureGrant()];
      return Promise.resolve(okResult(provenance, { grants, more: false, policy: FIXTURE_POLICY }, observation(now())));
    },
    grant(input: CliGrantInput) {
      const createdAtMs = now();
      const delta = DURATION_MS[input.duration];
      const grant: CliGrant = {
        id: "fixture:cli-grant-new",
        cli: input.cli,
        scope:
          input.scope.kind === "machine"
            ? { kind: "machine" }
            : { kind: "project", id: input.scope.id, label: null },
        duration: input.duration,
        createdAtMs,
        expiresAtMs: delta === null ? null : createdAtMs + delta,
        revokedAtMs: null,
        status: "active",
      };
      return Promise.resolve({ simulated: true, provenance, notice: FIXTURE_CLI_PERMISSION_NOTICE, grant });
    },
    revoke(grantId: string) {
      if (grantId !== fixtureGrant().id) {
        return Promise.reject(new DaemonError("grant-not-found", "Fixture data has no such CLI permission."));
      }
      return Promise.resolve({
        simulated: true,
        provenance,
        notice: FIXTURE_CLI_PERMISSION_NOTICE,
        grant: { ...fixtureGrant(), status: "revoked", revokedAtMs: now() },
      });
    },
  };
}
