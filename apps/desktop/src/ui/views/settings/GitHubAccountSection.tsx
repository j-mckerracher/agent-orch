/**
 * Settings > Cloud: the GitHub account that cloud agents act as (DPES-1292 S7). The card shows whether GitHub sign-in is
 * available, the connected login, and the code to enter on GitHub while the owner approves. It never shows a token: the
 * daemon sends none. Connect and Disconnect use the one action pattern (ui/action.tsx), so pending and failure read alike.
 */
import { useEffect, useRef, useState } from "react";
import { asDaemonError, presentError, type DaemonError } from "../../../daemon/errors";
import type { CloudGithubAuthorizationWire } from "../../../daemon/types";
import { ActionStatus, useAction, type Outcome } from "../../action";
import {
  awaitApproval,
  availabilityOf,
  refusalCode,
  SOURCE_OFF_CODE,
  type Availability,
  type FlowControl,
  type FlowResult,
  type GithubAccountClient,
} from "../../githubAccount";
import {
  CHECKING_TEXT,
  CONNECT_LABEL,
  connectedText,
  CONNECTED_OUTCOME_TEXT,
  DISCONNECT_LABEL,
  DISCONNECTED_TEXT,
  endedText,
  ENTER_CODE_TEXT,
  GITHUB_SECTION_INTRO,
  GITHUB_SECTION_TITLE,
  NOT_CONNECTED_TEXT,
  refusalText,
  REVOKE_NOT_CONFIRMED_TEXT,
  STOP_WAITING_LABEL,
  unavailableText,
  WAITING_TEXT,
} from "../../githubAccountCopy";
import { Button } from "../../theme";
import { ErrorNotice } from "../../widgets";
import { Section } from "./SupervisionSection";

export function GitHubAccountSection({ client }: { client: GithubAccountClient }) {
  const [availability, setAvailability] = useState<Availability | null>(null);
  const [loadError, setLoadError] = useState<DaemonError | null>(null);
  const [prompt, setPrompt] = useState<CloudGithubAuthorizationWire | null>(null);
  const connect = useAction();
  const disconnect = useAction();
  /** Set when the owner stops waiting or the card leaves the screen. The poll loop checks it between polls. */
  const stopped = useRef(false);
  /** Ends the loop's current wait at once, so stopping does not wait out the interval. */
  const wakeWait = useRef<(() => void) | null>(null);

  useEffect(() => {
    let current = true;
    void client.status().then(
      (status) => {
        if (current) setAvailability(availabilityOf(status));
      },
      (error: unknown) => {
        if (current) setLoadError(asDaemonError(error));
      },
    );
    return () => {
      current = false;
    };
  }, [client]);

  useEffect(() => {
    stopped.current = false;
    return () => {
      stopped.current = true;
      wakeWait.current?.();
    };
  }, []);

  function waitFor(ms: number): Promise<void> {
    return new Promise((resolve) => {
      const timer = setTimeout(finish, ms);
      function finish() {
        clearTimeout(timer);
        wakeWait.current = null;
        resolve();
      }
      wakeWait.current = finish;
    });
  }

  const flowControl: FlowControl = {
    wait: waitFor,
    stopped: () => stopped.current,
    now: () => Date.now(),
  };

  function stopWaiting() {
    stopped.current = true;
    wakeWait.current?.();
  }

  function failureOutcome(error: unknown): Outcome {
    const code = refusalCode(error);
    if (code === null) {
      const { reason, nextStep } = presentError(asDaemonError(error));
      return { kind: "failed", text: `${reason} ${nextStep}` };
    }
    if (code === SOURCE_OFF_CODE) setAvailability({ kind: "unavailable", reason: "source_off" });
    return { kind: "failed", text: refusalText(code) };
  }

  function resultOutcome(result: FlowResult): Outcome {
    if (result.kind === "connected") {
      setAvailability({ kind: "connected", login: result.login });
      return { kind: "saved", text: CONNECTED_OUTCOME_TEXT };
    }
    return { kind: "failed", text: endedText(result.kind) };
  }

  function connectAccount() {
    void connect.run(WAITING_TEXT, async () => {
      stopped.current = false;
      let authorization: CloudGithubAuthorizationWire;
      try {
        authorization = await client.connect();
      } catch (error) {
        return failureOutcome(error);
      }
      setPrompt(authorization);
      try {
        return resultOutcome(await awaitApproval(client, authorization, flowControl));
      } catch (error) {
        return failureOutcome(error);
      } finally {
        setPrompt(null);
      }
    });
  }

  function disconnectAccount() {
    void disconnect.run("Disconnecting…", async () => {
      try {
        const revocation = await client.disconnect();
        setAvailability({ kind: "disconnected" });
        return revocation.revoked_at_github === false
          ? { kind: "committed", text: REVOKE_NOT_CONFIRMED_TEXT }
          : { kind: "saved", text: DISCONNECTED_TEXT };
      } catch (error) {
        return failureOutcome(error);
      }
    });
  }

  return (
    <Section title={GITHUB_SECTION_TITLE} intro={GITHUB_SECTION_INTRO}>
      {loadError && <ErrorNotice action="read the GitHub account" error={loadError} />}
      {availability === null && !loadError && <p className="muted">{CHECKING_TEXT}</p>}
      {availability?.kind === "unavailable" && (
        <p className="muted" role="status">
          {unavailableText(availability.reason)}
        </p>
      )}
      {availability?.kind === "connected" && <p role="status">{connectedText(availability.login)}</p>}
      {availability?.kind === "disconnected" && !prompt && <p>{NOT_CONNECTED_TEXT}</p>}
      {prompt && (
        <div role="group" aria-label="GitHub sign-in code">
          <p>{ENTER_CODE_TEXT}</p>
          <p>
            Code: <code>{prompt.user_code}</code>
          </p>
          <p>
            Address:{" "}
            <a href={prompt.verification_uri} target="_blank" rel="noreferrer">
              {prompt.verification_uri}
            </a>
          </p>
          <Button variant="quiet" onClick={stopWaiting}>
            {STOP_WAITING_LABEL}
          </Button>
        </div>
      )}
      {availability?.kind === "disconnected" && !prompt && (
        <Button variant="primary" pending={connect.pending} onClick={connectAccount}>
          {CONNECT_LABEL}
        </Button>
      )}
      {availability?.kind === "connected" && (
        <Button variant="secondary" pending={disconnect.pending} onClick={disconnectAccount}>
          {DISCONNECT_LABEL}
        </Button>
      )}
      {/* Outside the branches above, so a disconnect's warning stays on screen after the card turns disconnected. */}
      {availability !== null && availability.kind !== "unavailable" && (
        <>
          <ActionStatus action={connect} />
          <ActionStatus action={disconnect} />
        </>
      )}
    </Section>
  );
}
