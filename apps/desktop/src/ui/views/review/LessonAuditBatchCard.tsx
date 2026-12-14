/** Pending fleet-wide lesson audit batch card rendered at the top of the Review "Needs you" tab. */
import { useEffect, useMemo, useState } from "react";
import { APPROVER_REQUIRED_NOTICE, asDaemonError, presentError } from "../../../daemon/errors";
import type {
  LessonAuditApplyResultWire,
  LessonAuditBatchWire,
  LessonAuditDecisionKind,
  LessonAuditFinding,
  LessonAuditItemWire,
} from "../../../daemon/types";
import { notOk, observation } from "../../../sources/surfaces/result";
import { ActionStatus, useAction } from "../../action";
import { useGate, useServices, useSurface } from "../../services";
import { Badge, Button, Pill, type Tone } from "../../theme";
import { Notice } from "../../widgets";
import "../workflows/workflows.css";

const FINDING_LABEL: Record<LessonAuditFinding, { label: string; tone: Tone }> = {
  still_valid: { label: "Still valid", tone: "ok" },
  outdated_or_replaced: { label: "Outdated / replaced", tone: "warn" },
  unverified: { label: "Unverified", tone: "neutral" },
};

const RECEIPT_TONE: Record<LessonAuditApplyResultWire["results"][number]["status"], Tone> = {
  kept: "neutral",
  verified: "ok",
  replaced: "ok",
  archived: "info",
  skipped_changed: "warn",
  over_budget: "warn",
  error: "bad",
};

function itemKey(item: Pick<LessonAuditItemWire, "scope" | "key">): string {
  return `${item.scope}::${item.key}`;
}

function safeRecommendation(item: LessonAuditItemWire): LessonAuditDecisionKind {
  if (item.recommended_decision === "verify" && !item.has_evidence) return "keep";
  if (item.recommended_decision === "replace" && !item.proposed_text) return "keep";
  return item.recommended_decision;
}

