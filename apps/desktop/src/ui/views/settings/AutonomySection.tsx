/**
 * Settings > Agent Permissions: the switches and the default worker permission. Each saves the moment it changes
 * (`autonomous_actions`, `chat_pr_delivery`, `mcp.enabled`, the unattended and pull-request switches, and
 * `default_task_permission`, `question_stance`). A setting the daemon does not send is left out.
 */
import { useEffect, useId, useState } from "react";
import { APPROVER_REQUIRED_NOTICE, asDaemonError } from "../../../daemon/errors";
import type { QuestionStance } from "../../../daemon/types";
import type { DefaultTaskPermission, GroupsPatch, SettingsSnapshot } from "../../../sources/surfaces/types";
import { ActionStatus, useAction } from "../../action";
import { useGate, useServices } from "../../services";
import { Disclosure } from "../../theme";
import { permissionLabel } from "../workspace/permissionLevel";
import { FIXTURE_SAVE_TEXT, NOT_CONNECTED_REASON, saveFailureText } from "./settingsModel";
import type { SettingsModel } from "./useSettings";

export const AUTONOMOUS_LABEL = "Let the orchestrator act on its own";
export const AUTONOMOUS_CONSEQUENCE =
  "When this is on, the orchestrator starts tasks, retries and cancels them, sends messages to waiting tasks, organizes workstreams, records learnings and routes work to workstreams by itself after your messages, and a workstream's coordinator starts the tasks for work routed to it. Revising a task, merging, removing a repository, holding a decision and saving a preference are never done on its own. When this is off, every action waits for your approval, unless a standing approval covers it.";
export const AUTONOMOUS_ON_SAVED_TEXT = "Saved. The orchestrator now starts, retries and cancels tasks without asking.";
export const AUTONOMOUS_OFF_SAVED_TEXT = "Saved. The orchestrator now waits for your approval before it starts, retries or cancels a task.";
export const CHAT_PR_LABEL = "Propose tasks that end in a pull request";
export const CHAT_PR_CONSEQUENCE =
  "When this is off, chat can only propose a report or a review on this machine. When it is on, a task you approve from chat can end in a pull request, in a repository set to a pull request mode.";
export const CHAT_PR_SAVED_TEXT = "Saved. New proposals follow this setting; proposals already waiting are checked again when you approve them.";
export const MCP_LABEL = "Chat looks up tasks and proposes actions";
export const MCP_CONSEQUENCE =
  "When on, the orchestrator chat can look up a task's state and its saved report, and it can propose actions while it answers. A proposed action is checked the same way as a card from its reply: an action the autonomy settings allow runs at once, and any other waits in Review for your approval. Applies from the next message.";
export const MCP_SAVED_TEXT = "Saved. The next message in the orchestrator chat follows this setting.";

export const UNATTENDED_PR_LABEL = "Run pull-request tasks without asking";
export const UNATTENDED_PR_CONSEQUENCE =
  "When this is on, autonomous actions and standing approvals can start a task that ends in a pull request without an approval card. When this is off, each such task waits for your approval.";
export const UNATTENDED_FULL_LABEL = "Run full-permission tasks without asking";
export const UNATTENDED_FULL_CONSEQUENCE =
  "When this is on, autonomous actions and standing approvals can start a task at the Full permission level without an approval card. Full lets the agent run any command and edit any file your account can. When this is off, each such task waits for your approval.";
export const AUTO_PR_LABEL = "Automatically create GitHub pull requests when workers finish";
export const AUTO_PR_CONSEQUENCE =
  "When a local task that delivers a pull request succeeds, MCAO pushes its branch and opens a pull request into the repository's base branch. Turning this on also publishes eligible completed local pull-request tasks already waiting in the backlog, in the same way.";
export const AUTO_PR_SAVED_TEXT = "Saved. New local tasks follow this setting, and eligible completed local pull-request tasks already waiting in the backlog are published too.";
export const DEFAULT_PERMISSION_LABEL = "Default worker permission";
export const DEFAULT_PERMISSION_HINT = "The level a new task starts at when nobody chooses one.";
export const DEFAULT_PERMISSION_CONSEQUENCE =
  "Full lets the agent run any command and edit any file your account can, with no sandbox and no approval checks.";
export const DEFAULT_PERMISSION_SAVED_TEXT = "Saved. New tasks that do not choose a level start at this one.";

export const QUESTION_STANCE_LABEL = "How orchestrators handle worker questions";
export const QUESTION_STANCE_SAVED_TEXT = "Saved. Questions workers raise from now on follow this setting; questions already open stay where they are.";

interface StanceOption {
  value: QuestionStance;
  label: string;
  detail: string;
}

