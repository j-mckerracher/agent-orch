import { useState, type FormEvent } from "react";
import type { CloudWorkDraft, CloudWorkPolicy, CloudWorkPreview, CloudWorkReference, CloudWorkResult } from "../../../daemon/types";
import { ActionStatus, useAction, type Outcome } from "../../action";
import { useServices } from "../../services";
import { Button } from "../../theme";
import { Notice } from "../../widgets";
import { cloudFailureText } from "./cloudFailure";
import { PENDING_CLOUD_WORK_APPROVAL } from "./cloudWorkStorage";
import { cloudStateText } from "./model";

const RUN_REFERENCE = "motif.cloud-work.last-reference";
const SHA256 = /^[0-9a-f]{64}$/;
const RUN_ID = /^run_[0-9a-f]{32}$/;
const REQUEST_ID = /^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
const TYPES = ["text/markdown", "text/plain", "text/csv", "application/json"];
const UNSURE = "Submission was not confirmed. Check its status or retry the same reviewed request. A new request may start a second run.";

type Approval = CloudWorkPreview["approval"];
type PendingApproval = Approval & { run_id?: string };
type WorkAction = "measure" | "send" | "refresh" | "inspect" | `save:${string}`;

function parseObject(text: string): unknown {
  if (text.length > 8192) return null;
  try { return JSON.parse(text); } catch { return null; }
}

function readReference(value: unknown): CloudWorkReference | null {
  if (typeof value !== "object" || value === null) return null;
  if ("reference" in value) value = value.reference;
  if (typeof value !== "object" || value === null) return null;
  if (!("run_id" in value) || typeof value.run_id !== "string" || !RUN_ID.test(value.run_id)
    || !("source_sha256" in value) || typeof value.source_sha256 !== "string" || !SHA256.test(value.source_sha256)
    || !("kind" in value) || (value.kind !== "report" && value.kind !== "files")
    || !("outputs" in value) || !Array.isArray(value.outputs) || value.outputs.length > 16
    || (value.outputs.length === 0) !== (value.kind === "report")) return null;
  const outputs: CloudWorkReference["outputs"] = [];
  for (const item of value.outputs) {
    const output: unknown = item;
    if (typeof output !== "object" || output === null || !("name" in output) || typeof output.name !== "string"
      || !/^[A-Za-z0-9][A-Za-z0-9._-]{0,79}$/.test(output.name)
      || !("media_type" in output) || typeof output.media_type !== "string" || !TYPES.includes(output.media_type)) return null;
    outputs.push({ name: output.name, media_type: output.media_type });
  }
  return { run_id: value.run_id, source_sha256: value.source_sha256, kind: value.kind, outputs };
}

function readApproval(value: unknown): PendingApproval | null {
  if (typeof value !== "object" || value === null || !("request_uuid" in value) || typeof value.request_uuid !== "string"
    || !REQUEST_ID.test(value.request_uuid) || !("approval_sha256" in value) || typeof value.approval_sha256 !== "string"
    || !SHA256.test(value.approval_sha256)) return null;
  const runId = "run_id" in value && typeof value.run_id === "string" && RUN_ID.test(value.run_id) ? value.run_id : undefined;
  return { request_uuid: value.request_uuid, approval_sha256: value.approval_sha256, run_id: runId };
}

function readStored(key: string): unknown {
  try { return parseObject(window.localStorage.getItem(key) ?? ""); } catch { return null; }
}

function store(key: string, value: CloudWorkReference | PendingApproval | null): boolean {
  try {
    if (value === null) window.localStorage.removeItem(key);
    else window.localStorage.setItem(key, JSON.stringify(value));
    return true;
  } catch { return false; }
}

function fileLines(text: string): string[] {
  return text.split(/\r?\n/).filter(Boolean);
}

