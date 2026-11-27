# DPES-1095 operator attach and Pi steer: security design

Status: Pi-only. Inert in production: no daemon path launches a Pi task, so no production session can be steered yet. Tests drive the full path against a fake Pi RPC child. No Windows claim: the named-pipe prerequisite (R11) is unverified.

Decision record: firstmate option A (2026-11-21). Scope extends to the executor, the agent contract and the Pi adapter, and the IPC connection id and disconnect hook. No Pi launcher. `permission.rs` untouched: Pi permission profiles are a captain decision.

## Trust boundary

- Attach, detach and steer are user-only. The approver flag is proven once at handshake (`session.rs`, `ApproverSecret::matches`) and fixed for that connection. Agent sessions connect without the secret.
- The method gate is `require_approver` over `USER_ONLY_METHODS` (`approver.rs`), which lists all three methods.
- MCP stays read-only: `McpView` has no write method (`mcp_server.rs`).
- A claim is bound to the IPC connection that made it (`CallContext.connection`), not to a user or a task.

## Wire methods

| Method | Params | Result | Refusals |
|---|---|---|---|
| `sessions.attach` | `task_id`, `session_id` | `writer`: `true` when this connection holds the claim, `false` when another connection holds it (read-only observer) | `Forbidden` (not approver, or no IPC connection); `NotFound` (session not in task); `SteerRefused` (-32026: not running, not Pi) |
| `sessions.detach` | `task_id`, `session_id` | `writer: false` | `Forbidden` (not approver); `NotFound`. Releasing a claim this connection does not hold is a no-op |
| `sessions.steer` | `task_id`, `session_id`, `message` | `disposition`: `handled` or `queued` | `Forbidden` (not approver, or no IPC connection); `InvalidParams` (-32602: empty, or over 8192 bytes); `NotFound`; `SteerNotWriter` (-32028: no claim); `SteerRefused` (-32026: not running, not Pi, a steer already pending, Pi refused); `SteerUnconfirmed` (-32027: delivery unknown) |

`SteerRefused` carries the refusal text, which names the cause. For other harnesses it names the harness: "Steering is supported only for Pi sessions. This session runs {agent}."

## Single writer and claims

- One route per live session, in `SteerRoutes` (`steer.rs`), keyed by session id: agent, whether the harness accepts steering, request sender, and the writer claim (a connection id, or none).
- Attach takes the claim if it is free or already held by the same connection. Another connection gets `writer: false` and observes. There is no takeover.
- Observers are every connection without the claim. They keep the read-only `sessions.*` methods and cannot steer.
- A claim ends when: its connection detaches; its connection closes (`RpcHandler::connection_closed`, called by the IPC server when the connection loop exits); its session ends (the monitor removes the route); or the daemon exits (memory only).

## Steer path

1. The daemon checks, in order: approver (IPC layer), message not empty, message length, session belongs to the task, caller has an IPC connection, session running, harness is Pi, claim held by the caller.
2. The request enters a capacity-1 channel to the monitor, which is the only owner of the agent handle. The send never blocks: while one steer waits, another is refused with "a steer is already pending".
3. The monitor calls `AgentHandle::steer`. The trait default refuses as unsupported. `PiRpcHandle` overrides it.
4. Pi: the adapter sends `{"type":"steer","message":...}` through `send_command`, the single stdin writer, then reads the correlated response within 10 s. It refuses an empty message, and a session already cancelled or exited.
   Pi's own reply decides whether the message is handled or queued. The adapter does not track whether a turn is open.
5. `success: true` reports `data.disposition` as Pi returns it. `queued` means Pi delivers the message after its current tool calls. It is not a read receipt.
6. `success: false` refuses with Pi's error text, sanitized and cut to 200 characters.
7. No response within 10 s, a stdin write error, or any other non-refusal agent error is `unconfirmed`. The message may or may not have reached Pi. The caller waits at most 15 s for the monitor. The desktop does not resend on its own.

Never sent: `prompt`, `follow_up`, a new turn, or raw stdin writes. The daemon never retries a refused or unconfirmed steer.

## Idempotency

No idempotency key. The repo convention for durable mutations does not fit: a steer is a live, at-most-once message to one process, and replaying it after a restart has no meaning. The operator decides whether to send again.

## Audit

Attach, detach and steer outcomes are logged once the session is resolved, with metadata only: task id, session id, connection id, byte length (steer only) and outcome. Message text is never logged.

## Failure modes

| Event | Result |
|---|---|
| Pi exits during a steer | The steer ends `SteerUnconfirmed`; the session ends and the monitor removes the route. A request still waiting is dropped unanswered and also ends `SteerUnconfirmed`; one sent after the route is gone gets `SteerRefused` "the session is not running" |
| Stdin closed | The Pi write fails; the steer ends `SteerUnconfirmed` |
| Client disconnects while holding a claim | Claim released by the disconnect hook |
| Daemon restarts | All claims and entries gone; no session is live |

## Open decisions

1. Pi launcher and per-level Pi permission profiles: captain decision. Until then steer is inert.
2. Board text: `board.json` is read-only for this worker. Firstmate updates DPES-1095 and DPES-885 to Pi-only steering.
