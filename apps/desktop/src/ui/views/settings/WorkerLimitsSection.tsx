/**
 * Settings > Limits: the most worker agents that run at once, in all and in any one project. Its fields save with the page's
 * Save bar, like the other limits on the page.
 */
import { useEffect, useState } from "react";
import type { SettingsSnapshot, WorkerLimits } from "../../../sources/surfaces/types";
import { outcomeOf, usePageSave } from "./pageSave";
import { Field, Section, useLockReason } from "./SupervisionSection";
import { INVALID_REASON, parseWhole } from "./supervisionModel";
import type { SettingsModel } from "./useSettings";
import { useSettingsGroups, type SettingsGroupsModel } from "./useSettingsGroups";

const MIN = 1;
const MAX = 64;
const INTRO = "The most worker agents that run at once, in all and in any one repository. Tasks past a limit wait for capacity.";
const HINT = `Whole number from ${MIN} to ${MAX}.`;
const RANGE_ERROR = `Enter a whole number from ${MIN} to ${MAX}.`;
const SAVED_TEXT = "Saved. New limits apply to tasks that start after this.";

type WorkerField = keyof WorkerLimits;
const FIELDS: readonly WorkerField[] = ["maxConcurrentWorkers", "maxWorkersPerProject"];
const LABEL: Record<WorkerField, string> = { maxConcurrentWorkers: "Max concurrent workers", maxWorkersPerProject: "Max workers per repository" };

/** The whole number in `text` when it is from 1 to 64, else null. */
function limitOf(text: string): number | null {
  const value = parseWhole(text);
  return value !== null && value >= MIN && value <= MAX ? value : null;
}

/** Renders nothing until the page has read the settings, and nothing when the daemon cannot change them. */
export function WorkerLimitsSection({ model }: { model: SettingsModel }) {
  const groups = useSettingsGroups();
  const { fresh, dropFresh } = groups;
  const snapshot: SettingsSnapshot | null = model.load.status === "ready" ? model.load.snapshot : null;
  // A newer read replaces the snapshot a save answered with.
  useEffect(() => dropFresh(), [snapshot, dropFresh]);
  const saved = (fresh ?? snapshot)?.workerLimits;
  if (saved === undefined) return null;
  return <WorkerLimitFields model={model} groups={groups} saved={saved} onSaved={model.reload} />;
}

function WorkerLimitFields({ model, groups, saved, onSaved }: { model: SettingsModel; groups: SettingsGroupsModel; saved: WorkerLimits; onSaved: () => void }) {
  const [typed, setTyped] = useState<Partial<Record<WorkerField, string>>>({});
  const { locked, reason: lockReason } = useLockReason(model);
  // An untouched field follows the daemon on every refresh; a typed one is never overwritten.
  const shown: Record<WorkerField, string> = {
    maxConcurrentWorkers: String(saved.maxConcurrentWorkers),
    maxWorkersPerProject: String(saved.maxWorkersPerProject),
    ...typed,
  };
  const invalid = FIELDS.some((field) => limitOf(shown[field]) === null);
  const reason = lockReason ?? (invalid ? INVALID_REASON : null);
  usePageSave(reason, async () => {
    // The values this save sends; on success only the drafts still equal to them are cleared.
    const submitted = { ...shown };
    const result = await groups.save({
      workerLimits: {
        maxConcurrentWorkers: limitOf(submitted.maxConcurrentWorkers) ?? saved.maxConcurrentWorkers,
        maxWorkersPerProject: limitOf(submitted.maxWorkersPerProject) ?? saved.maxWorkersPerProject,
      },
    });
    if (result.kind === "saved") {
      // Clears only drafts still equal to what was sent, so an edit typed while the save was pending is kept.
      setTyped((current) => {
        const newer: Partial<Record<WorkerField, string>> = {};
        for (const field of FIELDS) {
          const text = current[field];
          if (text !== undefined && text !== submitted[field]) newer[field] = text;
        }
        return newer;
      });
      onSaved();
    }
    return outcomeOf(result, SAVED_TEXT);
  });

  return (
    <Section title="Worker limits" intro={INTRO}>
      {FIELDS.map((field) => (
        <Field
          key={field}
          label={LABEL[field]}
          hint={HINT}
          value={shown[field]}
          error={limitOf(shown[field]) === null ? RANGE_ERROR : null}
          readOnly={locked}
          numeric
          onChange={(text) => setTyped((current) => ({ ...current, [field]: text }))}
        />
      ))}
    </Section>
  );
}
