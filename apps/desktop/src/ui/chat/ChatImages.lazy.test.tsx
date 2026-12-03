import { act, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ChatImages } from "./ChatImages";

// The cache and the fetch queue are module-level, so these tests live in their own file and use ids no other test touches.
function attachment(id: string) {
  return { id, mimeType: "image/png", byteSize: 3 };
}

class FakeIntersectionObserver {
  static instances: FakeIntersectionObserver[] = [];
  readonly disconnect = vi.fn();
  readonly observe = vi.fn();
  readonly unobserve = vi.fn();
  constructor(
    private readonly callback: IntersectionObserverCallback,
    readonly options?: IntersectionObserverInit,
  ) {
    FakeIntersectionObserver.instances.push(this);
  }
  takeRecords(): IntersectionObserverEntry[] {
    return [];
  }
  show() {
    act(() => {
      this.callback([{ isIntersecting: true } as IntersectionObserverEntry], this as unknown as IntersectionObserver);
    });
  }
}

function lastObserver(): FakeIntersectionObserver {
  return FakeIntersectionObserver.instances[FakeIntersectionObserver.instances.length - 1]!;
}

beforeEach(() => {
  FakeIntersectionObserver.instances = [];
  vi.stubGlobal("IntersectionObserver", FakeIntersectionObserver);
});

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("ChatImages loading", () => {
  it("fetches an image only once it is near the viewport", async () => {
    const fetchAttachment = vi.fn(async () => "YWJj");
    render(<ChatImages attachments={[attachment("lazy-1")]} fetchAttachment={fetchAttachment} />);

    expect(fetchAttachment).not.toHaveBeenCalled();
    expect(screen.getByText("Loading image…")).toBeInTheDocument();

    FakeIntersectionObserver.instances[0]!.show();

    expect(await screen.findByRole("img", { name: "Attached image 1" })).toBeInTheDocument();
    expect(fetchAttachment).toHaveBeenCalledWith("lazy-1");
  });

  it("fetches only the images that became visible", async () => {
    const fetchAttachment = vi.fn(async () => "YWJj");
    render(<ChatImages attachments={[attachment("lazy-2a"), attachment("lazy-2b")]} fetchAttachment={fetchAttachment} />);

    FakeIntersectionObserver.instances[1]!.show();

    await screen.findByRole("img", { name: "Attached image 2" });
    expect(fetchAttachment).toHaveBeenCalledTimes(1);
    expect(fetchAttachment).toHaveBeenCalledWith("lazy-2b");
  });

  it("runs at most three fetches at once and starts the next as each finishes", async () => {
    const resolvers = new Map<string, (base64: string) => void>();
    const fetchAttachment = vi.fn((id: string) => new Promise<string>((resolve) => resolvers.set(id, resolve)));
    const ids = ["queue-1", "queue-2", "queue-3", "queue-4", "queue-5"];
    render(<ChatImages attachments={ids.map(attachment)} fetchAttachment={fetchAttachment} />);
    for (const observer of FakeIntersectionObserver.instances) observer.show();

    await waitFor(() => expect(fetchAttachment).toHaveBeenCalledTimes(3));
    expect(fetchAttachment.mock.calls.map(([id]) => id)).toEqual(["queue-1", "queue-2", "queue-3"]);

    await act(async () => resolvers.get("queue-1")!("YWJj"));
    await waitFor(() => expect(fetchAttachment).toHaveBeenCalledTimes(4));
    expect(fetchAttachment).toHaveBeenLastCalledWith("queue-4");

    await act(async () => resolvers.get("queue-2")!("YWJj"));
    await waitFor(() => expect(fetchAttachment).toHaveBeenCalledTimes(5));
    expect(fetchAttachment).toHaveBeenLastCalledWith("queue-5");

    for (const id of ["queue-3", "queue-4", "queue-5"]) await act(async () => resolvers.get(id)!("YWJj"));
    expect(await screen.findAllByRole("img")).toHaveLength(5);
  });

  it("keeps a bounded number of fetched images, dropping the least recently used", async () => {
    const fetchAttachment = vi.fn(async () => "YWJj");
    const ids = Array.from({ length: 25 }, (_, index) => `bounded-${index}`);
    for (const id of ids) {
      const view = render(<ChatImages attachments={[attachment(id)]} fetchAttachment={fetchAttachment} />);
      lastObserver().show();
      await screen.findByRole("img", { name: "Attached image 1" });
      view.unmount();
    }
    expect(fetchAttachment).toHaveBeenCalledTimes(25);

    render(<ChatImages attachments={[attachment("bounded-0")]} fetchAttachment={fetchAttachment} />);
    lastObserver().show();
    await screen.findByRole("img", { name: "Attached image 1" });
    expect(fetchAttachment).toHaveBeenCalledTimes(26);

    render(<ChatImages attachments={[attachment("bounded-24")]} fetchAttachment={fetchAttachment} />);
    lastObserver().show();
    await waitFor(() => expect(screen.getAllByRole("img")).toHaveLength(2));
    expect(fetchAttachment).toHaveBeenCalledTimes(26);
  });

  it("drops a queued fetch whose image unmounts before it starts, and lets the started ones finish", async () => {
    const resolvers: Array<(base64: string) => void> = [];
    const fetchAttachment = vi.fn(() => new Promise<string>((resolve) => resolvers.push(resolve)));
    const ids = ["withdraw-1", "withdraw-2", "withdraw-3", "withdraw-4"];
    const view = render(<ChatImages attachments={ids.map(attachment)} fetchAttachment={fetchAttachment} />);
    for (const observer of FakeIntersectionObserver.instances) observer.show();
    await waitFor(() => expect(fetchAttachment).toHaveBeenCalledTimes(3));

    view.unmount();
    await act(async () => {
      for (const resolve of resolvers) resolve("YWJj");
    });
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });

    expect(fetchAttachment).toHaveBeenCalledTimes(3);
  });

  it("shares a fetch still in flight with a remount, however many other images load meanwhile", async () => {
    let resolveSlow: (base64: string) => void = () => {};
    const fetchAttachment = vi.fn((id: string) =>
      id === "shared-slow" ? new Promise<string>((resolve) => (resolveSlow = resolve)) : Promise.resolve("YWJj"),
    );
    const first = render(<ChatImages attachments={[attachment("shared-slow")]} fetchAttachment={fetchAttachment} />);
    lastObserver().show();
    await waitFor(() => expect(fetchAttachment).toHaveBeenCalledWith("shared-slow"));
    first.unmount();

    for (let index = 0; index < 25; index += 1) {
      const view = render(<ChatImages attachments={[attachment(`shared-${index}`)]} fetchAttachment={fetchAttachment} />);
      lastObserver().show();
      await screen.findByRole("img", { name: "Attached image 1" });
      view.unmount();
    }

    render(<ChatImages attachments={[attachment("shared-slow")]} fetchAttachment={fetchAttachment} />);
    lastObserver().show();
    await act(async () => resolveSlow("YWJj"));

    expect(await screen.findByRole("img", { name: "Attached image 1" })).toBeInTheDocument();
    expect(fetchAttachment.mock.calls.filter(([id]) => id === "shared-slow")).toHaveLength(1);
  });

  it("observes against the transcript scroller, so the prefetch margin applies to the scrolling log", () => {
    const fetchAttachment = vi.fn(async () => "YWJj");
    const { container } = render(
      <div className="ws-log">
        <ChatImages attachments={[attachment("root-1")]} fetchAttachment={fetchAttachment} />
      </div>,
    );

    expect(lastObserver().options?.root).toBe(container.querySelector(".ws-log"));
    expect(lastObserver().options?.rootMargin).toBe("200px");
  });
});
