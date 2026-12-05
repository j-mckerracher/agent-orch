/**
 * The Chat of one task (DPES-1088, DPES-1044): the workspace chat (thread and composer) bound to one task's session.
 * Order of the thread: the session's activity (thinking and tool calls, in the daemon's order), then its retained output,
 * then what was said in this window. The daemon gives activity and output separate sequences and no times, so they cannot
 * be interleaved with each other or with messages; the older entries sit first and the live status line sits last.
 * Sending goes to the task (`tasks.message`, or `decisions.answer` for an open question): the daemon refuses a message
 * while the task is being verified, queues one while it runs, and cannot address one session of several.
 */
import { useCallback, useState, type ReactNode } from "react";
import type { OutputLine, TaskState } from "../daemon/types";
import { notOk, observation } from "../sources/surfaces/result";
import type { CliGrantsSnapshot } from "../sources/surfaces/types";
import { usePendingAttachments } from "./chat/pendingAttachments";
import { ChatLog } from "./chat/ChatLog";
import { ChatImages } from "./chat/ChatImages";
import { Timestamp } from "./chat/Timestamp";
import { basename } from "./format";
import { useGate, useServices, useSurface } from "./services";
import { Bubble, CopyButton, EmptyState, Markdown } from "./theme";
import { type Turn, type TurnImage, TaskReply, useTaskReply } from "./TaskReply";
import { ActivityLog } from "./activity/ActivityLog";
import { ActivityStatus } from "./activity/ActivityStatus";
import { type OutputTailState, useOutputTail } from "./views/agents/useOutputTail";
import { useSessionActivity } from "./views/agents/useSessionActivity";
import { CliPermissionCard } from "./views/workspace/CliPermissionCard";
import { detectBlockedClisInEntries, GUARDED_CLIS_DEFAULT } from "./views/settings/cliPermissionsModel";
import { projectCode } from "./views/settings/projectCode";
import { ErrorNotice } from "./widgets";

interface Props {
  taskId: string;
  /** The open question the reply answers; the task's first open one when absent or no longer open. */
  questionId?: string;
  projectId?: string;
  state: TaskState;
  /** The session shown; null when the task has none yet. */
  sessionId: string | null;
  running: boolean;
  /** The agent's name, shown on its bubbles. */
  agent: string;
  /** The agent's id, which decides whether this task's messages may carry pictures. */
  agentId: string;
  onRetry?: () => void;
}

export function TaskConversation({ taskId, questionId, projectId, state, sessionId, running, agent, agentId, onRetry }: Props) {
  const reply = useTaskReply(taskId, state, questionId);
  const pictures = usePendingAttachments();
  const [turns, setTurns] = useState<Turn[]>([]);
  // An answered question stays in the thread as a turn, so the open copy of it is hidden once it is one.
  const open = reply.question && !turns.some((turn) => turn.key === reply.question?.id) ? reply.question : undefined;
  const announcement = reply.questions.announcement;
  // The session's output and thinking carry no times, so they come first and what was said in this window follows.
  const said = (
    <>
      {turns.map((turn) => (
        <TurnBubble key={turn.key} turn={turn} agent={agent} />
      ))}
      {open && (
        <Bubble from="coordinator" author={agent} time={<Timestamp at={open.askedAt} />} actions={<CopyButton text={open.question} />}>
          <Markdown text={open.question} />
        </Bubble>
      )}
      {/* A refused answer is shown as an alert beside the reply box, not here. */}
      {announcement !== "" && !reply.answerFailed && (
        <div className="ws-state">
          <p role="status">{announcement}</p>
        </div>
      )}
    </>
  );
  const scrollKey = `${turns.length}:${open?.id ?? ""}:${announcement}`;
  const label = `Conversation with ${agent}`;
  return (
    <section aria-label="Agent conversation" className="ps-section task-chat">
      {sessionId === null ? (
        <ChatLog label={label} scrollKey={scrollKey}>
          <EmptyState title="No messages yet" description="No session is recorded for this task, so the agent has not said anything." />
          {said}
        </ChatLog>
      ) : (
        <SessionThread key={sessionId} taskId={taskId} projectId={projectId} sessionId={sessionId} running={running} agent={agent} label={label} scrollKey={scrollKey} onRetry={onRetry}>
          {said}
        </SessionThread>
      )}
      {/* Not keyed by question: an unsettled message keeps its lock and Retry while a question opens or closes. */}
      <TaskReply taskId={taskId} agent={agentId} reply={reply} pictures={pictures} onTurns={(added) => setTurns((current) => [...current, ...added])} />
    </section>
  );
}

