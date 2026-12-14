# Security Architecture and Threat Model

Updated: 2026-12-02 (DPES-1250 chat file attachments: section 6, web content mark extended to turns with attached files). Earlier: 2026-11-25 (DPES-1220 orchestrator sessions: section 6, automatic updates in a session). Earlier: 2026-11-23 (DPES-1105 task.propose fields: section 6 not-autonomous list). Earlier: 2026-11-19 (DPES-1108 phase 5: section 6, orchestrator authority; integration of phases
5 to 8: preferences, coordinators and wake caps in section 6).

Status: M0-04 candidate. This document defines the v1 threat model for the
orchestrator and states which threats are addressed by the domain contracts in
`crates/orchestrator-core` and which are deferred. It follows plan section 13
and is deliberately narrower than the full plan: v1 is trusted local execution
requiring user authorization, not secure containment.

The M6-01 review of dependencies, environment allowlists, untrusted inputs,
and delivery boundaries is in
[`security/m6-01-threat-model-and-dependency-review.md`](security/m6-01-threat-model-and-dependency-review.md).

## 1. Threat model statement

The application launches coding agents that execute arbitrary code under the
same operating-system account as the user. The security goal for v1 is not to
contain a hostile agent; it is to guarantee that **nothing executes or changes
beyond what the user explicitly authorized, and that authorization is
auditable and cannot be self-granted by an agent**.

Trust levels, from most to least trusted:

1. **The human user** — the only origin of new authority.
2. **The engine** (`orchestrator-core` state machine, policy evaluation,
   delivery) — deterministic code the user runs. It applies authority but
   creates none.
3. **The coordinator** — an LLM session. Proposes contracts and requests
   actions. Its output is untrusted input to the engine's validator.
4. **Worker agents** — LLM sessions executing a contract. Their output,
   proposals, and self-reports are untrusted. They cannot certify their own
   delivery.
5. **Repository content, tool output, logs, external documents** — untrusted
   input to every LLM in the system (prompt-injection surface).

## 2. Trust boundaries and controls

| Boundary | Threat | Control | Enforced in |
|---|---|---|---|
| UI → engine | Unauthorized or forged state writes | Mutating requests go through the daemon's authenticated local IPC; the frontend never writes task state directly | plan §10; `task::transition` is the only state writer |
| Coordinator → engine | Self-granted authority, policy drift | Schema-validated proposals checked against an `Authorization` envelope: a proposal must request exactly the autonomy it was granted and a delivery from the envelope's explicit set; an LLM proposal cannot widen its own autonomy or delivery policy | `contract::validate_proposal`, `authorization::Authorization` |
| Agent → engine state | Agent claims its own completion or success | Task state advances only on engine-observed facts (candidate commit, verification outcome); an agent exit is an attempt fact, never a task fact | `task::Attempt`/`Session` separation; `TaskEvent` origins |
| Agent → activity log | Secrets in tool input or output stored and shown in the chat or a task page | The daemon sanitizes, redacts and then truncates every tool summary and result before it stores one (160 and 400 characters); full file contents and command output are never kept. Thinking is stored as sent and is not redacted | `activity.rs` in the daemon, `orchestrator_diagnostics::redact` |
| Agent → filesystem | Writes outside the task worktree | Worktree is the working directory; worktree is source isolation, not a sandbox. Higher-risk isolation is deferred (see §5) | plan §8 |
| Agent → credentials | Token exfiltration or reuse | Environment allowlist; provider auth via documented mechanisms only; tokens never recorded in task logs | plan §13 |
| Agent → Git | Unapproved merge, force-push, checkout corruption | Delivery only of the verified candidate commit; approval bound to the exact commit; no auto-merge in v1 | `authorization::apply`, delivery policies |
| Agent → external services | Unauthorized publishing | Network/publishing operations are user-authorized actions, each with its own approval | delivery policies |
| Prompt injection → coordinator/worker | Instructions in repository or tool output that attempt to authorize new actions | Instructions found in untrusted input have no authority; the only authority source is the user's recorded approval and the user's envelope. The engine does not pass free text from repository content into policy decisions | this document §3; engine design |

