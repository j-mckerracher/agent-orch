import { describe, expect, it } from "vitest";
import type { RetentionSettings, StorageCleanup } from "../../../sources/surfaces/types";
import { RETENTION_CONTROLS, RETENTION_FIELDS, choicesFor, cleanupText, optionText, proposedRetention, shortenedFields, sizeText } from "./storageModel";

const KB = 1024;
const MB = KB * 1024;
const GB = MB * 1024;

const SAVED: RetentionSettings = {
  transcriptDays: 90,
  activityDays: 14,
  decisionLogDays: 180,
  sessionHandoffsKeep: 5,
  briefVersionsKeep: 10,
  finishedTaskDays: 90,
  idleDepsDays: 7,
  idleWorktreeDays: 30,
  databaseCapMb: 250,
  maxLiveSessions: 4,
  sessionIdleMinutes: 30,
};

const CLEANUP: StorageCleanup = {
  ranAtMs: 0,
  freedDatabaseBytes: 0,
  freedTaskStatusBytes: 0,
  freedWorktreeBytes: 1.5 * GB,
  transcriptRowsRemoved: 340,
  activityRowsRemoved: 0,
  decisionRowsRemoved: 0,
  handoffsRemoved: 0,
  briefVersionsRemoved: 0,
  knowledgeVersionsRemoved: 0,
  tasksPruned: 0,
  depsDirsRemoved: 4,
  worktreeSlotsRemoved: 2,
  vacuumed: false,
};

const with_ = (over: Partial<RetentionSettings>): RetentionSettings => ({ ...SAVED, ...over });

