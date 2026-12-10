import { act, render, screen, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { Store } from "../daemon/store";
import type { Provenance } from "../sources/types";
import type { SurfaceResult } from "../sources/surfaces/types";
import { ServicesProvider, useSurface, type Services, type SurfaceRefresh } from "./services";

class StubConnection extends Store<{ generation: number; status: string; history: { reason: string | null } }> {
  constructor() {
    super({ generation: 1, status: "connected", history: { reason: null } });
  }

  reconnect(): void {
    this.update({ generation: 2 });
  }
}

const daemon: Provenance = { kind: "daemon", id: "D12", methods: ["conversations.get"] };
const ok = (data: string): SurfaceResult<string> => ({
  status: "ok",
  data,
  provenance: daemon,
  observedAt: new Date(0).toISOString(),
  ageMs: 0,
});

function Probe({
  load,
  surfaceKey = "probe",
  refresh,
}: {
  load: (signal?: AbortSignal) => Promise<SurfaceResult<string>>;
  surfaceKey?: string;
  refresh?: SurfaceRefresh;
}) {
  const state = useSurface(load, surfaceKey, daemon, refresh);
  return <p data-testid="out">{state.status === "ok" ? state.data : state.status}</p>;
}

function mountProbe(
  load: (signal?: AbortSignal) => Promise<SurfaceResult<string>>,
  surfaceKey = "probe",
  refresh?: SurfaceRefresh,
) {
  const services = { connection: new StubConnection() } as unknown as Services;
  const tree = (nextKey: string, nextRefresh?: SurfaceRefresh) => (
    <ServicesProvider services={services}>
      <Probe load={load} surfaceKey={nextKey} refresh={nextRefresh} />
    </ServicesProvider>
  );
  const view = render(tree(surfaceKey, refresh));
  return {
    ...view,
    setProps: (nextKey: string, nextRefresh?: SurfaceRefresh) => view.rerender(tree(nextKey, nextRefresh)),
  };
}

describe("useSurface cancellation and in-place reload", () => {
  it("passes an AbortSignal to load and aborts it on unmount", async () => {
    const signals: AbortSignal[] = [];
    const load = vi.fn((signal?: AbortSignal) => {
      if (signal) signals.push(signal);
      return new Promise<SurfaceResult<string>>(() => {});
    });

    const view = mountProbe(load, "target:a");
    expect(signals).toHaveLength(1);
    expect(signals[0]!.aborted).toBe(false);

    view.unmount();
    expect(signals[0]!.aborted).toBe(true);
  });

  it("aborts the previous AbortSignal on key change and ignores rejections from aborted signals", async () => {
    const signals: AbortSignal[] = [];
    const rejectors: Array<(reason?: unknown) => void> = [];
    const resolvers: Array<(value: SurfaceResult<string>) => void> = [];
    const load = vi.fn((signal?: AbortSignal) => {
      if (signal) signals.push(signal);
      return new Promise<SurfaceResult<string>>((resolve, reject) => {
        resolvers.push(resolve);
        rejectors.push(reject);
      });
    });

    const view = mountProbe(load, "target:a");
    expect(signals).toHaveLength(1);
    expect(signals[0]!.aborted).toBe(false);

    view.setProps("target:b");
    expect(signals).toHaveLength(2);
    expect(signals[0]!.aborted).toBe(true);
    expect(signals[1]!.aborted).toBe(false);

    // Rejecting the aborted load must not put the surface into "unavailable".
    await act(async () => {
      rejectors[0]!(new DOMException("Aborted", "AbortError"));
      await Promise.resolve();
    });
    expect(screen.getByTestId("out")).toHaveTextContent("loading");

    await act(async () => {
      resolvers[1]!(ok("target-b-data"));
      await Promise.resolve();
    });
    expect(screen.getByTestId("out")).toHaveTextContent("target-b-data");
  });

  it("keeps the previous settled result rendered while refresh.reloadOn reloads in place and ignores abort rejections", async () => {
    const signals: AbortSignal[] = [];
    const resolvers: Array<(value: SurfaceResult<string>) => void> = [];
    const rejectors: Array<(reason?: unknown) => void> = [];
    const load = vi.fn((signal?: AbortSignal) => {
      if (signal) signals.push(signal);
      return new Promise<SurfaceResult<string>>((resolve, reject) => {
        resolvers.push(resolve);
        rejectors.push(reject);
      });
    });

    const view = mountProbe(load, "target:global", { reloadOn: 0 });
    expect(screen.getByTestId("out")).toHaveTextContent("loading");

    await act(async () => {
      resolvers[0]!(ok("initial-transcript"));
      await Promise.resolve();
    });
    expect(screen.getByTestId("out")).toHaveTextContent("initial-transcript");

    // Trigger reloadOn: previous settled data stays rendered while the reload is in flight.
    view.setProps("target:global", { reloadOn: 1 });
    expect(screen.getByTestId("out")).toHaveTextContent("initial-transcript");
    expect(signals).toHaveLength(2);
    expect(signals[1]!.aborted).toBe(false);

    // Another reloadOn aborts the in-flight reload; its rejection is ignored and previous data stays rendered.
    view.setProps("target:global", { reloadOn: 2 });
    expect(signals[1]!.aborted).toBe(true);
    await act(async () => {
      rejectors[1]!(new DOMException("Aborted", "AbortError"));
      await Promise.resolve();
    });
    expect(screen.getByTestId("out")).toHaveTextContent("initial-transcript");

    await act(async () => {
      resolvers[2]!(ok("updated-transcript"));
      await Promise.resolve();
    });
    expect(screen.getByTestId("out")).toHaveTextContent("updated-transcript");
  });
});

function mountOn(services: Services, load: (signal?: AbortSignal) => Promise<SurfaceResult<string>>) {
  return render(
    <ServicesProvider services={services}>
      <Probe load={load} />
    </ServicesProvider>,
  );
}

describe("useSurface answers kept per connection", () => {
  it("shows the last ok answer at once when the surface remounts on the same connection, then reads again", async () => {
    const services = { connection: new StubConnection() } as unknown as Services;
    const first = mountOn(services, () => Promise.resolve(ok("first")));
    await waitFor(() => expect(screen.getByTestId("out")).toHaveTextContent("first"));
    first.unmount();
    const reload = vi.fn(() => new Promise<SurfaceResult<string>>(() => undefined));
    mountOn(services, reload);
    expect(screen.getByTestId("out")).toHaveTextContent("first");
    expect(reload).toHaveBeenCalledTimes(1);
  });

  it("misses the kept answer when the connection generation changes", async () => {
    const connection = new StubConnection();
    const services = { connection } as unknown as Services;
    const first = mountOn(services, () => Promise.resolve(ok("generation one")));
    await waitFor(() => expect(screen.getByTestId("out")).toHaveTextContent("generation one"));
    first.unmount();
    connection.reconnect();
    mountOn(services, () => new Promise<SurfaceResult<string>>(() => undefined));
    expect(screen.getByTestId("out")).toHaveTextContent("loading");
  });

  it("drops the kept answer once a read fails, so the next mount waits for a fresh answer", async () => {
    const connection = new StubConnection();
    const services = { connection } as unknown as Services;
    const first = mountOn(services, () => Promise.resolve(ok("kept")));
    await waitFor(() => expect(screen.getByTestId("out")).toHaveTextContent("kept"));
    first.unmount();
    const failed = mountOn(services, () => Promise.reject(new Error("kaput")));
    await waitFor(() => expect(screen.getByTestId("out")).toHaveTextContent("unavailable"));
    failed.unmount();
    mountOn(services, () => new Promise<SurfaceResult<string>>(() => undefined));
    expect(screen.getByTestId("out")).toHaveTextContent("loading");
  });

  it("shows loading on an in-mount nonce bump and keeps the latest answer on remount at #0", async () => {
    const services = { connection: new StubConnection() } as unknown as Services;
    const first = render(
      <ServicesProvider services={services}>
        <Probe load={() => Promise.resolve(ok("before"))} surfaceKey="grants#0" />
      </ServicesProvider>,
    );
    await waitFor(() => expect(screen.getByTestId("out")).toHaveTextContent("before"));
    let resolveSecond!: (value: SurfaceResult<string>) => void;
    const pendingSecond = new Promise<SurfaceResult<string>>((resolve) => {
      resolveSecond = resolve;
    });
    first.rerender(
      <ServicesProvider services={services}>
        <Probe load={() => pendingSecond} surfaceKey="grants#1" />
      </ServicesProvider>,
    );
    expect(screen.getByTestId("out")).toHaveTextContent("loading");
    resolveSecond(ok("after"));
    await waitFor(() => expect(screen.getByTestId("out")).toHaveTextContent("after"));
    first.unmount();
    render(
      <ServicesProvider services={services}>
        <Probe load={() => new Promise<SurfaceResult<string>>(() => undefined)} surfaceKey="grants#0" />
      </ServicesProvider>,
    );
    expect(screen.getByTestId("out")).toHaveTextContent("after");
  });
});
