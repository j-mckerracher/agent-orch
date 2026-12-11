/**
 * Settings > Agents: default model and effort for cloud tasks (`deepagents` harness).
 * Saves with the Agents page Save bar via `settings.set({ cloud_defaults })`, leaving local
 * `dispatch_defaults` untouched. Renders nothing when an older daemon omits `cloud_defaults`.
 */
import { useEffect, useId, useState } from "react";
import type { CloudDefaultsSettings, SettingsSnapshot } from "../../../sources/surfaces/types";
import type { Outcome } from "../../action";
import { outcomeOf, usePageSave } from "./pageSave";
import { Section, useLockReason } from "./SupervisionSection";
import type { SettingsModel } from "./useSettings";
import { useSettingsGroups, type SettingsGroupsModel } from "./useSettingsGroups";

type Draft = { model: string | null; effort: string | null };

export function CloudAgentsSection({ model }: { model: SettingsModel }) {
  const groups = useSettingsGroups();
  const { fresh, dropFresh } = groups;
  const snapshot: SettingsSnapshot | null = model.load.status === "ready" ? model.load.snapshot : null;
  useEffect(() => dropFresh(), [snapshot, dropFresh]);
  const current = fresh ?? snapshot;
  if (current === null || current.cloudDefaults === undefined) return null;
  return <CloudAgentsFields model={model} groups={groups} defaults={current.cloudDefaults} onSaved={model.reload} />;
}

/** Mounted only while a draft differs from saved values, so saving another section does not resend cloud_defaults. */
function PendingCloudDefaultsSave({ reason, run }: { reason: string | null; run: () => Promise<Outcome> }) {
  usePageSave(reason, run);
  return null;
}

function CloudAgentsFields({
  model,
  groups,
  defaults,
  onSaved,
}: {
  model: SettingsModel;
  groups: SettingsGroupsModel;
  defaults: CloudDefaultsSettings;
  onSaved: () => void;
}) {
  const id = useId();
  const [draft, setDraft] = useState<Draft | null>(null);
  const { locked, reason: lockReason } = useLockReason(model);
  const shown: Draft = draft ?? { model: defaults.model, effort: defaults.effort };
  const dirty = draft !== null && (draft.model !== defaults.model || draft.effort !== defaults.effort);

  const save = async (): Promise<Outcome> => {
    const sent = shown;
    const result = await groups.save({ cloudDefaults: { model: sent.model, effort: sent.effort } });
    if (result.kind === "saved") {
      setDraft((current) => (current && current.model === sent.model && current.effort === sent.effort ? null : current));
      onSaved();
    }
    return outcomeOf(result, "Saved. New cloud tasks use these defaults.");
  };

  return (
    <Section title="Cloud agents" intro={`Defaults for new cloud tasks (${defaults.harness} harness).`}>
      {lockReason && <p className="settings-hint">{lockReason}</p>}
      <div className="settings-row">
        <label htmlFor={`${id}-model`}>Cloud default model</label>
        <select
          id={`${id}-model`}
          value={shown.model ?? ""}
          disabled={locked}
          onChange={(event) => setDraft({ ...shown, model: event.target.value || null })}
        >
          <option value="">Default ({defaults.defaultModel})</option>
          {shown.model && !defaults.models.includes(shown.model) && (
            <option value={shown.model}>{shown.model} (unavailable)</option>
          )}
          {defaults.models.map((item) => (
            <option key={item} value={item}>
              {item}
            </option>
          ))}
        </select>
      </div>
      <div className="settings-row">
        <label htmlFor={`${id}-effort`}>Cloud default effort</label>
        <select
          id={`${id}-effort`}
          value={shown.effort ?? ""}
          disabled={locked}
          onChange={(event) => setDraft({ ...shown, effort: event.target.value || null })}
        >
          <option value="">Default ({defaults.defaultEffort})</option>
          {shown.effort && !defaults.efforts.includes(shown.effort) && (
            <option value={shown.effort}>{shown.effort} (unavailable)</option>
          )}
          {defaults.efforts.map((item) => (
            <option key={item} value={item}>
              {item}
            </option>
          ))}
        </select>
      </div>
      {dirty && <PendingCloudDefaultsSave reason={lockReason} run={save} />}
    </Section>
  );
}