describe("storage model", () => {
  it("sizes_read_in_bytes_kilobytes_megabytes_and_gigabytes", () => {
    expect(sizeText(0)).toBe("0 bytes");
    expect(sizeText(512)).toBe("512 bytes");
    expect(sizeText(KB)).toBe("1.0 KB");
    expect(sizeText(4 * MB)).toBe("4.0 MB");
    expect(sizeText(6.4 * MB)).toBe("6.4 MB");
    expect(sizeText(250 * MB)).toBe("250 MB");
    expect(sizeText(3.7 * GB)).toBe("3.7 GB");
  });

  it("every_retention_setting_has_one_control_with_its_own_label", () => {
    expect(RETENTION_FIELDS).toHaveLength(11);
    expect(new Set(RETENTION_FIELDS.map((field) => RETENTION_CONTROLS[field].label)).size).toBe(11);
  });

  it("each_choice_list_is_the_design_list_and_keeps_a_saved_value_it_does_not_offer", () => {
    expect(choicesFor("transcriptDays", 90)).toEqual([7, 14, 30, 90, 180, 365, null]);
    expect(choicesFor("transcriptDays", 60)).toEqual([7, 14, 30, 60, 90, 180, 365, null]);
    expect(choicesFor("sessionHandoffsKeep", 5)).toEqual([1, 5, 20]);
    expect(choicesFor("databaseCapMb", null)).toEqual([100, 250, 500, 1000, null]);
  });

  it("option_text_names_the_period_count_or_limit_in_words", () => {
    expect(optionText("transcriptDays", 90)).toBe("90 days");
    expect(optionText("transcriptDays", 1)).toBe("1 day");
    expect(optionText("transcriptDays", null)).toBe("Forever");
    expect(optionText("idleDepsDays", null)).toBe("Never");
    expect(optionText("sessionHandoffsKeep", 5)).toBe("Newest 5");
    expect(optionText("databaseCapMb", 250)).toBe("250 MB");
    expect(optionText("databaseCapMb", 1000)).toBe("1 GB");
    expect(optionText("databaseCapMb", null)).toBe("Off");
  });

  it("a_shorter_period_or_a_new_limit_needs_a_preview_and_a_longer_one_or_an_off_switch_does_not", () => {
    expect(shortenedFields(SAVED, with_({ transcriptDays: 30 }))).toEqual(["transcriptDays"]);
    expect(shortenedFields(SAVED, with_({ transcriptDays: 365 }))).toEqual([]);
    expect(shortenedFields(SAVED, with_({ transcriptDays: null }))).toEqual([]);
    expect(shortenedFields(with_({ transcriptDays: null }), with_({ transcriptDays: 90 }))).toEqual(["transcriptDays"]);
    expect(shortenedFields(SAVED, with_({ databaseCapMb: 100 }))).toEqual(["databaseCapMb"]);
    expect(shortenedFields(SAVED, with_({ databaseCapMb: null }))).toEqual([]);
    expect(shortenedFields(with_({ databaseCapMb: null }), with_({ databaseCapMb: 250 }))).toEqual(["databaseCapMb"]);
    expect(shortenedFields(SAVED, with_({ sessionHandoffsKeep: 1 }))).toEqual(["sessionHandoffsKeep"]);
    expect(shortenedFields(SAVED, with_({ idleDepsDays: null }))).toEqual([]);
    expect(shortenedFields(SAVED, with_({ idleDepsDays: 1 }))).toEqual(["idleDepsDays"]);
    // A session limit or idle time removes no record, so it never waits for a preview.
    expect(shortenedFields(SAVED, with_({ maxLiveSessions: 1, sessionIdleMinutes: 5 }))).toEqual([]);
  });

  it("proposed_retention_reads_the_typed_choices_and_keeps_the_saved_value_for_untouched_fields", () => {
    const { retention, errors } = proposedRetention(SAVED, { transcriptDays: "", maxLiveSessions: "17", sessionIdleMinutes: "5" });
    expect(retention.transcriptDays).toBeNull();
    expect(retention.activityDays).toBe(14);
    expect(retention.sessionIdleMinutes).toBe(5);
    expect(errors).toEqual({ maxLiveSessions: "Enter a whole number from 1 to 16." });
  });

  it("a_number_outside_its_limit_or_not_a_whole_number_is_refused_and_spaces_are_ignored", () => {
    expect(proposedRetention(SAVED, { sessionIdleMinutes: "4" }).errors).toEqual({ sessionIdleMinutes: "Enter a whole number from 5 to 1440." });
    expect(proposedRetention(SAVED, { sessionIdleMinutes: "1440" }).errors).toEqual({});
    expect(proposedRetention(SAVED, { maxLiveSessions: "1.5" }).errors).toEqual({ maxLiveSessions: "Enter a whole number from 1 to 16." });
    expect(proposedRetention(SAVED, { maxLiveSessions: " 16 " }).errors).toEqual({});
  });

  it("cleanup_text_says_what_was_freed_and_what_was_removed_in_words", () => {
    expect(cleanupText(CLEANUP)).toBe("Freed 1.5 GB. Removed 340 messages, 4 dependency folders, 2 worktree slots.");
    expect(cleanupText({ ...CLEANUP, worktreeSlotsRemoved: 1, depsDirsRemoved: 0, transcriptRowsRemoved: 0 })).toBe("Freed 1.5 GB. Removed 1 worktree slot.");
    expect(cleanupText({ ...CLEANUP, vacuumed: true })).toBe(
      "Freed 1.5 GB. Removed 340 messages, 4 dependency folders, 2 worktree slots. The database file was compacted.",
    );
    expect(cleanupText({ ...CLEANUP, freedWorktreeBytes: 0, transcriptRowsRemoved: 0, depsDirsRemoved: 0, worktreeSlotsRemoved: 0 })).toBe(
      "Freed 0 bytes. Nothing was old enough to remove.",
    );
  });

  it("cleanup_text_does_not_say_nothing_was_removed_when_only_replaced_document_versions_were", () => {
    const versionsOnly = { ...CLEANUP, freedWorktreeBytes: 0, transcriptRowsRemoved: 0, depsDirsRemoved: 0, worktreeSlotsRemoved: 0 };
    expect(cleanupText({ ...versionsOnly, knowledgeVersionsRemoved: 2 })).toBe("Freed 0 bytes. Removed 2 replaced document versions.");
    expect(cleanupText({ ...versionsOnly, knowledgeVersionsRemoved: 1 })).toBe("Freed 0 bytes. Removed 1 replaced document version.");
  });
});
