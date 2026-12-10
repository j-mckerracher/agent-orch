/** DPES-1105 Phase 5: the "Standing approvals" section of the Settings page. Hidden quietly for a daemon without the capability. */
import { Fragment, useEffect, useId, useRef, useState } from "react";
import { APPROVER_REQUIRED_NOTICE, asDaemonError } from "../../../daemon/errors";
import { basename } from "../../format";
import { notOk, observation } from "../../../sources/surfaces/result";
import type { GrantItem, GrantPolicy, GrantTerms, GrantsSnapshot, Workstream } from "../../../sources/surfaces/types";
import { ActionStatus, CLEAR_MS, useKeyedActions } from "../../action";
import { useGate, useServices, useStore, useSurface } from "../../services";
import { Badge, Button, Disclosure, Pill } from "../../theme";
import { Dialog } from "../../Dialog";
import { Notice } from "../../widgets";
import { SaveButton, useSaveGuard } from "./SaveBar";
import {
  FIXTURE_TEXT,
  INTRO_TEXT,
  INVALID_REASON,
  MERGE_BADGE,
  MERGE_BUDGET_NOTE,
  MERGE_CONFIRM_TEXT,
  MERGE_INTRO_TEXT,
  MERGE_INVALID_REASON,
  MERGE_TITLE,
  NEVER_GRANTED_TEXT,
  NOT_CONNECTED_REASON,
  REVOKE_LOCKED_NOTE,
  SECTION_TITLE,
  TOKEN_NOTE,
  UPDATE_NOTE,
  createFailureText,
  createdText,
  deleteActiveConfirmText,
  deleteFailureText,
  deletedText,
  branchPrefixText,
  hasErrors,
  hasMergeErrors,
  initialDraft,
  initialMergeDraft,
  isActive,
  isMergeGrant,
  kindLabel,
  maxHours,
  mergeCreateFailureText,
  mergeLimits,
  mergeOffered,
  mergeTermsOf,
  offeredKinds,
  revokeFailureText,
  revokedText,
  scopeText,
  shortGrantId,
  statusChip,
  termsOf,
  timeLeftText,
  tokensText,
  usesLeftText,
  validateDraft,
  validateMerge,
  type GrantDraft,
  type MergeDraft,
} from "./grantsModel";
import { projectCode } from "./projectCode";

/** A grant ends with no push from the daemon, so the list is read again on this interval. */
export const GRANTS_POLL_MS = 15_000;

type Field = "scope" | "kinds" | "hours" | "uses" | "budget";
type MergeField = "scope" | "prefix" | "hours" | "uses" | "budget" | "confirmed";

const describedBy = (...ids: Array<string | false | null | undefined>) => ids.filter(Boolean).join(" ") || undefined;

