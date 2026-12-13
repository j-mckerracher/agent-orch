import { useEffect, useRef, useState } from "react";
import { DaemonError } from "../daemon/errors";
import type { CloudSignInCheckWire } from "../daemon/types";
import { useGate, useServices } from "./services";
import { Button, Pill } from "./theme";
import "./CloudSignInBanner.css";

const CHECK_INTERVAL_MS = 5 * 60 * 1000;
const BUSY_GUIDANCE =
  "A Google Cloud sign-in or status check is already running. Finish the browser flow or wait for the check to finish, then check again.";
const RETRY_GUIDANCE = "Could not verify cloud sign-in. Check your internet connection, then try again.";

type BannerState =
  | { kind: "hidden" }
  | { kind: "sign_in_required"; command: string | null; detail: string | null; error: string | null };
type Action = "idle" | "login" | "check";

function safeDetail(detail: string | null | undefined): string | null {
  if (!detail) return null;
  const normalized = detail.toLowerCase();
  if (normalized.includes("cloud_login_unavailable") || normalized.includes("gcloud was not found")) {
    return "Install the Google Cloud SDK or set AGENT_ORCH_GCLOUD to its path, then restart the app.";
  }
  if (
    normalized.includes("application default credentials could not be used") ||
    normalized.includes("the token endpoint did not issue an access token")
  ) {
    return "Renew the file named by GOOGLE_APPLICATION_CREDENTIALS or point it at an authorized_user credential file, then select Check again.";
  }
  if (normalized.includes("service account key files")) {
    return "Service-account key files are not supported. Use an authorized_user credential file, then select Check again.";
  }
  return null;
}

function signInRequired(result: CloudSignInCheckWire, error: string | null): BannerState {
  const command =
    result.command === "gcloud auth login" || result.command === "gcloud auth application-default login"
      ? result.command
      : null;
  return { kind: "sign_in_required", command, detail: safeDetail(result.detail), error };
}

function loginError(error: unknown): { message: string; stopLogin: boolean } {
  const message = error instanceof Error ? error.message.toLowerCase() : "";
  if (message.includes("cloud_login_unavailable")) {
    return { message: "Install the Google Cloud SDK or set AGENT_ORCH_GCLOUD to its path.", stopLogin: true };
  }
  if ((error instanceof DaemonError && error.kind === "conflict") || message.includes("another sign-in is running")) {
    return { message: BUSY_GUIDANCE, stopLogin: true };
  }
  return {
    message: "Could not complete Google Cloud sign-in. Try again or use the terminal command above.",
    stopLogin: false,
  };
}

/**
 * Shell-level alert shown across every view when the daemon's deterministic cloud sign-in check
 * reports missing or expired Google Cloud credentials. Renders nothing when healthy, unconfigured,
 * disconnected, or in fixture mode so `.shell-strip` stays empty.
 */
