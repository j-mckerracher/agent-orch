import type { ReviewEvidence, ReviewEvidenceResult } from "./sources";
import { verificationOutcome } from "./binding";
import { escalationText } from "../ui/format";

/** A run that executed no command is not a passing test run; say so instead of showing "passed". */
function verificationLine(evidence: ReviewEvidence): string {
  const test = evidence.testEvidence;
  if (test && test.runId === evidence.verification.runId && test.ran.length === 0
      && (evidence.verification.outcome === "passed" || evidence.verification.outcome === "not_run")) {
    return test.admitted
      ? "No tests ran: tests are not required for this docs-only task."
      : "No tests ran, and no admitted decision allows delivery without them.";
  }
  if (evidence.verification.outcome === "passed" && verificationOutcome(evidence) !== "passed") {
    return verificationOutcome(evidence) === "not_run" ? "No tests ran." : "Test outcome unknown.";
  }
  return `${evidence.verification.outcome}: ${evidence.verification.summary}`;
}

/** D7: complete candidate, action and verification evidence preview. */
export function EvidencePanel({ evidence, loading }: { evidence: ReviewEvidenceResult | null; loading: boolean }) {
  return (
    <section aria-label="Action parameters and verification evidence" className="rv-panel">
      {loading || evidence === null ? (
        <p role="status">Loading evidence…</p>
      ) : evidence.state !== "available" ? (
        <p role="status">
          Evidence {evidence.state}: {evidence.reason}
        </p>
      ) : (
        <dl>
          <dt>Task / approval</dt>
          <dd>
            {evidence.evidence.taskId} / {evidence.evidence.approvalId}
          </dd>
          <dt>Candidate commit (base)</dt>
          <dd>
            <code>{evidence.evidence.candidate.commit}</code> (<code>{evidence.evidence.candidate.baseCommit}</code>)
          </dd>
          <dt>Workspace</dt>
          <dd>{evidence.evidence.workspaceId}</dd>
          <dt>Action</dt>
          <dd>
            {evidence.evidence.action.label} → {evidence.evidence.action.target ?? "no target"}
          </dd>
          <dt>Parameters</dt>
          <dd>
            <ul>
              {Object.entries(evidence.evidence.action.parameters).map(([k, v]) => (
                <li key={k}>
                  {k}: <code>{v}</code>
                </li>
              ))}
            </ul>
            Digest: <code>{evidence.evidence.action.digestHex}</code>
          </dd>
          <dt>Verification {evidence.evidence.verification.runId}</dt>
          <dd>
            {verificationLine(evidence.evidence)}
            <ul>
              {evidence.evidence.verification.checks.map((c) => (
                <li key={c.name}>
                  {c.name}: {c.outcome}
                </li>
              ))}
            </ul>
          </dd>
          <dt>Escalation</dt>
          <dd>{escalationText(evidence.evidence.verification.escalation)}</dd>
          {evidence.evidence.testEvidence ? (
            <>
              <dt>PR-body verification</dt>
              <dd>
                <pre>{evidence.evidence.testEvidence.markdown}</pre>
              </dd>
            </>
          ) : null}
        </dl>
      )}
    </section>
  );
}