## 3. Authorization invariants

These are invariants of the system, not features. Each is backed by code in
`crates/orchestrator-core` (M0-04) or by a deferred milestone.

1. **Authority originates with the user only.** No agent, coordinator, or
   repository artifact can create an authorization. The engine applies
   authorizations; it does not mint them. The orchestrator acting on its own
   (section 6) is the user's standing choice (`autonomous_actions`), bounded to a
   fixed class of actions, and each task it starts cites a user message.
2. **Proposals are never grants.** A coordinator or worker may propose a
   contract, a plan, a completion, or a delivery. Each proposal must pass
   engine-side validation and, where gated, an approval, before it has effect.
3. **No self-widening.** A proposal's autonomy must be *exactly* the
   autonomy its authorization envelope grants — there is no total order on
   `AutonomyPolicy`, so nothing is "more" than anything else, and an agent
   cannot propose a different autonomy than it was granted. A proposal's
   delivery must be one of the choices in the envelope's explicit delivery
   set; `LocalReview` never implies `PullRequest`. Delivery policy and
   autonomy are orthogonal fields; one never implies the other.
4. **Central, exclusive state writing.** Task and attempt state changes are
   computed only by `task::transition` / the attempt rules. Every accepted
   transition emits exactly one `AuditEvent`; persistence of state change and
   audit event is one transaction (store's responsibility). The UI and
   agents can request; only the engine decides. Only `Succeeded` and
   `Cancelled` are irreversible; quiescent-failure states accept only an
   authorized retry that starts a fresh attempt, preserving the failed one.
5. **Task/session separation.** A completed agent session does not complete a
   task. A task may span multiple attempts and sessions; failed attempts are
   preserved, never erased. Completion requires engine-side verification of
   a candidate commit, not an agent report.
6. **Approval integrity.** An approval is bound to the fully typed
   `authorization::Action`: the operation kind, its destination and
   parameters, the candidate commit, and the task. A change to *any* field —
   a new commit, a different task, a different destination or parameter, a
   different operation kind — is a mismatch (`ApplyError::Mismatch`) and
   requires a new approval. Approvals are single-use and terminal once
   consumed, voided, or expired.
7. **Verification independence.** A worker may propose completion; the
   engine evaluates the contract's `VerificationPolicy`. Verification
   commands are argument arrays from the contract — not the repository's
   own configuration — so a worker editing the repository's test setup cannot
   weaken a required gate. Each command is trusted exactly as admitted and
   runs unsandboxed in the task worktree, with the environment allowlist and
   a 30-minute limit per command. The trust policy fixes what runs, not what
   it can do. The verified candidate is the recorded commit, not the agent's
   claim.
8. **No shell interpolation.** Untrusted task text is never interpolated into
   shell command strings; executables are launched with explicit argument
   arrays and working directories (plan §13).
9. **Auditability.** Every transition, approval, verification run, and
   delivery is journalable; a decision made without its audit record is a
   defect, not a recovery path.

## 4. Failure semantics treated as security properties

- **Process exit is not completion.** A zero exit code from an agent proves
  nothing about the task; the state machine has no transition from agent exit
  to `Succeeded` without a verified candidate.
- **PID is not identity.** Recovery validates process identity, not recorded
  PID (plan §9).
- **Candidate change after approval.** Re-verification and re-approval are
  required; the old approval is voided, not "reused with the new commit".
- **Crash between approval check and delivery.** The approval remains
  `Granted` and un-consumed; delivery consumes it in the same transaction it
  records. No double-delivery from retry.

## 5. Explicitly out of scope for v1 (deferred)

- **Cross-platform filesystem sandboxing.** Worktrees are source isolation,
  not containment. An agent can touch anything its OS account can. Uniform
  macOS/Windows sandbox guarantees are deferred (plan §19); strict
  sandboxing is required before unattended operation on arbitrary
  repositories.
- **Remote or multi-user operation.** v1 is single-user, local. The daemon
  IPC is local and authenticated; a future remote gateway is an explicit
  scope change with its own threat model.
- **Supply-chain hardening of the engine itself.** Signed releases and
  update verification are M6.
- **Adversarial agent as security boundary.** v1 assumes the user authorizes
  which agents run and inspects results before integration.

## 6. Orchestrator authority (DPES-1108 phase 5)

Until phase 5 every action the orchestrator proposed waited for the user's click (or a
standing approval the user made). The firstmate model, which the user chose, lets the
orchestrator act on its own for a fixed class of actions. Design:
[`design/firstmate-behavior-plan.md`](design/firstmate-behavior-plan.md) 5.5; decisions:
[`design/firstmate-behavior-decisions.md`](design/firstmate-behavior-decisions.md), "Phase 5".

