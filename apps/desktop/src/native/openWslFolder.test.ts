import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, describe, expect, it, vi } from "vitest";
import { canOpenWslFolder, openWslFolder } from "./openWslFolder";

const WINDOWS_UA = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Edg/159.0";
const MAC_UA = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15";

afterEach(() => {
  clearMocks();
  vi.restoreAllMocks();
  Reflect.deleteProperty(window, "__TAURI_INTERNALS__");
});

describe("openWslFolder", () => {
  it("is_offered_only_inside_the_desktop_app_on_windows", () => {
    vi.spyOn(window.navigator, "userAgent", "get").mockReturnValue(WINDOWS_UA);
    expect(canOpenWslFolder()).toBe(false);
    mockIPC(() => undefined);
    expect(canOpenWslFolder()).toBe(true);
    vi.spyOn(window.navigator, "userAgent", "get").mockReturnValue(MAC_UA);
    expect(canOpenWslFolder()).toBe(false);
  });

  it("asks_the_host_for_the_pinned_home_with_a_null_target", async () => {
    const host = vi.fn(() => undefined);
    mockIPC(host);
    await openWslFolder();
    expect(host).toHaveBeenCalledWith("open_wsl_folder", { target: null });
  });

  it("rejects_with_the_host_code_so_the_ui_can_pick_its_message", async () => {
    mockIPC(() => Promise.reject("wsl_distro_not_pinned"));
    await expect(openWslFolder()).rejects.toThrow(/^wsl_distro_not_pinned$/);
  });

  it("rejects_with_a_generic_code_when_the_host_fails_without_a_string", async () => {
    mockIPC(() => Promise.reject(new Error("bridge down")));
    await expect(openWslFolder()).rejects.toThrow(/^wsl_failed$/);
  });
});