export const QUESTION_STANCE_OPTIONS: readonly StanceOption[] = [
  {
    value: "always_ask_user",
    label: "Always ask me",
    detail: "Worker questions go straight to Review & Decisions, without an orchestrator answering first.",
  },
  {
    value: "escalate_uncertain",
    label: "Escalate judgment calls",
    detail: "Orchestrators answer straightforward factual questions and escalate judgment calls to the global orchestrator, then to Review & Decisions.",
  },
  {
    value: "decide_when_confident",
    label: "Decide when confident",
    detail: "The dispatching orchestrator answers when it has the context and escalates to the global orchestrator when unsure. Only a question neither can answer reaches Review & Decisions.",
  },
  {
    value: "always_decide",
    label: "Always decide and log",
    detail: "Orchestrators answer worker questions themselves and log every decision. Actions needing your approval wait in Review & Decisions; other unrun actions are refused back.",
  },
];

/** The settings that save the moment they change: each is a snapshot field with the same name in `GroupsPatch`. */
type ImmediateKey = "autonomousActions" | "chatPrDelivery" | "mcpEnabled" | "unattendedPrTasks" | "unattendedFullPermission" | "autoCreatePullRequests" | "defaultTaskPermission" | "questionStance";
type ImmediateValue<K extends ImmediateKey> = NonNullable<SettingsSnapshot[K]>;
type SwitchKey = Exclude<ImmediateKey, "defaultTaskPermission" | "questionStance">;

interface SwitchSpec {
  key: SwitchKey;
  label: string;
  hint: string;
  detail: string;
  savedText: string | ((on: boolean) => string);
}

const SWITCHES: readonly SwitchSpec[] = [
  { key: "autonomousActions", label: AUTONOMOUS_LABEL, hint: "Starts, retries and cancels tasks without asking.", detail: AUTONOMOUS_CONSEQUENCE, savedText: (on) => (on ? AUTONOMOUS_ON_SAVED_TEXT : AUTONOMOUS_OFF_SAVED_TEXT) },
  { key: "chatPrDelivery", label: CHAT_PR_LABEL, hint: "You still approve each one.", detail: CHAT_PR_CONSEQUENCE, savedText: CHAT_PR_SAVED_TEXT },
  { key: "mcpEnabled", label: MCP_LABEL, hint: "Each proposed action is checked like a card in Review.", detail: MCP_CONSEQUENCE, savedText: MCP_SAVED_TEXT },
  { key: "unattendedPrTasks", label: UNATTENDED_PR_LABEL, hint: "Starts pull-request tasks without a card.", detail: UNATTENDED_PR_CONSEQUENCE, savedText: "Saved. New tasks follow this setting." },
  { key: "unattendedFullPermission", label: UNATTENDED_FULL_LABEL, hint: "Starts Full tasks without a card.", detail: UNATTENDED_FULL_CONSEQUENCE, savedText: "Saved. New tasks follow this setting." },
  { key: "autoCreatePullRequests", label: AUTO_PR_LABEL, hint: "Opens pull requests for new tasks and for completed tasks already waiting in the backlog.", detail: AUTO_PR_CONSEQUENCE, savedText: (on) => (on ? AUTO_PR_SAVED_TEXT : "Saved. New local tasks follow this setting.") },
];

/**
 * One setting that saves the moment it changes. The value being saved shows at once, and the daemon's answer shows until
 * the page reads a newer snapshot. A change while one is saving is refused and says so.
 */
function useImmediateSave<K extends ImmediateKey>(model: SettingsModel, snapshot: SettingsSnapshot, key: K, savedText: string | ((next: ImmediateValue<K>) => string)) {
  const { surfaces } = useServices();
  const gate = useGate();
  const [pending, setPending] = useState<ImmediateValue<K> | null>(null);
  const [fresh, setFresh] = useState<ImmediateValue<K> | null>(null);
  const [refused, setRefused] = useState(false);
  const action = useAction();
  useEffect(() => setFresh(null), [snapshot]);
  const saved = snapshot[key];
  const locked = model.live && !(gate.connected && gate.connection.approver);
  const blocked = model.live && !gate.connected ? NOT_CONNECTED_REASON : locked ? APPROVER_REQUIRED_NOTICE : null;

  // A flip while one is saving is refused and says so; the control keeps its focus, so it is aria-disabled, not disabled.
  const change = (next: ImmediateValue<K>) => {
    if (action.pending) {
      setRefused(true);
      return;
    }
    setRefused(false);
    // Inside the run, so a Retry shows the value being saved too, not the old one.
    void action.run("Saving…", async () => {
      setPending(next);
      try {
        const receipt = await surfaces.settings.setGroups({ [key]: next } as GroupsPatch);
        if (receipt.simulated) return { kind: "fixture", text: FIXTURE_SAVE_TEXT };
        setFresh((receipt.snapshot[key] ?? next) as ImmediateValue<K>);
        model.reload();
        return { kind: "saved", text: typeof savedText === "function" ? savedText(next) : savedText };
      } catch (error) {
        throw new Error(saveFailureText(asDaemonError(error)));
      } finally {
        setPending(null);
      }
    });
  };

  return { saved, shown: pending ?? fresh ?? saved, locked, blocked, action, refused, change };
}

