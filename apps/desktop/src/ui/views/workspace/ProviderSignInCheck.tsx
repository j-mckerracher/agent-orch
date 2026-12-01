/**
 * OMP provider sign-in check and interactive login flow (DPES-1234).
 *
 * Replaces CopilotSignInCheck with a provider-agnostic panel backed by
 * `agents.check_sign_in` and `agents.login`. OMP stores credentials in its own
 * `agent.db`; MCAO stores no credentials.
 */
import { useEffect, useState } from "react";
import { asDaemonError, type DaemonError } from "../../../daemon/errors";
import type { CheckSignInResponse, LoginProviderStatus, LoginResponse } from "../../../daemon/types";
import { Button } from "../../theme";
import { ErrorNotice } from "../../widgets";

export interface ProviderSignInCheckProps {
  providers: readonly LoginProviderStatus[];
  onRefresh: () => Promise<CheckSignInResponse>;
  onLogin: (provider: string) => Promise<LoginResponse>;
}

export function ProviderSignInCheck({ providers, onRefresh, onLogin }: ProviderSignInCheckProps) {
  const [busyProvider, setBusyProvider] = useState<string | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  const [loginFlow, setLoginFlow] = useState<LoginResponse | null>(null);
  const [error, setError] = useState<DaemonError | null>(null);

  useEffect(() => {
    if (!loginFlow) return;
    const match = providers.find((p) => p.id === loginFlow.provider);
    if (match?.authenticated) {
      setLoginFlow(null);
    }
  }, [loginFlow, providers]);

  async function handleRefresh() {
    setRefreshing(true);
    setError(null);
    try {
      const response = await onRefresh();
      if (loginFlow && response.providers.some((p) => p.id === loginFlow.provider && p.authenticated)) {
        setLoginFlow(null);
      } else if (loginFlow?.state === "pending") {
        const failed = response.logins?.find((item) => item.provider === loginFlow.provider && item.state === "failed");
        if (failed) setLoginFlow(failed);
      }
    } catch (err) {
      setError(asDaemonError(err));
    } finally {
      setRefreshing(false);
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
        <Button variant="quiet" disabled={refreshing} onClick={() => void handleRefresh()}>
          {refreshing ? "Checking..." : "Refresh"}
        </Button>
      </div>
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
