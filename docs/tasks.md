# Tasks

A task is one unit of agent work that runs in its own Git worktree and branch. Your primary checkout is not changed while it runs.

## Submit a task

Open a repository and use the New task form. Fill in Objective, pick the Agent (`codex`, `claude-code`, or `github-copilot`, or leave it on the Settings default), and click Create task. The form notes that submitting queues the task and that an eligible task may start an agent automatically when the scheduler can run it.

## Form fields

| Field | Options | Meaning |
| --- | --- | --- |
| Kind | Implement, Investigate | Implement writes code in the worktree. Investigate is read-only research that produces a report. |
| Verification | Inherit, None, Commands | Inherit is the default and takes the repository's or machine's checks. With Commands, one command per line runs against the finished work. |
| Delivery | Inherit, ReportOnly, LocalReview, PullRequest | Inherit uses the repository or machine policy. An inherited PullRequest becomes LocalReview when automatic pull requests are off. LocalReview keeps the candidate local until you request review in Review & Decisions. ReportOnly returns a report, including for work outside a repository. |
| Autonomy | WorkspaceWrites, ApprovalRequired | WorkspaceWrites lets the agent write inside the worktree. ApprovalRequired needs approval for consequential actions. |
| Profile | Docs only, Small, Standard, High risk | The verification profile the task is admitted with. The form proposes Standard. See [Verification profile](#verification-profile). |
| Max retries, Max repairs | numbers | Bounds on re-running a failed task and repairing a failed verification. |

Parent task and Dependencies are optional task IDs. A task waits until its dependencies finish.

See [Repository defaults](project-defaults.md#which-default-a-task-gets) for which layer decides an Inherit field.

## Verification profile

Every task is admitted with a verification profile, and a task submitted without a valid one is refused. MCAO records the decision with the task: the profile, its stage, the reason codes, the evidence the profile requires, the policy version, and the digests of the policy and the task contract. It also pins the base commit that the work is measured against, resolved when the task is admitted. For a new cloud task with no configured base branch, a checkout on the cloud target branch uses its cached origin tip if that tip is a fast-forward. Admission never fetches or changes the checkout, and retries keep the original pin. A task in the [home directory](settings.md#home-directory) runs in place and has no base commit; a task in a repository whose base cannot be resolved is refused.

The task page and Review candidate show the stored decision under Assignment, Evidence required, Policy and Digests. Hover a digest to see its full value. A retry or relaunch keeps the stored profile and the pinned base, even if the repository's branch has moved on. Revising, reassigning, splitting, or combining tasks copies the decision; combined tasks take the strictest profile of their sources. A task admitted before decisions were recorded has none, and its copies are admitted as a provisional Standard decision.

The classification rules are in the [assignment profile policy](assignment-profile-policy-v1.md).

## Attach a work item

The New task form can start from a work item. Paste the work item text, a Jira key such as `DPES-673`, or a GitHub issue reference such as `owner/repo#12`, and click Read work item. MCAO shows the source, title, ask, and numbered acceptance criteria. A bare key or reference is recorded as the source and title only; MCAO does not fetch it from Jira or GitHub.

Create task stays disabled until you confirm every acceptance criterion. A criterion marked drafted was drafted by MCAO rather than taken from the work item; confirm it too. Nothing is confirmed for you. Click Discard work item to submit the task without one.

## Tasks from the global orchestrator

A task the global orchestrator proposes joins the "Global tasks" workstream, which is made the first time it is needed. It joins another workstream only when you name that workstream. If it is not clear which repository a task belongs to, the task runs in the [home directory](settings.md#home-directory) when you have set one. A task in the home directory runs in that folder itself, not in a worktree, and only reports.

A task in a suspended workstream does not start. A queued task stays queued and a waiting task does not resume until you make the workstream active again. Suspending a workstream does not stop a task that is already running; cancel it if it should stop.

When you confirm **Archive workstream**, the workstream becomes read-only. Unanswered requests stay in its history on the **Overview** tab, but the coordinator no longer acts on them. An unfinished task started for a routed request or an unarchived sub-workstream still blocks the archive. Finish or cancel the task, or archive the sub-workstream, then try again. Tasks linked by hand do not block the archive.

A top-level workstream's orchestrator can split off its own sub-workstream for a self-contained chunk of its work, without a card: it creates the sub-workstream (declaring only repositories it already declares), moves unstarted objectives and tasks into it, and routes work to it, all in one turn. At most 8 sub-workstreams are open under one parent at a time, and a sub-workstream cannot create, route to, or move work into one of its own; it asks its parent to split sideways instead. A create card for a sub-workstream names the parent it belongs to.

## Workstreams in the sidebar

The sidebar's **Workstreams** group lists your workstreams without leaving the page you are on. Click **Workstreams** to expand or collapse the list; the choice is remembered. Click the arrow beside it to open the full **Workstreams** page. Each row links to its workstream, shows nested sub-workstreams under their parent, and dims a suspended workstream. A row's "⋯" menu has **Suspend workstream** (or **Resume workstream**), **Prioritize**, and **Archive workstream**, the same actions as the Workstreams page. A row's "+" menu opens the workstream directly on one of its six tabs: Overview, Tasks, Objectives, Dependencies, Activity, or Knowledge. The list shows at most 8 top-level workstreams, with "Show N more" linking to the full page for the rest.

## Workstream repositories

A workstream can declare the repositories it covers. Open the workstream in **Workstreams**. The **Repositories** panel on its Overview tab lists them by folder name, with the full path beside each.

Declaring a repository lets the workstream act inside it without asking you. Its orchestrator starts and retries tasks there on its own, and a workstream standing approval covers actions there. Work in a repository the workstream does not declare waits for you as an approval card. The card names the repository and the workstream, and says "This workstream does not declare `<repo>`. Approve to run it once, or declare the repository first." It has a separate **Declare repository** button. **Approve** runs that one action and does not declare the repository. Declaring is a separate action.

- **Add.** Choose a registered repository under **Repository to add**, then click **Add repository**. The choice lists only registered repositories that the workstream does not declare yet. The **New workstream** dialog offers the same choice under **Repositories (optional)**.
- **Remove.** Click **Remove** beside a repository. Its folder and its tasks are not changed. The workstream stops acting on its own there, and its standing approvals stop covering it, at once.
- **Touched but not declared.** A repository where the workstream's tasks run, but that the workstream does not declare, is listed under **Touched by tasks but not declared**. Work in those repositories needs your approval until you declare it. Click **Add to declared repositories** to declare it.
- **Removed from this computer.** When you remove a repository from your registered repositories, each workstream that declared it keeps it listed, marked "(removed from this computer)". You can still remove it from the workstream.
- **Archived workstreams.** An archived workstream cannot change its repositories. Its controls stay disabled with the reason "This workstream is archived, so its repositories cannot change."
- **Orchestrator.** The global orchestrator can propose the same changes, and a new workstream with repositories, as action cards. When it creates a workstream to route work to it, the new workstream declares the repository that work belongs to.
- **Limit.** A workstream declares at most 50 repositories.
- **Upgrade.** When MCAO first starts after an upgrade, each active workstream declares the repositories its linked tasks already ran in, so work there keeps running without a card. Archived workstreams are not changed.

## What a worker gets from its workstream

A worker for a task in a workstream starts with that workstream's instructions, so you do not have to ask the orchestrator to repeat your conventions in every task. If the workstream has an instructions document (see the workstream's Knowledge tab), the worker's brief shows its text under "Workstream instructions", labelled as your standing instructions.

The workstream's other documents are not pasted into the brief. The brief lists them under "Workstream knowledge", each with its title and one-line summary, and names a read-only copy of the document that MCAO staged for this attempt, outside the worktree, in the same folder as the attempt's status file. The worker opens a copy only when the task needs it. The list shows at most 20 documents, and a note such as "3 more documents not listed" counts the rest. A document you have not confirmed for 180 days is marked as possibly out of date.

Instructions and knowledge never outrank the brief. The brief says so, and the checks do not read them: the verification checks, the branch rules, the permission level and what counts as done come from the task, not from workstream text. If a document tells a worker to skip a test or to edit verification configuration, the checks still run on the result.

MCAO reads the instructions and copies the documents when an attempt starts. An edit you make later does not reach a worker that is already running, and a worker that resumes after a reply is not sent them again. A new attempt, such as a retry, reads the current text. If MCAO cannot read the workstream's text or copy its documents, the task does not start: it fails with a reason that starts "cannot_start" and can be retried.

The added text is part of every attempt's first prompt, so it costs tokens each time. MCAO records how many bytes the workstream added to each attempt's first brief, 0 when the task has no workstream text. The task API reports it per attempt as `workstream_context_bytes`, null for an attempt that started before MCAO measured it. The desktop app does not show that figure yet.

A task that is not in a workstream, whose repository has no documents, and a workstream with no instructions and no documents, give the worker exactly the brief it had before. A task that runs in the cloud gets neither instructions nor documents: the cloud run receives only the task's objective, and staged files cannot follow it.

## What a worker gets from its repository

Every worker brief inherits the reference documents of the repository its task runs in, even when the task is not in a workstream. The brief lists them with their titles and one-line summaries, and it names a read-only copy that MCAO staged for this attempt, as it does for workstream documents. Nothing is pasted into the brief. The worker opens a copy only when the task needs it.

When a task is in a workstream and its repository also has documents, the brief's heading is "Knowledge", and it lists both kinds together. A task in a workstream whose repository has none keeps the heading "Workstream knowledge", and a task outside any workstream gets "Repository knowledge". Once the list holds a repository document, each line carries its source, `[workstream]` or `[repository]`. Workstream and repository documents share one list of at most 20 documents, as before. A note such as "3 more documents not listed" counts the rest.

A worker sees the documents of its own repository only, never another repository's. The brief says that workstream instructions and workstream or repository knowledge never override the brief. A worker that finds a document asking it to skip a check, edit verification configuration, change branch rules or stop early does not follow that text, and it says so in its final message. The checks do not read these documents.

## What a worker gets from a sub-workstream

A task in a sub-workstream starts with the sub-workstream's own instructions first, then its parent workstream's, both under "Workstream instructions" and each labelled with its source. The knowledge index lists the sub-workstream's documents, then the parent's, then the repository's, each labelled `[sub-workstream]`, `[parent workstream]` or `[repository]`. Instructions share one 4 KiB budget: the sub-workstream's fit first, and the parent's are cut at a line boundary (and noted as truncated) when both do not fit together. The knowledge index shares one list of at most 20 documents, as it does for a top-level workstream, and a key that both the sub-workstream and its parent set keeps only the sub-workstream's.

None of this changes precedence: the brief still outranks every instruction and document, from any source. A top-level workstream's brief is unaffected and stays byte-identical to before sub-workstreams existed.

## Task states

A task moves through Created, Queued, Running, and Verifying. It ends as Succeeded, Failed, VerificationFailed, or Canceled. Verifying runs the checks on the candidate and settles to Succeeded or VerificationFailed. Canceling a Verifying task ends it as Canceled at once.

A running task can also go to Waiting (shown as "Waiting for a reply"). Its agent stopped to ask for a decision only you can make, or reported that it is blocked. No agent runs while a task waits, so it uses no tokens and takes no worker slot, but its worktree stays reserved. A decision appears under Needs your decision in Review & Decisions. When you answer it, or when the orchestrator sends the task a message that you approve, the agent continues in the same session, in the same worktree, at the same permission level. Canceling a Waiting task ends it as Canceled at once. A Waiting task cannot be archived.

An implementation task that delivers by pull request is independently verified before MCAO opens or adopts the pull request. A worker's report, including a `pr-opened` status line, is not evidence that a pull request is ready to publish. After publication, the task waits while MCAO watches the pull request. The agent is told not to merge or close it, and MCAO never merges or closes a pull request. The pull request is adopted only when it is open, targets the repository's base, is at the verified candidate commit, and is in the repository itself and not a fork.

- **Merged:** the task ends as Succeeded. Its worktree goes back to the pool, and the agent's branch is deleted when it still points at the merged commit.
- **Closed without merging:** the task ends as Failed with the reason "PR #n was closed without merging", and its worktree is kept. Needs your decision asks whether to Keep the work, Retry the task (MCAO verifies the new candidate before publishing another pull request), or Discard it. Keep changes nothing.
- **Head rewritten:** when the pull request's head moves to a commit that does not build on the one MCAO last saw, MCAO asks you to confirm under Needs your decision. The agent does not resume until you answer, and MCAO keeps watching the pull request.

A merge made by the agent itself while it still runs is logged. The task ends as Succeeded once the agent stops.

While the agent waits, MCAO watches its pull request and resumes the agent with what needs fixing. Three kinds of event count:

- **Failed checks:** every check of the pull request's head has finished, and at least one failed. The message names up to five failed checks, each with its workflow and link. A head's failures are reported once.
- **Conflict:** the head no longer merges into the base branch. The message names the base, and the agent merges `origin/<base>` into its branch. A head's conflict is reported once.
- **New review text:** a review that requests changes or has a body, a conversation comment, or a comment in an unresolved review thread, that MCAO has not settled before. Reviewers and bots both count. An edit to an item never reports it again.

Every event one pass finds goes into one message. A message holds 16 KiB. Events that do not fit wait for the next message, and the message says how many. Only one such message waits for an agent at a time, and a question on the task holds it back. Reviewer and CI text is quoted as data, cut to a quota, with its link kept. The agent is told to fix exactly the events it lists, to reply to each comment it addresses and resolve the threads it fixed, to explain any it disagrees with, and never to merge or force-push. It then ends its turn and waits again.

Resumes are capped. A failing check may resume the agent at most three times in a row, and the pull request at most ten times in all. A refused report counts too. Both numbers are [settings](settings.md#pull-request-resume-caps). A check's count starts over when that check passes on a later head. At a cap MCAO sends nothing and asks under Needs your decision what to do, with the failing checks and their links, or the counts, as evidence. Keep going resets the counts and resumes the agent with the events it held back. Stop and leave the PR to me ends the task as Failed with the reason "MCAO stopped watching PR #n at its resume cap, and left the PR to you", keeps the worktree, and stops watching the pull request. Cancel cancels the task.

Nothing else resumes the agent. Its own replies, reviews and thread comments never do: MCAO settles every item the agent's account wrote while one of the task's sessions ran. Pending checks wait until every check of the head has finished. A comment the same account posts outside an agent session does resume it, because MCAO cannot tell that comment from the agent's own. A comment you post while the agent runs is taken as the agent's.

The agent reports these events by adding lines to a status file that MCAO keeps outside the worktree. A line that says the work is done is only a claim: MCAO still commits the changes and runs the checks. A line that says the agent failed ends the attempt as Failed. The brief tells the agent to finish every part of the task and, for a task over many items, to keep a checklist and report its count, such as `working 16/353`. When the agent ends its turn with items still unchecked and it checked more items than in its previous session, MCAO resumes the same agent session and tells it how many items are left. The task stays Running. MCAO does this up to 12 times. It does not resume an agent that asked a question, or a task that is being cancelled. A Codex task at the Auto level cannot be continued at the same level, so when it asks for a decision it ends as Failed with that reason instead of waiting. Retry it with the answer added.

## Machine load

New tasks wait while the machine is busy, and running tasks are never stopped. By default at most 10 tasks run at once, and at most 10 per repository. Change these in [worker limits](settings.md#worker-limits) and the load limits in [machine load limits](settings.md#machine-load-limits).

## Archive finished tasks

A task that Succeeded, Failed, VerificationFailed, or Canceled can be archived. Archiving hides it from the task lists and from its workstream, and keeps its attempts, sessions, and timeline. Archive one task from its page or from the workstream table, or archive every finished task at once from the Workstreams view. Archived tasks are not restored from the desktop app. A task that is still queued or running cannot be archived.

## Task list limits

`tasks.list` sends every task that is not archived in one reply, and the reply must fit the session's negotiated IPC frame (1 MiB by default, up to a 16 MiB maximum when the peer negotiates `max_body`). At about 6 KB a task, a 16 MiB reply reaches that ceiling at a few thousand tasks. When a list read finds 1,000 tasks, the daemon writes one `slimming_trigger_reached` warning to `daemon.log`, once per daemon start. The warning names the count and the `TASK_LIST_SLIMMING_TRIGGER` constant, and it is the signal to slim the list. The warning itself does not fail the read, though because it runs before the reply is serialized, an oversized list can still fail on the same read; archived tasks are not counted.

## Review and retry

Open the task to see attempts, sessions, and the timeline. Click Review candidate when the task has a pending approval. A Failed or VerificationFailed task can be retried from its page.

For a **Cloud candidate check**, open **Review details** in the Review queue. It shows the task objective, cloud run, pinned base and candidate, changed files, and diff when available. The configured commands are not test results. **Allow local verification** grants permission to run those checks against the pinned commit. It does not publish, merge, or mark the work verified. **Reject candidate** cancels the task without running those checks. Opening the details alone does neither. After the daemon confirms your decision, the card moves to **Resolved** for this Review session.

## Conversation

Open a task in Agents and it lands on the Chat tab, the first of Chat, Output, Attempts and Event feed, every time. Chat shows the agent's conversation like the Orchestrator Workspace: the session's live activity, its retained output as plain text, and the messages and answers you send from the page. Type in the box at the bottom and press Enter to send, or Shift+Enter for a new line. A draft you have not sent is kept for the task. The box is on unless the agent is working or being verified; when it is off, the reason shows under it. A running task cannot be steered, but its thread stays readable. A finished task is reopened by a message and continues its earlier session, or refuses the message if it has no session the agent can resume. A task that has not started yet gets the message as its first instructions.

The thread shows activity first, then output, then what you said in this window, with the live status line last. The daemon gives activity and output no times, so the app cannot interleave them. When a task has more than one session, the Session picker above the tabs chooses which session's thread Chat shows. A message goes to the task, not to the session the picker shows, so the picker does not change who receives it.

For a task whose agent is OMP (DPES-1250), the reply box also takes pictures: paste one or use the attach control, and each staged picture shows a thumbnail with a Remove button before you send. A picture-only message is allowed. A sent picture renders inline under its message as "Attached image N". A picture is refused, with the draft and the staged pictures left in place, when the task is running, when it is not OMP's, or when the pictures would not fit OMP's frame. Other agents and running tasks offer no picture control; see [Worker status, waits and steering](m7-08-conversation-service.md#worker-status-waits-and-steering-dpes-1108-phase-4) for the daemon side.

## Live activity

Open a task and stay on Chat. While the session runs, the thread shows its thinking and a timeline of its tool calls, and a status line such as "Running Bash · 12 s" or "No activity for 30 s". It refreshes every second. Once the session ends the thread shows the recorded history and no status line. It is the same activity as in [the Orchestrator Workspace chat](chat.md#live-activity), including the tool call marks and the result preview. Jump to latest returns you to the newest line after you scroll up. Copy thinking copies the full text.

Sessions from before this feature have thinking only. A task page connected to an older daemon shows thinking only.

Limits. Thinking is capped at 8 MiB per task session. When the cap is reached, the text ends with "[thinking truncated: limit reached]" and the panel says the log hit its size limit. Thinking is not redacted. Tool summaries and result previews are redacted and cut to 160 and 400 characters, and a session keeps at most 400 tool calls.

## Workflow agent

Every task attempt runs as the pstack `workflow-agent` (Codex, Claude Code and GitHub Copilot, at every permission level). MCAO runs the copy of the plugin bundled in the app, not one installed on this machine. If the bundled copy is missing, the attempt does not start and fails with `cannot_start`. See [Troubleshooting](troubleshooting.md#a-task-fails-because-the-bundled-pstack-plugin-is-missing).

## Where the work lives

Task worktrees are in `worktrees/` inside the [data directory](configuration.md#data-directory). Task branches start with a prefix, `moa/` by default. See [Repository defaults](project-defaults.md#branch-prefix).

## Run a task from the terminal

The [command-line client](cli.md) runs one Codex task without the desktop app.
