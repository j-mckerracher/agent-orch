/**
 * Single place where the M7 UI items are wired into the app shell: every global view
 * (`globalViews`) and every shell slot (`shellSlots`). `main.tsx` passes both to `<App>`.
 */
import type { GlobalViewRenderer } from "../App";
import type { GlobalView } from "./router";
import { ambientBackgroundRegistration } from "./background";
import type { ShellSlots } from "./shell/slots";
import { ActivityPanel } from "./shell/ActivityPanel";
import { topBarSlots } from "./shell/TopBar";
import { agentsGlobalViews } from "./views/agents/register";
import { CloudAgentsView } from "./views/cloud/CloudAgentsView";
import { mcpGlobalViews } from "./views/mcp/register";
import { reviewGlobalViews } from "./views/review/register";
import { settingsGlobalViews } from "./views/settings/register";
import { skillsGlobalViews } from "./views/skills/register";
import { workflowsGlobalViews } from "./views/workflows/register";
import { workspaceRegistration } from "./views/workspace/register";
import { workstreamsGlobalViews } from "./views/workstreams/register";

export const appGlobalViews: Partial<Record<GlobalView, GlobalViewRenderer>> = {
  ...workspaceRegistration.globalViews,
  ...workstreamsGlobalViews,
  ...agentsGlobalViews,
  "cloud-agents": () => <CloudAgentsView />,
  ...skillsGlobalViews,
  ...reviewGlobalViews,
  ...mcpGlobalViews,
  ...settingsGlobalViews,
  ...workflowsGlobalViews,
};


export const appShellSlots: Partial<ShellSlots> = {
  activity: <ActivityPanel />,
  ...topBarSlots,
};

export { ambientBackgroundRegistration };