function GrantsBody({ grants, policy, fixture, reload, headingId }: { grants: GrantItem[]; policy: GrantPolicy; fixture: boolean; reload: () => void; headingId: string }) {
  const { surfaces, data } = useServices();
  const gate = useGate();
  const source = surfaces.grants;
  const { projects } = useStore(data);
  const [typed, setTyped] = useState<GrantDraft | null>(null);
  const [touched, setTouched] = useState<ReadonlySet<Field>>(new Set());
  const [busy, setBusy] = useState<string | null>(null);
  const [adding, setAdding] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState<GrantItem | null>(null);
  const [announcement, setAnnouncement] = useState<{ kind: "ok" | "bad"; text: string } | null>(null);
  const grantActions = useKeyedActions<string>();
  const [departed, setDeparted] = useState<ReadonlyMap<string, number>>(() => new Map());
  const [lastKind, setLastKind] = useState<ReadonlyMap<string, "revoke" | "delete">>(() => new Map());
  const [mergeTyped, setMergeTyped] = useState<MergeDraft | null>(null);
  const [mergeTouched, setMergeTouched] = useState<ReadonlySet<MergeField>>(new Set());
  const mergeGuard = useSaveGuard();
  const rows = useRef(new Map<string, HTMLLIElement>());
  const headingRef = useRef<HTMLHeadingElement>(null);
  const pendingFocusRef = useRef<string | null>(null);
  const working = useRef(false);
  const ids = { reason: useId(), scope: useId(), kinds: useId(), hours: useId(), uses: useId(), budget: useId(), select: useId() };
  const mergeIds = { reason: useId(), select: useId(), prefix: useId(), hours: useId(), uses: useId(), budget: useId(), confirm: useId() };

  const draft = typed ?? initialDraft(policy);
  const errors = validateDraft(draft, policy);
  const live = !fixture;
  const locked = live && !(gate.connected && gate.connection.approver);
  const reason =
    live && !gate.connected ? NOT_CONNECTED_REASON : locked ? APPROVER_REQUIRED_NOTICE : hasErrors(errors) ? INVALID_REASON : null;
  const shown = (field: Field) => (touched.has(field) ? errors[field] : null);
  const update = (patch: Partial<GrantDraft>, field: Field) => {
    setTyped({ ...draft, ...patch });
    setTouched((current) => new Set(current).add(field));
  };
  const offered = offeredKinds(policy);
  const mergeDraft = mergeTyped ?? initialMergeDraft(policy);
  const mergeErrors = validateMerge(mergeDraft, policy);
  const mergeLimit = mergeLimits(policy);
  const mergeReason =
    live && !gate.connected ? NOT_CONNECTED_REASON : locked ? APPROVER_REQUIRED_NOTICE : hasMergeErrors(mergeErrors) ? MERGE_INVALID_REASON : null;
  const mergeShown = (field: MergeField) => (mergeTouched.has(field) ? mergeErrors[field] : null);
  const updateMerge = (patch: Partial<MergeDraft>, field: MergeField) => {
    setMergeTyped({ ...mergeDraft, ...patch });
    setMergeTouched((current) => new Set(current).add(field));
  };
  const nowMs = Date.now();
  // Deleted grants leave the list; each keeps its result where its row was until its keyed action clears.
  const goneEntries = Array.from(departed.entries()).filter(
    ([id]) => !grants.some((grant) => grant.id === id) && grantActions.actionFor(`delete:${id}`).state.phase !== "idle",
  );
  const deleting = confirmDelete !== null && grantActions.actionFor(`delete:${confirmDelete.id}`).pending;

  // Workstreams are read only once the person asks for that scope.
  const wantWorkstreams = draft.scopeKind === "workstream";
  const loadedWorkstreams = useSurface(
    () =>
      wantWorkstreams
        ? surfaces.workstreams.workstreams()
        : Promise.resolve(notOk<Workstream[]>(surfaces.workstreams.provenance, "unsupported", "not asked for", observation(Date.now()))),
    `grants-workstreams:${wantWorkstreams}`,
    surfaces.workstreams.provenance,
  );
  const workstreams = loadedWorkstreams.status === "ok" ? loadedWorkstreams.data : [];
  const projectOptions = (projects.data ?? [])
    .filter((row) => row.archived !== true)
    .map((row) => ({ value: projectCode(row.id), label: basename(row.id) }));
  const scopeOptions = wantWorkstreams
    ? workstreams.map((item) => ({ value: item.id, label: item.title }))
    : projectOptions;

  // A minor confirmation (a new approval) clears itself; a destructive or merge result stays until the next action.
  const clearTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const finish = (kind: "ok" | "bad", text: string, minor = false) => {
    clearTimeout(clearTimer.current);
    setAnnouncement({ kind, text });
    if (minor && kind === "ok") clearTimer.current = setTimeout(() => setAnnouncement(null), CLEAR_MS);
  };

  /** One create for both forms: `blocked` is the form's disabled reason, `reset` clears the form once the grant is saved. */
  const submit = async (blocked: string | null, busyKey: string, terms: GrantTerms, reset: () => void, failure: typeof createFailureText) => {
    if (blocked !== null || working.current) return;
    working.current = true;
    setBusy(busyKey);
    setAnnouncement(null);
    try {
      const receipt = await source.create(terms);
      if (receipt.simulated) {
        finish("ok", receipt.notice ?? FIXTURE_TEXT, busyKey === "create");
      } else {
        finish("ok", createdText(receipt.grant), busyKey === "create");
        reset();
        reload();
      }
    } catch (error) {
      finish("bad", failure(asDaemonError(error)));
    } finally {
      working.current = false;
      setBusy(null);
    }
  };

  const create = () =>
    submit(reason, "create", termsOf(draft, policy), () => {
      setAdding(false);
      setTyped(null);
      setTouched(new Set());
    }, createFailureText);
  const createMerge = () =>
    submit(mergeReason, "merge", mergeTermsOf(mergeDraft), () => {
      setAdding(false);
      // The prefix stays: it is a per-machine choice, not part of one approval.
      setMergeTyped({ ...initialMergeDraft(policy), prefix: mergeDraft.prefix });
      setMergeTouched(new Set());
    }, mergeCreateFailureText);

  const revoke = (grant: GrantItem) => {
    if (locked) return;
    setLastKind((prev) => new Map(prev).set(grant.id, "revoke"));
    void grantActions
      .run(`revoke:${grant.id}`, "Revoking…", async () => {
        try {
          const receipt = await source.revoke(grant.id);
          reload();
          return {
            kind: receipt.simulated ? "fixture" : "saved",
            text: receipt.simulated ? `${revokedText(0)} ${receipt.notice ?? FIXTURE_TEXT}` : revokedText(receipt.stopped),
          };
        } catch (error) {
          throw new Error(revokeFailureText(asDaemonError(error)));
        }
      })
      // The Revoke button is off once the grant ends: focus moves to its row so it is not lost to the page.
      .then(() => rows.current.get(grant.id)?.focus());
  };

  const focusAfterDelete = (deletedId: string) => {
    const idx = grants.findIndex((item) => item.id === deletedId);
    const neighbor = grants[idx + 1] ?? grants[idx - 1];
    // Defer focus until after dialog unmount and list reload so Dialog's opener-restore does not steal it.
    pendingFocusRef.current = neighbor ? neighbor.id : "";
  };

  useEffect(() => {
    if (pendingFocusRef.current === null || confirmDelete !== null) return;
    const targetId = pendingFocusRef.current;
    pendingFocusRef.current = null;
    const target = targetId === "" ? headingRef.current : (rows.current.get(targetId) ?? headingRef.current);
    target?.focus();
  }, [grants, confirmDelete]);

  const remove = (grant: GrantItem) => {
    if (locked) return;
    setLastKind((prev) => new Map(prev).set(grant.id, "delete"));
    const index = grants.findIndex((item) => item.id === grant.id);
    void grantActions.run(`delete:${grant.id}`, "Deleting…", async () => {
      try {
        const receipt = await source.delete(grant.id);
        focusAfterDelete(grant.id);
        setConfirmDelete(null);
        setDeparted((prev) => new Map(prev).set(grant.id, index));
        reload();
        return {
          kind: receipt.simulated ? "fixture" : "saved",
          text: receipt.simulated ? `${deletedText(0)} ${receipt.notice ?? FIXTURE_TEXT}` : deletedText(receipt.stopped),
        };
      } catch (error) {
        throw new Error(deleteFailureText(asDaemonError(error)));
      }
    });
  };

  // One polite region for create and merge. A failure is an alert beside it, and it sits in the Add dialog while that is open.
  const busyLabel = busy === null ? null : busy === "merge" ? "Saving…" : "Creating…";
  const announced = (
    <div className="settings-result">
      <div role="status" aria-live="polite" aria-label="Standing approvals result">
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
        <h3 id={headingId} ref={headingRef} tabIndex={-1}>{SECTION_TITLE}</h3>
        <Button onClick={() => setAdding(true)}>Add</Button>
      </div>
      {adding && (
        <Dialog title="Add a standing approval" onClose={() => setAdding(false)} footer={<Button onClick={() => setAdding(false)}>Cancel</Button>}>
          <p>{INTRO_TEXT}</p>
          <p className="settings-hint">{NEVER_GRANTED_TEXT}</p>
      <form
        noValidate
        aria-disabled={locked || undefined}
        onSubmit={(event) => {
          event.preventDefault();
          void create();
        }}
      >
        <fieldset className="settings-fieldset" disabled={locked || busy !== null}>
          <div className="settings-row" role="radiogroup" aria-labelledby={ids.scope}>
            <span id={ids.scope} className="settings-label">
              Covers
            </span>
            <div className="settings-field">
              {(["project", "workstream"] as const).map((scopeKind) => (
                <label key={scopeKind} className="settings-choice">
                  <input
                    type="radio"
                    name={`${ids.scope}-kind`}
                    value={scopeKind}
                    checked={draft.scopeKind === scopeKind}
                    onChange={() => update({ scopeKind, scopeId: "" }, "scope")}
                  />
                  {scopeKind === "project" ? "One repository" : "One workstream"}
                </label>
              ))}
            </div>
          </div>
          <div className="settings-row">
            <label htmlFor={ids.select} className="settings-label">
              {draft.scopeKind === "project" ? "Repository" : "Workstream"}
            </label>
            <select
              id={ids.select}
              value={draft.scopeId}
              aria-invalid={shown("scope") ? "true" : undefined}
              aria-describedby={describedBy(shown("scope") && `${ids.select}-error`)}
              onChange={(event) => update({ scopeId: event.target.value }, "scope")}
            >
              <option value="">{scopeOptions.length === 0 ? `No ${draft.scopeKind}s to choose` : `Choose a ${draft.scopeKind}`}</option>
              {scopeOptions.map((option) => (
                <option key={option.value} value={option.value}>
                  {option.label}
                </option>
              ))}
            </select>
            {shown("scope") && (
              <p id={`${ids.select}-error`} role="alert" className="settings-error">
                {errors.scope}
              </p>
            )}
          </div>

          <fieldset className="settings-row settings-kinds" aria-describedby={describedBy(ids.kinds, shown("kinds") && `${ids.kinds}-error`)}>
            <legend>Kinds of action</legend>
            {offered.map((kind) => (
              <label key={kind} className="settings-choice">
                <input
                  type="checkbox"
                  value={kind}
                  checked={draft.kinds.includes(kind)}
                  onChange={(event) =>
                    update({ kinds: event.target.checked ? [...draft.kinds, kind] : draft.kinds.filter((item) => item !== kind) }, "kinds")
                  }
                />
                {kindLabel(kind)}
              </label>
            ))}
            <p id={ids.kinds} className="settings-hint">
              {offered.includes("workstream.update") ? `${UPDATE_NOTE} ` : ""}
              Choose at least one.
            </p>
            {shown("kinds") && (
              <p id={`${ids.kinds}-error`} role="alert" className="settings-error">
                {errors.kinds}
              </p>
            )}
          </fieldset>

          <NumberField
            id={ids.hours}
            label="Expires in (hours)"
            hint={`Default ${Math.round(policy.defaultExpiresInSecs / 3600)}, at most ${maxHours(policy)} (7 days). The approval ends then.`}
            value={draft.hours}
            error={shown("hours")}
            onChange={(hours) => update({ hours }, "hours")}
          />
          <NumberField
            id={ids.uses}
            label="Uses"
            hint={`Default ${policy.defaultMaxUses}, at most ${policy.maxMaxUses}. Each action it approves is one use.`}
            value={draft.uses}
            error={shown("uses")}
            onChange={(uses) => update({ uses }, "uses")}
          />
          <NumberField
            id={ids.budget}
            label="Token budget"
            hint={TOKEN_NOTE}
            value={draft.budget}
            error={shown("budget")}
            onChange={(budget) => update({ budget }, "budget")}
          />
        </fieldset>
        <div className="settings-actions">
          <Button
            type="submit"
            variant="primary"
            disabled={reason !== null}
            pending={busy === "create"}
            aria-describedby={reason === null ? undefined : ids.reason}
          >
            Create standing approval
          </Button>
          {reason !== null && (
            <p id={ids.reason} className="settings-reason">
              {reason}
            </p>
          )}
        </div>
      </form>

      {mergeOffered(policy) && (
        <Disclosure summary="Unattended merges (advanced)">
        <form
          noValidate
          aria-label={MERGE_TITLE}
          aria-disabled={locked || undefined}
          className="settings-danger"
          onSubmit={(event) => {
            mergeGuard.guard(mergeReason, () => void createMerge())(event);
            // A blocked save shows every field's error, not only the ones already touched.
            if (mergeReason !== null) setMergeTouched(new Set<MergeField>(["scope", "prefix", "hours", "uses", "budget", "confirmed"]));
          }}
        >
          <fieldset className="settings-fieldset" disabled={locked || busy !== null}>
            <legend>{MERGE_TITLE}</legend>
            <Notice tone="warn">{MERGE_INTRO_TEXT}</Notice>
            <div className="settings-row">
              <label htmlFor={mergeIds.select} className="settings-label">
                Repository for unattended merges
              </label>
              <select
                id={mergeIds.select}
                value={mergeDraft.scopeId}
                aria-invalid={mergeShown("scope") ? "true" : undefined}
                aria-describedby={describedBy(mergeShown("scope") && `${mergeIds.select}-error`)}
                onChange={(event) => updateMerge({ scopeId: event.target.value }, "scope")}
              >
                <option value="">{projectOptions.length === 0 ? "No repositories to choose" : "Choose a repository"}</option>
                {projectOptions.map((option) => (
                  <option key={option.value} value={option.value}>
                    {option.label}
                  </option>
                ))}
              </select>
              {mergeShown("scope") && (
                <p id={`${mergeIds.select}-error`} role="alert" className="settings-error">
                  {mergeErrors.scope}
                </p>
              )}
            </div>
            <div className="settings-row">
              <label htmlFor={mergeIds.prefix}>Branch prefix</label>
              <input
                id={mergeIds.prefix}
                type="text"
                autoComplete="off"
                value={mergeDraft.prefix}
                aria-invalid={mergeShown("prefix") ? "true" : undefined}
                aria-describedby={describedBy(`${mergeIds.prefix}-hint`, mergeShown("prefix") && `${mergeIds.prefix}-error`)}
                onChange={(event) => updateMerge({ prefix: event.target.value }, "prefix")}
              />
              <p id={`${mergeIds.prefix}-hint`} className="settings-hint">
                Merge only pull requests whose branch starts with this, for example mcao/. Required.
              </p>
              {mergeShown("prefix") && (
                <p id={`${mergeIds.prefix}-error`} role="alert" className="settings-error">
                  {mergeErrors.prefix}
                </p>
              )}
            </div>
            <NumberField
              id={mergeIds.hours}
              label="Merge approval expires in (hours)"
              hint={`Default ${mergeLimit.defaultHours}, at most ${mergeLimit.maxHours}. The approval ends then.`}
              value={mergeDraft.hours}
              error={mergeShown("hours")}
              onChange={(hours) => updateMerge({ hours }, "hours")}
            />
            <NumberField
              id={mergeIds.uses}
              label="Merge approval uses"
              hint={`Default ${mergeLimit.defaultUses}, at most ${mergeLimit.maxUses}. Each merge is one use.`}
              value={mergeDraft.uses}
              error={mergeShown("uses")}
              onChange={(uses) => updateMerge({ uses }, "uses")}
            />
            <NumberField
              id={mergeIds.budget}
              label="Merge approval token budget"
              hint={MERGE_BUDGET_NOTE}
              value={mergeDraft.budget}
              error={mergeShown("budget")}
              onChange={(budget) => updateMerge({ budget }, "budget")}
            />
            <div className="settings-row">
              <label className="settings-choice">
                <input
                  type="checkbox"
                  checked={mergeDraft.confirmed}
                  aria-invalid={mergeShown("confirmed") ? "true" : undefined}
                  aria-describedby={describedBy(mergeShown("confirmed") && `${mergeIds.confirm}-error`)}
                  onChange={(event) => updateMerge({ confirmed: event.target.checked }, "confirmed")}
                />
                {MERGE_CONFIRM_TEXT}
              </label>
              {mergeShown("confirmed") && (
                <p id={`${mergeIds.confirm}-error`} role="alert" className="settings-error">
                  {mergeErrors.confirmed}
                </p>
              )}
            </div>
          </fieldset>
          <div className="settings-actions">
            <SaveButton label="Save unattended merge approval" reason={mergeReason} saving={busy === "merge"} tried={mergeGuard.tried} reasonId={mergeIds.reason} />
          </div>
        </form>
        </Disclosure>
      )}

          {announced}
        </Dialog>
      )}
      {grants.length === 0 && goneEntries.length === 0 ? (
        <p className="settings-hint">None yet. Nothing runs without your approval.</p>
      ) : (
        <ul className="settings-grants" aria-label="Standing approvals">
          {grants.map((grant, index) => {
            const chip = statusChip(grant, nowMs);
            const name = `${scopeText(grant)}, ${shortGrantId(grant.id)}`;
            const active = isActive(grant, nowMs);
            const revokeAction = grantActions.actionFor(`revoke:${grant.id}`);
            const rawDeleteAction = grantActions.actionFor(`delete:${grant.id}`);
            // Retrying a failed delete of an active grant reopens the confirmation dialog instead of deleting directly.
            const deleteAction = active
              ? { ...rawDeleteAction, retry: () => setConfirmDelete(grant) }
              : rawDeleteAction;
            // One status per row: whichever of its two actions ran last shows its result.
            const last = lastKind.get(grant.id);
            const rowAction =
              last === "revoke"
                ? revokeAction
                : last === "delete"
                  ? deleteAction
                  : deleteAction.state.phase !== "idle"
                    ? deleteAction
                    : revokeAction;
            return (
              <Fragment key={grant.id}>
                {goneEntries
                  .filter(([, at]) => at === index)
                  .map(([id]) => (
                    <li key={`gone:${id}`} className="settings-grant">
                      <ActionStatus action={grantActions.actionFor(`delete:${id}`)} />
                    </li>
                  ))}
                <li
                  className="settings-grant"
                  tabIndex={-1}
                  ref={(node) => {
                    if (node === null) rows.current.delete(grant.id);
                    else rows.current.set(grant.id, node);
                  }}
                >
                  <span className="settings-grant-title">
                    {scopeText(grant)} <span className="settings-hint">{shortGrantId(grant.id)}</span>
                    <Pill tone={chip.tone}>{chip.text}</Pill>
                    {isMergeGrant(grant) && <Pill tone="bad">{MERGE_BADGE}</Pill>}
                    {fixture && <Badge tone="placeholder">Fixture data</Badge>}
                  </span>
                  <span className="settings-hint">{grant.kinds.map(kindLabel).join(", ")}</span>
                  {isMergeGrant(grant) && <span className="settings-hint">{branchPrefixText(grant)}</span>}
                  <span className="settings-hint">
                    {usesLeftText(grant)} · {timeLeftText(grant, nowMs)} · {tokensText(grant)}
                  </span>
                  <div className="settings-grant-actions">
                    {isActive(grant, nowMs) && (
                      <Button
                        aria-label={`Revoke standing approval: ${name}`}
                        aria-describedby={locked ? `${ids.reason}-revoke` : undefined}
                        disabled={locked || busy !== null}
                        pending={revokeAction.pending}
                        onClick={() => revoke(grant)}
                      >
                        Revoke
                      </Button>
                    )}
                    <Button
                      variant="danger"
                      aria-label={`Delete standing approval: ${name}`}
                      aria-describedby={locked ? `${ids.reason}-revoke` : undefined}
                      disabled={locked || busy !== null}
                      pending={deleteAction.pending}
                      onClick={() => {
                        if (isActive(grant, nowMs)) setConfirmDelete(grant);
                        else remove(grant);
                      }}
                    >
                      Delete
                    </Button>
                  </div>
                  {confirmDelete?.id !== grant.id && <ActionStatus action={rowAction} />}
                </li>
              </Fragment>
            );
          })}
          {goneEntries
            .filter(([, at]) => at >= grants.length)
            .map(([id]) => (
              <li key={`gone:${id}`} className="settings-grant">
                <ActionStatus action={grantActions.actionFor(`delete:${id}`)} />
              </li>
            ))}
        </ul>
      )}
      {locked && (
        <p id={`${ids.reason}-revoke`} className="settings-reason">
          {REVOKE_LOCKED_NOTE}
        </p>
      )}
      {confirmDelete && (
        <Dialog
          title="Delete active standing approval?"
          onClose={() => {
            if (busy === null && !deleting) setConfirmDelete(null);
          }}
          footer={
            <>
              <Button onClick={() => setConfirmDelete(null)} disabled={busy !== null || deleting}>
                Cancel
              </Button>
              <Button variant="danger" data-dialog-default disabled={locked || busy !== null} pending={deleting} onClick={() => void remove(confirmDelete)}>
                Delete
              </Button>
            </>
          }
        >
          <p>{deleteActiveConfirmText(confirmDelete)}</p>
          <ActionStatus action={grantActions.actionFor(`delete:${confirmDelete.id}`)} />
        </Dialog>
      )}
      {!adding && !confirmDelete && announced}
    </>
  );
}

