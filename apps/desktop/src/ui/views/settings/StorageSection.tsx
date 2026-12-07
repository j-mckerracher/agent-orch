/**
 * The Storage section of Settings (DPES-1220): what MCAO keeps on this machine, how long each kind of record is kept,
 * and one cleanup pass. A save that shortens what is kept shows what it would remove first, and saves only once the
 * person confirms. Saving removes nothing by itself.
 */
import { useEffect, useId, useRef, useState } from "react";
import { APPROVER_REQUIRED_NOTICE, asDaemonError } from "../../../daemon/errors";
import type { RetentionSettings, StoragePreview, StorageSource, StorageUsage } from "../../../sources/surfaces/types";
import { ActionStatus, useAction, type Outcome } from "../../action";
import { useGate, useServices, useSurface } from "../../services";
import { Button } from "../../theme";
import { Notice } from "../../widgets";
import { FIXTURE_SAVE_TEXT, NOT_CONNECTED_REASON, saveFailureText } from "./settingsModel";
import { SaveButton, useSaveGuard } from "./SaveBar";
import {
  CAP_PROTECTED_TEXT,
  INVALID_REASON,
  PREVIEW_FAILED_TEXT,
  RETENTION_CONTROLS,
  RETENTION_FIELDS,
  RETENTION_UNAVAILABLE,
  STORAGE_INTRO,
  STORAGE_SAVED_TEXT,
  USAGE_UNSUPPORTED,
  choiceValue,
  choicesFor,
  cleanupText,
  databaseText,
  kindText,
  optionText,
  orchestratorText,
  proposedRetention,
  repoText,
  shortenedFields,
  taskStatusText,
  worktreesText,
  type RetentionField,
  type RetentionTyped,
} from "./storageModel";
import type { SettingsModel } from "./useSettings";
import { useSettingsGroups, type SettingsGroupsModel } from "./useSettingsGroups";

/** The reason saving is blocked for lack of a connection or the approver, else null. Cleanup is blocked by the same reason. */
function useStorageLock(model: SettingsModel): { locked: boolean; reason: string | null } {
  const gate = useGate();
  const locked = model.live && !(gate.connected && gate.connection.approver);
  return { locked, reason: model.live && !gate.connected ? NOT_CONNECTED_REASON : locked ? APPROVER_REQUIRED_NOTICE : null };
}

export function StorageSection({ model }: { model: SettingsModel }) {
  const groups = useSettingsGroups();
  const headingId = useId();
  const snapshot = model.load.status === "ready" ? model.load.snapshot : null;
  const { dropFresh } = groups;
  // A newer read replaces the snapshot a save answered with.
  useEffect(() => dropFresh(), [snapshot, dropFresh]);
  const saved = groups.fresh?.retention ?? snapshot?.retention;
  return (
    <section aria-labelledby={headingId} className="settings-section">
      <h3 id={headingId}>Use and retention</h3>
      <p className="settings-intro">{STORAGE_INTRO}</p>
      <UsageFigures />
      {snapshot !== null &&
        (saved === undefined ? (
          <p className="settings-hint">{RETENTION_UNAVAILABLE}</p>
        ) : (
          <RetentionForm model={model} saved={saved} groups={groups} />
        ))}
      <CleanupPass model={model} />
    </section>
  );
}

