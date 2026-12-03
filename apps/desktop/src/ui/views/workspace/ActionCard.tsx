import { useEffect, useId, useRef, useState } from "react";
import type { DaemonError } from "../../../daemon/errors";
import type { ActionProposal, Decision } from "../../../sources/surfaces/types";
import type { Route } from "../../router";
import { NavLink } from "../../shell/NavLink";
import { Badge, Button, Disclosure, Pill } from "../../theme";
import { Notice } from "../../widgets";
import {
  actionPhrase,
  approvedByText,
  briefOf,
  cardTitle,
  doneOnItsOwnText,
  fieldsOf,
  openTaskId,
  openWorkstreamId,
  overrideLines,
  projectFolderField,
  requestErrorText,
  viewOf,
  type Field,
  type ProjectFolders,
  type WorkstreamNames,
} from "./actionCardModel";
import "./ActionCard.css";

/** A field's value: text as it is, a body with its whitespace kept, or one item per line of a list. */
export function FieldValue({ field }: { field: Field }) {
  if (typeof field.value !== "string") {
    return (
      <ul>
        {field.value.map((line, index) => (
          <li key={index}>{line}</li>
        ))}
      </ul>
    );
  }
  return field.preformatted ? <pre className="ui-preformatted">{field.value}</pre> : field.value;
}

export interface ActionCardProps {
  proposal: ActionProposal;
  parent: ActionProposal | null;
  names: WorkstreamNames;
  /** Each project's full folder by its code; empty when the daemon sends no codes. */
  projectFolders: ProjectFolders;
  /** The workstream this conversation belongs to; null for Global. */
  scope: string | null;
  /** Where a task's page is, or null while the app has not listed that task. A project id is needed, and the card holds none. */
  taskRoute: (taskId: string) => Route | null;
  live: boolean;
  canDecide: boolean;
  /** False while the daemon session is down, so the card asks the user to reconnect. */
  connected: boolean;
  /** False when this session is not the approver (DPES-1105). */
  approver: boolean;
  deciding: boolean;
  /** A fixture receipt. Nothing was sent. */
  notice: string | null;
  error: DaemonError | null;
  onDecide: (decision: Decision) => void;
}

/** How many facts the compact card shows; the Details section lists every field. */
const FACT_COUNT = 2;

