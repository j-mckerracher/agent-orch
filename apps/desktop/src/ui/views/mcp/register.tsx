import type { GlobalViewRenderer } from "../../../App";
import type { GlobalView } from "../../router";
import { McpView } from "./McpView";

export const mcpGlobalViews: Partial<Record<GlobalView, GlobalViewRenderer>> = {
  mcp: () => <McpView />,
};