/** What MCAO keeps now. Zero reads the figures; each refresh measures again first. */
function UsageFigures() {
  const { surfaces } = useServices();
  const source = surfaces.storage;
  const [pass, setPass] = useState(0);
  const usage = useSurface(() => (pass === 0 ? source.usage() : source.refresh()), `storage-usage#${pass}`, source.provenance);
  // A refresh keeps the last answer on screen while it measures, so the figures and the button do not move.
  const last = useRef<{ data: StorageUsage | null; failure: string | null }>({ data: null, failure: null });
  if (usage.status === "ok") last.current = { data: usage.data, failure: null };
  if (usage.status === "unavailable" || usage.status === "unknown") last.current = { data: null, failure: usage.reason };
  if (usage.status === "unsupported") return <Notice tone="warn" role="status">{USAGE_UNSUPPORTED}</Notice>;
  if (usage.status === "loading" && pass === 0) return <p className="settings-hint" role="status">Measuring storage.</p>;
  const { data, failure } = last.current;
  return (
    <>
      {usage.status === "loading" && <p className="settings-hint" role="status">Measuring storage.</p>}
      {failure !== null && (
        <Notice tone="warn" role="alert">
          Storage use could not be read. {failure}
        </Notice>
      )}
      {data !== null && <Figures data={data} />}
      <Button pending={usage.status === "loading"} onClick={() => setPass((count) => count + 1)}>
        {failure !== null ? "Retry" : "Refresh figures"}
      </Button>
    </>
  );
}

function Figures({ data }: { data: StorageUsage }) {
  return (
    <>
      <ul>
        <li>{databaseText(data.databaseBytes, data.capMb)}</li>
        <li>{taskStatusText(data.taskStatusBytes)}</li>
        <li>{worktreesText(data.worktreesBytes)}</li>
      </ul>
      {data.capExceededProtectedOnly && <Notice tone="warn">{CAP_PROTECTED_TEXT}</Notice>}
      <ul aria-label="Use by record kind">
        {data.byKind.map((row) => (
          <li key={row.kind}>{kindText(row)}</li>
        ))}
      </ul>
      <ul aria-label="Use by orchestrator">
        {data.byOrchestrator.map((row) => (
          <li key={`${row.targetKind}:${row.targetId}`}>{orchestratorText(row)}</li>
        ))}
      </ul>
      <ul aria-label="Worktrees by repository">
        {data.worktreesByRepo.map((row) => (
          <li key={row.projectId}>{repoText(row)}</li>
        ))}
      </ul>
    </>
  );
}

interface Pending {
  retention: RetentionSettings;
  preview: StoragePreview;
}

interface Status {
  tone: "ok" | "info" | "bad";
  text: string;
}

function RetentionForm({ model, saved, groups }: { model: SettingsModel; saved: RetentionSettings; groups: SettingsGroupsModel }) {
  const { surfaces } = useServices();
  const { locked, reason: lockReason } = useStorageLock(model);
  const { tried, guard } = useSaveGuard();
  const reasonId = useId();
  const [typed, setTyped] = useState<RetentionTyped>({});
  const [pending, setPending] = useState<Pending | null>(null);
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState<Status | null>(null);
  const { retention, errors } = proposedRetention(saved, typed);
  const invalid = Object.keys(errors).length > 0;
  const reason = lockReason ?? (invalid ? INVALID_REASON : null);

  const saveNow = async (next: RetentionSettings) => {
    setBusy(true);
    const result = await groups.save({ retention: next });
    setBusy(false);
    setPending(null);
    if (result.kind === "saved") {
      setTyped({});
      setNotice({ tone: "ok", text: STORAGE_SAVED_TEXT });
      void model.reload();
    } else if (result.kind === "fixture") {
      setNotice({ tone: "info", text: FIXTURE_SAVE_TEXT });
    } else {
      setNotice({ tone: "bad", text: result.message });
    }
  };

  // A save that shortens what is kept shows what it would remove, and waits for the confirmation.
  const review = async () => {
    if (shortenedFields(saved, retention).length === 0) return saveNow(retention);
    setBusy(true);
    const read = await surfaces.storage.preview(retention);
    setBusy(false);
    if (read.status !== "ok") {
      setNotice({ tone: "bad", text: PREVIEW_FAILED_TEXT });
      return;
    }
    setNotice(null);
    setPending({ retention, preview: read.data });
  };

  return (
    <>
      <form noValidate aria-label="Record retention" onSubmit={guard(reason, () => void review())}>
        {RETENTION_FIELDS.map((field) => (
          <RetentionControl
            key={field}
            field={field}
            saved={saved[field]}
            text={typed[field] ?? choiceValue(saved[field])}
            error={errors[field] ?? null}
            locked={locked}
            onChange={(value) => setTyped((current) => ({ ...current, [field]: value }))}
          />
        ))}
        <SaveButton label="Save storage settings" reason={reason} saving={busy} tried={tried} reasonId={reasonId} />
      </form>
      {pending && (
        <section aria-label="What these settings remove" className="settings-section">
          {pending.preview.items.length === 0 ? (
            <p className="settings-hint">Nothing would be removed now.</p>
          ) : (
            <ul aria-label="Removed by these settings">
              {pending.preview.items.map((item) => (
                <li key={item.kind}>{item.summary}</li>
              ))}
            </ul>
          )}
          <div className="settings-actions">
            <Button variant="primary" pending={busy} onClick={() => void saveNow(pending.retention)}>
              Confirm and save
            </Button>
            <Button onClick={() => setPending(null)}>Cancel</Button>
          </div>
        </section>
      )}
      {notice &&
        (notice.tone === "bad" ? (
          <Notice tone="bad" role="alert">
            {notice.text}
          </Notice>
        ) : (
          <p role="status">{notice.text}</p>
        ))}
    </>
  );
}

