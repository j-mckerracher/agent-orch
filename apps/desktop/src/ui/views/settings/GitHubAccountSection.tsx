/**
 * Settings > Cloud: the GitHub account that cloud agents act as (DPES-1292 S7). The card shows whether GitHub sign-in is
 * available, the connected login, and the code to enter on GitHub while the owner approves. It never shows a token: the
 * daemon sends none. Connect and Disconnect use the one action pattern (ui/action.tsx), so pending and failure read alike.
 */
import { useCallback, useEffect, useRef, useState, type MouseEvent } from "react";
import { asDaemonError, presentError } from "../../../daemon/errors";
import type { CloudGithubAuthorizationWire } from "../../../daemon/types";
import { openExternalUrl } from "../../../native/openExternalUrl";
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
  CODE_COPIED_TEXT,
  CONNECT_LABEL,
  connectedText,
  CONNECTED_OUTCOME_TEXT,
  COPY_AND_OPEN_FAILED_TEXT,
  COPY_FAILED_TEXT,
  DISCONNECT_LABEL,
  DISCONNECTED_TEXT,
  endedText,
  ENTER_CODE_TEXT,
  GITHUB_SECTION_INTRO,
  GITHUB_SECTION_TITLE,
  LINK_COPY_HINT_TEXT,
  OPEN_FAILED_TEXT,
  NOT_CONNECTED_TEXT,
  refusalText,
  REVOKE_NOT_CONFIRMED_TEXT,
  STOP_WAITING_LABEL,
  unavailableText,
  WAITING_TEXT,
} from "../../githubAccountCopy";
import { Button } from "../../theme";
import { Notice } from "../../widgets";
import { Section } from "./SupervisionSection";
export function GitHubAccountSection({
  client,
  reconnectKey,
  openUrl = openExternalUrl,
}: {
  client: GithubAccountClient;
  reconnectKey?: number;
  openUrl?: (url: string) => Promise<void>;
}) {
  const [availability, setAvailability] = useState<Availability | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [prompt, setPrompt] = useState<CloudGithubAuthorizationWire | null>(null);
  const [linkNotice, setLinkNotice] = useState<{ kind: "copied" | "failed"; text: string } | null>(null);
  const [statusNonce, setStatusNonce] = useState(0);
  const connect = useAction();
  const disconnect = useAction();
  /** Set when the owner stops waiting or the card leaves the screen. The poll loop checks it between polls. */
  const stopped = useRef(false);
  /** Ends the loop's current wait at once, so stopping does not wait out the interval. */
  const wakeWait = useRef<(() => void) | null>(null);
  /** True if a previous disconnect failed with an indeterminate outcome, so a retry returning null keeps the warning. */
  const disconnectUncertain = useRef(false);
  const cardRef = useRef<HTMLDivElement>(null);
  const promptRef = useRef<HTMLDivElement>(null);
  const hadPrompt = useRef(false);
  const actionTriggered = useRef(false);

  const describeError = useCallback((error: unknown): string => {
    const code = refusalCode(error);
    if (code !== null) return refusalText(code);
    const { reason, nextStep } = presentError(asDaemonError(error));
    return `${reason} ${nextStep}`;
  }, []);

  useEffect(() => {
    let current = true;
    setLoadError(null);
    void client.status().then(
      (status) => {
        if (!current) return;
        setLoadError(null);
        setAvailability(availabilityOf(status));
      },
      (error: unknown) => {
        if (!current) return;
        const code = refusalCode(error);
        if (code === SOURCE_OFF_CODE) {
          setLoadError(null);
          setAvailability({ kind: "unavailable", reason: "source_off" });
        } else {
          setLoadError(describeError(error));
        }
      },
    );
    return () => {
      current = false;
    };
  }, [client, statusNonce, reconnectKey, describeError]);

  useEffect(() => {
    const promptOpened = prompt !== null && !hadPrompt.current;
    const promptClosed = prompt === null && hadPrompt.current;
    hadPrompt.current = prompt !== null;
    const focus = document.activeElement;
    const focusLost = !focus || focus === document.body || !focus.isConnected;
    if (promptOpened) {
      if (focusLost || cardRef.current?.contains(focus)) promptRef.current?.focus();
      return;
    }
    if ((promptClosed || actionTriggered.current) && focusLost) {
      actionTriggered.current = false;
      cardRef.current?.querySelector<HTMLButtonElement>("button[data-account-action]")?.focus();
    }
  }, [prompt, availability]);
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

  function openVerificationLink(event: MouseEvent<HTMLAnchorElement>, authorization: CloudGithubAuthorizationWire) {
    event.preventDefault();
    const anchor = event.currentTarget;
    // Start clipboard write synchronously in the click handler so WebKit keeps user activation.
    const copyPromise = navigator.clipboard?.writeText
      ? navigator.clipboard.writeText(authorization.user_code).then(
          () => true,
          () => false,
        )
      : Promise.resolve(false);
    const openPromise = openUrl(authorization.verification_uri).then(
      () => true,
      () => false,
    );
    void Promise.all([copyPromise, openPromise]).then(([copied, opened]) => {
      if (!anchor.isConnected) return;
      if (copied && opened) {
        setLinkNotice({ kind: "copied", text: CODE_COPIED_TEXT });
      } else if (opened) {
        setLinkNotice({ kind: "failed", text: COPY_FAILED_TEXT });
      } else if (copied) {
        setLinkNotice({ kind: "failed", text: OPEN_FAILED_TEXT });
      } else {
        setLinkNotice({ kind: "failed", text: COPY_AND_OPEN_FAILED_TEXT });
      }
    });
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
    actionTriggered.current = true;
    void connect.run(WAITING_TEXT, async () => {
      stopped.current = false;
      let authorization: CloudGithubAuthorizationWire;
      try {
        authorization = await client.connect();
      } catch (error) {
        return failureOutcome(error);
      }
      setLinkNotice(null);
      setPrompt(authorization);
      try {
        return resultOutcome(await awaitApproval(client, authorization, flowControl));
      } catch (error) {
        const code = refusalCode(error);
        if (code === null) {
          // An indeterminate poll failure may have saved the grant at the controller; reconcile with status().
          try {
            const reconciled = availabilityOf(await client.status());
            setAvailability(reconciled);
            if (reconciled.kind === "connected") {
              return { kind: "saved", text: CONNECTED_OUTCOME_TEXT };
            }
          } catch {
            setAvailability(null);
            setLoadError(describeError(error));
            return failureOutcome(error);
          }
        }
        return failureOutcome(error);
      } finally {
        setLinkNotice(null);
        setPrompt(null);
      }
    });
  }

  function disconnectAccount() {
    actionTriggered.current = true;
    void disconnect.run("Disconnecting…", async () => {
      try {
        const revocation = await client.disconnect();
        setAvailability({ kind: "disconnected" });
        const uncertain = disconnectUncertain.current;
        disconnectUncertain.current = false;
        if (revocation.revoked_at_github === true) {
          return { kind: "saved", text: DISCONNECTED_TEXT };
        }
        if (revocation.revoked_at_github === false || uncertain) {
          return { kind: "committed", text: REVOKE_NOT_CONFIRMED_TEXT };
        }
        return { kind: "saved", text: DISCONNECTED_TEXT };
      } catch (error) {
        if (refusalCode(error) === null) disconnectUncertain.current = true;
        return failureOutcome(error);
      }
    });
  }

  return (
    <Section title={GITHUB_SECTION_TITLE} intro={GITHUB_SECTION_INTRO}>
      <div ref={cardRef}>
        {loadError && (
          <Notice tone="bad" role="alert">
            {loadError}{" "}
            <Button variant="quiet" onClick={() => setStatusNonce((value) => value + 1)}>
              Retry
            </Button>
          </Notice>
        )}
        {availability === null && !loadError && <p className="muted">{CHECKING_TEXT}</p>}
        {availability?.kind === "unavailable" && (
          <p className="muted" role="status">
            {unavailableText(availability.reason)}
          </p>
        )}
        {availability?.kind === "connected" && <p role="status">{connectedText(availability.login)}</p>}
        {availability?.kind === "disconnected" && !prompt && <p>{NOT_CONNECTED_TEXT}</p>}
        {prompt && (
          <div ref={promptRef} tabIndex={-1} role="group" aria-label="GitHub sign-in code">
            <p>{ENTER_CODE_TEXT}</p>
            <p>
              Code: <code>{prompt.user_code}</code>
            </p>
            <p>
              Address:{" "}
              <a
                href={prompt.verification_uri}
                target="_blank"
                rel="noreferrer"
                onClick={(event) => openVerificationLink(event, prompt)}
              >
                {prompt.verification_uri}
              </a>
            </p>
            <p className="muted">{LINK_COPY_HINT_TEXT}</p>
            <div role="status">{linkNotice?.kind === "copied" && <p>{linkNotice.text}</p>}</div>
            {linkNotice?.kind === "failed" && <p role="alert">{linkNotice.text}</p>}
            <Button variant="quiet" onClick={stopWaiting}>
              {STOP_WAITING_LABEL}
            </Button>
          </div>
        )}
        {availability?.kind === "disconnected" && !prompt && (
          <Button data-account-action="connect" variant="primary" pending={connect.pending} onClick={connectAccount}>
            {CONNECT_LABEL}
          </Button>
        )}
        {availability?.kind === "connected" && (
          <Button data-account-action="disconnect" variant="secondary" pending={disconnect.pending} onClick={disconnectAccount}>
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
      </div>
    </Section>
  );
}
