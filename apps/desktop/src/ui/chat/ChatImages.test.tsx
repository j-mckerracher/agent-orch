import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { ChatImages } from "./ChatImages";

// The cache is module-level, so each test uses attachment ids that no other test touches.
function attachment(id: string) {
  return { id, mimeType: "image/png", byteSize: 3 };
}

const src = "data:image/png;base64,YWJj";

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

  it("shows a loading state until the bytes arrive", () => {
    const fetchAttachment = vi.fn(() => new Promise<string>(() => {}));
    render(<ChatImages attachments={[attachment("loading-1")]} fetchAttachment={fetchAttachment} />);

    expect(screen.getByText("Loading image…")).toBeInTheDocument();
    expect(screen.queryByRole("img")).not.toBeInTheDocument();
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

    fireEvent.click(screen.getByRole("button", { name: "Retry" }));

    expect(await screen.findByRole("img", { name: "Attached image 1" })).toHaveAttribute("src", src);
    expect(screen.queryByRole("button", { name: "Retry" })).not.toBeInTheDocument();
    expect(fetchAttachment).toHaveBeenCalledTimes(2);
  });

  it("offers Retry again when the retried fetch fails too", async () => {
    const fetchAttachment = vi.fn(() => Promise.reject(new Error("still offline")));
    render(<ChatImages attachments={[attachment("retry-button-2")]} fetchAttachment={fetchAttachment} />);
    await screen.findByText("Image unavailable");

    fireEvent.click(screen.getByRole("button", { name: "Retry" }));

    await waitFor(() => expect(fetchAttachment).toHaveBeenCalledTimes(2));
    expect(await screen.findByRole("button", { name: "Retry" })).toBeInTheDocument();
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
