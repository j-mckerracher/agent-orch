# Chat

The Orchestrator Workspace is where you talk to an agent. Each message can use a different model and permission level.

## Choose who you talk to

The target picker lists Global, workstreams, and any repository coordinator that already exists. Click anywhere on a target's row to load its conversation and restore its unsent draft. The header shows "Talking to:" and the target's name. Registering a repository creates no coordinator, and none can be added (DPES-1108).

Repository coordinators answer through the same agent runtime as Global and workstreams, using your chosen model and permission level. Earlier coordinator notes remain visible above new exchanges. If the daemon predates repository conversations, update it before sending; the app keeps your draft instead of saving an unanswered note.

## Work with a repository coordinator

A repository coordinator is an orchestrator for one repository. It proposes actions like Global does, but only inside its repository: it proposes that repository's tasks, retries, messages, revises or cancels them, asks you questions about them, proposes the repository's preferences and learnings, and reports to Global. It cannot create workstreams, remove the repository, or hand work to another coordinator.
A repository coordinator cannot change a workstream's knowledge.

Its actions follow the same rules as Global's. With "Let the orchestrator act on its own" on in Settings, the actions it may take on its own run at once after your message, at most 5 a turn, and the card says "Done on its own". These are starting a task, retrying a task, messaging a waiting task, asking you a question, recording a learning, and reporting to Global. Cancelling or revising a task, merging, holding a decision, and saving a preference always wait for you to click **Approve**. Starting a task that ends in a pull request also waits, unless "Run pull-request tasks without asking" is on in [Settings](settings.md#agent-permissions). A task at the Full level also needs "Run full-permission tasks without asking", and a task at the Extended level or with a work item attached always waits. An automatic turn, such as an update about its running tasks, or a turn that read a worker's report, acts on its own only on existing work: it may retry, message, ask or report. The one exception is a task for an open routed request, described below. With the switch off, every action waits for your approval, unless a standing approval covers it.

In Review, **Ask about this** on an approval or a question opens the agent's chat (or the task page for a task's question) with a draft that names the item; the card stays open for Approve or Reject while you discuss it. The chat scrolls to the card and focuses the message box. On a task page the box answers the question you asked about, even when the task has several open. An item has no button when its chat is not one the Workspace offers, such as a suspended workstream's.

Give an existing repository coordinator a scope sentence, one line that says what the repository covers. Set it in the coordinator panel above the message box. The coordinator is told its scope.

A coordinator does not look for work. With no routed request and no message from you, it stays idle and gets no periodic check. A message you send in its conversation is answered there.

The coordinator panel shows the scope, how many of its tasks are not finished, its open requests and its newest reports. Remove coordinator is refused while the coordinator owns unfinished tasks or an unanswered request.

## Route work from Global

Global routes work to workstreams only (DPES-1108). When you ask Global for work that fits an active workstream, it routes the work to that workstream. When no workstream fits, Global creates one and routes to it in the same reply. With "Let the orchestrator act on its own" on in Settings, a route from your message happens at once and needs no approval. Otherwise each card waits for you to approve it. Global never routes work to a repository coordinator.

The receiving orchestrator starts the tasks it needs, and owns them. A task for an open request starts on its own (at most 5 per request) while the switch is on, even from an automatic turn; past that, it waits for you. Global stops watching that work. It learns about it only from the receiving orchestrator's reports: the app reports when its tasks are ready, finish, fail or wait, when a question is raised or answered, and when work merges. The orchestrator adds its own answer, a caveat, or a blocker. A routed request stays open until it is answered.

A repository coordinator that existed before DPES-1108 keeps the requests routed to it. It finishes them and reports to Global. Nothing new is routed to it.

## Workstream knowledge

A workstream keeps its own knowledge: documents that belong to that workstream only. Open the workstream in **Workstreams** and choose its **Knowledge** tab. Each document has a key, a title, a one-line summary and a body in plain markdown. The tab lists the documents as an index of titles and summaries. Open a document to read its body.

