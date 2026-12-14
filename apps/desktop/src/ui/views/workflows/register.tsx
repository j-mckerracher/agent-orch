/** Registration for the shell's `globalViews` prop: the `#/workflows` route. */
import type { GlobalViewRenderer } from "../../../App";
import type { GlobalView } from "../../router";
import { WorkflowsView } from "./WorkflowsView";

export const workflowsGlobalViews: Partial<Record<GlobalView, GlobalViewRenderer>> = {
  workflows: () => <WorkflowsView />,
};
