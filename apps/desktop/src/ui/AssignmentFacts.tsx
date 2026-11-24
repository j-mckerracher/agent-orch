import type { TaskAssignmentWire } from "../daemon/types";
import { assignmentText, evidenceText, shortDigest } from "./format";

/** The stored assignment decision as rows of a `<dl>`, shared by task detail and review. */
export function AssignmentFacts({ assignment }: { assignment: TaskAssignmentWire }) {
  return (
    <>
      <dt>Assignment</dt>
      <dd>{assignmentText(assignment)}</dd>
      <dt>Evidence required</dt>
      <dd>{evidenceText(assignment)}</dd>
      <dt>Policy</dt>
      <dd>{assignment.policy_version}</dd>
      <dt>Digests</dt>
      <dd>
        policy <code title={assignment.policy_digest}>{shortDigest(assignment.policy_digest)}</code>, contract{" "}
        <code title={assignment.contract_digest}>{shortDigest(assignment.contract_digest)}</code>
      </dd>
    </>
  );
}
