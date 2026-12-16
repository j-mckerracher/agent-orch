/**
 * The pages of Settings and the settings each one holds (DPES-1044). Wiring a new section is two lines:
 *  - its component in the page's `sections` below (a section that lives inside a disclosure, like adapter detection in
 *    `InstalledAdapters`, goes inside that disclosure's component instead), and
 *  - its labels in `SETTINGS`, so "Find a setting" can reach it.
 * A section hides itself when the daemon cannot do what it controls; a page with no section says so in one line.
 */
import type { ComponentType } from "react";
import { insideTauri } from "../../../native/tauriConnector";
import { useGate, useServices } from "../../services";
import { NotificationsSection } from "./NotificationsSection";
import { InstalledAdapters } from "./AgentsInventorySection";
import { AppearanceSection } from "./AppearanceSection";
import { AutonomySection } from "./AutonomySection";
import { CliPermissionsSection } from "./CliPermissionsSection";
import { McpServersSection } from "./McpServersSection";
import { CloudAgentsSection } from "./CloudAgentsSection";
import { DispatchDefaultsSection } from "./DispatchDefaultsSection";
import { FactoryResetSection } from "./FactoryResetSection";
import { GrantsSection } from "./GrantsSection";
import { HomeDirectorySection } from "./HomeDirectorySection";
import { LimitsMachineLoadSection } from "./LimitsMachineLoadSection";
import { CloudOverflowSection } from "./CloudOverflowSection";
import { CloudRepositoriesSection } from "./CloudRepositoriesSection";
import { GitHubAccountSection } from "./GitHubAccountSection";
import { LowBatterySection } from "./LowBatterySection";
import { MachineLoadSection } from "./MachineLoadSection";
import { PreferencesSection } from "./PreferencesSection";
import { RepositoriesSection } from "./RepositoriesSection";
import { RulesSection } from "./RulesSection";
import { StorageSection } from "./StorageSection";
import { SupervisionSections } from "./SupervisionSection";
import { WorkClassesSection } from "./WorkClassesSection";
import { WorkerLimitsSection } from "./WorkerLimitsSection";
import type { SettingsModel } from "./useSettings";

export interface SettingsPageDef {
  id: string;
  label: string;
  intro: string;
  sections: ComponentType<{ model: SettingsModel }>[];
}

// Takes no settings model: its controls talk to the desktop host (`services.notifications`) and apply on click.
const Notifications = () => <NotificationsSection client={useServices().notifications} />;
const GitHubAccount = () => {
  const { githubAccount } = useServices();
  const gate = useGate();
  return <GitHubAccountSection client={githubAccount} reconnectKey={gate.connected ? 1 : 0} />;
};

export const PAGES: readonly SettingsPageDef[] = [
  { id: "agents", label: "Agents", intro: "Defaults for new tasks.", sections: [DispatchDefaultsSection, CloudAgentsSection, WorkClassesSection, InstalledAdapters] },
  { id: "limits", label: "Limits", intro: "How much the machine takes on, and how often work is checked.", sections: [LimitsMachineLoadSection, MachineLoadSection, LowBatterySection, WorkerLimitsSection, SupervisionSections] },
  { id: "permissions", label: "Agent Permissions", intro: "What the orchestrator may do without asking.", sections: [AutonomySection, CliPermissionsSection, McpServersSection, GrantsSection] },
  { id: "orchestrator", label: "Orchestrator", intro: "Standing instructions every orchestrator follows, and what it remembers.", sections: [RulesSection, PreferencesSection] },
  { id: "repositories", label: "Repositories", intro: "Where tasks run.", sections: [RepositoriesSection, HomeDirectorySection] },
  { id: "cloud", label: "Cloud", intro: "Where cloud agents run, and the GitHub account they act as.", sections: [CloudOverflowSection, GitHubAccount, CloudRepositoriesSection] },
  { id: "storage", label: "Storage", intro: "What MCAO keeps on this machine, and for how long.", sections: [StorageSection, FactoryResetSection] },
  { id: "notifications", label: "Notifications", intro: "How you hear about decisions.", sections: [Notifications] },
  { id: "appearance", label: "Appearance", intro: "Theme and background.", sections: [AppearanceSection] },
];

export interface SettingEntry {
  page: SettingsPageDef["id"];
  label: string;
  keywords?: string;
  nativeOnly?: true;
}

