import { invoke } from "@tauri-apps/api/core";
import { insideTauri } from "./tauriConnector";

export interface DebugLogsExport {
  filename: string;
  path: string;
  entryCount: number;
  skippedCount: number;
}

function parseExport(value: unknown): DebugLogsExport {
  if (
    typeof value !== "object" ||
    value === null ||
    !("filename" in value) ||
    !("path" in value) ||
    !("entryCount" in value) ||
    !("skippedCount" in value) ||
    typeof value.filename !== "string" ||
    value.filename.length === 0 ||
    typeof value.path !== "string" ||
    typeof value.entryCount !== "number" ||
    typeof value.skippedCount !== "number"
  ) {
    throw new Error("Unexpected response while exporting debug logs.");
  }
  return {
    filename: value.filename,
    path: value.path,
    entryCount: value.entryCount,
    skippedCount: value.skippedCount,
  };
}

function errorMessage(error: unknown): string {
  if (typeof error === "string" && error.trim().length > 0) return error.trim();
  if (error instanceof Error && error.message.trim().length > 0) return error.message.trim();
  return "Failed to export debug logs.";
}

/** Collects local diagnostic logs into a zip archive on the user's Desktop via the Tauri host. */
export async function exportDebugLogs(): Promise<DebugLogsExport> {
  if (typeof window === "undefined" || !insideTauri(window)) {
    throw new Error("Debug log export is only available in the desktop app.");
  }
  try {
    const result = await invoke<unknown>("desktop_export_debug_logs");
    return parseExport(result);
  } catch (error) {
    throw new Error(errorMessage(error));
  }
}
