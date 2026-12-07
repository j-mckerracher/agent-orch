/** Settings > Agent Permissions: time-bound CLI permissions section. Hidden quietly when the daemon lacks `cli_permissions`. */
import { Fragment, useId, useRef, useState } from "react";
import { APPROVER_REQUIRED_NOTICE, asDaemonError } from "../../../daemon/errors";
import type { CliDurationCode } from "../../../daemon/types";
import { notOk, observation } from "../../../sources/surfaces/result";
import type { CliGrant, CliGrantPolicy, CliGrantsSnapshot } from "../../../sources/surfaces/types";
import { ActionStatus, CLEAR_MS, useKeyedActions } from "../../action";
import { Dialog } from "../../Dialog";
import { basename } from "../../format";
import { useGate, useServices, useStore, useSurface } from "../../services";
import { Badge, Button, Pill } from "../../theme";
import { Notice } from "../../widgets";
import {
  CLI_CODEX_NOTE,
  CLI_DURATION_OPTIONS,
  CLI_FIXTURE_TEXT,
  CLI_NAME_REASON,
  CLI_NOT_CONNECTED_REASON,
  CLI_REVOKE_LOCKED_NOTE,
  CLI_SECTION_TITLE,
  CLI_STANCE_TEXT,
  DEFAULT_CLI_DURATION,
  GUARDED_CLIS_DEFAULT,
  cliExpiryText,
  cliGrantFailureText,
  cliRevokeFailureText,
  cliScopeText,
  cliStatusChip,
  isCliGrantActive,
  isValidCliName,
} from "./cliPermissionsModel";
import { projectCode } from "./projectCode";

export const CLI_PERMISSIONS_POLL_MS = 15_000;

