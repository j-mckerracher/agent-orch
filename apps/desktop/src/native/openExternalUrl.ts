import { invoke } from "@tauri-apps/api/core";
import { insideTauri } from "./tauriConnector";

/** Opens an http(s) URL in the OS default browser under Tauri, or a new tab in a regular browser. */
export async function openExternalUrl(url: string): Promise<void> {
  if (typeof window !== "undefined" && insideTauri(window)) {
    await invoke("open_external_url", { url });
    return;
  }
  if (typeof window !== "undefined") {
    // `noopener,noreferrer` returns null even when the tab opens, so do not treat null as failure.
    window.open(url, "_blank", "noopener,noreferrer");
  }
}