function SwitchRow({ model, snapshot, spec }: { model: SettingsModel; snapshot: SettingsSnapshot; spec: SwitchSpec }) {
  const id = useId();
  const { saved, shown, locked, blocked, action, refused, change } = useImmediateSave(model, snapshot, spec.key, spec.savedText);
  if (saved === undefined) return null;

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
        <label htmlFor={id}>{spec.label}</label>
      </div>
      <p id={`${id}-hint`} className="settings-hint">
        {spec.hint}
      </p>
      {blocked !== null && <p className="settings-reason">{blocked}</p>}
      <Disclosure summary="Details">
        <p className="settings-hint">{spec.detail}</p>
      </Disclosure>
      <ActionStatus action={action} />
      {refused && action.pending && <p className="settings-hint">Still saving the last change. Change it again when this finishes.</p>}
    </div>
  );
}

const DEFAULT_PERMISSION_LEVELS: readonly DefaultTaskPermission[] = ["restricted", "auto", "full"];

/** The default worker permission: a selector that saves when it changes. Shown only when the daemon sends the setting. */
function DefaultPermissionRow({ model, snapshot }: { model: SettingsModel; snapshot: SettingsSnapshot }) {
  const id = useId();
  const { saved, shown, locked, blocked, action, refused, change } = useImmediateSave(model, snapshot, "defaultTaskPermission", DEFAULT_PERMISSION_SAVED_TEXT);
  if (saved === undefined) return null;

  return (
    <div className="settings-row">
      <label htmlFor={id}>{DEFAULT_PERMISSION_LABEL}</label>
      <div className="settings-field">
        <select
          id={id}
          value={shown}
          disabled={locked}
          aria-disabled={action.pending || undefined}
          aria-busy={action.pending || undefined}
          aria-describedby={`${id}-hint`}
          onChange={(event) => change(event.target.value as DefaultTaskPermission)}
        >
          {DEFAULT_PERMISSION_LEVELS.map((level) => (
            <option key={level} value={level}>
              {permissionLabel(level)}
            </option>
          ))}
        </select>
      </div>
      <p id={`${id}-hint`} className="settings-hint">
        {DEFAULT_PERMISSION_HINT}
      </p>
      {blocked !== null && <p className="settings-reason">{blocked}</p>}
      <Disclosure summary="Details">
        <p className="settings-hint">{DEFAULT_PERMISSION_CONSEQUENCE}</p>
      </Disclosure>
      <ActionStatus action={action} />
      {refused && action.pending && <p className="settings-hint">Still saving the last change. Change it again when this finishes.</p>}
    </div>
  );
}

/** How orchestrators handle worker questions: a radio group that saves when it changes. Shown only when the daemon sends the setting. */
function QuestionStanceRow({ model, snapshot }: { model: SettingsModel; snapshot: SettingsSnapshot }) {
  const id = useId();
  const { saved, shown, locked, blocked, action, refused, change } = useImmediateSave(model, snapshot, "questionStance", QUESTION_STANCE_SAVED_TEXT);
  if (saved === undefined) return null;
  const active = QUESTION_STANCE_OPTIONS.find((option) => option.value === shown) ?? QUESTION_STANCE_OPTIONS[0]!;

  return (
    <div className="settings-switch">
      <fieldset className="settings-stance" disabled={locked} aria-busy={action.pending || undefined}>
        <legend>{QUESTION_STANCE_LABEL}</legend>
        <p id={`${id}-hint`} className="settings-hint">
          {active.detail}
        </p>
        <div className="settings-stance-options" role="radiogroup" aria-label={QUESTION_STANCE_LABEL} aria-describedby={`${id}-hint`}>
          {QUESTION_STANCE_OPTIONS.map((option) => (
            <label key={option.value} className="settings-stance-option">
              <input
                type="radio"
                name={`question-stance-${id}`}
                value={option.value}
                checked={shown === option.value}
                disabled={locked}
                aria-disabled={action.pending || undefined}
                onChange={() => change(option.value)}
              />
              <span>{option.label}</span>
            </label>
          ))}
        </div>
      </fieldset>
      {blocked !== null && <p className="settings-reason">{blocked}</p>}
      <ActionStatus action={action} />
      {refused && action.pending && <p className="settings-hint">Still saving the last change. Change it again when this finishes.</p>}
    </div>
  );
}

export function AutonomySection({ model }: { model: SettingsModel }) {
  const snapshot = model.load.status === "ready" ? model.load.snapshot : null;
  if (snapshot === null || (SWITCHES.every((spec) => snapshot[spec.key] === undefined) && snapshot.defaultTaskPermission === undefined && snapshot.questionStance === undefined)) return null;
  return (
    <section aria-label="Autonomy switches" className="settings-section">
      {SWITCHES.map((spec) => (
        <SwitchRow key={spec.key} model={model} snapshot={snapshot} spec={spec} />
      ))}
      <DefaultPermissionRow model={model} snapshot={snapshot} />
      <QuestionStanceRow model={model} snapshot={snapshot} />
    </section>
  );
}