function CliPermissionsBody({
  grants,
  policy,
  fixture,
  reload,
  headingId,
}: {
  grants: CliGrant[];
  policy: CliGrantPolicy;
  fixture: boolean;
  reload: () => void;
  headingId: string;
}) {
  const { surfaces, data } = useServices();
  const gate = useGate();
  const source = surfaces.cliPermissions;
  const { projects } = useStore(data);
  const guardedClis = policy.guardedClis.length > 0 ? policy.guardedClis : [...GUARDED_CLIS_DEFAULT];
  const durationOptions =
    policy.durations.length > 0
      ? CLI_DURATION_OPTIONS.filter((opt) => policy.durations.includes(opt.value))
      : CLI_DURATION_OPTIONS;

  const [adding, setAdding] = useState(false);
  const [showEnded, setShowEnded] = useState(false);
  const [cli, setCli] = useState<string>("");
  const [duration, setDuration] = useState<CliDurationCode>(DEFAULT_CLI_DURATION);
  const [scopeKind, setScopeKind] = useState<"machine" | "project">("machine");
  const [projectId, setProjectId] = useState<string>("");
  const [busy, setBusy] = useState<string | null>(null);
  const [announcement, setAnnouncement] = useState<{ kind: "ok" | "bad"; text: string } | null>(null);
  const revokes = useKeyedActions<string>();
  const [departed, setDeparted] = useState<ReadonlyMap<string, number>>(() => new Map());

  const working = useRef(false);
  const clearTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const rows = useRef(new Map<string, HTMLLIElement>());
  const ids = {
    cli: useId(),
    cliOptions: useId(),
    duration: useId(),
    scope: useId(),
    project: useId(),
    reason: useId(),
  };

  const live = !fixture;
  const locked = live && !(gate.connected && gate.connection.approver);
  const projectOptions = (projects.data ?? [])
    .filter((row) => row.archived !== true)
    .map((row) => ({ value: projectCode(row.id), label: basename(row.id) }));

  const cliName = cli.trim();
  const projectMissing = scopeKind === "project" && projectId === "";
  const formBlocked =
    live && !gate.connected
      ? CLI_NOT_CONNECTED_REASON
      : locked
        ? APPROVER_REQUIRED_NOTICE
        : !isValidCliName(cliName)
          ? CLI_NAME_REASON
          : projectMissing
            ? "Choose a CLI and a repository."
            : null;

  const nowMs = Date.now();
  const activeGrants = grants.filter((grant) => isCliGrantActive(grant, nowMs));
  const endedGrants = grants.filter((grant) => !isCliGrantActive(grant, nowMs));
  const visibleGrants = showEnded ? grants : activeGrants;
  // Revoked grants that leave the list keep their results where their rows were until each keyed action clears.
  const goneEntries = Array.from(departed.entries()).filter(
    ([id]) => !visibleGrants.some((grant) => grant.id === id) && revokes.actionFor(id).state.phase !== "idle",
  );

  const finish = (kind: "ok" | "bad", text: string, minor = false) => {
    clearTimeout(clearTimer.current);
    setAnnouncement({ kind, text });
    if (minor && kind === "ok") clearTimer.current = setTimeout(() => setAnnouncement(null), CLEAR_MS);
  };

  const grantCli = async () => {
    if (formBlocked !== null || working.current) return;
    working.current = true;
    setBusy("grant");
    setAnnouncement(null);
    try {
      const scope = scopeKind === "machine" ? ({ kind: "machine" } as const) : ({ kind: "project", id: projectId } as const);
      const receipt = await source.grant({ cli: cliName, scope, duration });
      setAdding(false);
      setCli("");
      setDuration(DEFAULT_CLI_DURATION);
      setScopeKind("machine");
      setProjectId("");
      finish(
        "ok",
        receipt.simulated ? `Allowed ${cliName}. ${receipt.notice ?? CLI_FIXTURE_TEXT}` : `Allowed ${cliName}.`,
        !receipt.simulated,
      );
      reload();
    } catch (error) {
      finish("bad", cliGrantFailureText(asDaemonError(error)));
    } finally {
      working.current = false;
      setBusy(null);
    }
  };

  const revoke = (grant: CliGrant) => {
    if (locked) return;
    const index = visibleGrants.indexOf(grant);
    void revokes
      .run(grant.id, "Revoking…", async () => {
        try {
          const receipt = await source.revoke(grant.id);
          setDeparted((prev) => new Map(prev).set(grant.id, index));
          reload();
          return {
            kind: receipt.simulated ? "fixture" : "saved",
            text: receipt.simulated ? `Revoked ${grant.cli}. ${receipt.notice ?? CLI_FIXTURE_TEXT}` : `Revoked ${grant.cli}.`,
          };
        } catch (error) {
          throw new Error(cliRevokeFailureText(asDaemonError(error)));
        }
      })
      .then(() => rows.current.get(grant.id)?.focus());
  };

  const busyLabel = busy === null ? null : "Allowing…";
  const announced = (
    <div className="settings-result">
      <div role="status" aria-live="polite" aria-label="CLI permissions result">
        {busyLabel !== null && <p className="ui-action-pending">{busyLabel}</p>}
        {announcement?.kind === "ok" && <p>{announcement.text}</p>}
      </div>
      {announcement?.kind === "bad" && (
        <Notice tone="bad" role="alert">
          {announcement.text}
        </Notice>
      )}
    </div>
  );

  return (
    <>
      <div className="settings-head-row">
        <h3 id={headingId}>
          {CLI_SECTION_TITLE}
          {fixture && (
            <>
              {" "}
              <Badge tone="placeholder">Fixture data</Badge>
            </>
          )}
        </h3>
        <Button onClick={() => setAdding(true)}>Allow CLI</Button>
      </div>
      <p className="settings-hint">{CLI_STANCE_TEXT}</p>
      <p className="settings-hint">{CLI_CODEX_NOTE}</p>

      {adding && (
        <Dialog
          title="Allow CLI"
          onClose={() => setAdding(false)}
          footer={
            <>
              <Button onClick={() => setAdding(false)}>Cancel</Button>
              <Button
                variant="primary"
                disabled={formBlocked !== null || busy !== null}
                pending={busy === "grant"}
                onClick={() => void grantCli()}
              >
                Save permission
              </Button>
            </>
          }
        >
          <form
            noValidate
            aria-disabled={locked || undefined}
            onSubmit={(event) => {
              event.preventDefault();
              void grantCli();
            }}
          >
            <fieldset className="settings-fieldset" disabled={locked || busy !== null}>
              <div className="settings-row">
                <label htmlFor={ids.cli} className="settings-label">
                  CLI
                </label>
                <input
                  id={ids.cli}
                  type="text"
                  list={ids.cliOptions}
                  value={cli}
                  placeholder="gh, docker, psql"
                  autoComplete="off"
                  onChange={(event) => setCli(event.target.value)}
                />
                <datalist id={ids.cliOptions}>
                  {guardedClis.map((name) => (
                    <option key={name} value={name} />
                  ))}
                </datalist>
              </div>
              <div className="settings-row">
                <label htmlFor={ids.duration} className="settings-label">
                  Duration
                </label>
                <select
                  id={ids.duration}
                  value={duration}
                  onChange={(event) => setDuration(event.target.value as CliDurationCode)}
                >
                  {durationOptions.map((option) => (
                    <option key={option.value} value={option.value}>
                      {option.label}
                    </option>
                  ))}
                </select>
              </div>
              <div className="settings-row" role="radiogroup" aria-labelledby={ids.scope}>
                <span id={ids.scope} className="settings-label">
                  Scope
                </span>
                <div className="settings-field">
                  <label className="settings-choice">
                    <input
                      type="radio"
                      name={`${ids.scope}-kind`}
                      value="machine"
                      checked={scopeKind === "machine"}
                      onChange={() => {
                        setScopeKind("machine");
                        setProjectId("");
                      }}
                    />
                    All repositories (machine)
                  </label>
                  <label className="settings-choice">
                    <input
                      type="radio"
                      name={`${ids.scope}-kind`}
                      value="project"
                      checked={scopeKind === "project"}
                      onChange={() => setScopeKind("project")}
                    />
                    One repository
                  </label>
                </div>
              </div>
              {scopeKind === "project" && (
                <div className="settings-row">
                  <label htmlFor={ids.project} className="settings-label">
                    Repository
                  </label>
                  <select id={ids.project} value={projectId} onChange={(event) => setProjectId(event.target.value)}>
                    <option value="">{projectOptions.length === 0 ? "No repositories to choose" : "Choose a repository"}</option>
                    {projectOptions.map((option) => (
                      <option key={option.value} value={option.value}>
                        {option.label}
                      </option>
                    ))}
                  </select>
                </div>
              )}
            </fieldset>
            {formBlocked !== null && <p className="settings-reason">{formBlocked}</p>}
          </form>
          {announced}
        </Dialog>
      )}

      {endedGrants.length > 0 && (
        <label className="settings-choice">
          <input type="checkbox" checked={showEnded} onChange={(event) => setShowEnded(event.target.checked)} />
          Show expired and revoked ({endedGrants.length})
        </label>
      )}

      {visibleGrants.length === 0 && goneEntries.length === 0 ? (
        <p className="settings-hint">No active CLI permissions. Guarded CLIs will prompt before running.</p>
      ) : (
        <ul className="settings-grants" aria-label="CLI permissions">
          {visibleGrants.map((grant, index) => {
            const chip = cliStatusChip(grant, nowMs);
            const active = isCliGrantActive(grant, nowMs);
            const scope = cliScopeText(grant);
            return (
              <Fragment key={grant.id}>
                {goneEntries
                  .filter(([, at]) => at === index)
                  .map(([id]) => (
                    <li key={`gone:${id}`} className="settings-grant">
                      <ActionStatus action={revokes.actionFor(id)} />
                    </li>
                  ))}
                <li
                  ref={(node) => {
                    if (node) rows.current.set(grant.id, node);
                    else rows.current.delete(grant.id);
                  }}
                  tabIndex={-1}
                  className="settings-grant"
                >
                  <div className="settings-grant-title">
                    <code>{grant.cli}</code>
                    <span>{scope}</span>
                    <Pill tone={chip.tone}>{chip.text}</Pill>
                  </div>
                  <span className="settings-hint">{cliExpiryText(grant, nowMs)}</span>
                  {active && (
                    <Button
                      aria-label={`Revoke CLI permission: ${grant.cli} (${scope})`}
                      aria-describedby={locked ? `${ids.reason}-revoke` : undefined}
                      disabled={locked || busy !== null}
                      pending={revokes.actionFor(grant.id).pending}
                      onClick={() => revoke(grant)}
                    >
                      Revoke
                    </Button>
                  )}
                  <ActionStatus action={revokes.actionFor(grant.id)} />
                </li>
              </Fragment>
            );
          })}
          {goneEntries
            .filter(([, at]) => at >= visibleGrants.length)
            .map(([id]) => (
              <li key={`gone:${id}`} className="settings-grant">
                <ActionStatus action={revokes.actionFor(id)} />
              </li>
            ))}
        </ul>
      )}
      {locked && (
        <p id={`${ids.reason}-revoke`} className="settings-reason">
          {CLI_REVOKE_LOCKED_NOTE}
        </p>
      )}
      {!adding && announced}
    </>
  );
}