export function LessonAuditBatchCard({ onPendingChange }: { onPendingChange?: (hasPending: boolean) => void } = {}) {
  const { surfaces } = useServices();
  const gate = useGate();
  const source = surfaces.workflows;
  const live = source.provenance.kind === "daemon";
  const supported = !live || gate.connection.capabilities.includes("workflows");
  const locked = live && !(gate.connected && gate.connection.approver);

  const [reload, setReload] = useState(0);
  const pendingState = useSurface(
    () =>
      supported
        ? source.lessonsAuditPending()
        : Promise.resolve(notOk<LessonAuditBatchWire | null>(source.provenance, "unsupported", "Workflows unsupported.", observation(Date.now()))),
    "review-lesson-audit-pending",
    source.provenance,
    { reloadOn: reload },
  );

  const batch = pendingState.status === "ok" ? pendingState.data : null;
  const loadError = supported && pendingState.status !== "ok" && pendingState.status !== "loading" ? pendingState.reason : null;
  const [choices, setChoices] = useState<Record<string, LessonAuditDecisionKind>>({});
  const [replacements, setReplacements] = useState<Record<string, string>>({});
  const [applyResult, setApplyResult] = useState<LessonAuditApplyResultWire | null>(null);
  const applyAction = useAction();

  useEffect(() => {
    onPendingChange?.(Boolean(batch && batch.items.length > 0));
  }, [batch, onPendingChange]);

  useEffect(() => {
    if (!batch) return;
    const initialChoices: Record<string, LessonAuditDecisionKind> = {};
    const initialReplacements: Record<string, string> = {};
    for (const item of batch.items) {
      const id = itemKey(item);
      initialChoices[id] = "keep";
      initialReplacements[id] = item.proposed_text ?? "";
    }
    setChoices(initialChoices);
    setReplacements(initialReplacements);
  }, [batch?.id]);

  const counts = useMemo(() => {
    const summary = { verify: 0, replace: 0, archive: 0, keep: 0 };
    if (!batch) return summary;
    for (const item of batch.items) {
      const choice = choices[itemKey(item)] ?? "keep";
      summary[choice] += 1;
    }
    return summary;
  }, [batch, choices]);

  const missingReplacement = useMemo(() => {
    if (!batch) return false;
    return batch.items.some((item) => {
      const id = itemKey(item);
      return (choices[id] ?? "keep") === "replace" && (replacements[id] ?? "").trim().length === 0;
    });
  }, [batch, choices, replacements]);

  const useRecommendations = () => {
    if (!batch) return;
    const next: Record<string, LessonAuditDecisionKind> = {};
    for (const item of batch.items) {
      next[itemKey(item)] = safeRecommendation(item);
    }
    setChoices(next);
  };

  const applyBatch = () => {
    if (!batch) return;
    void applyAction.run("Applying lesson audit decisions…", async () => {
      try {
        const result = await source.lessonsAuditApply({
          batch_id: batch.id,
          decisions: batch.items.map((item) => {
            const id = itemKey(item);
            const decision = choices[id] ?? "keep";
            const replacementText = (replacements[id] ?? item.proposed_text ?? "").trim();
            return {
              scope: item.scope,
              key: item.key,
              decision,
              replacement_text: decision === "replace" ? replacementText : null,
              expected_confirmed_at_ms: item.confirmed_at_ms,
              expected_text: item.text,
            };
          }),
        });
        setApplyResult(result);
        setReload((v) => v + 1);
        return {
          kind: live ? "saved" : "fixture",
          text: live
            ? `Applied lesson audit batch (${result.results.length} item(s)).`
            : `Fixture data: simulated applying ${result.results.length} lesson decision(s).`,
        };
      } catch (error) {
        const { reason, nextStep } = presentError(asDaemonError(error));
        throw new Error(`Could not apply lesson audit decisions. ${reason} ${nextStep}`.trim());
      }
    });
  };

  if (!supported) return null;
  if (!batch && !applyResult && !loadError) return null;

  return (
    <section className="la-card" aria-label="Lesson audit batch" data-testid="lesson-audit-batch-card">
      <header className="la-head">
        <div>
          <h2>Saved lessons audit</h2>
          {batch && <p className="wf-meta">Review each saved lesson and apply all choices in one batch.</p>}
        </div>
        {batch && (
          <Button variant="quiet" disabled={locked || applyAction.pending} onClick={useRecommendations}>
            Use recommendations
          </Button>
        )}
      </header>

      {loadError && !batch && (
        <div className="wf-row" data-testid="lesson-audit-load-error">
          <Notice tone="warn" role="alert">
            Saved lessons audit could not be loaded. {loadError}
          </Notice>
          <Button variant="quiet" onClick={() => setReload((v) => v + 1)}>
            Retry
          </Button>
        </div>
      )}

      {locked && batch && (
        <Notice tone="warn" role="status">
          {APPROVER_REQUIRED_NOTICE}
        </Notice>
      )}

      {batch && (
        <>
          <ul className="la-items">
            {batch.items.map((item) => {
              const id = itemKey(item);
              const selected = choices[id] ?? "keep";
              const finding = FINDING_LABEL[item.finding];
              const canVerify = item.has_evidence;
              const replacementValue = replacements[id] ?? "";
              return (
                <li key={id} className="la-item" data-testid={`lesson-audit-item-${item.key}`}>
                  <div className="la-item-meta">
                    <Badge>{item.scope_label}</Badge>
                    <code>{item.key}</code>
                    {item.stale && <Pill tone="warn">Stale</Pill>}
                    <Pill tone={finding.tone}>{finding.label}</Pill>
                  </div>
                  <p className="la-item-text">{item.text}</p>
                  <p className="la-evidence">Evidence: {item.evidence}</p>
                  {item.proposed_text && (
                    <p className="la-proposed">
                      Proposed replacement: <strong>{item.proposed_text}</strong>
                    </p>
                  )}
                  <fieldset className="la-radios" disabled={locked || applyAction.pending}>
                    <legend>Decision for {item.key}</legend>
                    <label className="la-radio">
                      <input
                        type="radio"
                        name={`la-${id}`}
                        checked={selected === "keep"}
                        onChange={() => setChoices((prev) => ({ ...prev, [id]: "keep" }))}
                      />
                      <span>Keep as-is</span>
                    </label>
                    <label className="la-radio">
                      <input
                        type="radio"
                        name={`la-${id}`}
                        disabled={!canVerify}
                        checked={selected === "verify"}
                        onChange={() => setChoices((prev) => ({ ...prev, [id]: "verify" }))}
                      />
                      <span>Mark verified</span>
                    </label>
                    <label className="la-radio">
                      <input
                        type="radio"
                        name={`la-${id}`}
                        checked={selected === "replace"}
                        onChange={() => setChoices((prev) => ({ ...prev, [id]: "replace" }))}
                      />
                      <span>Replace</span>
                    </label>
                    <label className="la-radio">
                      <input
                        type="radio"
                        name={`la-${id}`}
                        checked={selected === "archive"}
                        onChange={() => setChoices((prev) => ({ ...prev, [id]: "archive" }))}
                      />
                      <span>Archive</span>
                    </label>
                  </fieldset>
                  {selected === "replace" && (
                    <label className="wf-field">
                      <span>Replacement text for {item.key}</span>
                      <textarea
                        aria-label={`Replacement text for ${item.key}`}
                        placeholder="Enter revised lesson wording…"
                        value={replacementValue}
                        disabled={locked || applyAction.pending}
                        onChange={(event) => setReplacements((prev) => ({ ...prev, [id]: event.target.value }))}
                      />
                    </label>
                  )}
                </li>
              );
            })}
          </ul>

          <div className="la-footer">
            <span className="wf-meta" data-testid="lesson-audit-counts">
              {counts.verify} verify · {counts.replace} replace · {counts.archive} archive · {counts.keep} keep
            </span>
            <Button variant="primary" pending={applyAction.pending} disabled={locked || missingReplacement} onClick={applyBatch}>
              Apply changes ({counts.verify} verify · {counts.replace} replace · {counts.archive} archive · {counts.keep} keep)
            </Button>
          </div>
        </>
      )}

      <ActionStatus action={applyAction} />

      {applyResult && (
        <ul className="wf-list" data-testid="lesson-audit-receipts">
          {applyResult.results.map((entry) => (
            <li key={`${entry.scope}::${entry.key}`}>
              <Pill tone={RECEIPT_TONE[entry.status]}>{entry.status}</Pill> <code>{entry.key}</code> ({entry.scope})
              {entry.reason ? ` — ${entry.reason}` : ""}
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}
