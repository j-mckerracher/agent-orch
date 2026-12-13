import type { ProjectRow } from "../daemon/types";

export const REPOSITORY_PATH_LABEL = "Repository folder on this computer";

export const REPOSITORY_PATH_EXAMPLE = "/Users/you/code/my-repo";

export const REPOSITORY_PATH_HINT =
  "Enter the path to the repository's folder on this computer, such as /Users/you/code/my-repo or C:\\Users\\you\\code\\my-repo. " +
  "This is not a web address (URL). Nothing is cloned or downloaded.";

const REQUIRED_FORM = "It starts with / or a drive letter such as C:\\.";

/** `https://…`, `ssh://…`, `file://…`, or the `git@host:owner/repo` form. A scheme has two or more characters, so `C://repo` is a drive path. */
function looksLikeUrl(path: string): boolean {
  return /^[A-Za-z][A-Za-z0-9+.-]+:\/\//.test(path) || /^[\w.-]+@[\w.-]+:/.test(path);
}

function isAbsolutePath(path: string): boolean {
  return path.startsWith("/") || /^[A-Za-z]:[\\/]/.test(path) || path.startsWith("\\\\");
}

/** What is wrong with `path` and how to fix it, or null when it can be sent to the daemon. */
export function repositoryPathProblem(path: string): string | null {
  if (looksLikeUrl(path)) {
    return `That is a web address. Enter the path to the repository's folder on this computer instead. ${REQUIRED_FORM} Clone the repository first if you do not have a copy.`;
  }
  if (!isAbsolutePath(path)) {
    return `Enter the full path to the repository's folder on this computer. ${REQUIRED_FORM}`;
  }
  return null;
}

const WORKTREE_CONTAINER_SEGMENTS = new Set([".treehouse", ".worktrees"]);
const WORKTREE_CONTAINER_PARENTS = new Set([".git", ".claude", "agent-orch"]);

/** Pool paths also identify deleted slots and slots from daemons that omit `root_state`. */
export function isWorktreeProject(row: Pick<ProjectRow, "id" | "root_state">): boolean {
  if (row.root_state === "linked_worktree") return true;
  const parents = row.id.replace(/[/\\]+$/, "").split(/[/\\]/).slice(0, -1).map((segment) => segment.toLowerCase());
  return parents.some(
    (segment, index) =>
      WORKTREE_CONTAINER_SEGMENTS.has(segment) ||
      (segment === "worktrees" && index > 0 && WORKTREE_CONTAINER_PARENTS.has(parents[index - 1]!)),
  );
}