export function CloudSignInBanner() {
  const { connection, bridgeBound } = useServices();
  const gate = useGate();
  const { approver, generation } = gate.connection;
  const canCheck = bridgeBound && gate.connected && gate.can("cloud");
  const [state, setState] = useState<BannerState>({ kind: "hidden" });
  const [action, setAction] = useState<Action>("idle");
  const mounted = useRef(true);
  const loginAttempt = useRef<{ generation: number; pending: boolean } | null>(null);
  const manualCheckPending = useRef(false);
  const statusRequestRevision = useRef(0);

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);

  useEffect(() => {
    if (!canCheck) {
      if (!loginAttempt.current?.pending && !manualCheckPending.current) {
        setState({ kind: "hidden" });
      }
      return;
    }
    let active = true;
    let checking = false;
    async function check() {
      const attempt = loginAttempt.current;
      if (
        checking ||
        manualCheckPending.current ||
        (attempt?.pending && attempt.generation === generation)
      ) return;
      checking = true;
      const revision = ++statusRequestRevision.current;
      try {
        const result = await connection.onSeparateConnection((api) => api.cloudCheckSignIn());
        if (!active || revision !== statusRequestRevision.current) return;
        if (result.status === "sign_in_required") {
          setState((current) => signInRequired(result, current.kind === "sign_in_required" ? current.error : null));
        } else if (result.status === "signed_in" || result.status === "not_configured") {
          setState({ kind: "hidden" });
        }
      } catch {
        // Background checks are best effort; keep the last confirmed guidance.
      } finally {
        checking = false;
      }
    }
    void check();
    const timer = window.setInterval(() => void check(), CHECK_INTERVAL_MS);
    return () => {
      active = false;
      window.clearInterval(timer);
    };
  }, [canCheck, connection, generation]);

  const loginPending = loginAttempt.current?.pending === true;
  const manualStatusCheckPending = manualCheckPending.current;
  if ((!canCheck && !loginPending && !manualStatusCheckPending) || state.kind === "hidden") return null;
  const signIn = state;
  const canLogin = canCheck && approver && signIn.command !== null;
  const canCheckAgain = canCheck && approver;

  function canUseActions(): boolean {
    const current = connection.getSnapshot();
    return (
      canCheck &&
      approver &&
      gate.can("cloud") &&
      current.status === "connected" &&
      current.generation === generation
    );
  }

  async function refreshSignInAfterReconnect(previousGeneration: number): Promise<void> {
    manualCheckPending.current = true;
    setAction("check");
    let checkedGeneration = previousGeneration;
    try {
      while (mounted.current) {
        const snapshot = connection.getSnapshot();
        if (snapshot.status !== "connected" || snapshot.generation === checkedGeneration) return;
        checkedGeneration = snapshot.generation;
        const revision = ++statusRequestRevision.current;
        try {
          const result = await connection.onSeparateConnection((api) => api.cloudCheckSignIn());
          const current = connection.getSnapshot();
          if (!mounted.current || revision !== statusRequestRevision.current) return;
          if (current.status !== "connected") return;
          if (current.generation !== checkedGeneration) continue;
          if (result.status === "signed_in" || result.status === "not_configured") {
            setState({ kind: "hidden" });
          } else if (result.status === "sign_in_required") {
            setState(signInRequired(result, null));
          }
          return;
        } catch {
          const current = connection.getSnapshot();
          if (
            mounted.current &&
            revision === statusRequestRevision.current &&
            current.status === "connected" &&
            current.generation !== checkedGeneration
          ) continue;
          return;
        }
      }
    } finally {
      manualCheckPending.current = false;
      if (mounted.current) setAction("idle");
    }
  }

  async function checkAgain() {
    if (!canUseActions() || manualCheckPending.current || loginAttempt.current?.pending) return;
    manualCheckPending.current = true;
    const revision = ++statusRequestRevision.current;
    setAction("check");
    try {
      const result = await connection.onSeparateConnection((api) => api.cloudCheckSignIn());
      const latest = connection.getSnapshot();
      if (
        !mounted.current ||
        revision !== statusRequestRevision.current ||
        latest.status !== "connected" ||
        latest.generation !== generation
      ) return;
      if (result.status === "signed_in" || result.status === "not_configured") {
        setState({ kind: "hidden" });
      } else if (result.status === "sign_in_required") {
        setState(signInRequired(result, null));
      } else if (result.status === "unreachable") {
        setState((current) =>
          current.kind === "sign_in_required" ? { ...current, error: RETRY_GUIDANCE } : current,
        );
      }
    } catch (error) {
      if (mounted.current && revision === statusRequestRevision.current) {
        const message = error instanceof DaemonError && error.kind === "conflict" ? BUSY_GUIDANCE : RETRY_GUIDANCE;
        setState((current) =>
          current.kind === "sign_in_required" ? { ...current, error: message } : current,
        );
      }
    } finally {
      const latest = connection.getSnapshot();
      if (mounted.current && latest.status === "connected" && latest.generation !== generation) {
        await refreshSignInAfterReconnect(generation);
      } else {
        manualCheckPending.current = false;
        if (mounted.current) setAction("idle");
      }
    }
  }

  async function login() {
    if (!canLogin || !canUseActions() || manualCheckPending.current || loginAttempt.current?.pending) return;
    const attempt = { generation, pending: true };
    loginAttempt.current = attempt;
    const revision = ++statusRequestRevision.current;
    setAction("login");
    setState({ ...signIn, error: null });
    const stillCurrent = () => {
      const latest = connection.getSnapshot();
      return (
        mounted.current &&
        revision === statusRequestRevision.current &&
        latest.status === "connected" &&
        latest.generation === generation
      );
    };
    try {
      const result = await connection.onSeparateConnection((api) => api.cloudLogin());
      if (!stillCurrent()) return;
      switch (result.status) {
        case "signed_in":
        case "not_configured":
          setState({ kind: "hidden" });
          break;
        case "sign_in_required":
          setState(signInRequired(result, "Google Cloud still requires sign-in. Finish the browser flow, then check again."));
          break;
        case "unreachable":
          setState({
            ...signIn,
            error: "Could not verify cloud sign-in. Check your internet connection, then try again.",
          });
          break;
      }
    } catch (error) {
      if (stillCurrent()) {
        const recovery = loginError(error);
        setState({ ...signIn, command: recovery.stopLogin ? null : signIn.command, error: recovery.message });
      }
    } finally {
      if (loginAttempt.current === attempt) loginAttempt.current = { generation, pending: false };
      const latest = connection.getSnapshot();
      if (mounted.current && latest.status === "connected" && latest.generation !== generation) {
        await refreshSignInAfterReconnect(generation);
      } else if (mounted.current) {
        setAction("idle");
      }
    }
  }

  return (
    <div className="strip cloud-signin-strip" role="alert" data-testid="cloud-sign-in-banner">
      <Pill tone="warn" hideMark>
        Cloud sign-in required
      </Pill>
      {canLogin && (
        <Button pending={action !== "idle"} onClick={() => void login()}>
          gcloud login
        </Button>
      )}
      {canCheckAgain && (
        <Button pending={action !== "idle"} onClick={() => void checkAgain()}>
          Check again
        </Button>
      )}
      {action === "login" ? (
        <p className="cloud-signin-copy" role="status">Finish signing in in your browser.</p>
      ) : (
        <p className="cloud-signin-copy">
          {signIn.command ? (
            <>Cloud tasks cannot start until you sign in. You can also run <code>{signIn.command}</code> in a terminal.</>
          ) : (
            <>Cloud tasks cannot start. {signIn.detail ?? "Review the daemon's Google Cloud credential settings."}</>
          )}
        </p>
      )}
      {signIn.error && (
        <p className="cloud-signin-error" data-testid="cloud-sign-in-error">
          {signIn.error}
        </p>
      )}
    </div>
  );
}
