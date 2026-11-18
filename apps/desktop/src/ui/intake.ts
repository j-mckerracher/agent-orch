import type { WorkItemWire } from "../daemon/types";

/** Where the work item came from. A key or reference is recorded only; nothing is fetched. */
export function sourceLabel({ source }: WorkItemWire): string {
  const reference = source.reference ?? "";
  switch (source.kind) {
    case "jira":
      return `Jira ${reference}`;
    case "github_issue":
      return `GitHub issue ${reference}`;
    case "text":
      return "Pasted text";
  }
}

/** Returns the draft with one criterion's confirmation replaced. The draft itself is never mutated. */
export function confirmCriterion(item: WorkItemWire, index: number, confirmed: boolean): WorkItemWire {
  return {
    ...item,
    acceptance_criteria: item.acceptance_criteria.map((criterion, i) =>
      i === index ? { ...criterion, confirmed } : criterion,
    ),
  };
}

/** Why Submit must wait for this work item, or null when it may be sent. Mirrors the daemon's refusals. */
export function intakeBlock(item: WorkItemWire | null): string | null {
  if (item === null) return null;
  const criteria = item.acceptance_criteria;
  if (criteria.length === 0) return "The work item has no acceptance criteria; discard it to submit without one.";
  const open = criteria.filter((criterion) => !criterion.confirmed).length;
  return open === 0 ? null : `Confirm every acceptance criterion before submitting (${open} not confirmed).`;
}
