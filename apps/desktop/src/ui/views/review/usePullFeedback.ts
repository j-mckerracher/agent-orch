// The review feedback the daemon reads for delivered pull requests (DPES-852). Read only: the daemon runs the operator's
// own `gh`, and nothing here approves, merges or changes a pull request.
import { notOk, observation } from "../../../sources/surfaces/result";
import type { PullFeedbackItem } from "../../../sources/surfaces/types";
import { useGate, useServices, useSurface } from "../../services";
import { useRetained } from "../workspace/useRetained";
import { PULLS_POLL_MS } from "./usePulls";

export interface PullFeedbackModel {
  /** False for a live daemon without the `landing` capability: the section is not shown, and no error either. */
  supported: boolean;
  loading: boolean;
  /** Why feedback could not be read; null while it can. */
  unavailable: string | null;
  items: PullFeedbackItem[];
}

const NO_ITEMS: PullFeedbackItem[] = [];

export function usePullFeedback(): PullFeedbackModel {
  const { surfaces } = useServices();
  const gate = useGate();
  const source = surfaces.pulls;
  const live = source.provenance.kind === "daemon";
  // Read from the negotiated list, as usePulls does, so the section does not flicker while the connection restarts.
  const supported = !live || gate.connection.capabilities.includes("landing");
  const loaded = useSurface(
    () =>
      supported
        ? source.feedback()
        : Promise.resolve(notOk<PullFeedbackItem[]>(source.provenance, "unsupported", "This daemon does not read pull request feedback.", observation(Date.now()))),
    `pull-feedback:${supported}`,
    source.provenance,
    supported ? { pollMs: PULLS_POLL_MS, onFocus: true } : undefined,
  );
  const result = useRetained(loaded, "pull-feedback");
  return {
    supported: supported && result.status !== "unsupported",
    loading: result.status === "loading",
    unavailable: result.status === "unavailable" || result.status === "unknown" ? result.reason : null,
    items: result.status === "ok" ? result.data : NO_ITEMS,
  };
}
