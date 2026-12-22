import { invoke } from "@tauri-apps/api/core";
import { insideTauri } from "./tauriConnector";

/** Mirrors `COLD_START_TIMEOUT` in `src-tauri/src/open_path.rs`: the host gives up on WSL after this long. */
export const WSL_OPEN_BOUND_SECONDS = 60;

/** The host command exists only in the Windows desktop app. */
export function canOpenWslFolder(): boolean {
  return typeof window !== "undefined" && insideTauri(window) && /Windows/i.test(navigator.userAgent);
}

/** Opens the pinned WSL home in Explorer. Rejects with the host's stable code, such as `wsl_timed_out`. */
export async function openWslFolder(): Promise<void> {
  try {
    await invoke("open_wsl_folder", { target: null });
  } catch (failure) {
    throw new Error(typeof failure === "string" ? failure : "wsl_failed");
  }
}
