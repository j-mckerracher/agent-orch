import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ChatImages, MAX_CACHED_IMAGES, MAX_CONCURRENT_IMAGE_FETCHES } from "./ChatImages";

// The cache is module-level, so each test uses attachment ids that no other test touches.
function attachment(id: string) {
  return { id, mimeType: "image/png", byteSize: 3 };
}

const src = "data:image/png;base64,YWJj";

function deferred() {
  let resolve!: (base64: string) => void;
  const promise = new Promise<string>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}

// jsdom has no IntersectionObserver, which ChatImages treats as everything being on screen.
function stubIntersectionObserver() {
  const callbacks: IntersectionObserverCallback[] = [];
  class FakeIntersectionObserver {
    constructor(callback: IntersectionObserverCallback) {
      callbacks.push(callback);
    }
    observe() {}
    unobserve() {}
    disconnect() {}
  }
  vi.stubGlobal("IntersectionObserver", FakeIntersectionObserver);
  return {
    scrollIntoView: () =>
      act(() => {
        for (const callback of callbacks) {
          callback([{ isIntersecting: true } as IntersectionObserverEntry], {} as IntersectionObserver);
        }
      }),
  };
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("ChatImages", () => {
  it("renders each attachment from its data URL, numbered from 1", async () => {
    const fetchAttachment = vi.fn(async () => "YWJj");
    render(
      <ChatImages attachments={[attachment("render-1"), attachment("render-2")]} fetchAttachment={fetchAttachment} />,
    );

    expect(await screen.findByRole("img", { name: "Attached image 1" })).toHaveAttribute("src", src);
    expect(await screen.findByRole("img", { name: "Attached image 2" })).toHaveAttribute("src", src);
    expect(fetchAttachment).toHaveBeenCalledWith("render-1");
  });

  it("shows a loading state until the bytes arrive", async () => {
    const bytes = deferred();
    const fetchAttachment = vi.fn(() => bytes.promise);
    render(<ChatImages attachments={[attachment("loading-1")]} fetchAttachment={fetchAttachment} />);

    expect(screen.getByText("Loading image…")).toBeInTheDocument();
    expect(screen.queryByRole("img")).not.toBeInTheDocument();

    bytes.resolve("YWJj");
    expect(await screen.findByRole("img", { name: "Attached image 1" })).toBeInTheDocument();
  });

  it("fetches an image only once it scrolls into view", async () => {
    const observer = stubIntersectionObserver();
    const fetchAttachment = vi.fn(async () => "YWJj");
    render(<ChatImages attachments={[attachment("seen-1")]} fetchAttachment={fetchAttachment} />);

    expect(screen.getByText("Loading image…")).toBeInTheDocument();
    expect(fetchAttachment).not.toHaveBeenCalled();

    observer.scrollIntoView();
    expect(await screen.findByRole("img", { name: "Attached image 1" })).toHaveAttribute("src", src);
    expect(fetchAttachment).toHaveBeenCalledWith("seen-1");
  });

  it("runs at most a few fetches at once and starts the next as each finishes", async () => {
    const ids = Array.from({ length: MAX_CONCURRENT_IMAGE_FETCHES + 1 }, (_, index) => `limit-${index}`);
    const gates = new Map<string, ReturnType<typeof deferred>>();
    const fetchAttachment = vi.fn((id: string) => {
      const gate = deferred();
      gates.set(id, gate);
      return gate.promise;
    });
    render(<ChatImages attachments={ids.map(attachment)} fetchAttachment={fetchAttachment} />);

    await waitFor(() => expect(fetchAttachment).toHaveBeenCalledTimes(MAX_CONCURRENT_IMAGE_FETCHES));
    expect(fetchAttachment).not.toHaveBeenCalledWith(ids[MAX_CONCURRENT_IMAGE_FETCHES]!);

    gates.get(ids[0]!)?.resolve("YWJj");
    await waitFor(() => expect(fetchAttachment).toHaveBeenCalledWith(ids[MAX_CONCURRENT_IMAGE_FETCHES]!));

    for (const gate of gates.values()) gate.resolve("YWJj");
    await waitFor(() => expect(screen.getAllByRole("img")).toHaveLength(ids.length));
  });

  it("does not fetch queued images once their view is gone", async () => {
    const ids = Array.from({ length: MAX_CONCURRENT_IMAGE_FETCHES + 2 }, (_, index) => `abandon-${index}`);
    const gates = new Map<string, ReturnType<typeof deferred>>();
    const fetchAttachment = vi.fn((id: string) => {
      const gate = deferred();
      gates.set(id, gate);
      return gate.promise;
    });
    const abandoned = render(<ChatImages attachments={ids.map(attachment)} fetchAttachment={fetchAttachment} />);
    await waitFor(() => expect(fetchAttachment).toHaveBeenCalledTimes(MAX_CONCURRENT_IMAGE_FETCHES));
    abandoned.unmount();

    for (const gate of gates.values()) gate.resolve("YWJj");
    const next = vi.fn(async () => "YWJj");
    render(<ChatImages attachments={[attachment("abandon-next")]} fetchAttachment={next} />);
    await screen.findByRole("img", { name: "Attached image 1" });

    expect(fetchAttachment).toHaveBeenCalledTimes(MAX_CONCURRENT_IMAGE_FETCHES);
    expect(next).toHaveBeenCalledTimes(1);
  });

  it("keeps a queued fetch while another mounted view still needs it", async () => {
    const ids = Array.from({ length: MAX_CONCURRENT_IMAGE_FETCHES + 1 }, (_, index) => `shared-${index}`);
    const queued = ids[MAX_CONCURRENT_IMAGE_FETCHES]!;
    const gates = new Map<string, ReturnType<typeof deferred>>();
    const fetchAttachment = vi.fn((id: string) => {
      const gate = deferred();
      gates.set(id, gate);
      return gate.promise;
    });
    const first = render(<ChatImages attachments={ids.map(attachment)} fetchAttachment={fetchAttachment} />);
    await waitFor(() => expect(fetchAttachment).toHaveBeenCalledTimes(MAX_CONCURRENT_IMAGE_FETCHES));
    const second = render(<ChatImages attachments={[attachment(queued)]} fetchAttachment={fetchAttachment} />);
    first.unmount();

    gates.get(ids[0]!)?.resolve("YWJj");
    await waitFor(() => expect(fetchAttachment).toHaveBeenCalledWith(queued));
    gates.get(queued)?.resolve("YWJj");
    expect(await within(second.container).findByRole("img", { name: "Attached image 1" })).toHaveAttribute("src", src);
    for (const gate of gates.values()) gate.resolve("YWJj");
  });

  it("drops the least recently used image once the cache is full", async () => {
    const ids = Array.from({ length: MAX_CACHED_IMAGES + 1 }, (_, index) => `lru-${index}`);
    const fetchAttachment = vi.fn(async () => "YWJj");
    const all = render(<ChatImages attachments={ids.map(attachment)} fetchAttachment={fetchAttachment} />);
    await waitFor(() => expect(screen.getAllByRole("img")).toHaveLength(ids.length));
    all.unmount();
    expect(fetchAttachment).toHaveBeenCalledTimes(ids.length);

    const newest = render(<ChatImages attachments={[attachment(ids[ids.length - 1]!)]} fetchAttachment={fetchAttachment} />);
    await screen.findByRole("img", { name: "Attached image 1" });
    expect(fetchAttachment).toHaveBeenCalledTimes(ids.length);
    newest.unmount();

    render(<ChatImages attachments={[attachment(ids[0]!)]} fetchAttachment={fetchAttachment} />);
    await screen.findByRole("img", { name: "Attached image 1" });
    expect(fetchAttachment).toHaveBeenCalledTimes(ids.length + 1);
  });

  it("fetches an attachment once when a second view asks for it while its request is pending", async () => {
    // More ids than the cache holds: a cache that also held pending fetches would drop the first one.
    const ids = Array.from({ length: MAX_CACHED_IMAGES + 2 }, (_, index) => `pending-${index}`);
    const gates = new Map<string, ReturnType<typeof deferred>>();
    const fetchAttachment = vi.fn((id: string) => {
      const gate = deferred();
      gates.set(id, gate);
      return gate.promise;
    });
    render(<ChatImages attachments={ids.map(attachment)} fetchAttachment={fetchAttachment} />);
    await waitFor(() => expect(fetchAttachment).toHaveBeenCalledTimes(MAX_CONCURRENT_IMAGE_FETCHES));
    render(<ChatImages attachments={[attachment(ids[0]!)]} fetchAttachment={fetchAttachment} />);

    await waitFor(() => {
      for (const gate of gates.values()) gate.resolve("YWJj");
      expect(screen.getAllByRole("img")).toHaveLength(ids.length + 1);
    });
    expect(fetchAttachment.mock.calls.filter(([id]) => id === ids[0])).toHaveLength(1);
  });

  it("says the image is unavailable when its fetch fails", async () => {
    const fetchAttachment = vi.fn(() => Promise.reject(new Error("not found")));
    render(<ChatImages attachments={[attachment("failed-1")]} fetchAttachment={fetchAttachment} />);

    expect(await screen.findByText("Image unavailable")).toBeInTheDocument();
  });

  it("retries an attachment whose fetch failed, on a later render", async () => {
    const fetchAttachment = vi
      .fn<(id: string) => Promise<string>>()
      .mockRejectedValueOnce(new Error("offline"))
      .mockResolvedValueOnce("YWJj");
    const first = render(<ChatImages attachments={[attachment("retry-1")]} fetchAttachment={fetchAttachment} />);
    expect(await screen.findByText("Image unavailable")).toBeInTheDocument();
    first.unmount();

    render(<ChatImages attachments={[attachment("retry-1")]} fetchAttachment={fetchAttachment} />);
    expect(await screen.findByRole("img", { name: "Attached image 1" })).toHaveAttribute("src", src);
    expect(fetchAttachment).toHaveBeenCalledTimes(2);
  });

  it("fetches a failed image again when Retry is pressed, without a remount", async () => {
    const fetchAttachment = vi
      .fn<(id: string) => Promise<string>>()
      .mockRejectedValueOnce(new Error("offline"))
      .mockResolvedValueOnce("YWJj");
    render(<ChatImages attachments={[attachment("retry-button-1")]} fetchAttachment={fetchAttachment} />);
    await screen.findByText("Image unavailable");

    fireEvent.click(screen.getByRole("button", { name: "Retry Attached image 1" }));

    expect(await screen.findByRole("img", { name: "Attached image 1" })).toHaveAttribute("src", src);
    expect(screen.queryByRole("button", { name: "Retry Attached image 1" })).not.toBeInTheDocument();
    expect(fetchAttachment).toHaveBeenCalledTimes(2);
  });

  it("names each Retry after its image, so several failed images are told apart", async () => {
    const fetchAttachment = vi.fn(() => Promise.reject(new Error("offline")));
    render(<ChatImages attachments={[attachment("retry-name-1"), attachment("retry-name-2")]} fetchAttachment={fetchAttachment} />);

    expect(await screen.findByRole("button", { name: "Retry Attached image 1" })).toBeInTheDocument();
    expect(await screen.findByRole("button", { name: "Retry Attached image 2" })).toBeInTheDocument();
  });

  it("moves focus to the image's figure when Retry is pressed, so the keyboard keeps its place", async () => {
    const fetchAttachment = vi
      .fn<(id: string) => Promise<string>>()
      .mockRejectedValueOnce(new Error("offline"))
      .mockResolvedValueOnce("YWJj");
    render(<ChatImages attachments={[attachment("retry-focus-1")]} fetchAttachment={fetchAttachment} />);
    await screen.findByText("Image unavailable");
    const retry = screen.getByRole("button", { name: "Retry Attached image 1" });
    retry.focus();

    fireEvent.click(retry);

    expect(screen.getByRole("figure", { name: "Attached image 1" })).toHaveFocus();
    expect(await screen.findByRole("img", { name: "Attached image 1" })).toBeInTheDocument();
    expect(screen.getByRole("figure", { name: "Attached image 1" })).toHaveFocus();
  });

  it("offers Retry again when the retried fetch fails too", async () => {
    const fetchAttachment = vi.fn(() => Promise.reject(new Error("still offline")));
    render(<ChatImages attachments={[attachment("retry-button-2")]} fetchAttachment={fetchAttachment} />);
    await screen.findByText("Image unavailable");

    fireEvent.click(screen.getByRole("button", { name: "Retry Attached image 1" }));

    await waitFor(() => expect(fetchAttachment).toHaveBeenCalledTimes(2));
    expect(await screen.findByRole("button", { name: "Retry Attached image 1" })).toBeInTheDocument();
  });

  it("fetches an attachment once and reuses it across renders", async () => {
    const fetchAttachment = vi.fn(async () => "YWJj");
    const first = render(<ChatImages attachments={[attachment("cached-1")]} fetchAttachment={fetchAttachment} />);
    await screen.findByRole("img", { name: "Attached image 1" });
    first.unmount();

    render(<ChatImages attachments={[attachment("cached-1")]} fetchAttachment={fetchAttachment} />);
    expect(await screen.findByRole("img", { name: "Attached image 1" })).toHaveAttribute("src", src);
    expect(fetchAttachment).toHaveBeenCalledTimes(1);
  });
});
