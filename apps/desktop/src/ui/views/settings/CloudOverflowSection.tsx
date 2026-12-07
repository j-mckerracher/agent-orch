/**
 * Settings > Limits: when this machine is over its limits (DPES-1296). The daemon-wide switch saves the moment it
 * changes, and turning it off stops new placements. The wait before overflow saves with the page's Save bar, like the
 * other limits. The named agent, model and thinking and the data boundary are read-only. Renders nothing when the
 * daemon does not send the group.
 */
import { useEffect, useId, useState } from "react";
import type { SettingsSnapshot } from "../../../sources/surfaces/types";
import { ActionStatus, useAction, type Outcome } from "../../action";
import {
  CLOUD_AFTER_ERROR,
  CLOUD_AFTER_HINT,
  CLOUD_AFTER_LABEL,
  CLOUD_AFTER_MIN,
  CLOUD_AFTER_SAVED,
  CLOUD_SECTION_INTRO,
  CLOUD_SECTION_TITLE,
  CLOUD_SWITCH_HELP,
  CLOUD_SWITCH_LABEL,
  CLOUD_SWITCH_SAVED,
  cloudAgentLine,
  dataBoundarySentence,
} from "../../cloudOverflowCopy";
import { outcomeOf, usePageSave } from "./pageSave";
import { Field, Section, useLockReason } from "./SupervisionSection";
import { INVALID_REASON, parseWhole } from "./supervisionModel";
import type { SettingsModel } from "./useSettings";
import { useSettingsGroups, type SettingsGroupsModel } from "./useSettingsGroups";
import type { CloudOverflowSettings } from "../../../sources/surfaces/types";

/** The wait in whole seconds when it is at least the daemon's minimum, else undefined. */
function secondsOf(text: string): number | undefined {
  const value = parseWhole(text);
  return value !== null && value >= CLOUD_AFTER_MIN ? value : undefined;
}

export function CloudOverflowSection({ model }: { model: SettingsModel }) {
  const groups = useSettingsGroups();
  const { fresh, dropFresh } = groups;
  const snapshot: SettingsSnapshot | null = model.load.status === "ready" ? model.load.snapshot : null;
  // A newer read replaces the snapshot a save answered with.
  useEffect(() => dropFresh(), [snapshot, dropFresh]);
  const current = fresh ?? snapshot;
  if (current === null || current.cloudOverflow === undefined) return null;
  return <CloudOverflowFields model={model} groups={groups} overflow={current.cloudOverflow} onSaved={model.reload} />;
}

/** Mounted only while the wait field holds an edit, so a save of any other section never resends it. */
function PendingAfterSave({ reason, run }: { reason: string | null; run: () => Promise<Outcome> }) {
  usePageSave(reason, run);
  return null;
}

function CloudOverflowFields({
  model,
  groups,
  overflow,
  onSaved,
}: {
  model: SettingsModel;
  groups: SettingsGroupsModel;
  overflow: CloudOverflowSettings;
  onSaved: () => void;
}) {
  const [typed, setTyped] = useState<string | null>(null);
  const { locked, reason: lockReason } = useLockReason(model);
  // An untouched field follows the daemon on every refresh; a typed one is never overwritten.
  const shown = typed ?? String(overflow.afterSeconds);
  const parsed = secondsOf(shown);
  const saveAfter = async (): Promise<Outcome> => {
    // The Save bar runs this with the latest draft, which can turn invalid while an earlier section saves.
    const sent = secondsOf(shown);
    if (sent === undefined) return { kind: "failed", text: CLOUD_AFTER_ERROR };
    const result = await groups.save({ cloudOverflow: { afterSeconds: sent } });
    if (result.kind === "saved") {
      // The draft is cleared only when it still equals the text this save sent, so an edit typed meanwhile is kept.
      setTyped((text) => (text === shown ? null : text));
      onSaved();
    }
    return outcomeOf(result, CLOUD_AFTER_SAVED);
  };

  return (
    <Section title={CLOUD_SECTION_TITLE} intro={CLOUD_SECTION_INTRO}>
      <CloudSwitch model={model} groups={groups} enabled={overflow.enabled} />
      <Field
        label={CLOUD_AFTER_LABEL}
        hint={CLOUD_AFTER_HINT}
        value={shown}
        error={parsed === undefined ? CLOUD_AFTER_ERROR : null}
        readOnly={locked}
        numeric
        onChange={setTyped}
      />
      {typed !== null && <PendingAfterSave reason={lockReason ?? (parsed === undefined ? INVALID_REASON : null)} run={saveAfter} />}
      <p className="settings-hint">{cloudAgentLine(overflow)}</p>
      <p className="settings-hint">{dataBoundarySentence(overflow.agent, overflow.model)}</p>
    </Section>
  );
}

/** The daemon-wide switch. It saves the moment it changes, like the autonomy switches. */
function CloudSwitch({ model, groups, enabled }: { model: SettingsModel; groups: SettingsGroupsModel; enabled: boolean }) {
  const id = useId();
  const { locked, reason } = useLockReason(model);
  const action = useAction();
  const [pending, setPending] = useState<boolean | null>(null);
  const shown = pending ?? enabled;

  const change = (next: boolean) => {
    if (action.pending) return;
    void action.run("Saving…", async () => {
      setPending(next);
      try {
        const result = await groups.save({ cloudOverflow: { enabled: next } });
        if (result.kind === "saved") model.reload();
        return outcomeOf(result, CLOUD_SWITCH_SAVED);
      } finally {
        setPending(null);
      }
    });
  };

  return (
    <div className="settings-switch">
      <div className="settings-field">
        <input
          id={id}
          type="checkbox"
          role="switch"
          checked={shown}
          disabled={locked}
          aria-disabled={action.pending || undefined}
          aria-busy={action.pending || undefined}
          aria-describedby={`${id}-hint`}
          onChange={(event) => change(event.target.checked)}
        />
        <label htmlFor={id}>{CLOUD_SWITCH_LABEL}</label>
      </div>
      <p id={`${id}-hint`} className="settings-hint">
        {CLOUD_SWITCH_HELP}
      </p>
      {reason !== null && <p className="settings-reason">{reason}</p>}
      <ActionStatus action={action} />
    </div>
  );
}