function TurnBubble({ turn, agent }: { turn: Turn; agent: string }) {
  return (
    <Bubble
      from={turn.from === "you" ? "human" : "coordinator"}
      author={turn.from === "you" ? "You" : agent}
      time={<Timestamp at={turn.at} />}
      actions={<CopyButton text={turn.text} />}
    >
      <Markdown text={turn.text} />
      {turn.images && turn.images.length > 0 && <TurnPictures images={turn.images} />}
    </Bubble>
  );
}

/** The pictures a message in this window carried. Their bytes are already here, so they are served from the turn. */
function TurnPictures({ images }: { images: readonly TurnImage[] }) {
  const fetchAttachment = useCallback(
    (id: string) => {
      const image = images.find((item) => item.id === id);
      return image ? Promise.resolve(image.base64) : Promise.reject(new Error(`No picture ${id} in this message.`));
    },
    [images],
  );
  return <ChatImages attachments={images} fetchAttachment={fetchAttachment} />;
}

/** The session's activity (thinking and tool calls) and retained output as thread entries, then `children` (what was said in this window). */
function SessionThread({
  taskId,
  projectId,
  sessionId,
  running,
  agent,
  label,
  scrollKey,
  onRetry,
  children,
}: Omit<Props, "state" | "agentId"> & { sessionId: string; label: string; scrollKey: string; children: ReactNode }) {
  const { surfaces } = useServices();
  const gate = useGate();
  const tail = useOutputTail(taskId, sessionId, running);
  const activity = useSessionActivity(sessionId, running);
  const live = surfaces.cliPermissions.provenance.kind === "daemon";
  const cliPermissionsSupported = !live || gate.connection.capabilities.includes("cli_permissions");
  const [cliGrantsNonce, setCliGrantsNonce] = useState(0);
  const [dismissed, setDismissed] = useState<ReadonlySet<string>>(() => new Set());
  const cliGrantsLoaded = useSurface(
    () =>
      cliPermissionsSupported
        ? surfaces.cliPermissions.list(false)
        : Promise.resolve(
            notOk<CliGrantsSnapshot>(
              surfaces.cliPermissions.provenance,
              "unsupported",
              "This daemon has no CLI permissions.",
              observation(Date.now()),
            ),
          ),
    `task-cli-grants:${sessionId}#${cliGrantsNonce}`,
    surfaces.cliPermissions.provenance,
  );
  const cliGrants = cliGrantsLoaded.status === "ok" ? cliGrantsLoaded.data.grants : [];
  const cliPolicy = cliGrantsLoaded.status === "ok" ? cliGrantsLoaded.data.policy : null;
  const scopedProjectCode = projectId ? projectCode(projectId) : null;
  const blockedClis =
    cliPermissionsSupported && activity.items.length > 0
      ? detectBlockedClisInEntries(activity.items, cliGrants, {
          projectId: scopedProjectCode,
          guardedClis: cliPolicy?.guardedClis ?? GUARDED_CLIS_DEFAULT,
        }).filter((cli) => !dismissed.has(cli))
      : [];
  const last = activity.items[activity.items.length - 1];
  // Grows with every line, with every chunk of the newest thinking, and when the newest tool call ends.
  const grown = `${activity.items.length}:${last?.kind === "thinking" ? last.text.length : last?.kind === "tool" ? last.state : ""}`;
  return (
    <>
      <ChatLog label={label} scrollKey={`${tail.lines.length}:${grown}:${scrollKey}`}>
        {activity.error && <ErrorNotice error={activity.error} action="Refreshing activity" />}
        {activity.items.length > 0 && <ActivityLog items={activity.items} streaming={running} active={running} />}
        {activity.truncated && <p className="ws-small">Thinking log hit its size limit.</p>}
        {blockedClis.map((cli) => (
          <CliPermissionCard
            key={`task-cli:${sessionId}:${cli}`}
            cli={cli}
            projectId={scopedProjectCode}
            projectLabel={projectId ? basename(projectId) : null}
            connected={!live || gate.connected}
            approver={!live || gate.connection.approver}
            durations={cliPolicy?.durations}
            onGrant={async (input) => {
              await surfaces.cliPermissions.grant(input);
              setCliGrantsNonce((value) => value + 1);
            }}
            onRetry={onRetry}
            onDismiss={() =>
              setDismissed((current) => {
                const next = new Set(current);
                next.add(cli);
                return next;
              })
            }
          />
        ))}
        <Output tail={tail} running={running} agent={agent} />
        {children}
      </ChatLog>
      {running && <ActivityStatus live={activity.live} />}
    </>
  );
}

