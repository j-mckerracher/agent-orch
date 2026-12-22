/** Windows-only "Open WSL folder" action under Settings > Repositories > Home directory. It never touches the saved home setting. */
import { useEffect, useRef, useState } from "react";
import { canOpenWslFolder, openWslFolder, WSL_OPEN_BOUND_SECONDS } from "../../../native/openWslFolder";
import { Button } from "../../theme";

export const OPEN_WSL_FOLDER_LABEL = "Open WSL folder";
export const OPEN_WSL_FOLDER_RETRY_LABEL = "Try again";
export const OPEN_WSL_FOLDER_HINT = "Opens the Firstmate folder in WSL in Windows Explorer. This does not change the home directory above.";
export const OPEN_WSL_FOLDER_OPENED_TEXT = "Asked Explorer to open the folder. If no window appears, try again.";
const PIN_FILE = "%LOCALAPPDATA%\\agent-orch\\wsl-distro.json";

export const openingText = (seconds: number) => `Opening. Starting the Linux distro can take up to ${seconds} seconds.`;

/** Plain-language text for each stable code `open_wsl_folder` returns. Every one ends with what to do next. */
export function openWslFolderFailureText(code: string, seconds: number): string {
  switch (code) {
    case "wsl_distro_not_pinned":
      return `No WSL distro is pinned. Create ${PIN_FILE} with the distro name and its home folder, then try again.`;
    case "wsl_distro_pin_invalid":
      return `${PIN_FILE} is not valid. It needs a distro name and an absolute home folder, and nothing else. Fix it and try again.`;
    case "wsl_home_invalid":
      return `The pinned home folder in ${PIN_FILE} must be an absolute Linux path with no ".." in it. Fix it and try again.`;
    case "wsl_path_outside_home":
      return "That folder is outside the pinned WSL home, so it was not opened.";
    case "wsl_unavailable":
      return "WSL could not be run. Check that WSL is installed, then try again.";
    case "wsl_timed_out":
      return `The distro did not answer within ${seconds} seconds. It may still be starting. Try again.`;
    case "wsl_translation_failed":
      return "WSL could not find that folder in the pinned distro. Check that the distro and the folder exist, then try again.";
    case "explorer_unavailable":
      return "Windows Explorer could not be started. Try again.";
    default:
      return "The folder could not be opened. Try again.";
  }
}

type State = { kind: "idle" } | { kind: "opening" } | { kind: "opened" } | { kind: "failed"; code: string };

export function OpenWslFolder({
  open = openWslFolder,
  available = canOpenWslFolder(),
  boundSeconds = WSL_OPEN_BOUND_SECONDS,
}: {
  open?: () => Promise<void>;
  available?: boolean;
  boundSeconds?: number;
}) {
  const [state, setState] = useState<State>({ kind: "idle" });
  // A late answer from a request the guard already gave up on must not overwrite what the person sees.
  const attempt = useRef(0);
  const guard = useRef<number | undefined>(undefined);
  useEffect(() => () => {
    attempt.current += 1;
    clearTimeout(guard.current);
  }, []);
  if (!available) return null;

  const start = () => {
    const mine = ++attempt.current;
    const settle = (next: State) => {
      if (attempt.current !== mine) return;
      clearTimeout(guard.current);
      setState(next);
    };
    setState({ kind: "opening" });
    // The host bounds the call, but the button never stays disabled if it does not answer.
    guard.current = window.setTimeout(() => {
      settle({ kind: "failed", code: "wsl_timed_out" });
      attempt.current += 1;
    }, (boundSeconds + 5) * 1000);
    open().then(
      () => settle({ kind: "opened" }),
      (error: unknown) => settle({ kind: "failed", code: error instanceof Error ? error.message : "" }),
    );
  };

  return (
    <div className="settings-row">
      <Button variant="secondary" pending={state.kind === "opening"} onClick={start}>
        {state.kind === "failed" ? OPEN_WSL_FOLDER_RETRY_LABEL : OPEN_WSL_FOLDER_LABEL}
      </Button>
      <p className="settings-hint">{OPEN_WSL_FOLDER_HINT}</p>
      {state.kind === "opening" && <p role="status">{openingText(boundSeconds)}</p>}
      {state.kind === "opened" && <p role="status">{OPEN_WSL_FOLDER_OPENED_TEXT}</p>}
      {state.kind === "failed" && <p role="alert">{openWslFolderFailureText(state.code, boundSeconds)}</p>}
    </div>
  );
}
