import { useEffect, useId, useRef, useState } from "react";
import { APPROVER_REQUIRED_NOTICE, asDaemonError } from "../../../daemon/errors";
import type { AgentChoice, DispatchDefaults, ModelProvider, RoleChoices } from "../../../sources/surfaces/types";
import { useGate, useServices, useSurface } from "../../services";
import { ActionStatus, useAction, useKeyedActions } from "../../action";
import { Button, Disclosure } from "../../theme";
import { Notice } from "../../widgets";
import { effortsFor, MAX_AUTO_RETRIES, RETRY_MS } from "../workspace/ModelPicker";
import { outcomeOf, usePageSave, type Outcome } from "./pageSave";
import { NOT_CONNECTED_REASON, saveFailureText } from "./settingsModel";
import type { SettingsModel } from "./useSettings";

export function DispatchDefaultsSection({ model }: { model: SettingsModel }) {
  const saved = model.load.status === "ready" ? model.load.snapshot.dispatchDefaults : undefined;
  return saved === undefined ? null : <DefaultsForm model={model} saved={saved} />;
}

type Selection = { model?: string; effort?: string };

const NO_MODELS = "This provider lists no models to choose from. It runs with its own default model.";
const OWN_EFFORT = "It runs with its own default effort.";
const NO_EFFORTS = `No effort levels to choose from. ${OWN_EFFORT}`;

/** The agents a sub-orchestrator may run with; the daemon refuses any other. */
const SUB_ORCHESTRATOR_AGENTS = new Set(["codex", "claude-code", "github-copilot"]);

/** A provider picked fresh: the provider's own model and effort, so no earlier selection carries over. */
function freshChoice(agent: string | null): AgentChoice | null {
  return agent === null ? null : { agent, selection: {} };
}

/** A backup on its primary's provider could never take over: provider limits are kept per provider, whatever the model or effort. */
function duplicatesPrimary(backup: AgentChoice | null, primary: AgentChoice | null): boolean {
  if (backup === null || primary === null) return false;
  return backup.agent === primary.agent;
}

/** One provider's model and effort pickers. `names` are the two labels. */
function PairRows({
  provider,
  selection,
  names,
  idPrefix,
  disabled,
  onChoose,
}: {
  provider: ModelProvider;
  selection: Selection;
  names: { model: string; effort: string };
  idPrefix: string;
  disabled: boolean;
  onChoose: (selection: Selection) => void;
}) {
  const models = provider.models.status === "ok" ? provider.models.value : [];
  const selected = models.find((item) => item.id === selection.model);
  const efforts = effortsFor(provider, selected);
  // A list with nothing to pick stays disabled, and says why in place: the provider runs with its own default.
  const noModels = models.length === 0 && !selection.model;
  const noEfforts = efforts.length === 0 && !selection.effort;
  const modelHint = provider.models.status !== "ok" ? provider.models.reason : noModels ? NO_MODELS : null;
  // A chosen model with no levels says so. Otherwise, with models to pick from, an unsupported effort list is the
  // per-model case: choosing a model fills it in.
  const effortHint = !noEfforts
    ? null
    : selected
      ? `This model has no effort levels. ${OWN_EFFORT}`
      : provider.efforts.status === "ok"
        ? NO_EFFORTS
        : models.length > 0
          ? provider.efforts.reason
          : `${provider.efforts.reason} ${OWN_EFFORT}`;
  return (
    <>
      <div className="settings-row">
        <label htmlFor={`${idPrefix}-model`}>{names.model}</label>
        <select
          id={`${idPrefix}-model`}
          value={selection.model ?? ""}
          disabled={disabled || noModels}
          aria-describedby={modelHint ? `${idPrefix}-model-hint` : undefined}
          onChange={(event) => onChoose(event.target.value ? { model: event.target.value } : {})}
        >
          <option value="">Provider default model</option>
          {selection.model && !selected && <option value={selection.model}>{selection.model} (unavailable)</option>}
          {models.map((item) => (
            <option key={item.id} value={item.id}>
              {item.label}
            </option>
          ))}
        </select>
        {modelHint && (
          <p id={`${idPrefix}-model-hint`} className="settings-hint">
            {modelHint}
          </p>
        )}
      </div>
      <div className="settings-row">
        <label htmlFor={`${idPrefix}-effort`}>{names.effort}</label>
        <select
          id={`${idPrefix}-effort`}
          value={selection.effort ?? ""}
          disabled={disabled || noEfforts}
          aria-describedby={effortHint ? `${idPrefix}-effort-hint` : undefined}
          onChange={(event) => onChoose({ ...selection, effort: event.target.value || undefined })}
        >
          <option value="">Provider default effort</option>
          {selection.effort && !efforts.includes(selection.effort) && <option value={selection.effort}>{selection.effort} (unavailable)</option>}
          {efforts.map((effort) => (
            <option key={effort} value={effort}>
              {effort}
            </option>
          ))}
        </select>
        {effortHint && (
          <p id={`${idPrefix}-effort-hint`} className="settings-hint">
            {effortHint}
          </p>
        )}
      </div>
    </>
  );
}