export function CliPermissionsSection() {
  const { surfaces } = useServices();
  const gate = useGate();
  const source = surfaces.cliPermissions;
  const live = source.provenance.kind === "daemon";
  const supported = !live || gate.connection.capabilities.includes("cli_permissions");
  const [nonce, setNonce] = useState(0);
  const headingId = useId();

  const loaded = useSurface(
    () =>
      supported
        ? source.list(true)
        : Promise.resolve(
            notOk<CliGrantsSnapshot>(
              source.provenance,
              "unsupported",
              "This daemon has no CLI permissions.",
              observation(Date.now()),
            ),
          ),
    `cli-permissions#${nonce}`,
    source.provenance,
    supported ? { pollMs: CLI_PERMISSIONS_POLL_MS, onFocus: true } : undefined,
  );

  const last = useRef<typeof loaded | null>(null);
  if (loaded.status !== "loading") last.current = loaded;
  const result = loaded.status === "loading" && last.current !== null ? last.current : loaded;

  if (!supported || result.status === "unsupported" || result.status === "loading") return null;
  if (gate.settling && result.status !== "ok") return null;

  return (
    <section aria-labelledby={headingId} className="settings-section">
      {result.status !== "ok" ? (
        <>
          <h3 id={headingId}>{CLI_SECTION_TITLE}</h3>
          <Notice tone="warn" role="status">
            CLI permissions could not be read. {result.reason}
          </Notice>
        </>
      ) : (
        <CliPermissionsBody
          grants={result.data.grants}
          policy={result.data.policy}
          fixture={!live}
          headingId={headingId}
          reload={() => setNonce((value) => value + 1)}
        />
      )}
    </section>
  );
}
