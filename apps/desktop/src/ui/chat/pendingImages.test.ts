import { act, renderHook } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import {
  CHAT_IMAGE_MAX_BYTES,
  CHAT_IMAGE_MAX_TOTAL_BYTES,
  imageFilesFrom,
  readPendingImages,
  usePendingImages,
  type PendingImage,
} from "./pendingImages";

function png(name: string): File {
  return new File(["abc"], name, { type: "image/png" });
}

function staged(id: string, byteSize = 3): PendingImage {
  return {
    id,
    name: `${id}.png`,
    mimeType: "image/png",
    byteSize,
    previewUrl: "data:image/png;base64,YWJj",
    base64: "YWJj",
  };
}

// jsdom has no DataTransfer, so these fakes carry the two lists that imageFilesFrom reads.
type FakeItem = { kind: string; getAsFile: () => File | null };
const textItem: FakeItem = { kind: "string", getAsFile: () => null };
function transfer(fake: { files: File[]; items: FakeItem[] }): DataTransfer {
  return fake as unknown as DataTransfer;
}

describe("imageFilesFrom", () => {
  it("is empty without clipboard or drop data", () => {
    expect(imageFilesFrom(null)).toEqual([]);
    expect(imageFilesFrom(undefined)).toEqual([]);
  });

  it("keeps image files from the items and skips text and other files", () => {
    const image = png("shot.png");
    const pdf = new File(["%PDF"], "doc.pdf", { type: "application/pdf" });
    const data = transfer({
      files: [image, pdf],
      items: [{ kind: "file", getAsFile: () => image }, { kind: "file", getAsFile: () => pdf }, textItem],
    });
    expect(imageFilesFrom(data)).toEqual([image]);
  });

  it("falls back to the files list when no item is a file", () => {
    const image = png("shot.png");
    expect(imageFilesFrom(transfer({ files: [image], items: [] }))).toEqual([image]);
  });

  it("is empty for a text-only paste", () => {
    expect(imageFilesFrom(transfer({ files: [], items: [textItem] }))).toEqual([]);
  });
});

describe("readPendingImages", () => {
  it("reads an accepted image into a data URL and base64 with its metadata", async () => {
    const { added, error } = await readPendingImages([png("shot.png")], []);
    expect(error).toBeNull();
    expect(added).toEqual([
      {
        id: expect.any(String),
        name: "shot.png",
        mimeType: "image/png",
        byteSize: 3,
        previewUrl: "data:image/png;base64,YWJj",
        base64: "YWJj",
      },
    ]);
  });

  it("names an unnamed pasted image so its thumbnail has a label", async () => {
    const { added } = await readPendingImages([new File(["abc"], "", { type: "image/png" })], []);
    expect(added[0].name).toBe("Pasted image");
  });

  it("refuses a type outside the allow-list and keeps the other files", async () => {
    const bmp = new File(["BM"], "scan.bmp", { type: "image/bmp" });
    const { added, error } = await readPendingImages([bmp, png("ok.png")], []);
    expect(added.map((image) => image.name)).toEqual(["ok.png"]);
    expect(error).toBe('"scan.bmp" was not added: only PNG, JPEG, GIF, and WebP images can be attached.');
  });

  it("refuses an empty file", async () => {
    const { added, error } = await readPendingImages([new File([], "empty.png", { type: "image/png" })], []);
    expect(added).toEqual([]);
    expect(error).toBe('"empty.png" was not added: the file is empty.');
  });

  it("refuses a file over the per-image limit", async () => {
    const big = new File([new Uint8Array(CHAT_IMAGE_MAX_BYTES + 1)], "big.png", { type: "image/png" });
    const { added, error } = await readPendingImages([big], []);
    expect(added).toEqual([]);
    expect(error).toBe('"big.png" was not added: it is over 4 MB.');
  });

  it("refuses a fourth image", async () => {
    const existing = [staged("a"), staged("b"), staged("c")];
    const { added, error } = await readPendingImages([png("d.png")], existing);
    expect(added).toEqual([]);
    expect(error).toBe('"d.png" was not added: a message takes at most 3 images.');
  });

  it("counts the files accepted earlier in the same call", async () => {
    const files = ["a", "b", "c", "d"].map((name) => png(`${name}.png`));
    const { added, error } = await readPendingImages(files, []);
    expect(added.map((image) => image.name)).toEqual(["a.png", "b.png", "c.png"]);
    expect(error).toBe('"d.png" was not added: a message takes at most 3 images.');
  });

  it("refuses a file that would take the message past the total limit", async () => {
    const existing = [staged("a", CHAT_IMAGE_MAX_TOTAL_BYTES)];
    const { added, error } = await readPendingImages([png("c.png")], existing);
    expect(added).toEqual([]);
    expect(error).toBe('"c.png" was not added: the images in a message take at most 8 MB.');
  });

  it("reports a file the browser cannot read instead of rejecting", async () => {
    const readAs = vi.spyOn(FileReader.prototype, "readAsDataURL").mockImplementation(function (this: FileReader) {
      this.dispatchEvent(new Event("error"));
    });
    try {
      const { added, error } = await readPendingImages([png("ok.png")], []);
      expect(added).toEqual([]);
      expect(error).toBe('"ok.png" was not added: it could not be read.');
    } finally {
      readAs.mockRestore();
    }
  });
});