/** A provider picker, then the chosen provider's model and effort pickers. `allowed` limits the providers offered. */
function ChoiceRows({
  idPrefix,
  names,
  none,
  providers,
  allowed = () => true,
  primary,
  choice,
  disabled,
  onAgent,
  onSelection,
}: {
  idPrefix: string;
  names: { provider: string; model: string; effort: string };
  none: string;
  providers: ModelProvider[];
  allowed?: (provider: ModelProvider) => boolean;
  /** The backup's primary provider: listed but disabled, so a saved choice of it still shows. */
  primary?: string | null;
  choice: AgentChoice | null;
  disabled: boolean;
  onAgent: (agent: string | null) => void;
  onSelection: (choice: AgentChoice) => void;
}) {
  const offered = providers.filter(allowed);
  const chosen = offered.find((provider) => provider.id === choice?.agent);
  return (
    <>
      <div className="settings-row">
        <label htmlFor={`${idPrefix}-provider`}>{names.provider}</label>
        <select
          id={`${idPrefix}-provider`}
          value={choice?.agent ?? ""}
          disabled={disabled}
          onChange={(event) => onAgent(event.target.value || null)}
        >
          <option value="">{none}</option>
          {choice && !chosen && <option value={choice.agent}>{choice.agent} (unavailable)</option>}
          {offered.map((provider) => {
            const available = provider.launchable && provider.installed;
            const reason = provider.id === primary ? " (same as primary)" : available ? "" : " (unavailable)";
            return (
              <option key={provider.id} value={provider.id} disabled={!available || provider.id === primary}>
                {provider.name}
                {reason}
              </option>
            );
          })}
        </select>
      </div>
      {choice && chosen && (
        <PairRows
          provider={chosen}
          selection={choice.selection}
          names={names}
          idPrefix={idPrefix}
          disabled={disabled}
          onChoose={(selection) => onSelection({ agent: chosen.id, selection })}
        />
      )}
    </>
  );
}

