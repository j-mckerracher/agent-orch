import { act, renderHook } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import {
  attachmentFilesFrom,
  CHAT_ATTACHMENT_MAX_TOTAL_BYTES,
  CHAT_FILE_MAX_BYTES,
  CHAT_IMAGE_MAX_BYTES,
  imageTextBudgetFor,
  readPendingAttachments,
  usePendingAttachments,
  type PendingAttachment,
} from "./pendingAttachments";

function png(name: string): File {
  return new File(["abc"], name, { type: "image/png" });
}

function board(name = "board.json"): File {
  return new File(["{}"], name, { type: "" });
}

function staged(id: string, byteSize = 3): PendingAttachment {
  return {
    id,
    kind: "image",
    name: `${id}.png`,
    mimeType: "image/png",
    byteSize,
    previewUrl: "data:image/png;base64,YWJj",
    base64: "YWJj",
  };
}

// jsdom has no DataTransfer, so these fakes carry the two lists that attachmentFilesFrom reads.
type FakeItem = { kind: string; getAsFile: () => File | null };
const textItem: FakeItem = { kind: "string", getAsFile: () => null };
function transfer(fake: { files: File[]; items: FakeItem[] }): DataTransfer {
  return fake as unknown as DataTransfer;
}

describe("attachmentFilesFrom", () => {
  it("is empty without clipboard or drop data", () => {
    expect(attachmentFilesFrom(null)).toEqual([]);
    expect(attachmentFilesFrom(undefined)).toEqual([]);
  });

  it("keeps every file item, of any type, and skips text", () => {
    const image = png("shot.png");
    const pdf = new File(["%PDF"], "doc.pdf", { type: "application/pdf" });
    const data = transfer({
      files: [image, pdf],
      items: [{ kind: "file", getAsFile: () => image }, { kind: "file", getAsFile: () => pdf }, textItem],
    });
    expect(attachmentFilesFrom(data)).toEqual([image, pdf]);
  });

  it("falls back to the files list when no item is a file", () => {
    const image = png("shot.png");
    expect(attachmentFilesFrom(transfer({ files: [image], items: [] }))).toEqual([image]);
  });

  it("is empty for a text-only paste", () => {
    expect(attachmentFilesFrom(transfer({ files: [], items: [textItem] }))).toEqual([]);
  });
});

