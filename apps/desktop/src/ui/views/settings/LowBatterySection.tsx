/**
 * Settings > Limits: the low-battery pause (DPES-1273). On battery power, with the charge below the threshold, new
 * dispatch waits; tasks already running continue. Dispatch resumes at the threshold plus five points, or as soon as the
 * machine is plugged in. Saves with the page's Save bar, like the other limits on the page.
 */
import { useEffect, useState } from "react";
import type { SettingsSnapshot } from "../../../sources/surfaces/types";
import type { Outcome } from "../../action";
import { outcomeOf, usePageSave } from "./pageSave";
import { Field, Section, useLockReason } from "./SupervisionSection";
import { INVALID_REASON, parseWhole } from "./supervisionModel";
import type { SettingsModel } from "./useSettings";
import { useSettingsGroups, type SettingsGroupsModel } from "./useSettingsGroups";

const MIN = 5;
const MAX = 95;
/** Dispatch resumes this many points above the threshold, so a charge that hovers at it does not flap. The daemon's margin. */
const RESUME_MARGIN = 5;
const INTRO = "Holds new dispatch while this machine runs on battery and its charge is below the threshold. Running tasks continue.";
const HINT = `Whole number from ${MIN} to ${MAX}. Leave it empty to turn the pause off.`;
const RANGE_ERROR = `Enter a whole number from ${MIN} to ${MAX}, or leave it empty to turn the pause off.`;
const UNSUPPORTED =
  "This machine has no battery the daemon can read, so the pause cannot run here. It reads batteries on macOS and Windows.";
const UNREADABLE =
  "The battery charge could not be read, so the pause cannot judge it. Dispatch is not held for the battery until a reading succeeds.";
const SAVED_TEXT = "Saved. The pause applies from the next dispatch check.";

/** Null for an empty field (pause off), the threshold for a whole number from 5 to 95, else undefined. */
function thresholdOf(text: string): number | null | undefined {
  if (text.trim() === "") return null;
  const value = parseWhole(text);
  return value !== null && value >= MIN && value <= MAX ? value : undefined;
}

/** Renders nothing until the page has read the settings, and nothing when the daemon does not send the setting. */
export function LowBatterySection({ model }: { model: SettingsModel }) {
  const groups = useSettingsGroups();
  const { fresh, dropFresh } = groups;
  const snapshot: SettingsSnapshot | null = model.load.status === "ready" ? model.load.snapshot : null;
  // A newer read replaces the snapshot a save answered with.
  useEffect(() => dropFresh(), [snapshot, dropFresh]);
  const current = fresh ?? snapshot;
  if (current === null || current.lowBatteryThresholdPercent === undefined) return null;
  return <LowBatteryFields model={model} groups={groups} current={current} onSaved={model.reload} />;
}

/**
 * Registers the threshold with the page's Save bar. It is mounted only while the field holds an edit, so a save of any
 * other section never resends a threshold the user did not change.
 */
function PendingThresholdSave({ reason, run }: { reason: string | null; run: () => Promise<Outcome> }) {
  usePageSave(reason, run);
  return null;
}

function LowBatteryFields({
  model,
  groups,
  current,
  onSaved,
}: {
  model: SettingsModel;
  groups: SettingsGroupsModel;
  current: SettingsSnapshot;
  onSaved: () => void;
}) {
  const [typed, setTyped] = useState<string | null>(null);
  const { locked, reason: lockReason } = useLockReason(model);
  const saved = current.lowBatteryThresholdPercent ?? null;
  const battery = current.lowBattery;
  const supported = battery?.supported !== false;
  // A battery is present but its charge is not reported, and the machine is not on mains power.
  const chargeUnknown = battery?.supported === true && battery.percent === null && battery.onAcPower !== true;
  // An untouched field follows the daemon on every refresh; a typed one is never overwritten.
  const shown = typed ?? (saved === null ? "" : String(saved));
  const parsed = thresholdOf(shown);
  const reason = lockReason ?? (parsed === undefined ? INVALID_REASON : null);
  const save = async (): Promise<Outcome> => {
    // The Save bar runs this section with its latest draft, which can turn invalid while an earlier section saves.
    // An invalid draft fails here; it must not write the previous threshold and report success.
    const submitted = shown;
    const sent = thresholdOf(submitted);
    if (sent === undefined) return { kind: "failed", text: RANGE_ERROR };
    const result = await groups.save({ lowBatteryThresholdPercent: sent });
    if (result.kind === "saved") {
      // The draft is cleared only when it still equals the text this save sent, so an edit typed meanwhile is kept.
      setTyped((text) => (text === submitted ? null : text));
      onSaved();
    }
    return outcomeOf(result, SAVED_TEXT);
  };
  return (
    <Section title="Low-battery pause" intro={INTRO}>
      <Field
        label="Pause new dispatch below this battery percent"
        hint={HINT}
        value={shown}
        error={parsed === undefined ? RANGE_ERROR : null}
        readOnly={locked || !supported}
        numeric
        onChange={setTyped}
      />
      {typed !== null && supported && <PendingThresholdSave reason={reason} run={save} />}
      {!supported && <p className="settings-hint">{UNSUPPORTED}</p>}
      {chargeUnknown && battery?.paused !== true && saved !== null && (
        <p className="settings-hint" data-testid="low-battery-unreadable">
          {UNREADABLE}
        </p>
      )}
      {battery?.paused === true && saved !== null && (
        <p className="settings-hint" data-testid="low-battery-status">
          {battery.percent === null
            ? `Dispatch is paused. The battery charge could not be read, so the pause keeps its last decision. It resumes at ${saved + RESUME_MARGIN}% or when the machine is plugged in.`
            : `Dispatch is paused: the battery is at ${battery.percent}%. It resumes at ${saved + RESUME_MARGIN}% or when the machine is plugged in.`}
        </p>
      )}
    </Section>
  );
}