export function CloudWorkPanel({ available }: { available: boolean }) {
  const { data } = useServices();
  const action = useAction();
  const [operation, setOperation] = useState<WorkAction | null>(null);
  const [kind, setKind] = useState<CloudWorkDraft["kind"]>("report");
  const [policy, setPolicy] = useState<CloudWorkPolicy | "">("");
  const [task, setTask] = useState("");
  const [inputs, setInputs] = useState("");
  const [outputs, setOutputs] = useState("");
  const [review, setReview] = useState<{ draft: CloudWorkDraft; preview: CloudWorkPreview } | null>(null);
  const [attested, setAttested] = useState(false);
  const [pending, setPending] = useState(() => readApproval(readStored(PENDING_CLOUD_WORK_APPROVAL)));
  const [reference, setReference] = useState(() => readReference(readStored(RUN_REFERENCE)));
  const [referenceText, setReferenceText] = useState("");
  const [state, setState] = useState<string | null>(null);
  const [result, setResult] = useState<CloudWorkResult | null>(null);
  const [directory, setDirectory] = useState("");
  const busy = !available || action.pending;

  function runAction(next: WorkAction, text: string, fn: () => Promise<Outcome>) {
    setOperation(next);
    void action.run(text, fn);
  }

  function button(next: WorkAction, blocked = false) {
    const pending = action.pending && operation === next;
    return { pending, disabled: !available || (!pending && (blocked || action.pending)) };
  }

  function selectRun(next: CloudWorkReference, status: string | null): boolean {
    setReference(next);
    setState(status);
    setResult(null);
    setDirectory("");
    return store(RUN_REFERENCE, next);
  }

  function clearPending() {
    setPending(null);
    store(PENDING_CLOUD_WORK_APPROVAL, null);
  }

  function clearReview() {
    setReview(null);
    setAttested(false);
  }

  function measure(event: FormEvent) {
    event.preventDefault();
    if (!policy || busy || review !== null) return;
    const draft: CloudWorkDraft = {
      kind, input_policy: policy, task, inputs: fileLines(inputs), outputs: kind === "files" ? fileLines(outputs) : [],
    };
    runAction("measure", "Measuring inputs…", async () => {
      const measured = await data.cloudWork("cloud.work_preview", draft);
      if (!measured.ok) return { kind: "failed", text: cloudFailureText("Measure inputs", measured.error) };
      setAttested(false);
      setReview({ draft, preview: measured.value });
      return { kind: "saved", text: "Inputs measured. Nothing was sent." };
    });
  }

  function send() {
    if (busy || !review || !attested || pending && pending.approval_sha256 !== review.preview.approval.approval_sha256) return;
    const { request_uuid, approval_sha256 } = pending ?? review.preview.approval;
    const approval = { request_uuid, approval_sha256 };
    runAction("send", "Sending reviewed work…", async () => {
      const retry = { ...approval, run_id: pending?.run_id };
      if (!store(PENDING_CLOUD_WORK_APPROVAL, retry)) {
        return { kind: "failed", text: "Nothing was sent. Desktop could not save the retry reference." };
      }
      setPending(retry);
      const submitted = await data.cloudWork("cloud.work_submit", { draft: review.draft, approval });
      if (!submitted.ok) {
        if (submitted.error.kind === "invalid-params" && submitted.error.message === "cloud_work_idempotency_expired") {
          clearPending();
          clearReview();
          return { kind: "failed", text: "The previous request expired. Measure the inputs again before submitting." };
        }
        if (!submitted.error.indeterminate && pending === null) clearPending();
        const warning = submitted.error.indeterminate ? ` ${UNSURE}` : "";
        return { kind: "failed", text: `${cloudFailureText("Submit work", submitted.error)}${warning}` };
      }
      const saved = selectRun(submitted.value.reference, submitted.value.status);
      if (submitted.value.status === "submission_unconfirmed" || submitted.value.status === "unknown") {
        const known = { ...approval, run_id: submitted.value.reference.run_id };
        setPending(known);
        store(PENDING_CLOUD_WORK_APPROVAL, known);
        return { kind: "failed", text: UNSURE };
      }
      clearReview();
      if (saved) clearPending();
      if (submitted.value.status === "start_not_accepted") {
        const keep = saved ? "" : " Copy its run reference because Desktop could not store it.";
        return { kind: "failed", text: `The cloud refused to start this run. Check its status before submitting again.${keep}` };
      }
      if (!saved) {
        return { kind: "committed", text: "The run started. Copy its run reference because Desktop could not store it." };
      }
      setTask("");
      setInputs("");
      setOutputs("");
      setPolicy("");
      return { kind: "saved", text: "Work submitted without a repository." };
    });
  }

  function refresh() {
    if (!reference || busy) return;
    runAction("refresh", "Checking work status…", async () => {
      const status = await data.cloudWork("cloud.work_status", { reference });
      if (!status.ok) {
        setState(null);
        setResult(null);
        return { kind: "failed", text: cloudFailureText("Check work status", status.error) };
      }
      setState(status.value.state);
      if (status.value.state !== "succeeded") setResult(null);
      if (pending?.run_id === reference.run_id && status.value.state !== "awaiting_upload" && status.value.state !== "unknown") {
        if (!store(RUN_REFERENCE, reference)) {
          return { kind: "committed", text: "Copy the run reference because Desktop could not store it." };
        }
        clearPending();
        clearReview();
      }
      return { kind: "saved", text: "Work status checked." };
    });
  }

  function inspect() {
    if (!reference || busy) return;
    runAction("inspect", "Verifying report and files…", async () => {
      setResult(null);
      const verified = await data.cloudWork("cloud.work_result", { reference });
      if (!verified.ok) return { kind: "failed", text: cloudFailureText("Inspect report", verified.error) };
      setResult(verified.value);
      return { kind: "saved", text: "Report and file checks passed." };
    });
  }

  function save(name: string) {
    if (!reference || !result || !directory || busy) return;
    runAction(`save:${name}`, "Saving verified file…", async () => {
      const saved = await data.cloudWork("cloud.work_save", { reference, name, directory, package_sha256: result.package_sha256 });
      if (!saved.ok) return { kind: "failed", text: cloudFailureText("Save file", saved.error) };
      return { kind: "saved", text: `Saved ${saved.value.saved}.` };
    });
  }

  const mismatched = review !== null && pending !== null && pending.approval_sha256 !== review.preview.approval.approval_sha256;
  const imported = readReference(parseObject(referenceText));
  return (
    <section className="cloud-work" aria-label="Cloud work without a repository">
      <p>Send only synthetic material or material approved for this cloud service. Do not send PHI or other regulated data, including in the instructions.</p>
      {!available && <p>Cloud work is unavailable on this connection.</p>}
      <form onSubmit={measure}>
        <fieldset disabled={busy || review !== null}>
          <legend>Prepare work</legend>
          <label className="cloud-field">Result type
            <select value={kind} onChange={(event) => setKind(event.target.value === "files" ? "files" : "report")}>
              <option value="report">Report</option><option value="files">Report and named files</option>
            </select>
          </label>
          <label className="cloud-field">Data policy
            <select required value={policy} onChange={(event) => {
              const value = event.target.value;
              setPolicy(value === "synthetic" || value === "approved" ? value : "");
            }}>
              <option value="">Select a policy</option><option value="synthetic">Synthetic</option><option value="approved">Approved for this cloud</option>
            </select>
          </label>
          <label className="cloud-field">Task instructions<textarea required value={task} onChange={(event) => setTask(event.target.value)} /></label>
          <label className="cloud-field">Input file paths<textarea placeholder="One absolute path per line, optional" value={inputs} onChange={(event) => setInputs(event.target.value)} /></label>
          {kind === "files" && <label className="cloud-field">Output filenames<textarea required placeholder="One filename per line" value={outputs} onChange={(event) => setOutputs(event.target.value)} /></label>}
        </fieldset>
        <Button type="submit" {...button("measure", review !== null)}>Measure inputs</Button>
      </form>
      {pending && <p>{UNSURE} If you reopened Desktop, re-enter the same draft and measure it again to retry.</p>}
      {review && <section aria-label="Review measured work">
        <p>Source archive SHA-256: <code>{review.preview.source_sha256}</code></p>
        {review.preview.inputs.length === 0 ? <p>No attached files. The task instructions will still be sent.</p> : (
          <ul>{review.preview.inputs.map((input) => <li key={input.path}>
            <span>{input.path}</span> ({input.size_bytes} bytes) <code>{input.sha256}</code>
          </li>)}</ul>
        )}
        {mismatched && <p>This draft does not match the earlier request. It cannot be sent as a retry.</p>}
        <label>
          <input type="checkbox" checked={attested} disabled={busy || mismatched} onChange={(event) => { setAttested(event.target.checked); action.clear(); }} />{" "}
          {review.draft.input_policy === "synthetic"
            ? "I attest that these instructions and measured files are synthetic."
            : "I attest that I am authorized to send these instructions and measured files to this cloud service."}
        </label>
        <div className="cloud-actions">
          <Button variant="primary" {...button("send", !attested || mismatched)} onClick={send}>Send to cloud</Button>
          <Button disabled={busy} onClick={() => { clearReview(); action.clear(); }}>Edit draft</Button>
        </div>
      </section>}
      {pending && <Button disabled={busy} onClick={() => {
        clearPending();
        clearReview();
        action.clear();
      }}>Discard retry information</Button>}
      <form onSubmit={(event) => {
        event.preventDefault();
        if (imported && !busy) { selectRun(imported, null); setReferenceText(""); action.clear(); }
      }}>
        <label className="cloud-field">Saved run reference<textarea disabled={busy} value={referenceText} onChange={(event) => setReferenceText(event.target.value)} /></label>
        <Button type="submit" disabled={busy || imported === null}>Open work run</Button>
      </form>
      {reference && <section aria-label="Repo-less run status">
        <p><code>{reference.run_id}</code> · {cloudStateText(state)}</p>
        <label className="cloud-field">Run reference to keep<textarea readOnly value={JSON.stringify(reference)} /></label>
        <div className="cloud-actions">
          <Button {...button("refresh")} onClick={refresh}>Refresh work status</Button>
          {state === "succeeded" && <Button {...button("inspect")} onClick={inspect}>Inspect report</Button>}
        </div>
        {result && <section aria-label="Verified cloud work result">
          <p>The package and report structure passed checks. The report's claims have not been independently verified.</p>
          <pre className="cloud-work-report">{result.report}</pre>
          {result.outputs.length > 0 && <label className="cloud-field">Save directory
            <input disabled={busy} placeholder="An existing absolute directory" value={directory} onChange={(event) => { setDirectory(event.target.value); action.clear(); }} />
          </label>}
          <ul>{result.outputs.map((file) => <li key={file.name}>
            <span>{file.name} ({file.size_bytes} bytes)</span> <code>{file.sha256}</code>{" "}
            <Button {...button(`save:${file.name}`, directory.length === 0)} onClick={() => save(file.name)}>Save {file.name}</Button>
          </li>)}</ul>
        </section>}
      </section>}
      {action.state.phase === "done" && action.state.outcome.kind === "failed"
        ? <Notice tone="bad" role="alert">{action.state.outcome.text} <Button variant="quiet" onClick={action.clear}>Dismiss</Button></Notice>
        : <ActionStatus action={action} />}
    </section>
  );
}