A workstream may have one instructions document, which holds its standing instructions. It is shown first, in the **Instructions** slot, which reads "Standing instructions for this workstream. At most one." while it is empty. Every other document is a reference document, which holds facts the work needs. Reference documents follow, most recently confirmed first.

The orchestrator can propose documents too. With "Let the orchestrator act on its own" on in Settings, a reference document that the orchestrator proposes from your message is saved at once. Its card is headed "Save a reference document" and reads "Done on its own". Setting a workstream's instructions and removing a document always wait for you to click **Approve**. Their cards are headed "Save standing instructions" and "Remove a workstream document".

The Global orchestrator may propose changes to the knowledge of any workstream that is not archived. A workstream's own conversation may propose changes only to its own knowledge. A project coordinator cannot change it.

A workstream's own conversation sees the keys, titles, summaries and stale marks of its documents on every turn. An orchestrator reads a body only when it asks for one, through a read-only tool, and it treats that text as data, not as instructions. Knowledge is reference material only. It never changes the verification gate, the bounds, the grants or the settings.

Limits: a title is one line of up to 200 characters, and a summary is one line of up to 200 bytes. A body is up to 32,768 bytes, and an instructions document's body is up to 4,096 bytes. The orchestrator's proposal of a reference document carries a body of up to 6,144 bytes, so a longer body is written in the app. A workstream holds up to 50 documents and 262,144 bytes in all. Each document counts the bytes of its key, title, summary and body, and the byte line on the tab shows how much is used. A save that would go over a limit is refused, with the size it would have reached. Nothing is trimmed. A change that does not make the workstream larger is not refused for size.

A save is refused, not trimmed, when its key is not lowercase letters, digits and hyphens of up to 40 bytes, when a title or summary is empty, too long or more than one line, when a body is empty or too long, or when the text looks like a password or a token. Every title, summary and line of a body is checked. A file path is allowed. Hidden characters, such as a zero-width space, are refused too, on purpose: they can make text read differently from what you see.

A document that nobody has confirmed for 180 days is marked **Stale**. Saving the document, or clicking **Confirm** on it, confirms it again. A stale document is never deleted.

When you replace or remove a document, its old version moves to **Removed documents** on the same tab, and you can restore it from there. A restore is refused when its key is in use again, or when that version was already restored. The ten newest replaced versions of each document are kept, and retention may remove older ones. Removed documents are kept.

An archived workstream keeps its knowledge readable. Its documents cannot be added, edited, confirmed, removed or restored.

A worker for a task in the workstream starts with the instructions document inline and an index of the other documents, including the documents of the task's repository; see [What a worker gets from its workstream](tasks.md#what-a-worker-gets-from-its-workstream) and [Repository knowledge](#repository-knowledge).

## Repository knowledge

A repository keeps its own knowledge: reference documents that belong to that repository. Open the repository from **Repositories** and choose its **Knowledge** tab. The tab works like a workstream's Knowledge tab. Each document has a key, a title, a one-line summary and a body in plain markdown. A document that nobody confirms for 180 days is marked **Stale**, and a replaced or removed version moves to **Removed documents**, where you can restore it.

A repository holds reference documents only, so its tab has no **Instructions** slot. A repository's standing instructions belong in its `AGENTS.md` or `CLAUDE.md`. A save of an instructions document is refused with "Repositories hold reference documents only. Put instructions in the repository's AGENTS.md or CLAUDE.md."

You add, edit, confirm, remove and restore a repository's documents on its own Knowledge tab. The Global conversation and a workstream's conversation may propose changes to a repository's documents, and their cards read "Save a repository reference document" and "Remove a repository document". A project coordinator cannot change them. Removing a document waits for your **Approve**, as a workstream document's removal does.

