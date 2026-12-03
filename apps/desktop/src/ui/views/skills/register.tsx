/** Registration for the shell's `globalViews` prop: the `#/skills` route. */
import type { GlobalViewRenderer } from "../../../App";
import type { GlobalView } from "../../router";
import { SkillsView } from "./SkillsView";

export const skillsGlobalViews: Partial<Record<GlobalView, GlobalViewRenderer>> = {
  skills: () => <SkillsView />,
};