/** What "Find a setting" can find, besides the page names. */
export const SETTINGS: readonly SettingEntry[] = [
  { page: "agents", label: "Default provider", keywords: "agent claude codex" },
  { page: "agents", label: "Default model" },
  { page: "agents", label: "Default effort", keywords: "reasoning" },
  { page: "agents", label: "Per-provider overrides", keywords: "model effort" },
  { page: "agents", label: "Installed adapters", keywords: "inventory resume interactive capabilities" },
  { page: "agents", label: "Cloud agents", keywords: "cloud deepagents vertex model effort" },
  { page: "agents", label: "Cloud default model", keywords: "cloud gemini vertex" },
  { page: "agents", label: "Cloud default effort", keywords: "cloud thinking reasoning" },
  { page: "agents", label: "Work classes" },
  { page: "limits", label: "Current machine load", keywords: "agent slots cpu memory gpu disk usage" },
  { page: "cloud", label: "GitHub account", keywords: "github connect sign in device code cloud agents pull request" },
  { page: "cloud", label: "Cloud repositories", keywords: "cloud execution allow tasks repository project" },
  { page: "cloud", label: "When this machine is over its limits", keywords: "cloud overflow wait seconds agent model thinking placement" },
  { page: "limits", label: "Machine load limits", keywords: "cpu memory disk busy percent" },
  { page: "limits", label: "Checks on running work", keywords: "supervision interval wake stuck" },
  { page: "limits", label: "Automatic replies", keywords: "wake replies per hour per day token budget" },
  { page: "limits", label: "Max concurrent workers", keywords: "worker agents parallel tasks at once cap" },
  { page: "limits", label: "Max workers per repository", keywords: "worker agents repository cap" },
  { page: "permissions", label: "Let the orchestrator act on its own", keywords: "autonomy autonomous actions" },
  { page: "permissions", label: "Propose tasks that end in a pull request", keywords: "chat delivery" },
  { page: "permissions", label: "Read-only task tools in chat", keywords: "mcp" },
  { page: "permissions", label: "Run pull-request tasks without asking", keywords: "unattended autonomous standing approval" },
  { page: "permissions", label: "Run full-permission tasks without asking", keywords: "unattended autonomous standing approval full" },
  { page: "permissions", label: "Automatically create GitHub pull requests when workers finish", keywords: "auto push branch open pr" },
  { page: "permissions", label: "Default worker permission", keywords: "restricted auto full level new tasks" },
  { page: "permissions", label: "CLI permissions", keywords: "cli gh aws gcloud az kubectl terraform grant approve duration" },
  { page: "permissions", label: "MCP servers", keywords: "mcp model context protocol tools http sse stdio header env secret server" },
  { page: "permissions", label: "Standing approvals", keywords: "grants revoke add merge" },
  { page: "orchestrator", label: "Orchestrator rules", keywords: "rules instructions prompt system behavior" },
  { page: "repositories", label: "Add repository", keywords: "register repositories path git" },
  { page: "repositories", label: "Home directory", keywords: "folder where tasks run" },
  { page: "orchestrator", label: "Preferences", keywords: "memory shared repository workstream" },
  { page: "orchestrator", label: "Learnings", keywords: "memory removed entries restore" },
  { page: "orchestrator", label: "Standing brief", keywords: "goals direction constraints plan" },
  { page: "orchestrator", label: "Open commitments", keywords: "promised done close" },
  { page: "storage", label: "Storage use", keywords: "disk space database worktrees size" },
  { page: "storage", label: "Record retention", keywords: "keep days transcript decision log handoffs brief versions finished tasks" },
  { page: "storage", label: "Database size limit", keywords: "cap megabytes mb" },
  { page: "storage", label: "Live orchestrator sessions", keywords: "sessions at most idle stop minutes" },
  { page: "storage", label: "Clean up now", keywords: "remove prune free space cleanup" },
  { page: "storage", label: "Factory reset", keywords: "reset MCAO", nativeOnly: true },
  { page: "agents", label: "Agent detection", keywords: "detected agents launch available" },
  { page: "notifications", label: "Decision notifications", keywords: "reminder interval permission enable desktop" },
  { page: "appearance", label: "Theme", keywords: "dark light" },
  { page: "appearance", label: "Background animation", keywords: "ambient" },
];

/** Page names, then available setting labels, that contain every word of `query`. */
export function searchSettings(query: string): SettingEntry[] {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean);
  if (words.length === 0) return [];
  const native = typeof window !== "undefined" && insideTauri();
  // Page names first, so Enter opens the page a name was typed for.
  const entries: SettingEntry[] = [...PAGES.map((page) => ({ page: page.id, label: page.label })), ...SETTINGS];
  return entries.filter((entry) => {
    if (entry.nativeOnly && !native) return false;
    const text = `${entry.label} ${entry.keywords ?? ""}`.toLowerCase();
    return words.every((word) => text.includes(word));
  });
}
