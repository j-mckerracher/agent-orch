import { describe, expect, it } from "vitest";
import { createFixtureKnowledge, FIXTURE_KNOWLEDGE_NOTICE, mapKnowledgeList } from "./knowledge";

describe("knowledge source", () => {
  it("knowledge_wire_maps_the_index_archive_and_limits_without_bodies", () => {
    const snapshot = mapKnowledgeList({
      workstream_id: "ws-1",
      workstream_archived: false,
      documents: [
        { key: "standing-rules", kind: "instructions", title: "Standing rules", summary: "Rules", written_by: "user", created_at_ms: 1, confirmed_at_ms: 2, stale: false, bytes: 30 },
      ],
      bytes: 30,
      budget: 262144,
      count: 1,
      max_documents: 50,
      archived: [
        { id: 7, key: "old", kind: "reference", title: "Old", summary: "Gone", written_by: "orchestrator", archived_at_ms: 3, reason: "replaced", archived_by: "user", restored: false, bytes: 20 },
      ],
      archive_has_more: true,
      limits: { max_key_bytes: 40, max_title_chars: 200, max_summary_bytes: 200, max_body_bytes: 32768, max_instructions_bytes: 4096, stale_after_days: 180 },
    });
    expect(snapshot).toEqual({
      workstreamId: "ws-1",
      workstreamArchived: false,
      documents: [{ key: "standing-rules", kind: "instructions", title: "Standing rules", summary: "Rules", writtenBy: "user", createdAtMs: 1, confirmedAtMs: 2, stale: false, bytes: 30 }],
      bytes: 30,
      budget: 262144,
      count: 1,
      maxDocuments: 50,
      archived: [{ id: 7, key: "old", kind: "reference", title: "Old", summary: "Gone", writtenBy: "orchestrator", archivedAtMs: 3, reason: "replaced", archivedBy: "user", restored: false, bytes: 20 }],
      archiveHasMore: true,
      limits: { maxKeyBytes: 40, maxTitleChars: 200, maxSummaryBytes: 200, maxBodyBytes: 32768, maxInstructionsBytes: 4096, staleAfterDays: 180 },
    });
  });

  it("fixture_index_lists_the_instructions_first_and_carries_no_body", async () => {
    const listed = await createFixtureKnowledge("success", () => 0).list("ws-1");
    expect(listed).toMatchObject({ status: "ok", data: { workstreamId: "ws-1", budget: 262144 } });
    if (listed.status !== "ok") throw new Error("the fixture index should be readable");
    expect(listed.data.documents[0]).toMatchObject({ key: "standing-rules", kind: "instructions" });
    expect(listed.data.documents.every((doc) => !("body" in doc))).toBe(true);
  });

  it("fixture_writes_save_nothing_and_say_so", async () => {
    const source = createFixtureKnowledge("success", () => 0);
    const before = await source.list("ws-1");
    const input = { key: "only-this", kind: "reference" as const, title: "Only", summary: "Only this.", body: "Only this." };
    expect(await source.set("ws-1", input)).toMatchObject({ simulated: true, notice: FIXTURE_KNOWLEDGE_NOTICE });
    expect(await source.confirm("ws-1", "api-notes")).toMatchObject({ simulated: true });
    expect(await source.remove("ws-1", "api-notes")).toMatchObject({ simulated: true });
    expect(await source.restore(1)).toMatchObject({ simulated: true });
    expect(FIXTURE_KNOWLEDGE_NOTICE).toBe("Fixture data: nothing was saved.");
    expect(await source.list("ws-1")).toEqual(before);
  });

  it("fixture_empty_scenario_has_no_documents_and_unavailable_says_so", async () => {
    const empty = await createFixtureKnowledge("empty", () => 0).list("ws-1");
    expect(empty).toMatchObject({ status: "ok", data: { documents: [], archived: [], count: 0 } });
    expect(await createFixtureKnowledge("unavailable", () => 0).list("ws-1")).toMatchObject({ status: "unavailable" });
  });
});
