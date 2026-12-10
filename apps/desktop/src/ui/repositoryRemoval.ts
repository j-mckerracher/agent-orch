import type { AppData } from "../daemon/appData";
import { presentError, type DaemonError } from "../daemon/errors";

export function removalFailure(error: DaemonError): string {
  if (error.kind === "conflict") return "Cannot delete this repository while it has active tasks or pending approvals.";
  const { reason, nextStep } = presentError(error);
  return `The repository was not deleted. ${reason} ${nextStep}`;
}

export async function removeRepositories(data: AppData, ids: readonly string[]) {
  const failed: Array<{ id: string; reason: string }> = [];
  for (const id of ids) {
    const result = await data.removeProject(id, { refresh: false });
    if (!result.ok && result.error.kind !== "not-found") failed.push({ id, reason: removalFailure(result.error) });
  }
  await data.refreshAll();
  return failed;
}
