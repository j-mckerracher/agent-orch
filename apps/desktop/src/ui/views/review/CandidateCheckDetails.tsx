import { useEffect, useRef, useState } from "react";
import { APPROVER_REQUIRED_NOTICE, asDaemonError } from "../../../daemon/errors";
import type { Approval, ResolveDecision, ReviewEvidenceWire, TaskRecord } from "../../../daemon/types";
import type { ReviewClient } from "../../../review/client";
import type { ReviewSession } from "../../../review/reviewSession";
import { Button, Disclosure } from "../../theme";

type Evidence = Pick<ReviewEvidenceWire, "approval" | "candidate_check" | "snapshot">;
type Read = { status: "loading" } | { status: "failed"; message: string } | { status: "ready"; evidence: Evidence };

function checkEvidence(evidence: Evidence | null, approval: Approval) {
  const record = evidence?.approval;
  return record?.id === approval.id && record.kind === "candidate_check" &&
    record.task_id === approval.action.task_id && record.candidate_commit === approval.action.candidate_commit
    ? evidence?.candidate_check ?? null : null;
}

function checkSnapshot(evidence: Evidence | null, base: string | undefined, commit: string) {
  const snapshot = evidence?.snapshot;
  return snapshot?.base_commit === base && snapshot?.candidate_commit === commit ? snapshot : null;
}

interface Props {
  approval: Approval;
  client: ReviewClient;
  session: ReviewSession;
  onResolved: (restoreFocus: boolean) => void;
}

export function CandidateCheckDetails(props: Props) {
  const [open, setOpen] = useState(false);
  return (
    <Disclosure summary="Review details" onToggle={(event) => setOpen(event.currentTarget.open)}>
      {open && <CandidateCheckEvidence {...props} />}
    </Disclosure>
  );
}