describe("readPendingAttachments", () => {
  it("stages an image as a picture with its preview, and any other file as a file with no preview", async () => {
    const { added, error } = await readPendingAttachments([png("shot.png"), board()], []);
    expect(error).toBeNull();
    expect(added).toEqual([
      {
        id: expect.any(String),
        kind: "image",
        name: "shot.png",
        mimeType: "image/png",
        byteSize: 3,
        previewUrl: "data:image/png;base64,YWJj",
        base64: "YWJj",
      },
      { id: expect.any(String), kind: "file", name: "board.json", mimeType: "", byteSize: 2, base64: "e30=" },
    ]);
  });

  it("names an unnamed pasted file so its chip has a label", async () => {
    const { added } = await readPendingAttachments([new File(["abc"], "", { type: "" })], []);
    expect(added[0].name).toBe("Pasted file");
  });

  it("refuses an empty file", async () => {
    const { added, error } = await readPendingAttachments([new File([], "empty.txt", { type: "" })], []);
    expect(added).toEqual([]);
    expect(error).toBe('"empty.txt" was not added: the file is empty.');
  });

  it("refuses a file over the per-file limit and an image over the per-image limit", async () => {
    const big = new File([new Uint8Array(CHAT_FILE_MAX_BYTES + 1)], "big.zip", { type: "application/zip" });
    const bigImage = new File([new Uint8Array(CHAT_IMAGE_MAX_BYTES + 1)], "big.png", { type: "image/png" });
    const { added, error } = await readPendingAttachments([big, bigImage], []);
    expect(added).toEqual([]);
    expect(error).toBe('"big.zip" was not added: it is over 8 MB. "big.png" was not added: it is over 4 MB.');
  });

  it("refuses a fourth image and a fourth file, each against its own count", async () => {
    const { added, error } = await readPendingAttachments([png("d.png")], [staged("a"), staged("b"), staged("c")]);
    expect(added).toEqual([]);
    expect(error).toBe('"d.png" was not added: a message takes at most 3 images.');

    const files = ["a", "b", "c", "d"].map((name) => board(`${name}.json`));
    const second = await readPendingAttachments(files, []);
    expect(second.added.map((attachment) => attachment.name)).toEqual(["a.json", "b.json", "c.json"]);
    expect(second.error).toBe('"d.json" was not added: a message takes at most 3 files.');
  });

  it("refuses a file name longer than the filesystem allows", async () => {
    const longName = `${"n".repeat(256)}.txt`;
    const { added, error } = await readPendingAttachments([board(longName)], []);
    expect(added).toEqual([]);
    expect(error).toBe(`"${longName}" was not added: its name is longer than 255 bytes.`);
  });

  it("refuses a file that would take the message past the total limit, counting images and files together", async () => {
    const existing = [staged("a", CHAT_ATTACHMENT_MAX_TOTAL_BYTES)];
    const { added, error } = await readPendingAttachments([board()], existing);
    expect(added).toEqual([]);
    expect(error).toBe('"board.json" was not added: the images and files in a message take at most 8 MB.');
  });

  it("reports a file the browser cannot read instead of rejecting", async () => {
    const readAs = vi.spyOn(FileReader.prototype, "readAsDataURL").mockImplementation(function (this: FileReader) {
      this.dispatchEvent(new Event("error"));
    });
    try {
      const { added, error } = await readPendingAttachments([board("ok.json")], []);
      expect(added).toEqual([]);
      expect(error).toBe('"ok.json" was not added: it could not be read.');
    } finally {
      readAs.mockRestore();
    }
  });
});