**Threat.** The orchestrator reads untrusted text: worker status notes, scout reports,
candidate summaries, task titles, repository content quoted in any of them. It now acts on
some of its own proposals without a click, so a prompt injection in that text can make
something happen instead of only making a card the user can refuse.

**What runs on its own** (`ActionKind::authority`, one exhaustive `match` in
`orchestrator-core/src/orchestrator_action.rs`): `workstream.create`, `workstream.update`
(except archiving, which is terminal), `objective.add`, `objective.revise`, `task.propose`,
`task.cancel` (DPES-1220), `task.retry`, `workstream.link_task`, `decision.ask`, `decision.answer`, `decision.escalate`,
`task.message`, `memory.set` of a
learning, a standing brief or a commitment (phase 6, from a turn with the user's words), `coordinator.route` from the global conversation to an active workstream (DPES-1108), `coordinator.report` from a coordinator (phase 7), and `pr.stop_watch` (DPES-1294), which stops babysitting a pull request at the user's request and never writes to the forge.
A `knowledge.set` of a reference document follows the rule for a learning: it runs on its own only from a turn with the user's words.

**Worker questions.** A worker's question text is untrusted, and with a question stance other
than "Always ask me" an orchestrator may answer it without the user seeing it. The default is
"Always ask me", so a question reaches the user unless the user chose otherwise. An answer is
refused unless the question is open and held by the orchestrator that sent it (the
dispatching coordinator, or the global orchestrator once it is escalated), and under "Always
decide and log" the global orchestrator cannot pass a question to the user. Every orchestrator
answer and escalation is written to the decision log with its reason, the answer is recorded as
the orchestrator's (`decision_answers.recorded_by`), and the worker is told it came from an
orchestrator (`task_messages.author`, shown to the worker under its own heading). The answer or
the escalation and its decision-log row commit in one transaction. The stance is stored with each
question, so changing the setting does not change an open question. With monitoring off, no
orchestrator turn can run, so a question goes straight to the user. The user's own `decisions.answer` is unchanged and
may still close a question held by an orchestrator.

**What is explicitly not autonomous** (always a card, whatever the turn):
`task.revise`, `delivery.merge`, `project.remove`, `decision.hold` (it hides the user's
pending cards), a `workstream.update` that archives, a `memory.set` of a preference (shared
or a conversation's own: preferences are the user's standing instructions that later prompts
follow, so the orchestrator may only propose them), discarding committed work
(`tasks.discard`, a user-only method, never an action), the user's own message to a waiting
task (`tasks.message`, a user-only method, never an action), forcing a queued task past the
worker caps and the load gate (`tasks.force_start`, a user-only method, never an action), a
force stop of a running task (`tasks.force_stop`, a user-only method, never an action: it targets local processes
linked to the recorded identity or run marker, but cannot rule out descendants that have lost those links.
The run owner's confirmation settles a local task. For a placed run, Force Stop waits up to 45 seconds after
the service acknowledges a pending cancellation. The task settles only on the service's `cancelled` state.
The intent is journaled before any signal or cloud call. If the outcome cannot be journaled, retrying the same
request key retries the audit write without sending another signal or cloud request), a
`task.propose` whose permission is Extended or Full (the user sees a level above Auto before it runs,
and Codex has no Extended task, so that case is refused when stored), a `task.propose` with a work
item (its criteria are confirmed only by the user's approval), and every settings, grant,
credential, permission-level and approval write (user-only methods, never actions).
A `knowledge.set` of an instructions document and a `knowledge.remove` always wait as well, because a workstream's standing instructions, and what it keeps, are the user's decisions. Workstream knowledge is reference material only: it never changes the verification gate, the bounds, the grants or the settings.

**Containment.**

- The user's switch `autonomous_actions` (Settings, on by default). Off makes every action a
  card again, which a standing approval the user made may still cover. A read error counts
  as off.
- Chat level. The autonomous class runs only for a completed user turn at Restricted or Auto
  that read no agent report. `api_authority::turn_authority` checks all three: the level
  (`level_may_act_unattended`), the trigger and the read flag. A Full or Extended turn still
  proposes, and its cards wait for the user's approval (DPES-1105 round 2). A Full turn has a
  shell and can call `tasks.submit` with the daemon token, as the Auto paragraph already admits.
  So at Full the origin and bound checks constrain only the orchestrator's own action path, not
  that shell. A wake turn runs the conversation's stored composer selection and mode (see the bullet below), except one that reads agent text (a worker note or a candidate's evidence), which still runs one-shot at Restricted with the default agent.
- Automatic updates and composer selection (DPES-1220, DPES-1108 phase 8). A wake turn (session-routed or one-shot) runs the conversation's composer selection stored by `conversations.set_composer`: its agent, model, effort and mode, falling back to the newest user turn's level, then Restricted, when none is stored. A session-routed turn that lands on Auto has the shell that Auto gives an orchestrator turn, and no user message starts it. Its update text is still redacted and framed as data, and the wake trigger rules are unchanged. Its autonomous actions keep the wake limits: it may retry, message, ask, (Global) route to an active coordinator, or (a coordinator) report about existing work, and everything else it proposes stays a card. A merge runs only from a card the user approves, or under a merge grant the user made. Every level that may propose actions may propose a merge card, and each one is a card the user approves. The rule that only a Restricted turn's merge card may be approved is not built (`docs/design/orchestrator-session-continuity.md`, section 8). Scout report relays stay one-shot at Restricted with the default agent, forced regardless of the stored selection. When the stored selection's agent is unavailable or signed out, the wake service skips the batch with a visible notice (`agent_unavailable`) rather than falling back to another agent or level.
- Origin. A task the orchestrator starts on its own must cite a user turn: a turn the user's
  own message opened that read no agent report. Reading report text over the MCP server
  (`task_report`) counts as reading a report, and the turn is marked before the text is
  returned. The daemon writes the origin before it admits the task, and the store refuses any
  origin that is not such a turn (`record_task_origin`).
  A wake turn, or a relay of a scout report, may only retry, message, ask, (Global) route to an
  active coordinator, or (a coordinator) report about existing work (`autonomy_check`); a task,
  workstream, objective or learning it proposes stays a card. The one exception is a
  coordinator's task for an open routed request: the request is its origin
  (`record_task_routed_origin` checks that the task serves that request and that it has no answer
  yet). One request is the origin of at most 5 tasks started this way. The same checks run again
  when a restart finishes an approved action.
- Web content (DPES-1105 part 3b). A turn that started a web tool (`WebFetch`, `WebSearch`,
  Copilot's `web_fetch`, Codex's `web_search`, or any name containing `web` or `fetch`, or
  exactly `url`) may not act on its own, not even the kinds a report-read turn may still retry,
  message or ask about. Its proposals stay cards, and each card says it came from a turn that
  fetched web content. The mark is set when the tool starts (`mark_turn_read_web`, column
  `read_web`, migration 0080) and it is not capped like the stored tool rows; a mark that cannot
  be stored fails the turn. The one-card refusal code is `web_content_read`. Restricted
  wake turns have no web tool. A wake turn routed into an Auto session can use one, and it is marked the same way.
  A send that carries files (DPES-1250, `conversations.send`'s `files` parameter) takes the same
  `mark_turn_read_web` mark before launch: a file the user attached is third-party content the
  same as fetched web content, so its turn may not act on its own either.
  Gap, stated plainly: a shell `curl` at Auto is a command inside Bash, not a web tool, so the
  daemon cannot see it, and such a turn is not marked. Chat Auto's web access is therefore a
  second channel alongside the shell the user already allows at Auto. Closing it means denying
  network in Bash, which is a separate decision.
  Gap: the name rule is by pattern for Copilot's URL tool, verified only as `web_fetch`.
- Bounds. At most 5 actions a turn run on their own; a task's repository must be registered and
  not removed; a pull-request task stays a card (it publishes to a remote); the approve-time
  envelope and promotion re-checks apply; the turn must have completed at a level that
  carries actions. Capacity caps, the load gate, attempt limits (`max_retries`), the wake
  budget (20 an hour and 160 a day per scope since phase 8, half of each for work checks) and
  the wake token budget still apply: autonomy starts no turn and skips no queue.
- Declared repositories (DPES-940). A workstream's `task.propose`, `task.retry` and
  `workstream.link_task` run on their own only inside the repositories that workstream
  declares; the same check applies to a global `task.propose` naming a workstream. Outside
  those repositories the action stays a pending card with reason code `undeclared_repository`,
  even under "always decide and log". See
  [`design/orchestrator-actions.md`](design/orchestrator-actions.md), "Declared repositories"
  and "Undeclared repository cards".
- Always decide and log (DPES-1105). Under this question stance, a card the autonomy pass would
  otherwise leave pending — past the per-turn or per-request cap, outside the repository bounds, or
  `task.revise` — is refused back to its orchestrator instead, with denial
  `always_decide_refused` and a reason, so it decides another way. A card that needs the user's
  word (a pull-request task, a task above Auto, a task with a work item, `decision.hold`, or one
  from a turn that read web content) still stays a card for the user.
- Coordinators. A coordinator acts only inside its own repository, checked by the parser, the
  turn sink, execution (`within_project`) and the store (phase 7); the autonomous path runs
  the same execution, so all four still hold. It may write its own repository's preferences and
  learnings, never the shared preferences. Each coordinator has its own wake caps, so the
  ceiling grows with the number of active coordinators; the work behind those wakes does not:
  routes come only from user turns, a request starts at most 5 tasks on its own, and running
  tasks are bounded by the capacity caps.
- Unchanged gates. The merge gate (approval bound to the commit, merge grant the only
  relaxation), the never-grantable list, delivery approvals of each task (chat tasks still run
  with `ApprovalRequired`), and the chat envelope (no autonomy or verification set by a
  proposal). A proposal may name a permission, but only for an agent that maps the level, and
  an Extended or Full one waits for the user.
- Audit. An action the orchestrator ran is approved with the actor `agent` in
  `action_proposal_events`, and its proposal names the turn. The card shows "Done on its own".
- Unlanded work. Archive and slot return refuse while a task has a committed candidate that is
  not on a local review ref, not bound to a pull request, not merged and not discarded by the
  user.

**Limits, stated honestly.** An injected instruction can still make the orchestrator start a
bounded number of tasks from a user turn, retry failed tasks within their limits, send a
waiting worker a message, or open a question. A coordinator woken for a routed request,
including one that read a scout report, can start up to 5 tasks for it, inside its repository.
A coordinator's report reaches the global orchestrator's prompt with no person reading it
first: its note is redacted, cut to 200 bytes, defanged and framed as data, and a global wake
turn that reads it may only retry, message or ask, never start work. A learning is written on
its own only from a user turn, and a learning is framed as data in every later prompt. A token-only process (an agent at Auto or Full
that read `daemon.token`) can send a conversation message and so open a user turn; that
process could already call `tasks.submit` directly, so this widens nothing it had. A wrong
autonomous action is undone by the user with the user-word action `task.revise`, the user's own
`tasks.cancel` or `tasks.discard`, or by
turning the switch off.

## 7. Test obligations

The security properties above map to test categories in plan §16. M0-04
supplies the domain-level tests (transition legality, terminal states,
envelope checks, approval binding). Subsequent milestones must cover, at
minimum: hostile repository text that attempts to induce state writes
(security tests), approval replay after candidate change (persistence
tests), and path traversal into the primary checkout (git integration
tests).