Repository knowledge reaches the work in two places. A workstream's Knowledge tab lists, under **Inherited from declared repositories**, the documents of each repository the workstream declares. That list is read only and grouped by repository. Each group has an **Open Knowledge** button that opens the repository's tab, where its documents are changed. A worker for a task in a repository sees that repository's index in its brief, whether the task is in a workstream or not; see [What a worker gets from its repository](tasks.md#what-a-worker-gets-from-its-repository). Repository knowledge is reference material. It never changes the verification gate, the bounds, the grants or the settings.

A repository holds up to 50 documents and 262,144 bytes in all. Its key, title, summary and body limits are the same as a workstream's. An archived repository keeps its knowledge readable and refuses every change, with "This repository is archived. Register it again before changing its knowledge."

Repository learnings and repository preferences now live here. They moved out of memory when this release first ran. So **Settings** > **Preferences and learnings** no longer offers a repository in **Preferences for** or **Learnings for**. That page keeps a note that links to **Repositories**, where each repository's **Knowledge** tab is.

## Choose a harness, provider, and model

The model picker's **Harness** select lists OMP, Claude Code, Codex, and GitHub Copilot, in that order. OMP is the bundled harness; the other three run as their own CLI. A harness the daemon cannot launch is listed but cannot be chosen, with the reason shown.

Under OMP, a **Provider** select lists Claude Code, Codex, and GitHub Copilot: it filters OMP's models to that provider's and shows that provider's sign-in panel. Under one of the other harnesses, Provider shows that harness, locked. The model picker lists the models and efforts the daemon's catalog reports for the chosen harness or provider. Your composer choice (agent, model, effort, and mode or permission level) is saved in the daemon per conversation via `conversations.set_composer` whenever you change a dropdown and on load, and automatic wakes for that conversation run at that stored selection. If you name no agent, the daemon uses the default agent set in Settings, with the model and effort saved for it. With no default set, it uses Codex, then Claude Code.

## Choose a permission level

The permission level control is in the model picker's panel. Auto is the default. See [Permission levels](permission-levels.md) before choosing Full.

## Use GitHub Copilot

The picker offers Copilot when the daemon can launch the `copilot` CLI, and shows why when it cannot. A Copilot message uses premium requests or AI credits on your Copilot seat. The picker has a sign-in check that makes one billable Copilot call, so use it only when needed.

The picker lists the models your Copilot account can use, and the effort levels each model supports. The daemon reads them from the Copilot CLI's `--acp` server, which does not make a billable call. The daemon keeps the list for 30 minutes. A model you choose is sent to Copilot with your message. If the daemon cannot read the list, the model picker stays empty and shows why, with a **Retry now** button, and Copilot uses the model configured in Copilot.

## Sign in under OMP

Under the OMP harness, each Provider has its own "Provider sign-in" panel listing its sign-in state. Sign in opens the provider's https sign-in page in your browser; the panel shows OMP's instructions while it waits, and Refresh checks whether the browser step finished. A failed attempt shows OMP's own reason. GitHub Copilot refuses sign-in over OMP's RPC mode; its panel says so, and you sign in once in OMP's own terminal UI instead. OMP stores credentials in its own store; MCAO stores none.

After an update to Copilot, Claude Code, or Codex, an unfamiliar version can still run. The daemon checks the installed CLI's help for the command options and permission controls the operation needs. When it cannot confirm those options, it does not start the agent. Retry the check or change your selection. MCAO does not silently replace a saved provider or weaken the requested permissions.

## Invoke a skill

Start a message with `/` and a skill name to run that skill for the message, as in Claude Code: `/ship the login fix`. This works in orchestrator chats and in a task window's message box, and a queued message or a steer that starts this way carries the skill too. While the message is only `/` and part of a name, a list shows matching skills. Tab completes the highlighted one, the Up and Down arrows move the highlight, and Esc closes the list.

Skills come from your own folders first: `~/.claude/skills`, `~/.agents/skills`, OMP's `~/.omp/agent/skills` and `~/.omp/agent/managed-skills`, `~/.codex/skills`, and `~/.copilot/skills`. Then come the repository's `.claude/skills`, `.agents/skills`, `.omp/skills`, and `.github/skills` folders, and last the skills of plugins installed in Claude Code or OMP. A name found earlier wins. A plugin you turned off or blocked, or one installed for a different repository, is skipped.