function DefaultsForm({ model, saved }: { model: SettingsModel; saved: DispatchDefaults }) {
  const { surfaces } = useServices();
  const gate = useGate();
  const id = useId();
  const [reloads, setReloads] = useState(0);
  const [coldRetries, setColdRetries] = useState(0);
  const catalog = useSurface(() => surfaces.models.catalog(), `dispatch-models:${reloads}`, surfaces.models.provenance, {
    reloadOn: coldRetries,
  });
  const [typed, setTyped] = useState<DispatchDefaults | null>(null);
  const [fresh, setFresh] = useState<{ base: DispatchDefaults; value: DispatchDefaults } | null>(null);
  const lastRead = fresh?.base === saved ? fresh.value : saved;
  const value = typed ?? lastRead;
  const providers = catalog.status === "ok" ? catalog.data.providers : [];
  const cold =
    model.live &&
    catalog.status === "ok" &&
    providers.some((provider) => provider.models.status === "unknown");
  useEffect(() => {
    if (!cold) {
      setColdRetries(0);
      return;
    }
    if (coldRetries >= MAX_AUTO_RETRIES) return;
    const timer = setTimeout(() => setColdRetries((count) => count + 1), RETRY_MS);
    return () => clearTimeout(timer);
  }, [cold, coldRetries]);
  const locked = model.live && !(gate.connected && gate.connection.approver);
  const reason = model.live && !gate.connected ? NOT_CONNECTED_REASON : locked ? APPROVER_REQUIRED_NOTICE : null;
  const change = (next: DispatchDefaults) => setTyped(next);
  const choose = (agent: string, selection: Selection) => {
    const next = { ...value.providers };
    if (selection.model || selection.effort) next[agent] = selection;
    else delete next[agent];
    change({ ...value, providers: next });
  };
  // The implementation primary is the default provider and its saved pair; it is not a role slot.
  const implementation = value.defaultAgent ? { agent: value.defaultAgent, selection: value.providers[value.defaultAgent] ?? {} } : null;
  // What each backup is compared with. A scout with no primary runs the implementation default. An unset
  // sub-orchestrator primary is the Global default, which this page cannot read, so nothing is compared with it.
  const backupPrimary = { implementation, scout: value.scout.primary ?? implementation, subOrchestrator: value.subOrchestrator.primary };
  const roleRows = (
    role: "scout" | "subOrchestrator",
    slot: keyof RoleChoices,
    names: { provider: string; model: string; effort: string },
    none: string,
    allowed?: (provider: ModelProvider) => boolean,
  ) => {
    const roles = value[role];
    const set = (next: AgentChoice | null) => change({ ...value, [role]: { ...roles, [slot]: next } });
    return (
      <ChoiceRows
        idPrefix={`${id}-${role}-${slot}`}
        names={names}
        none={none}
        providers={providers}
        allowed={allowed}
        primary={slot === "backup" ? backupPrimary[role]?.agent : undefined}
        choice={roles[slot]}
        disabled={locked}
        onAgent={(agent) => set(freshChoice(agent))}
        onSelection={set}
      />
    );
  };

  // Refresh models settles when the catalog read it asked for finishes; the action waits on that answer.
  const refresh = useAction();
  const refreshDone = useRef<((outcome: Outcome) => void) | null>(null);
  useEffect(() => {
    const done = refreshDone.current;
    if (done === null || catalog.status === "loading") return;
    refreshDone.current = null;
    done(
      catalog.status === "ok"
        ? { kind: "saved", text: "Model list refreshed." }
        : { kind: "failed", text: `The model list could not be refreshed. ${catalog.reason}` },
    );
  }, [catalog]);
  const refreshModels = () =>
    void refresh.run(
      "Refreshing the model list…",
      () =>
        new Promise<Outcome>((resolve) => {
          setColdRetries(0);
          refreshDone.current = resolve;
          setReloads((n) => n + 1);
        }),
    );

  // Clearing edits the form only; Save changes sends it. A cleared choice's result stays where its notice was.
  const clears = useKeyedActions<string>();
  const [clearedAgent, setClearedAgent] = useState<string | null>(null);
  const clearChoice = (target: string, edit: () => void) =>
    void clears.run(target, "Clearing…", async () => {
      edit();
      return { kind: "saved", text: "Cleared. Save changes to apply." };
    });
  const agentKey = (agent: string) => `agent:${agent}`;
  const clearAgent = (agent: string) => {
    setClearedAgent(agent);
    clearChoice(agentKey(agent), () => choose(agent, {}));
  };

  usePageSave(reason, async (): Promise<Outcome> => {
    const backups = [
      { what: "The implementation backup", backup: value.implementationBackup, primary: backupPrimary.implementation },
      { what: "The scout backup", backup: value.scout.backup, primary: backupPrimary.scout },
      { what: "The sub-orchestrator backup", backup: value.subOrchestrator.backup, primary: backupPrimary.subOrchestrator },
    ];
    for (const { what, backup, primary } of backups) {
      if (duplicatesPrimary(backup, primary)) {
        return { kind: "failed", text: `${what} uses the same provider as its primary. Choose a different provider, or No backup.` };
      }
    }
    try {
      if (model.live && surfaces.models.validate) {
        if (value.defaultAgent && !value.providers[value.defaultAgent]) {
          const provider = providers.find((item) => item.id === value.defaultAgent);
          if (provider && (!provider.installed || provider.detail)) {
            return { kind: "failed", text: `${provider.name}: ${provider.detail ?? "This provider is unavailable."}` };
          }
        }
        const roleChoices = [value.implementationBackup, value.scout.primary, value.scout.backup, value.subOrchestrator.primary, value.subOrchestrator.backup];
        const checks: Array<[string, Selection]> = Object.entries(value.providers);
        // A role choice with no model or effort is the provider's own default, so there is nothing to check.
        for (const choice of roleChoices) {
          if (choice && (choice.selection.model || choice.selection.effort)) checks.push([choice.agent, choice.selection]);
        }
        for (const [agent, selection] of checks) {
          const checked = await surfaces.models.validate(agent, selection);
          if (checked.status !== "ok") return { kind: "failed", text: `${agent}: ${checked.reason}` };
          if (!checked.data.valid) return { kind: "failed", text: `${agent}: ${checked.data.detail}` };
        }
      }
      const receipt = await surfaces.settings.setGroups({ dispatchDefaults: { value, lastRead } });
      if (receipt.simulated) return outcomeOf({ kind: "fixture" }, "");
      // Keep the accepted values visible until the next settings read catches up.
      setFresh({ base: saved, value: receipt.snapshot.dispatchDefaults ?? value });
      setTyped(null);
      model.reload();
      return outcomeOf({ kind: "saved" }, "Saved. New tasks use these defaults.");
    } catch (error) {
      return outcomeOf({ kind: "failed", message: saveFailureText(asDaemonError(error)) }, "");
    }
  });

  const others = providers.filter((provider) => provider.id !== value.defaultAgent);
  const overridden = others.filter((provider) => value.providers[provider.id] !== undefined).length;
  return (
    <section aria-label="Defaults for new tasks" className="settings-section">
      <p className="settings-intro">
        Applies to new tasks and new conversation turns only. Queued and running tasks are unchanged. A backup is used while its
        primary provider reports that it is out of usage.
      </p>
      {reason && <p className="settings-hint">{reason}</p>}
      {catalog.status === "loading" && <p role="status">Loading the model catalog...</p>}
      {catalog.status !== "loading" && catalog.status !== "ok" && <Notice tone="warn">{catalog.reason}</Notice>}
      <fieldset>
        <legend>Implementation tasks</legend>
        <ChoiceRows
          idPrefix={`${id}-default`}
          names={{ provider: "Default provider", model: "Default model", effort: "Default effort" }}
          none="No default (tasks must choose a provider)"
          providers={providers}
          choice={implementation}
          disabled={locked}
          onAgent={(agent) => change({ ...value, defaultAgent: agent })}
          onSelection={(next) => choose(next.agent, next.selection)}
        />
        <ChoiceRows
          idPrefix={`${id}-backup`}
          names={{ provider: "Backup provider", model: "Backup model", effort: "Backup effort" }}
          none="No backup"
          providers={providers}
          primary={backupPrimary.implementation?.agent}
          choice={value.implementationBackup}
          disabled={locked}
          onAgent={(agent) => change({ ...value, implementationBackup: freshChoice(agent) })}
          onSelection={(next) => change({ ...value, implementationBackup: next })}
        />
        {others.length > 0 && (
          <Disclosure summary="Per-provider overrides" count={overridden > 0 ? `${overridden} set` : undefined}>
            {others.map((provider) => (
              <fieldset key={provider.id} disabled={locked}>
                <legend>{provider.name}</legend>
                {!provider.launchable && <p className="settings-hint">{provider.detail ?? "This provider is unavailable."}</p>}
                <PairRows
                  provider={provider}
                  selection={value.providers[provider.id] ?? {}}
                  names={{ model: `${provider.name} model`, effort: `${provider.name} effort` }}
                  idPrefix={`${id}-${provider.id}`}
                  disabled={false}
                  onChoose={(selection) => choose(provider.id, selection)}
                />
              </fieldset>
            ))}
          </Disclosure>
        )}
      </fieldset>
      <fieldset>
        <legend>Scout tasks</legend>
        {roleRows(
          "scout",
          "primary",
          { provider: "Scout provider", model: "Scout model", effort: "Scout effort" },
          "Same as implementation",
        )}
        {roleRows(
          "scout",
          "backup",
          { provider: "Scout backup provider", model: "Scout backup model", effort: "Scout backup effort" },
          "No backup",
        )}
      </fieldset>
      <fieldset>
        <legend>Sub-orchestrators</legend>
        {roleRows(
          "subOrchestrator",
          "primary",
          { provider: "Sub-orchestrator provider", model: "Sub-orchestrator model", effort: "Sub-orchestrator effort" },
          "Same as the Global orchestrator",
          (provider) => SUB_ORCHESTRATOR_AGENTS.has(provider.id),
        )}
        {roleRows(
          "subOrchestrator",
          "backup",
          {
            provider: "Sub-orchestrator backup provider",
            model: "Sub-orchestrator backup model",
            effort: "Sub-orchestrator backup effort",
          },
          "No backup",
          (provider) => SUB_ORCHESTRATOR_AGENTS.has(provider.id),
        )}
      </fieldset>
      {Object.keys(value.providers)
        .filter((agent) => catalog.status === "ok" && !providers.some((p) => p.id === agent))
        .map((agent) => (
          <Notice key={agent} tone="warn">
            Saved provider {agent} is unavailable.{" "}
            <Button disabled={locked} pending={clears.actionFor(agentKey(agent)).pending} onClick={() => clearAgent(agent)}>
              Clear {agent} choice
            </Button>
          </Notice>
        ))}
      {clearedAgent !== null && <ActionStatus action={clears.actionFor(agentKey(clearedAgent))} />}
      <div className="settings-inline-actions">
        <Button pending={refresh.pending} onClick={refreshModels}>
          Refresh models
        </Button>
        <ActionStatus action={refresh} />
        <Button
          disabled={locked}
          pending={clears.actionFor("defaults").pending}
          onClick={() => clearChoice("defaults", () => change({ ...value, defaultAgent: null, providers: {}, implementationBackup: null }))}
        >
          Clear defaults
        </Button>
        <ActionStatus action={clears.actionFor("defaults")} />
      </div>
    </section>
  );
}