describe("usePendingImages", () => {
  it("adds, removes, and clears staged images", async () => {
    const { result } = renderHook(() => usePendingImages());

    await act(() => result.current.addFiles([png("a.png"), png("b.png")]));
    expect(result.current.images.map((image) => image.name)).toEqual(["a.png", "b.png"]);

    act(() => result.current.remove(result.current.images[0].id));
    expect(result.current.images.map((image) => image.name)).toEqual(["b.png"]);

    act(() => result.current.clear());
    expect(result.current.images).toEqual([]);
    expect(result.current.notice).toBeNull();
  });

  it("checks overlapping adds against each other", async () => {
    const { result } = renderHook(() => usePendingImages());

    await act(async () => {
      await Promise.all([
        result.current.addFiles([png("a.png"), png("b.png")]),
        result.current.addFiles([png("c.png"), png("d.png")]),
      ]);
    });
    expect(result.current.images.map((image) => image.name)).toEqual(["a.png", "b.png", "c.png"]);
    expect(result.current.notice).toBe('"d.png" was not added: a message takes at most 3 images.');
  });

  it("drops an add requested for a target that is cleared before it lands", async () => {
    const { result } = renderHook(() => usePendingImages());

    let pending: Promise<void> = Promise.resolve();
    act(() => {
      pending = result.current.addFiles([png("a.png")]);
      result.current.clear();
    });
    await act(() => pending);
    expect(result.current.images).toEqual([]);
  });

  it("reports reading from the request until the files are staged", async () => {
    const { result } = renderHook(() => usePendingImages());
    expect(result.current.reading).toBe(false);

    let pending: Promise<void> = Promise.resolve();
    act(() => {
      pending = result.current.addFiles([png("a.png")]);
    });
    expect(result.current.reading).toBe(true);
    expect(result.current.images).toEqual([]);

    await act(() => pending);
    expect(result.current.reading).toBe(false);
    expect(result.current.images.map((image) => image.name)).toEqual(["a.png"]);
  });

  it("keeps reading until every overlapping add is staged", async () => {
    const { result } = renderHook(() => usePendingImages());

    let first: Promise<void> = Promise.resolve();
    let second: Promise<void> = Promise.resolve();
    act(() => {
      first = result.current.addFiles([png("a.png")]);
      second = result.current.addFiles([png("b.png")]);
    });
    await act(() => first);
    await act(() => second);

    expect(result.current.reading).toBe(false);
    expect(result.current.images.map((image) => image.name)).toEqual(["a.png", "b.png"]);
  });

  it("stops reading when the target is cleared, even before the cancelled read ends", async () => {
    const { result } = renderHook(() => usePendingImages());

    let pending: Promise<void> = Promise.resolve();
    act(() => {
      pending = result.current.addFiles([png("a.png")]);
      result.current.clear();
    });
    expect(result.current.reading).toBe(false);

    await act(() => pending);
    expect(result.current.reading).toBe(false);
  });
});