describe("usePendingAttachments", () => {
  it("adds, removes, and clears staged attachments of both kinds", async () => {
    const { result } = renderHook(() => usePendingAttachments());

    await act(() => result.current.addFiles([png("a.png"), board("b.json")]));
    expect(result.current.attachments.map((attachment) => attachment.name)).toEqual(["a.png", "b.json"]);

    act(() => result.current.remove(result.current.attachments[0].id));
    expect(result.current.attachments.map((attachment) => attachment.name)).toEqual(["b.json"]);

    act(() => result.current.clear());
    expect(result.current.attachments).toEqual([]);
    expect(result.current.notice).toBeNull();
  });

  it("checks overlapping adds against each other", async () => {
    const { result } = renderHook(() => usePendingAttachments());

    await act(async () => {
      await Promise.all([
        result.current.addFiles([png("a.png"), png("b.png")]),
        result.current.addFiles([png("c.png"), png("d.png")]),
      ]);
    });
    expect(result.current.attachments.map((attachment) => attachment.name)).toEqual(["a.png", "b.png", "c.png"]);
    expect(result.current.notice).toBe('"d.png" was not added: a message takes at most 3 images.');
  });

  it("reports reading from the moment an add starts until its files are staged", async () => {
    const { result } = renderHook(() => usePendingAttachments());
    expect(result.current.reading).toBe(false);

    let pending: Promise<void> = Promise.resolve();
    act(() => {
      pending = result.current.addFiles([png("a.png")]);
    });
    expect(result.current.reading).toBe(true);
    expect(result.current.attachments).toEqual([]);

    await act(() => pending);
    expect(result.current.reading).toBe(false);
    expect(result.current.attachments.map((attachment) => attachment.name)).toEqual(["a.png"]);
  });

  it("keeps reporting reading until every overlapping add has finished", async () => {
    const { result } = renderHook(() => usePendingAttachments());

    let first: Promise<void> = Promise.resolve();
    let second: Promise<void> = Promise.resolve();
    act(() => {
      first = result.current.addFiles([png("a.png")]);
      second = result.current.addFiles([png("b.png")]);
    });
    await act(() => first);
    expect(result.current.reading).toBe(true);

    await act(() => second);
    expect(result.current.reading).toBe(false);
  });

  it("stops reading when an add is dropped because its target was cleared", async () => {
    const { result } = renderHook(() => usePendingAttachments());

    let pending: Promise<void> = Promise.resolve();
    act(() => {
      pending = result.current.addFiles([png("a.png")]);
      result.current.clear();
    });
    await act(() => pending);
    expect(result.current.reading).toBe(false);
  });

  it("drops an add requested for a target that is cleared before it lands", async () => {
    const { result } = renderHook(() => usePendingAttachments());

    let pending: Promise<void> = Promise.resolve();
    act(() => {
      pending = result.current.addFiles([png("a.png")]);
      result.current.clear();
    });
    await act(() => pending);
    expect(result.current.attachments).toEqual([]);
  });

  it("reports reading from the request until the files are staged", async () => {
    const { result } = renderHook(() => usePendingAttachments());
    expect(result.current.reading).toBe(false);

    let pending: Promise<void> = Promise.resolve();
    act(() => {
      pending = result.current.addFiles([png("a.png")]);
    });
    expect(result.current.reading).toBe(true);
    expect(result.current.attachments).toEqual([]);

    await act(() => pending);
    expect(result.current.reading).toBe(false);
    expect(result.current.attachments.map((attachment) => attachment.name)).toEqual(["a.png"]);
  });

  it("keeps reading until every overlapping add is staged", async () => {
    const { result } = renderHook(() => usePendingAttachments());

    let first: Promise<void> = Promise.resolve();
    let second: Promise<void> = Promise.resolve();
    act(() => {
      first = result.current.addFiles([png("a.png")]);
      second = result.current.addFiles([png("b.png")]);
    });
    await act(() => first);
    await act(() => second);

    expect(result.current.reading).toBe(false);
    expect(result.current.attachments.map((attachment) => attachment.name)).toEqual(["a.png", "b.png"]);
  });

  it("stops reading when the target is cleared, even before the cancelled read ends", async () => {
    const { result } = renderHook(() => usePendingAttachments());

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

describe("pictures for a task message", () => {
  const bigPicture = (name: string) => new File([new Uint8Array(600 * 1024)], name, { type: "image/png" });

  it("takes only pictures", async () => {
    const { added, error } = await readPendingAttachments([png("shot.png"), board("board.json")], [], {
      imagesOnly: true,
    });
    expect(added.map((attachment) => attachment.name)).toEqual(["shot.png"]);
    expect(error).toBe('"board.json" was not added: a task message takes only pictures.');
  });

  it("refuses a picture that takes the message past the frame budget, and keeps the pictures already in it", async () => {
    // 600 KiB of picture is 800 KiB of base64 text: one fits OMP's budget, and a second would take it past.
    const limits = { imagesOnly: true, imageTextBudget: imageTextBudgetFor("omp") };
    const first = await readPendingAttachments([bigPicture("first.png")], [], limits);
    expect(first.added.map((attachment) => attachment.name)).toEqual(["first.png"]);

    const second = await readPendingAttachments([bigPicture("second.png")], first.added, limits);
    expect(second.added).toEqual([]);
    expect(second.error).toBe(
      '"second.png" was not added: with the pictures already in the message it would take more than the 960 KB this agent reads in one message.',
    );
  });

  it("applies no frame budget to an agent the app has no limit for", async () => {
    const { added, error } = await readPendingAttachments(
      [bigPicture("first.png"), bigPicture("second.png")],
      [],
      { imageTextBudget: imageTextBudgetFor("codex") },
    );
    expect(added.map((attachment) => attachment.name)).toEqual(["first.png", "second.png"]);
    expect(error).toBeNull();
  });
});
