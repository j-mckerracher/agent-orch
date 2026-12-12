import { useCallback, useEffect, useRef, useState } from "react";
import { useGate, useServices } from "./services";
import { Button, Pill } from "./theme";
import "./CloudSignInBanner.css";

const CHECK_INTERVAL_MS = 5 * 60 * 1000;
const DEFAULT_COMMAND = "gcloud auth login";

type BannerState =
  | { kind: "hidden" }
  | { kind: "sign_in_required"; command: string | null; detail: string | null; error: string | null };

/**
 * Shell-level alert shown across every view when the daemon's deterministic cloud sign-in check
 * reports missing or expired Google Cloud credentials. Renders nothing when healthy, unconfigured,
 * disconnected, or in fixture mode so `.shell-strip` stays empty.
 */
export function CloudSignInBanner() {
  const { connection, bridgeBound } = useServices();
  const gate = useGate();
  const canCheck = bridgeBound && gate.connected && gate.can("cloud");
  const [state, setState] = useState<BannerState>({ kind: "hidden" });
  const [checking, setChecking] = useState(false);
  const mounted = useRef(true);
  const inFlight = useRef(false);
  const queued = useRef(false);

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);

  const check = useCallback(
    async (manual: boolean): Promise<void> => {
      if (!canCheck) return;
      if (manual) setChecking(true);
      if (inFlight.current) {
        if (manual) queued.current = true;
        return;
      }
      inFlight.current = true;
      try {
        const result = await connection.onSeparateConnection((api) => api.cloudCheckSignIn());
        if (!mounted.current) return;
        if (result.status === "sign_in_required") {
          const command = result.command?.trim() || null;
          const detail = result.detail?.trim() || null;
          setState({
            kind: "sign_in_required",
            command: command ?? (detail ? null : DEFAULT_COMMAND),
            detail,
            error: null,
          });
        } else if (result.status === "signed_in" || result.status === "not_configured") {
          setState({ kind: "hidden" });
        } else if (manual) {
          setState((current) =>
            current.kind === "sign_in_required"
              ? { ...current, error: "Could not verify cloud sign-in. Try again." }
              : current,
          );
        }
      } catch {
        if (mounted.current && manual) {
          setState((current) =>
            current.kind === "sign_in_required"
              ? { ...current, error: "Could not verify cloud sign-in. Try again." }
              : current,
          );
        }
      } finally {
        inFlight.current = false;
        if (queued.current) {
          queued.current = false;
          if (mounted.current) void check(true);
        } else if (mounted.current) {
          setChecking(false);
        }
      }
    },
    [canCheck, connection],
  );

  useEffect(() => {
    if (!canCheck) {
      setState({ kind: "hidden" });
      return;
    }
    void check(false);
    const timer = window.setInterval(() => {
      void check(false);
    }, CHECK_INTERVAL_MS);
    return () => window.clearInterval(timer);
  }, [canCheck, check]);

  if (!canCheck || state.kind === "hidden") return null;

  return (
    <div className="strip cloud-signin-strip" role="alert" data-testid="cloud-sign-in-banner">
      <Pill tone="warn" hideMark>
        Cloud sign-in required
      </Pill>
      <p className="cloud-signin-copy">
        {state.command ? (
          <>
            Cloud tasks cannot start until you sign in. Run <code>{state.command}</code> in a terminal, then check again.
          </>
        ) : (
          <>Cloud tasks cannot start. {state.detail} Check again once resolved.</>
        )}
      </p>
      <Button pending={checking} onClick={() => void check(true)}>
        Check sign-in
      </Button>
      {state.error && (
        <p className="cloud-signin-error" data-testid="cloud-sign-in-error">
          {state.error}
        </p>
      )}
    </div>
  );
}