function NumberField({
  id,
  label,
  hint,
  value,
  error,
  onChange,
}: {
  id: string;
  label: string;
  hint: string;
  value: string;
  error: string | null;
  onChange: (text: string) => void;
}) {
  return (
    <div className="settings-row">
      <label htmlFor={id}>{label}</label>
      <input
        id={id}
        type="text"
        inputMode="numeric"
        autoComplete="off"
        value={value}
        aria-invalid={error ? "true" : undefined}
        aria-describedby={describedBy(`${id}-hint`, error && `${id}-error`)}
        onChange={(event) => onChange(event.target.value)}
      />
      <p id={`${id}-hint`} className="settings-hint">
        {hint}
      </p>
      {error && (
        <p id={`${id}-error`} role="alert" className="settings-error">
          {error}
        </p>
      )}
    </div>
  );
}

export function GrantsSection() {
  const { surfaces } = useServices();
  const gate = useGate();
  const source = surfaces.grants;
  const live = source.provenance.kind === "daemon";
  // Read from the negotiated list, so the section does not flicker while the connection restarts.
  const supported = !live || gate.connection.capabilities.includes("standing_approvals");
  const [nonce, setNonce] = useState(0);
  const headingId = useId();
  const loaded = useSurface(
    () =>
      supported
        ? source.list()
        : Promise.resolve(notOk<GrantsSnapshot>(source.provenance, "unsupported", "This daemon has no standing approvals.", observation(Date.now()))),
    `grants#${nonce}`,
    source.provenance,
    supported ? { pollMs: GRANTS_POLL_MS, onFocus: true } : undefined,
  );
  // The last answer stays on screen while a refresh loads, so a typed form is never torn down by a poll.
  const last = useRef<typeof loaded | null>(null);
  if (loaded.status !== "loading") last.current = loaded;
  const result = loaded.status === "loading" && last.current !== null ? last.current : loaded;

  if (!supported || result.status === "unsupported" || result.status === "loading") return null;
  if (gate.settling && result.status !== "ok") return null;
  return (
    <section aria-labelledby={headingId} className="settings-section">
      {result.status !== "ok" ? (
        <>
          <h3 id={headingId}>{SECTION_TITLE}</h3>
          <Notice tone="warn" role="status">
            Standing approvals could not be read. {result.reason}
          </Notice>
        </>
      ) : (
        <GrantsBody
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