function CandidateCheckEvidence({ approval, client, session, onResolved }: Props) {
  const { id, action: { task_id: taskId, candidate_commit: commit } } = approval;
  const [read, setRead] = useState<Read>({ status: "loading" });
  const [retry, setRetry] = useState(0);
  const [refusal, setRefusal] = useState<string | null>(null);
  const controls = useRef<HTMLDivElement>(null);

  useEffect(() => {
    let current = true;
    void client.call<Evidence>("review.evidence", { task_id: taskId, approval_id: id }).then(
      (evidence) => { if (current) setRead({ status: "ready", evidence }); },
      (error: unknown) => { if (current) setRead({ status: "failed", message: asDaemonError(error).message }); },
    );
    return () => { current = false; };
  }, [client, taskId, id, retry]);

  const evidence = read.status === "ready" ? read.evidence : null;
  const check = checkEvidence(evidence, approval);
  const snapshot = checkSnapshot(evidence, check?.base_commit, commit);
  const files = snapshot?.files.filter((file): file is string => typeof file === "string") ?? [];
  const commands = check && check.verification !== "None" ? check.verification.Commands.commands : [];

  const pending = approval.state.state === "requested";
  const evidenceSettled = check !== null && evidence?.approval?.state !== "requested";
  const canInspect = snapshot !== null && snapshot.diff_state !== "unavailable";
  const { status, approver } = client.connection();
  const blocked = status !== "connected"
    ? "Reconnect to the daemon to decide this request."
    : approver ? null : APPROVER_REQUIRED_NOTICE;
  const saved = session.state().candidateChecks[id];
  const sending = saved?.phase === "sending";
  const unknown = saved?.phase === "unknown" ? saved : null;

  const decide = async (decision: ResolveDecision) => {
    const current = session.state().candidateChecks[id];
    const connection = client.connection();
    if (!pending || connection.status !== "connected" || !connection.approver ||
        current?.phase === "sending" || current?.phase === "resolved") return;
    if (current?.phase === "unknown" ? current.decision !== decision
      : evidenceSettled || (decision === "approve" && !canInspect)) return;

    const focusedAtStart = controls.current?.contains(document.activeElement) === true;
    const key = current?.key ?? crypto.randomUUID();
    setRefusal(null);
    session.update((state) => ({
      ...state,
      candidateChecks: { ...state.candidateChecks, [id]: { phase: "sending", approval, decision, key } },
    }));
    let sent = current?.phase === "unknown";
    let receipt: Approval;
    try {
      if (!sent) {
        const [fresh, task] = await Promise.all([
          client.call<Evidence>("review.evidence", { task_id: taskId, approval_id: id }),
          client.call<TaskRecord>("tasks.get", { task_id: taskId }),
        ]);
        const binding = checkEvidence(fresh, approval);
        const freshSnapshot = checkSnapshot(fresh, binding?.base_commit, commit);
        if (!binding || fresh.approval?.state !== "requested" || task.state !== "Verifying" ||
            task.cloud_run?.run_id !== binding.run_id || task.assignment?.base_commit !== binding.base_commit ||
            !task.attempts.some((attempt) => attempt.state === "CandidateReady") ||
            (decision === "approve" && (!freshSnapshot || freshSnapshot.diff_state === "unavailable"))) {
          throw new Error("The candidate or its evidence changed. Refresh Review before deciding.");
        }
      }
      sent = true;
      receipt = await client.call<Approval>("approvals.resolve", { approval_id: id, decision, idempotency_key: key });
      if (receipt.id !== id || receipt.action.kind.type !== "candidate_check" || receipt.action.task_id !== taskId ||
          receipt.action.candidate_commit !== commit || receipt.state.state !== (decision === "approve" ? "approved" : "rejected")) {
        throw new Error("The daemon did not confirm the decision for this candidate.");
      }
    } catch (error) {
      const reason = asDaemonError(error);
      const definitive = ["conflict", "not-found", "invalid-params", "idempotency-conflict"].includes(reason.kind);
      const keepKey = sent && (reason.indeterminate || reason.committed || (current?.phase === "unknown" && !definitive));
      session.update((state) => ({
        ...state,
        candidateChecks: {
          ...state.candidateChecks,
          [id]: keepKey ? { phase: "unknown", approval, decision, key } : undefined,
        },
      }));
      setRefusal(keepKey ? null : `No decision confirmed. ${reason.message}`);
      if (!keepKey) setRetry((value) => value + 1);
      return;
    }
    const restoreFocus = controls.current?.contains(document.activeElement) === true ||
      (focusedAtStart && document.activeElement === document.body);
    session.update((state) => ({
      ...state,
      candidateChecks: { ...state.candidateChecks, [id]: { phase: "resolved", approval: receipt } },
    }));
    onResolved(restoreFocus);
  };

  return (
    <div className="rq-check-details">
      <p>Approval lets MCAO check out this exact cloud commit in an isolated worktree and run verification on this machine. This does not publish or merge the changes.</p>
      <p className="rq-note">Verification commands can execute code from the candidate. Rejecting cancels the task without running its local checks.</p>
      <dl className="rq-fields">
        {check && <div><dt>Task objective</dt><dd>{check.objective}</dd></div>}
        {check && <div><dt>Configured checks</dt><dd>
            {commands.length === 0 ? "No commands are configured in the task contract." : (
              <ul>{commands.map((argv, index) => <li key={index}><code>{argv.join(" ")}</code></li>)}</ul>
            )}
            <p className="rq-note">These are configured commands, not test results.</p>
        </dd></div>}
      </dl>
      {read.status === "loading" && <p role="status">Loading candidate evidence…</p>}
      {read.status === "failed" && <div role="alert">
        Candidate evidence could not be loaded. {read.message}{" "}
        <Button onClick={() => { setRead({ status: "loading" }); setRetry(retry + 1); }}>Try again</Button>
      </div>}
      {evidence !== null && !check && <p role="status">The daemon did not provide evidence for this approval.</p>}
      {pending && evidenceSettled && unknown === null && !sending && <p role="status">This approval is no longer pending. Refresh Review.</p>}
      {check && (snapshot === null || snapshot.diff_state === "unavailable") && <p role="status">The committed changes are not available to inspect here.</p>}
      {check && snapshot && snapshot.diff_state !== "unavailable" && (
        <section aria-label="Changed files">
          <p>{files.length === 0 ? "No changed files." : `${files.length}${snapshot.files_truncated ? "+" : ""} changed ${files.length === 1 ? "file" : "files"}`}</p>
          {files.length > 0 && (
            <ul className="rq-check-files" aria-label="Changed file paths" tabIndex={0}>
              {files.map((file) => <li key={file}>{file}</li>)}
            </ul>
          )}
          {snapshot.diff_state === "too_large" && <p>The diff is too large to show here. Inspect the candidate commit in the repository.</p>}
          {snapshot.diff && <Disclosure summary="Show diff"><pre aria-label="Candidate diff" tabIndex={0}>{snapshot.diff}</pre></Disclosure>}
        </section>
      )}
      <dl className="rq-fields">
        <div><dt>Candidate commit</dt><dd><code>{commit}</code></dd></div>
        {check && <>
          <div><dt>Base commit</dt><dd><code>{check.base_commit}</code></dd></div>
          <div><dt>Review branch</dt><dd><code>{check.branch}</code></dd></div>
          <div><dt>Cloud run</dt><dd><code>{check.run_id}</code></dd></div>
        </>}
        <div><dt>Approval ID</dt><dd><code>{id}</code></dd></div>
        <div><dt>Task ID</dt><dd><code>{taskId}</code></dd></div>
      </dl>
      {pending && (!evidenceSettled || unknown !== null || sending) && (
        <div ref={controls}>
          {blocked !== null && <p role="status">{blocked}</p>}
          {refusal !== null && <p role="alert">{refusal}</p>}
          {unknown !== null && <p role="alert">The daemon may have recorded your decision. Retry the same decision to confirm it.</p>}
          <div className="rq-actions">
            <Button
              variant="approve"
              disabled={sending
                ? saved.decision !== "approve"
                : blocked !== null || (unknown === null ? !canInspect : unknown.decision !== "approve")}
              pending={sending && saved.decision === "approve"}
              onClick={() => void decide("approve")}
            >
              Allow local verification
            </Button>
            <Button
              variant="danger"
              disabled={sending ? saved.decision !== "reject" : blocked !== null || unknown?.decision === "approve"}
              pending={sending && saved.decision === "reject"}
              onClick={() => void decide("reject")}
            >
              Reject candidate
            </Button>
          </div>
        </div>
      )}
    </div>
  );
}
