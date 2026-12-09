// Frontend boundary interfaces for the two review contracts (D7 complete review
// evidence, D8 request changes). Two adapter sets implement them and are
// interchangeable at the ReviewScreen boundary without any component change:
// the fixture adapters below, and the daemon-backed ones in daemonSources.ts.
import changeRequestFixture from "../fixtures/ui/change-request.json";
import reviewEvidenceFixture from "../fixtures/ui/review-evidence.json";
import type { AssignmentProfile, ReviewAttemptWire } from "../daemon/types";

export type Provenance = "daemon" | "fixture";

/** Checks the candidate's change set required beyond the stored profile (DPES-765), from the run's `selection.escalation`. */
export interface VerificationEscalation {
  /** `unresolved`: the change set could not be classified, so every check ran. */
  status: "classified" | "unresolved";
  /** The stored profile, or `null` when the task recorded none. */
  from: AssignmentProfile | null;
  to: AssignmentProfile;
  reasonCodes: string[];
  /** Paths that raised the profile, or that no rule recognizes; capped by the verifier, so `pathsTotal` may exceed the list. */
  paths: string[];
  pathsTotal: number;
}

export interface ReviewEvidence {
  provenance: Provenance;
  taskId: string;
  approvalId: string;
  workspaceId: string;
  candidate: { commit: string; baseCommit: string };
  action: {
    kind: string;
    label: string;
    target: string | null;
    parameters: Record<string, string>;
    /** Lowercase hex of the approval's parameter digest this evidence was built for. */
    digestHex: string;
  };
  verification: {
    runId: string;
    commit: string;
    outcome: "passed" | "failed" | "not_run" | "unknown";
    summary: string;
    checks: { name: string; outcome: "passed" | "failed" | "unknown" }[];
    /** Number of commands that started, or null when the run's details are unavailable. */
    commandsRun?: number | null;
    /** `unreadable`: the run recorded an escalation this view cannot read; it is shown, not dropped. */
    escalation: VerificationEscalation | "unreadable" | null;
  };
  /** Per-session model and usage receipts; absent when the daemon does not report them (an older daemon). */
  attempts?: ReviewAttemptWire[];
  /** The verification record a delivery would cite; absent when the daemon does not report it (an older daemon). */
  testEvidence?: ReviewTestEvidence;
}

/** D7 test evidence for the verification run a delivery would cite. */
export interface ReviewTestEvidence {
  runId: string;
  /** Stored statuses of the commands that ran; empty when none ran. A status may be missing or not a string. */
  ran: unknown[];
  /** Whether the delivery gate accepts this run. */
  admitted: boolean;
  reason: string | null;
  /** The PR-body verification section, built by the daemon from the stored record. */
  markdown: string;
}

export type ReviewEvidenceResult =
  | { state: "available"; evidence: ReviewEvidence }
  | { state: "missing" | "unavailable" | "error"; reason: string; provenance: Provenance };

export interface ReviewEvidenceRequest {
  taskId: string;
  approvalId: string;
  candidateCommit: string;
  digestHex: string;
}

export interface ReviewEvidenceSource {
  readonly provenance: Provenance;
  load(request: ReviewEvidenceRequest): Promise<ReviewEvidenceResult>;
}

export interface ChangeRequestReceipt {
  provenance: Provenance;
  requestId: string;
  taskId: string;
  candidateCommit: string;
  feedback: string;
  resultingState: string;
  submittedAt: string;
}

export type ChangeRequestHistory =
  | { state: "available"; items: ChangeRequestReceipt[] }
  | { state: "empty" | "unavailable" | "error"; reason: string };

export interface ChangeRequestInput {
  taskId: string;
  approvalId: string;
  candidateCommit: string;
  feedback: string;
}

/** User-facing wording the adapter owns, so a real adapter never shows fixture claims. */
export interface ChangeRequestLabels {
  description: string;
  submitAction: string;
  /** Appended to a submit receipt, e.g. "No daemon call was made." Empty for a real adapter. */
  receiptNote: string;
}

export interface ChangeRequestSource {
  readonly provenance: Provenance;
  readonly labels: ChangeRequestLabels;
  loadHistory(taskId: string): Promise<ChangeRequestHistory>;
  /** Rejects with Error when the contract is unavailable. */
  submit(input: ChangeRequestInput): Promise<ChangeRequestReceipt>;
}

// ---- Fixture adapters -------------------------------------------------------

type EvidenceFixture = {
  default: string;
  scenarios: Record<
    string,
    { delayMs?: number; result: { state: string; reason?: string; evidence?: Omit<ReviewEvidence, "provenance"> } }
  >;
};

export function createFixtureReviewEvidenceSource(
  scenario?: string,
  data: EvidenceFixture = reviewEvidenceFixture as EvidenceFixture,
): ReviewEvidenceSource {
  const entry = data.scenarios[scenario ?? data.default] ?? data.scenarios[data.default];
  return {
    provenance: "fixture",
    async load() {
      if (entry.delayMs) await new Promise((resolve) => setTimeout(resolve, entry.delayMs));
      const { result } = entry;
      // Provenance is forced here so fixture JSON can never claim to be daemon evidence.
      if (result.state === "available" && result.evidence) {
        return { state: "available", evidence: { ...result.evidence, provenance: "fixture" } };
      }
      return {
        state: result.state as "missing" | "unavailable" | "error",
        reason: result.reason ?? "No reason supplied by fixture.",
        provenance: "fixture",
      };
    },
  };
}

type ChangeRequestFixture = {
  default: string;
  scenarios: Record<
    string,
    {
      history: { requestId: string; feedback: string; resultingState: string; submittedAt: string }[];
      historyError?: string;
      submitError?: string;
      resultingState?: string;
    }
  >;
};

export function createFixtureChangeRequestSource(
  scenario?: string,
  data: ChangeRequestFixture = changeRequestFixture as ChangeRequestFixture,
  now: () => Date = () => new Date(),
): ChangeRequestSource {
  const entry = data.scenarios[scenario ?? data.default] ?? data.scenarios[data.default];
  const submitted: ChangeRequestReceipt[] = [];
  return {
    provenance: "fixture",
    labels: {
      description:
        "Preview only: no change-request endpoint exists, nothing is sent to the daemon, and this is not a Reject.",
      submitAction: "Send feedback (simulated)",
      receiptNote: "No daemon call was made.",
    },
    async loadHistory(taskId) {
      if (entry.historyError) return { state: "error", reason: entry.historyError };
      const items: ChangeRequestReceipt[] = [
        ...entry.history.map((h) => ({
          ...h,
          provenance: "fixture" as const,
          taskId,
          candidateCommit: "",
          feedback: h.feedback,
        })),
        ...submitted,
      ];
      return items.length === 0
        ? { state: "empty", reason: "No change requests recorded in the fixture dataset." }
        : { state: "available", items };
    },
    async submit({ taskId, candidateCommit, feedback }) {
      if (entry.submitError) throw new Error(entry.submitError);
      const receipt: ChangeRequestReceipt = {
        provenance: "fixture",
        requestId: `fixture-change-request-${submitted.length + 1}`,
        taskId,
        candidateCommit,
        feedback,
        resultingState: entry.resultingState ?? "changes requested (simulated)",
        submittedAt: now().toISOString(),
      };
      submitted.push(receipt);
      return receipt;
    },
  };
}
