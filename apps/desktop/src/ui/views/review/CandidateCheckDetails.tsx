import { useEffect, useState } from "react";
import { asDaemonError } from "../../../daemon/errors";
import type { Approval, ReviewEvidenceWire } from "../../../daemon/types";
import type { ReviewClient } from "../../../review/client";
import { Button, Disclosure } from "../../theme";

type Evidence = Pick<ReviewEvidenceWire, "approval" | "candidate_check" | "snapshot">;
type Read = { status: "loading" } | { status: "failed"; message: string } | { status: "ready"; evidence: Evidence };

export function CandidateCheckDetails({ approval, client }: { approval: Approval; client: ReviewClient }) {
  const [open, setOpen] = useState(false);
  return (
    <Disclosure summary="Review details" onToggle={(event) => setOpen(event.currentTarget.open)}>
      {open && <CandidateCheckEvidence approval={approval} client={client} />}
    </Disclosure>
  );
}

function CandidateCheckEvidence({ approval, client }: { approval: Approval; client: ReviewClient }) {
  const { id, action: { task_id: taskId, candidate_commit: commit } } = approval;
  const [read, setRead] = useState<Read>({ status: "loading" });
  const [retry, setRetry] = useState(0);

  useEffect(() => {
    let current = true;
    void client.call<Evidence>("review.evidence", { task_id: taskId, approval_id: id }).then(
      (evidence) => { if (current) setRead({ status: "ready", evidence }); },
      (error: unknown) => { if (current) setRead({ status: "failed", message: asDaemonError(error).message }); },
    );
    return () => { current = false; };
  }, [client, taskId, id, retry]);

  const evidence = read.status === "ready" ? read.evidence : null;
  const matches = evidence?.approval?.id === id && evidence.approval.candidate_commit === commit;
  const check = matches ? evidence.candidate_check : null;
  const snapshot = matches && evidence.snapshot?.candidate_commit === commit &&
    evidence.snapshot.base_commit === check?.base_commit ? evidence.snapshot : null;
  const files = snapshot?.files.filter((file): file is string => typeof file === "string") ?? [];
  const commands = check && check.verification !== "None" ? check.verification.Commands.commands : [];

  return (
    <div className="rq-check-details">
      <p>Approval lets MCAO check out this exact cloud commit in an isolated worktree and run verification on this machine. This does not publish or merge the changes.</p>
      <p className="rq-note">Verification commands can execute code from the candidate. You cannot approve or reject this request in Review.</p>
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
      {check && evidence?.approval?.state !== "requested" && <p role="status">This approval is no longer pending. Refresh Review.</p>}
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
    </div>
  );
}