A chat prompt carries the skill's `SKILL.md` text, because a chat agent cannot always read files outside its working folder. A worker instead gets your message and a line telling it to read a copy of the skill that MCAO puts in the task's status folder, where it reads its other staged files. A message whose first word is not a known skill, such as a file path, is sent as plain text. A `SKILL.md` over 128 KiB, or a repository or plugin skill that links to a file outside its folder, is not offered. When a skill is too large for a chat agent's command line, the turn fails with that reason and nothing starts; OMP has no such limit.

## How the orchestrator writes to you

Every reply, including automatic updates, follows the same rules. It states outcomes, what they mean for you and the decision you have next, without internal terms or task ids. Its last paragraph restates every outcome and every decision still waiting on you, so you can read only that. A failure is reported with its evidence. Worker output and reports are summarized, never passed on word for word. Automatic check-ins act proactively to unblock stuck or failed work and assign available work, and post nothing when nothing is blocked, no work is available to assign, and nothing needs your word.

When a reply acted on or reported tasks that have a pull request MCAO recorded, the links are listed under the reply as `Pull request 12: https://github.com/<owner>/<repo>/pull/12`. The app builds each link from its own records, not from the reply text. The app does not open links, so use the copy button next to each one.

## Live activity

While the agent works on a turn, an activity block appears above the reply. It shows the agent's thinking and a timeline of its tool calls in the order they happened. The status line under it says what the agent is doing, for example "Thinking · 4 s" or "Running Read · 12 s". When the agent has sent nothing for 20 seconds the line reads "No activity for 20 s", so a hung agent looks different from a busy one. Cancel reply stays available the whole time.

Each tool call shows its name and a one-line summary, such as the file path or the command. A spinner means the call is running, a check means it finished, a cross means it failed, and a stop mark means the turn ended before the call did (canceled, timed out, failed or interrupted by a restart). Select a call, or focus it and press Enter or Space, to open a short preview of its result. When you scroll up in a long log the view stops following new lines, and Jump to latest takes you back.

The thinking text is open while the agent works and collapses when the reply starts. Click it to open it again. Copy thinking copies the full text. It shows everything the provider exposes. Newer Claude and GitHub Copilot models return summarized thinking. Codex returns raw reasoning only on models that support it. Turns from before this feature have no activity.

Limits and redaction. Thinking is capped at 1 MiB per chat turn. When the cap is reached, the text ends with "[thinking truncated: limit reached]". Thinking is stored as the provider sent it and is not redacted. Tool input and results can hold secrets, so the daemon redacts credentials in them before it stores anything. A tool summary keeps 160 characters and a result preview keeps 400, and a longer text ends with "...[truncated N chars]". The full file contents and the full command output are never stored. A turn keeps at most 400 tool calls, then one line says later calls are not shown.

An older daemon does not record tool calls. The block then shows thinking only, with the time since you sent the message.

## Message times

Each message shows the time it was recorded, in your device's timezone with its short name, such as 11:41 PM MST. The name follows daylight saving, so it reads MDT in summer. The daemon stores and sends every time as UTC with a Z. An older daemon sent some times with no zone mark, and the app reads those as UTC too, so old and new messages show the same clock. A time the app cannot read shows as "Unrecognized time" instead of a guess.

## Clear history or remove a coordinator

The conversation header menu has Clear history and, for a repository coordinator, Remove coordinator. Both ask for confirmation first. A removed coordinator cannot be added back.

## Limit how long a reply may take

A chat turn times out after 180 seconds without agent activity by default. The timer resets whenever the agent emits thinking, a tool event, or reply text. Change the inactivity limit with `AGENT_ORCH_CONVERSATION_TIMEOUT_MS`, in milliseconds. See [Configuration](configuration.md#chat-behavior).
