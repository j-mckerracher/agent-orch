/**
 * OMP provider sign-in check and interactive login flow (DPES-1234).
 *
 * Replaces CopilotSignInCheck with a provider-agnostic panel backed by
 * `agents.check_sign_in` and `agents.login`. OMP stores credentials in its own
 * `agent.db`; MCAO stores no credentials.
 */
import { useEffect, useState } from "react";
import { asDaemonError, presentError, type DaemonError } from "../../../daemon/errors";
import type { CheckSignInResponse, LoginProviderStatus, LoginResponse } from "../../../daemon/types";
import { ActionStatus, type Outcome, useAction } from "../../action";
import { Button } from "../../theme";
import { ErrorNotice } from "../../widgets";

export interface ProviderSignInCheckProps {
  providers: readonly LoginProviderStatus[];
  onRefresh: () => Promise<CheckSignInResponse>;
  onLogin: (provider: string) => Promise<LoginResponse>;
}

export function ProviderSignInCheck({ providers, onRefresh, onLogin }: ProviderSignInCheckProps) {
  const [busyProvider, setBusyProvider] = useState<string | null>(null);
  const refresh = useAction();
  const [loginFlow, setLoginFlow] = useState<LoginResponse | null>(null);
  const [error, setError] = useState<DaemonError | null>(null);

  useEffect(() => {
    if (!loginFlow) return;
    const match = providers.find((p) => p.id === loginFlow.provider);
    if (match?.authenticated) {
      setLoginFlow(null);
    }
  }, [loginFlow, providers]);

  async function checkSignIn(): Promise<Outcome> {
    setError(null);
    try {
      const response = await onRefresh();
      setLoginFlow((current) => {
        if (!current) return current;
        if (response.providers.some((p) => p.id === current.provider && p.authenticated)) {
          return null;
        }
        if (current.state === "pending") {
          const failed = response.logins?.find((item) => item.provider === current.provider && item.state === "failed");
          if (failed) return failed;
        }
        return current;
      });
      return { kind: "saved", text: "Sign-in status refreshed." };
    } catch (err) {
      const { reason, nextStep } = presentError(asDaemonError(err));
      return { kind: "failed", text: `Sign-in status could not be refreshed. ${reason} ${nextStep}` };
    }
  }

  async function handleLogin(provider: string) {
    setBusyProvider(provider);
    setError(null);
    try {
      const response = await onLogin(provider);
      setLoginFlow(response);
      if (response.state === "authenticated") {
        await onRefresh();
      }
    } catch (err) {
      setError(asDaemonError(err));
    } finally {
      setBusyProvider(null);
    }
  }

  return (
    <div className="provider-sign-in">
      <div className="provider-sign-in-header">
        <span>Provider sign-in (stored by OMP)</span>
        <Button variant="quiet" pending={refresh.pending} onClick={() => void refresh.run("Checking…", checkSignIn)}>
          Refresh
        </Button>
      </div>
      <ActionStatus action={refresh} />
      {error && <ErrorNotice action="sign in" error={error} />}
      <ul className="ps-steps">
        {providers.map((provider) => (
          <li key={provider.id}>
            <span>
              {provider.name}: {provider.authenticated ? "signed in" : "not signed in"}
            </span>
            {!provider.authenticated && provider.available && (
              <Button
                variant="secondary"
                disabled={busyProvider !== null}
                onClick={() => void handleLogin(provider.id)}
              >
                {busyProvider === provider.id ? "Signing in..." : "Sign in"}
              </Button>
            )}
          </li>
        ))}
      </ul>
      {loginFlow && loginFlow.state === "pending" && (
        <div className="provider-login-pending" role="status">
          {loginFlow.verification_url && (
            <p>
              Open <a href={loginFlow.verification_url} target="_blank" rel="noreferrer">{loginFlow.verification_url}</a>
            </p>
          )}
          {loginFlow.user_code && (
            <p>
              Code: <code>{loginFlow.user_code}</code>
            </p>
          )}
          {loginFlow.detail && <p>{loginFlow.detail}</p>}
        </div>
      )}
      {loginFlow && loginFlow.state === "failed" && (
        <div className="provider-login-failed" role="alert">
          {loginFlow.detail || "Sign-in failed."}
        </div>
      )}
    </div>
  );
}
