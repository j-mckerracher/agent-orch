import { describe, expect, it } from "vitest";
import { createFixtureKnowledge, FIXTURE_KNOWLEDGE_NOTICE, mapKnowledgeList, repositoryOwner, workstreamOwner } from "./knowledge";

const LIMITS = { max_key_bytes: 40, max_title_chars: 200, max_summary_bytes: 200, max_body_bytes: 32768, max_instructions_bytes: 4096, stale_after_days: 180 };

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
      limits: LIMITS,
    });
    expect(snapshot).toEqual({
      owner: workstreamOwner("ws-1"),
      ownerArchived: false,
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

  it("knowledge_wire_maps_a_repository_owner_and_its_archive_flag", () => {
    const snapshot = mapKnowledgeList({
      project_id: "/work/repo",
      repository_archived: true,
      documents: [],
      bytes: 0,
      budget: 262144,
      count: 0,
      max_documents: 50,
      archived: [],
      archive_has_more: false,
      limits: LIMITS,
    });
    expect(snapshot).toMatchObject({ owner: repositoryOwner("/work/repo"), ownerArchived: true, documents: [] });
  });

  it("fixture_index_lists_the_instructions_first_and_carries_no_body", async () => {
    const listed = await createFixtureKnowledge("success", () => 0).list(workstreamOwner("ws-1"));
    expect(listed).toMatchObject({ status: "ok", data: { owner: workstreamOwner("ws-1"), budget: 262144 } });
    if (listed.status !== "ok") throw new Error("the fixture index should be readable");
    expect(listed.data.documents[0]).toMatchObject({ key: "standing-rules", kind: "instructions" });
    expect(listed.data.documents.every((doc) => !("body" in doc))).toBe(true);
  });

  it("fixture_repository_index_holds_reference_documents_only", async () => {
    const listed = await createFixtureKnowledge("success", () => 0).list(repositoryOwner("/work/repo"));
    if (listed.status !== "ok") throw new Error("the fixture index should be readable");
    expect(listed.data.owner).toEqual(repositoryOwner("/work/repo"));
    expect(listed.data.documents.length).toBeGreaterThan(0);
    expect(listed.data.documents.every((doc) => doc.kind === "reference")).toBe(true);
  });

  it("fixture_writes_save_nothing_and_say_so", async () => {
    const source = createFixtureKnowledge("success", () => 0);
    const owner = workstreamOwner("ws-1");
    const before = await source.list(owner);
    const input = { key: "only-this", kind: "reference" as const, title: "Only", summary: "Only this.", body: "Only this." };
    expect(await source.set(owner, input)).toMatchObject({ simulated: true, notice: FIXTURE_KNOWLEDGE_NOTICE });
    expect(await source.confirm(owner, "api-notes")).toMatchObject({ simulated: true });
    expect(await source.remove(owner, "api-notes")).toMatchObject({ simulated: true });
    expect(await source.restore(repositoryOwner("/work/repo"), 1)).toMatchObject({ simulated: true });
    expect(FIXTURE_KNOWLEDGE_NOTICE).toBe("Fixture data: nothing was saved.");
    expect(await source.list(owner)).toEqual(before);
  });

  it("fixture_empty_scenario_has_no_documents_and_unavailable_says_so", async () => {
    const empty = await createFixtureKnowledge("empty", () => 0).list(workstreamOwner("ws-1"));
    expect(empty).toMatchObject({ status: "ok", data: { documents: [], archived: [], count: 0 } });
    expect(await createFixtureKnowledge("unavailable", () => 0).list(workstreamOwner("ws-1"))).toMatchObject({ status: "unavailable" });
  });
});