export type OutputSegment =
  | { kind: "stdout"; firstSeq: number; text: string; truncated: boolean }
  | { kind: "stderr"; line: OutputLine };

/** Merges adjacent stdout lines into Markdown blocks while keeping stderr lines individual and literal. */
export function groupOutputSegments(lines: readonly OutputLine[]): OutputSegment[] {
  const segments: OutputSegment[] = [];
  for (const line of lines) {
    if (line.stream === "stderr") {
      segments.push({ kind: "stderr", line });
      continue;
    }
    const prev = segments[segments.length - 1];
    if (prev?.kind === "stdout") {
      prev.text = `${prev.text}\n${line.text}`;
      prev.truncated = prev.truncated || line.line_truncated;
    } else {
      segments.push({ kind: "stdout", firstSeq: line.sequence, text: line.text, truncated: line.line_truncated });
    }
  }
  return segments;
}

function Output({ tail, running, agent }: { tail: OutputTailState; running: boolean; agent: string }) {
  const { connected } = useGate();
  return (
    <>
      {!connected && (
        <p role="status" className="ws-small">
          Not connected to the daemon, so output is not refreshing.
        </p>
      )}
      {tail.error && <ErrorNotice error={tail.error} action="Refreshing recent output" />}
      {!tail.loaded ? (
        <p role="status" className="ws-small">
          Loading the conversation…
        </p>
      ) : !tail.available ? (
        <EmptyState
          title="No messages yet"
          description={
            tail.ended
              ? "The session ended and no output is retained."
              : "No output is available for this session: it has not started, or the daemon restarted."
          }
        />
      ) : tail.lines.length === 0 ? (
        <EmptyState title="No messages yet" description={tail.ended ? "The session ended without producing output." : "The agent has not produced output yet."} />
      ) : (
        <Bubble
          from="coordinator"
          author={agent}
          // Output lines carry no times, so the bubble says when the app last read them.
          time={tail.readAt && <>as of <Timestamp at={tail.readAt} /></>}
          actions={<CopyButton text={tail.lines.map((line) => line.text).join("\n")} label="Copy output" />}
        >
          {tail.olderDropped && <p className="ws-small">Older lines were dropped and are not shown.</p>}
          {groupOutputSegments(tail.lines).map((segment) =>
            segment.kind === "stdout" ? (
              <div key={segment.firstSeq}>
                <Markdown text={segment.text} />
                {segment.truncated && (
                  <p className="ws-small">
                    <span className="ws-output-stream">[line truncated]</span>
                  </p>
                )}
              </div>
            ) : (
              <div key={segment.line.sequence} className="ws-output">
                <OutputRow line={segment.line} />
              </div>
            ),
          )}
          <p className="ws-small">
            Output is plain text, best-effort redacted for common credential patterns. It may still contain secrets.
            {running ? " It refreshes about every 2 seconds." : ""}
            {tail.ended ? " The session ended; this is its final retained output." : ""}
          </p>
        </Bubble>
      )}
    </>
  );
}

function OutputRow({ line }: { line: OutputLine }) {
  return (
    <div data-stream={line.stream}>
      {line.stream === "stderr" && <span className="ws-output-stream">stderr </span>}
      {line.text}
      {line.line_truncated && <span className="ws-output-stream"> [line truncated]</span>}
    </div>
  );
}
