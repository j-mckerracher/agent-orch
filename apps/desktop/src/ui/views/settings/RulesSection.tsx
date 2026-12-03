/** The "Orchestrator rules" section of Settings > Orchestrator (`orchestrator_rules`): standing rules injected into every orchestrator turn. */
import { useEffect, useId, useState } from "react";
import { APPROVER_REQUIRED_NOTICE, asDaemonError } from "../../../daemon/errors";
import { MAX_RULES_BYTES, byteLength, normalizeRules, validateRulesText } from "../../../sources/surfaces/projectDefaults";
import { useGate, useServices } from "../../services";
import { Notice } from "../../widgets";
import { outcomeOf, usePageSave } from "./pageSave";
import { NOT_CONNECTED_REASON, saveFailureText } from "./settingsModel";
import type { SettingsModel } from "./useSettings";

export const ORCHESTRATOR_RULES_LABEL = "Global orchestrator rules";
export const ORCHESTRATOR_RULES_INTRO = "Standing instructions injected into every global, workstream, and repository orchestrator turn.";
export const ORCHESTRATOR_RULES_PLACEHOLDER =
  "For example: Always delegate code edits to workers. Prefer small, focused pull requests.";
export const ORCHESTRATOR_RULES_HINT =
  "Applies across all repositories unless a user message explicitly overrides it. Leave empty to clear.";
export const ORCHESTRATOR_RULES_REFUSED_TEXT =
  `The daemon refused these rules. Keep them within ${MAX_RULES_BYTES.toLocaleString()} bytes with no control characters other than tabs and line breaks.`;

export function RulesSection({ model }: { model: SettingsModel }) {
  const snapshot = model.load.status === "ready" ? model.load.snapshot : null;
  // An older daemon does not send the setting: hide the section cleanly.
  if (snapshot === null || snapshot.orchestratorRules === undefined) return null;
  return <RulesForm model={model} snapshotRules={snapshot.orchestratorRules} snapshotKey={snapshot} />;
}

function RulesForm({ model, snapshotRules, snapshotKey }: { model: SettingsModel; snapshotRules: string | null; snapshotKey: unknown }) {
  const { surfaces } = useServices();
  const gate = useGate();
  const inputId = useId();
  const hintId = useId();
  const errorId = useId();
  const headingId = useId();
  const [fresh, setFresh] = useState<{ rules: string | null } | null>(null);
  const [typed, setTyped] = useState<string | null>(null);
  useEffect(() => setFresh(null), [snapshotKey]);

  const saved = fresh ? fresh.rules : snapshotRules;
  const value = typed ?? saved ?? "";
  const normalized = normalizeRules(value);
  const bytes = normalized === null ? 0 : byteLength(normalized);
  const error = validateRulesText(value);
  const locked = model.live && !(gate.connected && gate.connection.approver);
  const reason = model.live && !gate.connected ? NOT_CONNECTED_REASON : locked ? APPROVER_REQUIRED_NOTICE : error;

  usePageSave(reason, async () => {
    try {
      const orchestratorRules = normalizeRules(value);
      const receipt = await surfaces.settings.setGroups({ orchestratorRules });
      if (receipt.simulated) return outcomeOf({ kind: "fixture" }, "");
      const rules = receipt.snapshot.orchestratorRules ?? orchestratorRules;
      setFresh({ rules });
      setTyped(null);
      model.reload();
      return outcomeOf(
        { kind: "saved" },
        rules === null ? "Cleared. No global rules will be injected." : "Saved. Global rules apply from the next orchestrator turn.",
      );
    } catch (err) {
      const daemonError = asDaemonError(err);
      return outcomeOf(
        { kind: "failed", message: daemonError.kind === "invalid-params" ? ORCHESTRATOR_RULES_REFUSED_TEXT : saveFailureText(daemonError) },
        "",
      );
    }
  });

  const describedBy = [hintId, error !== null ? errorId : null].filter(Boolean).join(" ") || undefined;

  return (
    <section aria-labelledby={headingId} className="settings-section">
      <h3 id={headingId}>Orchestrator rules</h3>
      <p className="settings-intro">{ORCHESTRATOR_RULES_INTRO}</p>
      <div className="settings-row">
        <label htmlFor={inputId}>{ORCHESTRATOR_RULES_LABEL}</label>
        <textarea
          id={inputId}
          className="settings-rules"
          rows={8}
          value={value}
          placeholder={ORCHESTRATOR_RULES_PLACEHOLDER}
          disabled={locked}
          aria-invalid={error !== null}
          aria-describedby={describedBy}
          onChange={(event) => setTyped(event.target.value)}
        />
        <p id={hintId} className="settings-hint">
          {ORCHESTRATOR_RULES_HINT} ({bytes.toLocaleString()} / {MAX_RULES_BYTES.toLocaleString()} bytes)
        </p>
        {error !== null && (
          <Notice tone="bad" id={errorId} role="alert">
            {error}
          </Notice>
        )}
      </div>
    </section>
  );
}
