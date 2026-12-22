# Settings

Open Settings from the sidebar. Each group has its own Save button.

## Agent dispatch defaults

Choose a default provider, then set the model and effort for each provider. Save changes to keep these choices across app and daemon restarts. Switching the default provider preserves the other providers' choices. Model and effort options come from the installed agents' catalogs; refresh the list if a catalog is still loading.

Under **Per-provider overrides**, a model or effort picker with nothing to choose from is greyed out, with the reason beneath it. Pi lists no models or efforts. GitHub Copilot lists the models its account can use and the levels each supports, and shows an empty model picker only when the daemon could not read that list. A picker with nothing to choose means the provider runs with its own default. A choice you saved earlier stays selectable so you can switch it back to **Provider default**, which clears that provider's override.

These settings apply to new app/daemon tasks across repositories, including chat-proposed tasks and workstream tasks. Explicit task choices take precedence, followed by named work classes, then the repository's saved agent (see [Repository defaults](project-defaults.md#agent)), then these defaults. An explicit provider uses only that provider's saved choices. An explicit different model does not inherit effort from the saved model. Choosing provider defaults leaves model or effort selection to the provider.

When **Copilot Fusion** is available in the GitHub Copilot model list, you can also choose it for local tasks. The effort selection sets the Fusion tier. Leaving it unset requests Standard. See [Use GitHub Copilot](chat.md#use-github-copilot) for version and account requirements.

Existing queued/running tasks, retries, and chat model choices are unchanged. Reassigning a task uses the new provider's defaults; revising a task retains its recorded choices. Standalone CLI execution is unchanged. An unavailable saved selection is refused on submission or before launch, never silently replaced. A new data directory starts with Claude Code as the default provider and the `haiku` model (the newest Haiku); the daemon or the CLI sets this when it first creates the store. An existing store is never reseeded, so your saved choices, including cleared defaults, are kept. Clear dispatch defaults and save to remove them; tasks without a provider then require an explicit choice.

The page has three groups. **Implementation tasks** holds the default provider with its model and effort, the per-provider overrides, and a **Backup provider**. **Scout tasks** and **Sub-orchestrators** each hold a primary provider and a backup. Scout tasks start from **Same as implementation**, and sub-orchestrators start from **Same as the Global orchestrator**. Sub-orchestrators run only with Codex, Claude Code, or GitHub Copilot. Each backup is either **No backup** or a provider, and a backup is never inherited, so **No backup** means none. **Clear defaults** clears the default provider, its overrides and the implementation backup, and leaves the scout and sub-orchestrator rows as they are.

A backup is used while its primary provider reports that it is out of usage, so a backup must use a different provider from its primary. In a backup's provider list, the primary's provider is greyed out and marked **(same as primary)**, and the page refuses a backup on that provider whatever its model or effort. A scout backup is compared with the scout's primary, or with the default provider when the scout uses **Same as implementation**. A sub-orchestrator backup is compared only with a sub-orchestrator primary that is set, because the page cannot see the Global orchestrator's provider. The choice applies to new tasks and new conversation turns only.

## Work classes

A work class is a named set of defaults for agent, model, and effort, such as `debugging` or `review`. A task submitted with a work class uses the class's choices for anything the task leaves unset. Add, edit, or remove classes, then click Save work classes. The whole set saves together.

Names use 1 to 32 lowercase letters, digits, or hyphens, and each must be unique. Model and effort options come from the installed agents' catalogs. Changing a class's agent clears its model and effort, and changing its model clears its effort. Leave a field on the agent default to leave it unset. The daemon checks each class's model and effort against the live catalog on save; if it refuses one, the notice names the class when it can and the whole set stays unsaved. The daemon limits how many classes you can add. Work classes need the daemon's agents capability; without it the section says they are not available.

## Harness test

Under **Agents**, an installed Codex, Claude Code, or Copilot adapter has a **Test harness** button. Nothing runs until you press it. The test uses one agent run of your account's usage. It runs one trivial task with that harness in a temporary scratch git repository, then checks that the harness committed `harness-check.txt` containing `ok` on the scratch branch. The result is Passed, or Failed with the reason, such as no commit, a commit on the wrong branch, or no result within 10 minutes. The scratch repository and its worktree are removed before the result appears. The test never touches your repositories. The button needs a running daemon.

## Machine load limits

New tasks wait while the machine is busy. Set CPU, Memory, and Disk limits as whole percents from 50 to 100. The defaults are CPU 80, Memory 85, and Disk 90. Each limit is compared with the average of the last 60 seconds, and 100 turns that check off. Running tasks are never stopped.

## Cloud: GitHub account

**Settings > Cloud** shows the GitHub account that cloud agents act as. Click **Connect GitHub account**, open the address shown on the card, enter the code there, and approve MCAO's access. When GitHub approves, the card shows **Connected as** your GitHub login. **Disconnect** revokes the grant at GitHub and deletes it here.

The token stays on the cloud controller and never reaches this machine. The card shows only the login. If GitHub does not confirm the revoke, the card says so; remove the app at github.com/settings/applications to revoke it yourself.

The card says that GitHub sign-in is not available when the cloud controller has it turned off, which is the default, or when this daemon has no cloud configuration. **Stop waiting** ends a sign-in on this machine. Connect again to start over.

## Cloud repositories

**Settings > Cloud** holds three sections, in this order: **When this machine is over its limits**, the GitHub account, and **Repositories**. **Repositories** lists each registered repository with an **Allow cloud tasks** switch. The switch starts on for repositories that inherit a pull request mode. Each switch saves when you click it. Repositories that allow cloud tasks are listed first, and the filter matches the folder name, path, or repository code.

A repository needs a pull request delivery mode, `direct-pr` or `no-mistakes`, before its switch can be turned on. Set the mode on the repository's Defaults tab. A switch stays off, with the reason beside it, for a review-only repository (`local-only`), for the home directory, and for a folder that is missing, is not a Git repository, or is a linked worktree. The same setting is on the repository's Defaults tab as **Allow cloud tasks**, just above **Allow overflow to cloud**. See [Repository defaults](project-defaults.md#cloud-overflow).

## Cloud overflow

A queued task can run in the cloud instead of waiting here when this machine stays over its limits. [Cloud overflow](cloud-overflow.md) explains when a task moves. **When this machine is over its limits** is the first section in **Settings > Cloud**.

- **Overflow to cloud** (`cloud_overflow.enabled`) is on by default. Turning it off is the kill switch. New placements stop on the next scheduling pass, and a placed task with no cloud request row yet waits too. A placed task that already has a cloud request row keeps running.
- **Wait before overflow (seconds)** (`cloud_overflow.after_seconds`) is how long a held task waits on this machine before it may move. Enter a whole number of seconds, at least 30. The default is 120.

For tasks sent directly to the cloud, choose the default model and thinking level in **Settings > Agents > Cloud agents**. Those defaults do not change the settings recorded in a task's overflow consent.

From the command line, `orchestrator-cli settings get` prints all five `cloud_overflow` values. `orchestrator-cli settings set cloud_overflow.enabled true|false` and `orchestrator-cli settings set cloud_overflow.after_seconds <seconds>` change the two settings. The daemon's `settings.set` takes the same two fields under `cloud_overflow`.

## Worker limits

Under **Limits**, two numbers cap how many tasks run at once:

- **Max concurrent workers** (default 10): tasks running at once across all repositories.
- **Max workers per repository** (default 10): tasks running at once in one repository.

Each is a whole number from 1 to 64, and both save together. A task over either limit waits in the queue and starts when a slot opens; the Activity panel shows the slots in use. The machine load limits still apply on top of these.

## Low-battery pause

Under **Limits**, set **Pause new dispatch below this battery percent** to a whole number from 5 to 95 to hold new agent dispatch while this machine runs on battery power and its charge is below that number. Dispatch resumes once the charge reaches the threshold plus 5 points, or as soon as the machine is plugged in. The default is off; leave the field empty to turn the pause off.

- Tasks already running continue. Only new starts wait, and the queue shows them as waiting for the low battery.
- A manual pause (**Pause new dispatch** in the Activity panel) is separate. It stays until you resume dispatch, and lifting it does not lift a low-battery pause. The Activity panel shows which pause is in effect.
- The daemon reads the battery with `pmset` on macOS and `GetSystemPowerStatus` on Windows. On a machine with no battery, or on another platform, the setting is read-only and the pause does not run.
- Each pause start and end is written to the daemon's diagnostics log as `low_battery` `pause_started` and `pause_ended` lines.

## Pull request resume caps

While a task waits for its pull request, MCAO resumes the agent when CI fails, a reviewer writes something new, or the head conflicts with its base. Two caps bound those resumes:

- **Per check** (`pr_resume_max_per_check`, default 3): how many times in a row one failing check may resume the agent. The count starts over when that check passes on a later head.
- **Per pull request** (`pr_resume_max_per_pr`, default 10): how many times the pull request may resume the agent in all. A refused report counts as one.

Each is a whole number from 1 to 50. When a resume would pass a cap, MCAO queues nothing and asks you under Needs your decision. [Tasks](tasks.md) describes the three answers. The desktop app has no control for the caps yet, so set them through `settings.set` on the daemon.

### Cloud First pull requests

When Cloud First and autonomous actions are on, the desktop daemon watches pull requests on verified Cloud First delivery branches. For each batch of new review feedback, settled failing checks, or a merge conflict, it queues a short cloud repair. No cloud worker stays alive waiting on GitHub. The original task still owns the pull request.

The repair uses GitHub source access and an artifact-only cloud worker. It never uploads repository history as a fallback or starts a local coding agent. The daemon uses the original task's verification policy and the existing candidate approval. It updates only the existing pull request branch after verification and a fresh head check. If the daemon cannot show that the repair left verification inputs intact, it keeps the candidate in Local Review instead of pushing. Repository publishing settings still apply. Motif never merges the pull request for you.

The daemon needs to be running to notice changes and publish a repair. It waits if the connected cloud service does not offer audited repairs. A moved head, a failed repair, or an unsupported merge conflict can stop the watch rather than send stale work. Stopping a watch prevents new pushes. A push already authorized may finish. The caps above also apply to cloud repairs.

## Standing approvals

A standing approval lets the orchestrator run chosen kinds of action without asking each time. It applies only inside the repository or workstream, time, count, and token limits you set. Nothing is on until you create one, and you can revoke it at any time. Standing approvals are under **Settings > Agent Permissions**.

A new approval lasts 8 hours and 20 uses unless you change it. It can last from 1 minute to 7 days, allow at most 200 uses, and cover at most 16 kinds of action.

A workstream standing approval covers only the repositories the workstream declares. It does not cover a repository that only its linked tasks touched, so work there waits for your approval until you declare the repository. Removing a repository from a workstream stops that coverage immediately. See [Workstream repositories](tasks.md#workstream-repositories).

### Actions that always need approval

Revising or discarding a task, removing a repository, setting a workstream's instructions, and removing a workstream document always need your approval. No standing approval can cover them. The orchestrator cancels a task on its own while acting on its own is on; when it is off, a cancel waits for your approval and no standing approval covers it.

### Unattended merges

"Allow unattended merges" lets the orchestrator merge pull requests for one repository without asking each time. It merges only when every required check has passed and the head commit is the one that was checked. A merge cannot be undone from this app, so you must tick a confirmation and enter the branch prefix it may merge. A merge approval lasts at most 24 hours and 20 merges, and allows 5 merges unless you change it.

## Orchestrator rules

**Settings > Orchestrator > Orchestrator rules** holds free text that is added to every global, workstream, and repository orchestrator turn. Use it for standing instructions, such as "Always delegate code edits to workers. Prefer small, focused pull requests." The rules apply across all repositories unless your message explicitly overrides them, and they apply from the next orchestrator turn. They can be up to 4,096 bytes. Save an empty box to clear them.

Use rules for instructions in your own words. Use [preferences](#preferences-and-learnings) for short named defaults that the orchestrator can also propose.

## Preferences and learnings

Preferences are your standing defaults for the orchestrator, such as "keep pull requests small". The orchestrator follows them unless your current message says otherwise. A preference never approves anything for you: merges, cancels and other actions that need your word still ask.

- **Shared preferences** apply to every conversation, including the turns the orchestrator starts on its own. Only you can change them; the global conversation may propose a change, which waits for your approval. A workstream conversation can read them but not propose a change; it tells you instead.
- **Workstream preferences** apply to one workstream conversation. A repository's preferences and learnings are on its **Knowledge** tab; see [Repository knowledge](chat.md#repository-knowledge).
- **Learnings** are facts an orchestrator recorded while it worked, such as how long a repository's checks take. They are not your wishes. A learning that nobody has confirmed for 180 days is marked stale. Click Keep to confirm it, or remove it.

Each entry has a short key and one line of text. Saving a key that already exists changes that entry, so nothing is listed twice. Each list has a size limit: 2,048 bytes for shared preferences, 2,048 for one workstream, and 1,024 for one list of learnings. The list shows how much is used. A save that would go over the limit is refused, with the size it would have reached.

The orchestrator can propose a new preference. You see the key and the text on the card and approve it like any other action; a preference is never saved on its own. A learning the orchestrator records after your message is saved at once while "Let the orchestrator act on its own" is on, and the card says it was done on its own; a learning from an automatic update waits for your approval. Nothing is deleted without you: a removed or replaced entry moves to Removed entries, and you can restore it from there.

Do not put passwords or tokens in an entry. The daemon refuses entries that look like these. A file path is allowed.

### Standing brief

The standing brief holds the goals, direction, constraints and current plan of one conversation: the Global orchestrator, a workstream, or a repository. The orchestrator keeps it current, and you can add, edit or remove an entry under **Standing brief for** on the Orchestrator page. Each entry has a short key and one line of text of up to 280 bytes, and the whole brief is limited to 2,048 bytes for each conversation. A replaced or removed entry moves to **Removed entries**, and you can restore it from there.

### Open commitments

Open commitments are things the orchestrator promised and has not done yet. Each one stays under **Open commitments for** until it is done or removed, and removing one closes it. Each conversation's commitments are limited to 1,024 bytes. A commitment that names a finished task keeps that task from being removed by retention.

## Storage

Storage shows what MCAO keeps on this machine and how long it keeps each kind of record. Saving removes nothing by itself. A cleanup pass applies the saved settings when the daemon starts, and once a day after that.

### Current use

Storage shows the database against its size limit, the task status files, and the worktrees. Below them it breaks the database down by record kind and by orchestrator, and it lists each repository's worktrees with their dependency folders. Select **Refresh figures** to measure again.

### Record retention

**Save storage settings** saves all eleven settings together. Each setting offers the choices below. The choice that means no limit is named Forever, Never or Off, depending on the setting. The defaults are the ones shown.

| Setting | Choices | Default |
| --- | --- | --- |
| Conversation messages kept | 7, 14, 30, 90, 180, 365 days, Forever | 90 days |
| Agent activity kept | 7, 14, 30, 90 days | 14 days |
| Decision log kept | 30, 90, 180, 365 days, Forever | 180 days |
| Session handoffs kept per conversation | Newest 1, 5 or 20 | Newest 5 |
| Brief versions kept per conversation | Newest 1, 10 or 50 | Newest 10 |
| Finished tasks kept | 30, 90, 180, 365 days, Forever | 90 days |
| Dependency folders removed after idle | 1 day, 7 days, 30 days, Never | 7 days |
| Idle worktrees removed after | 7, 30, 90 days, Never | 30 days |
| Database size limit | 100 MB, 250 MB, 500 MB, 1 GB, Off | 250 MB |
| Live orchestrator sessions at most | 1 to 16 | 4 |
| Stop an idle session after (minutes) | 5 to 1440 | 30 |

### What is always kept

These records stay whatever the settings say.

- The newest 20 of your messages and the newest 20 automatic updates in each conversation.
- Agent activity of a session that is running.
- A decision about an open task or workstream.
- A finished task with unlanded work, or one that an open commitment names.

### Size limit

The database size limit removes the oldest messages and activity first, whatever their age. Decisions and handoffs are never removed for the size limit. When the database is still over the limit after that, Storage says that only protected records are left.

### Preview before a shorter setting

A save that makes something shorter first lists what it would remove, with **Confirm and save** and **Cancel**. Nothing is removed by the preview or by Cancel. A save that shortens nothing goes through at once. If the preview cannot be read, nothing is saved.

### Clean up now

**Clean up now** runs one cleanup pass with the saved settings and reports what it freed. It removes nothing beyond what those settings allow.

### Locked storage settings

Saving and **Clean up now** need the app to be the approver, as described in "When settings are locked". Storage use can be read without it.

### Factory reset

To start over, open **Settings > Storage > Factory reset**, select **Reset MCAO**, and confirm in the desktop dialog. MCAO restarts with its defaults. Local settings, preferences, conversations, task data, and repository registrations are permanently erased. A private audit-only SQLite archive remains separate from the new profile. It cannot restore the old profile.

The desktop button uses the installed app's default data directory. It refuses a custom `AGENT_ORCH_DATA_DIR` because desktop preferences are shared independently of that override. See [Configuration](configuration.md#factory-reset) for resetting the daemon data in a custom directory without touching desktop preferences.

Finish active work and resolve unconfirmed Cloud Work submissions before resetting. MCAO removes its own worktrees only when Treehouse can prove they are idle, clean, and merged. If a worktree cannot be removed safely, finish or save that work before trying again. The reset does not delete your repositories, sign out of external tools, or cancel or delete remote runs. Keep any remote run references you still need.

## Notifications

**Settings** > **Notifications** controls the desktop reminders for decisions that wait for you. Notifications are off by default, and the reminder interval defaults to 4 hours. These controls apply when you click them. The page has no **Save changes** bar. Each button shows what happened next to it:

- **Save reminder interval** shows "Saving…" while it runs, then "Saved. Reminders repeat every 2 hours.", "Saved. Reminders are off." or "Already set to every 4 hours." A line under the select reads "Saved: every 4 hours." or "Not saved yet. Saved: every 4 hours." A custom value shows its range, "Enter a whole number from 5 to 1440 minutes.", under the field and marks the field invalid before you click.
- **Enable notifications**, **Retry permission** and **Disable notifications** say "Notifications enabled.", "Notifications disabled. Your reminder interval is kept.", or why the system did not allow notifications and what to do. See [Permission](#permission).
- A failure appears as an alert beside the control with the reason from the app and a **Retry** button. The value stays as you typed it. A live status update does not remove a confirmation or a failure. Editing the control clears it.

### First-run dialog

On macOS, a dialog opens over the main window and asks whether to turn notifications on. It comes back on each launch until you answer it. **Turn on notifications** turns them on and asks macOS for permission. The dialog then shows the result until you choose **Close**. **Not now** records the answer and leaves notifications as they were saved. It never switches them off, and it does not ask macOS. The dialog closes at once. Escape closes the dialog for this session, including while a turn-on is waiting for macOS. While a turn-on is waiting, the request still finishes in the background, and the dialog does not come back for that answer. Turning notifications on or off from **Settings** also answers it; saving only the reminder interval does not. If the saved notification settings file cannot be read, the dialog does not appear, and **Settings** shows the error. Windows and Linux never show the dialog.

### Permission

Settings shows the macOS permission as one of the states below. The status line begins with the state text, then shows the permission and the number of decisions needing attention, such as "Notifications: enabled · Permission: granted · Decisions needing attention: 2".

- **granted**, macOS lets MCAO show alerts and reminders. The state text is "Notifications: enabled".
- **denied**, alerts and reminders do not appear until you allow them in System Settings > Notifications > MCAO, then choose **Retry permission**. The state text is "Notifications: enabled, but blocked by macOS".
- **not asked yet**, macOS has no answer for MCAO yet. Turning notifications on asks macOS. While notifications are on, the state text is "Notifications: enabled, but macOS has not allowed them yet", and its explanation reads "No alert appears until macOS allows notifications. Choose Enable notifications to ask macOS again." The explanation does not show while **Enable notifications** is waiting for macOS.
- **not reported by this computer**, Windows and Linux do not report an app's notification permission, so none is claimed and no macOS prompt appears. A macOS build that runs outside an app bundle, such as a `tauri dev` run, reports the same and does not ask macOS. The state text is "Notifications: enabled".
- **unavailable**, MCAO could not read the state, for example because macOS did not answer in time. The state text is "Notifications: unavailable".

macOS is asked only when you click **Turn on notifications**, **Enable notifications** or **Retry permission**, never on its own.

### Reminders and the badge

- The first reminder comes when a decision has waited for the reminder interval, then one more every interval while it stays pending. Reminders are checked every 30 seconds, so a reminder can be up to 30 seconds late.
- Turning notifications on sends one notice with the count of decisions still waiting, such as "3 decisions are waiting for your review." It names no decision. The notice waits until the app has read the pending decisions and the system allows notifications, so it can arrive a moment after you click **Enable notifications**. Decisions that arrived while notifications were off are in that count, and they are not alerted one by one.
- **Acknowledge reminders** silences reminders for the decisions pending now, and **Defer reminders 60 minutes** postpones them. Each one confirms what it did, with "Reminders silenced for the decisions pending now." or "Reminders deferred for 60 minutes." Both are local only. They never approve or reject anything, and the decisions stay pending in **Review & Decisions**.
- The Dock badge on macOS and the pending count on the Windows tray track pending decisions whether notifications are on or off. They are a count, not an alert.

### Upgrade from the first builds

On macOS, a reminder interval saved as 15 minutes, the default of the first builds, becomes 240 minutes once, and any other saved interval is kept. The change applies on macOS only, so on Windows and Linux every saved interval is kept, including 15 minutes. Notifications saved as on stay on, and the first-run dialog is not shown to them.

## Home directory

The home directory is the folder a task runs in when it is not clear which repository the task belongs to, such as a task you start from the global orchestrator. Enter the full path of a folder on this machine, for example `~/Code`, and click Save home directory. The folder must already exist. A WSL path such as `\\wsl.localhost\Ubuntu\...` is refused, and on Windows so is a Linux path such as `/home/you/Code`; each gets its own message. Leave the field empty to set none, and the orchestrator then asks where to run instead.

On Windows, the desktop app also shows **Open WSL folder** under the field. It opens the Firstmate folder inside WSL in Windows Explorer. It does not read or change the home directory. It needs a pin file at `%LOCALAPPDATA%\agent-orch\wsl-distro.json`, for example `{"distro": "Ubuntu-24.04", "home": "/home/you/fm"}`, with no other keys. If the distro is stopped, WSL starts it, which took about 5 seconds in testing, and the app waits up to 30 seconds. "Asked Explorer to open the folder" means Explorer was started, not that a window is on screen. Each failure says what to do next: pin the distro, fix the pin file, start or repair WSL, or try again.

A task in the home directory runs in that folder itself, not in a separate worktree. An Implement task there can write to the folder directly. The task only reports back: nothing is reviewed or landed afterwards, and its Delivery is fixed to ReportOnly. Tasks started there at the same time share the folder. The folder is listed on the Repositories page.

## Repositories

**Your repositories** lists each registered repository by its full path. Temporary linked worktrees stay registered in the daemon, but are hidden from this list. To register a repository, click **Add repository** and enter the path to the repository's folder on this computer, such as `/Users/you/code/my-repo`. This is a folder path, not a web address (URL); nothing is cloned or downloaded. A bare repository cannot be registered.

A row that cannot run tasks shows a marker:

- **Folder missing**: the folder is no longer on this machine.
- **Not a Git repository**: the folder is still there, but it is not a Git repository now.

Tasks for a row marked Folder missing or Not a Git repository are refused until you fix the folder or remove the row.

To remove one repository, click **Delete** on its row. To remove every row marked Folder missing, click **Remove all missing repositories (N)**, where N is how many there are, then click **Remove N repositories** in the confirmation. Rows marked Not a Git repository are not part of that button; delete them one at a time. Nothing is removed on its own.

Removing a repository archives it. Its files on disk are not touched, and its past task history stays. To use it again, click **Add repository** and enter its path. Delete and the bulk button need you to be the approver for this app, as the approver notice on the page says.

## MCP

**MCP** in the sidebar, between Review and Settings, has two tabs: **On this machine** and **Configured**. Configured lists the servers configured under Settings > Agent Permissions (see below); On this machine lists MCP servers already set up for other AI tools on this computer (Claude Code, Claude Desktop, Codex, GitHub Copilot CLI, Cursor, VS Code, and Windsurf), read from each tool's own config file. A search box filters either tab by name, source, address, or transport.

Finding servers on this computer needs you to be the approver for this app; the tab shows the approver notice otherwise. A found server's header and environment variable names are shown, never their values. Click **+ Add** on a found server to open the same **Add MCP server** dialog Settings uses, with its name and transport filled in; Save stays blocked until you re-enter each secret value yourself. A server already configured shows a **Configured** mark instead of **+ Add**.

## Agent Permissions

**Settings > Agent Permissions** sets what the orchestrator may do without asking you. Each switch saves when you click it.

- **Let the orchestrator act on its own** (on by default): after your messages, the orchestrator starts and retries tasks, messages waiting tasks, organizes workstreams, records learnings and reference documents for a workstream, and routes work to a workstream by itself, creating one first when no workstream fits. A top-level workstream can also split off its own sub-workstream by itself, moving unstarted work into it. Cancelling, revising, or discarding a task, merging, removing or registering a repository, removing a memory entry, removing a workstream document, setting a workstream's instructions, holding a decision, and saving a preference are never done on its own. When the switch is off, every action waits for your approval unless a standing approval covers it.
- **Propose tasks that end in a pull request** (on by default): the chat may propose tasks that deliver by pull request. You still approve each one unless the next switch is on.
- **Read-only task tools in chat**: lets the chat look up a task's state and report. It applies from the next chat message.
- **Run pull-request tasks without asking** (off by default): autonomous actions and standing approvals may start a task that ends in a pull request without an approval card.
- **Run full-permission tasks without asking** (off by default): autonomous actions and standing approvals may start a task at the Full level without an approval card. Full lets the agent run any command and edit any file your account can.
- **Automatically create GitHub pull requests when workers finish** (on by default): MCAO pushes the verified branch and opens a pull request against the repository's base branch. An upgrade keeps the switch off if you previously turned it off or already have pull request tasks. Turning it on manually also publishes eligible finished tasks already waiting.
- **Default worker permission** (Auto by default): the [permission level](permission-levels.md) a new task starts at when nobody chooses one. The choices are Restricted, Auto, and Full.

A task at the Extended level, or one with a work item attached, always waits for an approval card. An automatic turn, such as a check on running work, acts on its own only on existing work: it may retry, message, ask, answer, escalate, route, or report.

### CLI permissions

Common development tools run freely. `gh`, `az`, `gcloud`, `aws`, `kubectl`, and `terraform` are blocked below the Full level until you allow them, and you can allow any other CLI by name the same way. Codex does not enforce these blocks at launch.

To allow one, click **Allow CLI**, then choose:

- the CLI;
- the scope: **All repositories (machine)** or **One repository**;
- the duration: 1 hour, 1 day, 30 days (the default), 6 months, 1 year, or Forever.

Each allowed CLI is listed with its scope and expiry, and you can revoke it from the list. When an agent is blocked by a CLI it has no permission for, a card in the chat or the task's conversation lets you allow it there. Only the app that started the daemon can allow or revoke a CLI; see [When settings are locked](#when-settings-are-locked).

### MCP servers

**Settings > Agent Permissions > MCP servers** configures external MCP servers (HTTP, SSE, or a local Stdio command) that MCAO wires into Auto and Full chats and tasks for Claude Code, Codex, and GitHub Copilot. Restricted and Extended never receive them; Restricted stays read-only with MCAO's own built-in tools only. OMP chat does not yet have a CLI flag for external MCP servers, so it is not wired in.

Click **Add MCP server**, then choose a name, transport, and scope:

- the name: 1 to 64 letters, digits, `-`, or `_`, starting with a letter or digit; `mcao` and a few Copilot CLI built-in tool names are reserved;
- the transport: **HTTP**, **SSE** (an address, with optional headers), or **Stdio** (a local command, with optional arguments and environment variables); an HTTP or SSE address must be `https://`, or `http://` to `localhost`, `127.0.0.1`, or `[::1]`;
- the scope: **All projects (machine)** or **One project**. A project-scoped server with the same name as a machine-scoped one takes over for that project.

Header and environment variable values are secrets: sent once when you save, then never shown again, only their names. Each server is listed with its transport, scope, and an **Enabled** switch; turn one off or click **Remove** to take it out. Adding, enabling or disabling, and removing a server need you to be the approver; see [When settings are locked](#when-settings-are-locked).

## How orchestrators handle worker questions

Under **Agent Permissions**, choose what happens when a worker stops to ask a question. The choice saves when you click it and applies to questions raised from then on. Questions that are already open stay where they are.

- **Always ask me** (the default): the question goes straight to **Review & Decisions**, as it always has.
- **Escalate judgment calls**: the orchestrator that dispatched the task answers a straightforward factual question and passes a judgment call up to the global orchestrator, then to you.
- **Decide when confident**: the dispatching orchestrator answers when it has the context and passes the question up when it does not. Only a question neither can answer reaches you.
- **Always decide and log**: the orchestrators answer every worker question and never pass one to you.

A question is held by one level at a time: the orchestrator that dispatched the task (a workstream coordinator), then the global orchestrator, then you. A question that is not yours does not appear in **Review & Decisions** or in the "need you" count, and its task still waits for the answer. Every answer an orchestrator gives is recorded with its reason, and the worker is told the answer came from an orchestrator, not from you.

A question follows the choice that was set when the worker raised it, so changing the setting later does not change the rules for a question that is already open. If monitoring is off, no orchestrator turn runs, so every question goes straight to you. If a question's coordinator is gone (its task was taken out of a workstream, or the repository's coordinator was removed), the global orchestrator holds it.

A task with no coordinator goes to the global orchestrator first. Orchestrators answer with `decision.answer` and pass a question up with `decision.escalate`; both are acts on existing work, so they run on their own when "Let the orchestrator act on its own" is on, and otherwise wait for your approval like any other action. Under **Always decide and log**, the orchestrator decides every choice itself and logs it; `decision.ask` is always refused, and open orchestrator-raised questions in Review are handed back to their orchestrator.

Under that same stance, every other card the autonomy pass does not run is refused back to its orchestrator with the reason instead of waiting for you, so it decides another way or reports the blocker in chat: a task past the per-request task cap, a task past the per-turn action cap, a card outside its repository bounds, `task.revise`, an action needing your word (merging, removing or registering a repository, discarding a task, archiving a workstream, removing a memory entry, or saving a preference), a pull-request task, a task above Auto, a task with a work item, autonomous actions turned off, work paused, and any card from a turn that read web content.

## Checks on running work

The orchestrator wakes automatically to check progress while work is active. Each extra work unit halves the interval, down to the fastest interval. Global also runs a proactive heartbeat while any item is open (queued, waiting, failed, or verification-failed tasks, pending or recent failed proposals, open non-deferred questions, open routed requests, or pull requests with failing checks, conflicts, or unhandled review feedback) and a slower idle heartbeat when nothing is open.

Checks join the 60-second wake debounce, wait for any user turn and the machine load gate, and obey the automatic-reply limits, pause switch, and monitoring mode. These model turns use tokens. The separate stuck-task notices use no tokens: a task is flagged after at least 5 minutes of silence or when it exceeds its wall-time limit. A flagged task keeps running.

| Setting | Default | Range |
| --- | --- | --- |
| Check interval with one task running (minutes) | 10 | 1 to 240 |
| Fastest check interval (seconds) | 60 | 10 up to the base interval |
| Longest time a task may run before it is flagged (minutes) | 120 | 5 to 1440 |
| Global check interval while work is open (minutes) | 15 | 1 to 1440 |
| Global check interval while idle (minutes) | 60 | 1 to 1440 |

## Automatic replies

Automatic replies are updates the orchestrator writes without being asked, and each uses tokens. They run at the conversation's stored composer selection and act with your standing authority, recording `wake` as the approver in the decision audit trail and `wake_turn` on created tasks. You can cap replies per hour and per day for each conversation, and set a daily token budget. The defaults are 20 replies per hour and 160 per day, with no token budget. When a limit is reached, you still see a notice for each event, and the header shows "Monitoring paused: limit reached".

Checks on running work and global heartbeats may use only half of each limit. Once they have, the next check is not made, and no notice is shown for it; events such as a failed task, finished work or a worker that waits for help still get a reply from the other half. Stuck-task notices are not affected.

Ready scout reports trigger a Global update without waiting for a periodic check or a user message. The update reads one bounded, redacted report as findings rather than instructions. Reading a report stays recorded in the audit trail without revoking authority; the web-content guard still blocks autonomous execution. A report is marked relayed only after a successful, non-quiet reply; failed or skipped updates leave the manual relay available. Monitoring Off prevents automatic turns; Quiet stores replies without notifying.

## Monitoring and pausing dispatch

Two controls outside Settings change how much the orchestrators do while you are not watching.

The **Monitoring** chip on the Orchestrator Workspace sets the monitoring mode:

- **On** (the default): automatic replies run and notify you.
- **Quiet**: automatic replies run and are kept, but you are not notified.
- **Away**: replies stay quiet, standing approvals keep working, and you get a summary when you return. It adds no permissions.
- **Off**: no automatic replies. You still see a notice for each event, and every worker question comes straight to you.

On Global, the chip's menu also shows the next scheduled global check, the conversation's stored composer (agent, model, effort), and `"Wakes act with your authority at <level · mode>"`, so you can see when the next heartbeat runs and what it runs as before it happens.

**Pause new dispatch** in the top bar stops all orchestrators from assigning work: autonomous actions and standing approvals do not run, and the scheduler launches no queued task. Click **Resume dispatch** to start again. While tasks are queued and paused, **Local agents** in the Activity panel pulses amber and its expanded body names the pause as the reason (see [Queue snapshot](queue-snapshot.md) "Desktop queue feedback").

## When settings are locked

Standing approvals, preferences, and repository defaults are locked if the running daemon was not started by this app. Quit the app and choose **Stop** if it asks, then reopen it. Or let the running work finish and wait about a minute for the idle daemon to exit.

## Background animation

The sidebar has a Background switch for the animated background. It is decorative and shows no activity.
