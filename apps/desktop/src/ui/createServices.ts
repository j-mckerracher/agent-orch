import { AppData, type AppDataOptions } from "../daemon/appData";
import { ConnectionManager, type ConnectionOptions } from "../daemon/connection";
import { DaemonError } from "../daemon/errors";
import type { DaemonConnector } from "../daemon/session";
import { decisionNotificationsClient, type DecisionNotificationsClient } from "../native/decisionNotifications";
import { createDaemonSources } from "../sources/daemon";
import { createFixtureSources } from "../sources/fixtures";
import { createDerivedSurfaces } from "../sources/surfaces/derived";
import { createFixtureSurfaces } from "../sources/surfaces/fixtures";
import type { SurfaceSources } from "../sources/surfaces/types";
import type { Sources } from "../sources/types";
import { DraftsStore, type DraftStorage } from "./drafts";
import { CloudRunsStore } from "./cloudRuns";
import { createFixtureGithubAccount, createGithubAccountClient, type GithubAccountClient } from "./githubAccount";
import { HistoryStore } from "./history";
import { RouterStore, type Route } from "./router";
import type { Services } from "./services";

export interface CreateServicesOptions {
  /** Host-supplied authenticated connector. Without one the app is in explicit fixture demo mode. */
  connector?: DaemonConnector;
  /** Overrides the default: daemon adapters when a connector is supplied, fixtures otherwise. */
  sources?: Sources;
  /** Overrides the D9-D16 default: derived adapters when a connector is supplied, fixtures otherwise. */
  surfaces?: SurfaceSources;
  initialRoute?: Route;
  connection?: Omit<ConnectionOptions, "connector">;
  data?: AppDataOptions;
  /** Persists form drafts across window close/reopen. */
  draftStorage?: DraftStorage;
  /** Overrides the desktop host's reminder settings client. */
  notifications?: DecisionNotificationsClient;
  /** Overrides the GitHub account client. Without one: the daemon's client, or the demo fixture with no daemon. */
  githubAccount?: GithubAccountClient;
}

const unboundConnector: DaemonConnector = {
  open: () => Promise.reject(new DaemonError("disconnected", "native bridge not bound")),
};

export function createServices(options: CreateServicesOptions = {}): Services {
  const connection = new ConnectionManager({ ...options.connection, connector: options.connector ?? unboundConnector });
  return {
    connection,
    data: new AppData(connection, options.data),
    sources: options.sources ?? (options.connector ? createDaemonSources(connection) : createFixtureSources()),
    surfaces: options.surfaces ?? (options.connector ? createDerivedSurfaces(connection) : createFixtureSurfaces()),
    router: new RouterStore(options.initialRoute),
    drafts: new DraftsStore(options.draftStorage),
    history: new HistoryStore(options.draftStorage),
    cloudRuns: new CloudRunsStore(),
    githubAccount:
      options.githubAccount ??
      (options.connector ? createGithubAccountClient(connection) : createFixtureGithubAccount()),
    bridgeBound: options.connector !== undefined,
    notifications: options.notifications ?? decisionNotificationsClient,
  };
}