/** One proposed action under the reply that proposed it (DPES-1105). Its state is only what the daemon reported. */
export function ActionCard({
  proposal,
  parent,
  names,
  projectFolders,
  scope,
  taskRoute,
  live,
  canDecide,
  connected,
  approver,
  deciding,
  notice,
  error,
  onDecide,
}: ActionCardProps) {
  const headingId = useId();
  const pillId = useId();
  const messageId = useId();
  const briefId = useId();
  const articleRef = useRef<HTMLElement>(null);
  const wasDeciding = useRef(false);
  // Which button was pressed: that one shows the spinner, while the card's other decision stays off.
  const [sent, setSent] = useState<Decision | null>(null);
  const approving = deciding && sent === "approve";
  const rejecting = deciding && sent === "reject";
  const decide = (decision: Decision) => {
    setSent(decision);
    onDecide(decision);
  };
  const view = viewOf(proposal, parent, { canDecide, connected, approver, deciding, names });
  const phrase = actionPhrase(proposal, names);
  const link = view.state === "executed" ? openWorkstreamId(proposal, parent, scope) : null;
  const taskId = view.state === "executed" ? openTaskId(proposal) : null;
  const taskLink = taskId !== null ? taskRoute(taskId) : null;
  const approvedBy = approvedByText(proposal);
  const onItsOwn = doneOnItsOwnText(proposal);
  const fields = fieldsOf(proposal, names, parent);
  const brief = briefOf(proposal);
  const folder = projectFolderField(proposal, projectFolders);
  const detailFields = folder === null ? fields : [...fields, folder];
  // "Nothing runs until you approve." is the card's resting message; every other message says why something is off or what happened.
  const restingMessage = view.state === "pending" && view.message.tone === "info";
  const messageNotice = (
    <Notice id={messageId} tone={view.message.tone}>
      {view.message.text}
    </Notice>
  );

  // The buttons leave the page once the state settles, so keep focus on the card instead of letting it fall to the body.
  useEffect(() => {
    if (deciding) {
      wasDeciding.current = true;
      return;
    }
    if (!wasDeciding.current) return;
    wasDeciding.current = false;
    const active = document.activeElement;
    if (active === null || active === document.body || articleRef.current?.contains(active)) articleRef.current?.focus();
  }, [deciding]);

  return (
    // The card sits inside the transcript's role="log", which announces additions. Outcomes are announced once,
    // through the conversation's polite region, so the card opts out and stays visible.
    <article
      ref={articleRef}
      tabIndex={-1}
      className="ws-action-card"
      data-proposal-id={proposal.id}
      aria-live="off"
      aria-labelledby={headingId}
      aria-describedby={pillId}
    >
      <header className="ws-action-head">
        <h3 id={headingId}>{cardTitle(proposal.kind, proposal.params)}</h3>
        <Pill id={pillId} tone={view.pill.tone}>
          {view.pill.text}
        </Pill>
        {!live && <Badge tone="placeholder">Fixture data</Badge>}
      </header>
      <div id={briefId}>
        {brief.why !== null && <p className="ws-action-detail">{brief.why}</p>}
        {brief.approve !== null &&
          (view.state === "pending" ? (
            <>
              <p className="ws-action-approver">If you approve: {brief.approve}</p>
              <p className="ws-action-approver">If you reject: nothing runs.</p>
            </>
          ) : (
            <p className="ws-action-approver">What approving does: {brief.approve}</p>
          ))}
      </div>
      <dl className="ws-action-fields">
        {fields.slice(0, FACT_COUNT).map((item) => (
          <div key={item.label} className="ws-action-field">
            <dt>{item.label}</dt>
            <dd>{typeof item.value === "string" ? item.value : `${item.value[0]}${item.value.length > 1 ? " …" : ""}`}</dd>
          </div>
        ))}
      </dl>
      {!restingMessage && messageNotice}
      {view.detail !== null && <p className="ws-action-detail">{view.detail}</p>}
      {notice !== null && <Notice tone="info">{notice}</Notice>}
      {error !== null && (
        <Notice tone="bad" role="alert">
          {requestErrorText(error, parent)}
        </Notice>
      )}
      {view.state === "pending" && (
        <div className="ws-action-buttons">
          <Button
            variant="approve"
            aria-label={`Approve: ${phrase}`}
            aria-describedby={view.approve.enabled ? briefId : `${briefId} ${messageId}`}
            pending={approving}
            disabled={!view.approve.enabled && !approving}
            onClick={() => decide("approve")}
          >
            Approve
          </Button>
          <Button
            variant="danger"
            aria-label={`Reject: ${phrase}`}
            aria-describedby={view.reject.enabled ? briefId : `${briefId} ${messageId}`}
            pending={rejecting}
            disabled={!view.reject.enabled && !rejecting}
            onClick={() => decide("reject")}
          >
            Reject
          </Button>
        </div>
      )}
      {(taskLink !== null || link !== null) && (
        <div className="ws-action-buttons">
          {taskLink !== null && (
            <NavLink to={taskLink} className="ws-chip-link">
              Open task
            </NavLink>
          )}
          {link !== null && (
            <NavLink to={{ name: "global", view: "workstreams", workstreamId: link }} className="ws-chip-link">
              Open workstream
            </NavLink>
          )}
        </div>
      )}
      <Disclosure summary="Details" className="ws-action-details">
        <dl className="ws-action-fields">
          {detailFields.map((item) => (
            <div key={item.label} className="ws-action-field">
              <dt>{item.label}</dt>
              <dd>
                <FieldValue field={item} />
              </dd>
            </div>
          ))}
        </dl>
        {restingMessage && messageNotice}
        {approvedBy !== null && <p className="ws-action-approver">{approvedBy}</p>}
        {onItsOwn !== null && <p className="ws-action-approver">{onItsOwn}</p>}
        {overrideLines(proposal).map((line) => (
          <p key={line} className="ws-action-approver">
            {line}
          </p>
        ))}
      </Disclosure>
    </article>
  );
}