function RetentionControl({
  field,
  saved,
  text,
  error,
  locked,
  onChange,
}: {
  field: RetentionField;
  saved: number | null;
  text: string;
  error: string | null;
  locked: boolean;
  onChange: (text: string) => void;
}) {
  const id = useId();
  const hintId = `${id}-hint`;
  const errorId = `${id}-error`;
  const control = RETENTION_CONTROLS[field];
  if (control.choices) {
    return (
      <div className="settings-row">
        <label htmlFor={id}>{control.label}</label>
        <select id={id} value={text} disabled={locked} aria-describedby={hintId} onChange={(event) => onChange(event.target.value)}>
          {choicesFor(field, saved).map((choice) => (
            <option key={choiceValue(choice)} value={choiceValue(choice)}>
              {optionText(field, choice)}
            </option>
          ))}
        </select>
        <p id={hintId} className="settings-hint">
          {control.hint}
        </p>
      </div>
    );
  }
  return (
    <div className="settings-row">
      <label htmlFor={id}>{control.label}</label>
      <input
        id={id}
        type="number"
        inputMode="numeric"
        step={1}
        value={text}
        disabled={locked}
        aria-invalid={error ? "true" : undefined}
        aria-describedby={error ? `${hintId} ${errorId}` : hintId}
        onChange={(event) => onChange(event.target.value)}
      />
      <p id={hintId} className="settings-hint">
        {control.hint}
      </p>
      {error && (
        <p id={errorId} role="alert" className="settings-error">
          {error}
        </p>
      )}
    </div>
  );
}

async function cleanUpOutcome(source: StorageSource): Promise<Outcome> {
  try {
    const receipt = await source.cleanup();
    return receipt.simulated ? { kind: "fixture", text: receipt.notice } : { kind: "saved", text: cleanupText(receipt.result) };
  } catch (error) {
    return { kind: "failed", text: saveFailureText(asDaemonError(error)) };
  }
}

/** One pass with the saved settings, now. Its answer says what it freed. */
function CleanupPass({ model }: { model: SettingsModel }) {
  const { surfaces } = useServices();
  const { locked } = useStorageLock(model);
  const headingId = useId();
  const action = useAction();
  return (
    <section aria-labelledby={headingId} className="settings-section">
      <h4 id={headingId}>Clean up now</h4>
      <p className="settings-hint">Runs one pass with the saved settings, and reports what it freed. Nothing else is removed.</p>
      <Button
        disabled={locked || action.pending}
        pending={action.pending}
        onClick={() => void action.run("Cleaning up…", () => cleanUpOutcome(surfaces.storage))}
      >
        Clean up now
      </Button>
      <ActionStatus action={action} />
    </section>
  );
}
