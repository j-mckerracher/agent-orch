# Smoke test runner prompt

This file holds a short smoke test of the basic actions of the desktop app: launch, navigation, repositories, chat, skills, the message box, tasks, review, settings, and failure handling. Paste the prompt below, unchanged, into a fresh AI agent that has computer use and a terminal on a Mac. It tests the newest build of a GitHub ref, built and opened by [`scripts/smoke/github-instance.sh`](../../scripts/smoke/github-instance.sh).

It is shorter than the full suite. For a release check, also run the full suite with [RUNNER.md](RUNNER.md).

## Before you paste the prompt

- **The run spends money.** It uses real Codex turns and task runs on your own Codex sign-in, about 12 chat turns and 6 task runs.
- The machine needs a checkout of this repository, `gh` signed in with read access to it, the build tools in [Build from source](../build-from-source.md), and the `codex` CLI installed and signed in.
- The smoke build has its own identifier and its own data, so it can run while the installed app is open. The prompt never touches the installed app.
- Fill in the values at the top of the prompt. The agent and model default to Codex with GPT-6 Luna. Change them only if that model is not offered.

## The prompt

````text
You are running a manual smoke test of the MCAO desktop app through its UI, using computer use.
You have a terminal at the root of a checkout of the motif-mcao repository. Use the terminal only
where a step gives you a command. Run the tests one at a time, in order.

=== VALUES FOR THIS RUN (the user fills these in) ===
- Ref to test: <branch, tag or commit; leave empty for the default branch>
- Harness and model: Codex, GPT-6 Luna

=== FIXED REQUIREMENTS ===
- App under test: only the app that scripts/smoke/github-instance.sh builds and opens. It carries
  the identifier com.agent-orch.desktop.smoke and starts on an empty data folder. Never test any
  other MCAO window, a dev build (tauri dev), or a build you made another way.
- Agent: the harness and model above, for chat and for tasks. Leave effort at its default. If they
  are not offered, stop and mark every test BLOCKED with the reason the app shows.
- Do not change files in the repository. Do not quit or click any other MCAO window.
- Do not install tools or change Rust or Node versions. If the build fails, report it. Do not fix it.
- Delete only files and folders that this run created and recorded below.

=== STEP 0: BUILD AND LAUNCH ===
0.1 Run df -h /. If less than 30G is free, stop and report it.
0.2 Run this, with <ref> replaced by the ref to test or removed when it is empty. Wait up to 60
    minutes:
      set -o pipefail; scripts/smoke/github-instance.sh <ref> 2>&1 | tee /tmp/mcao-smoke-build.log; echo "SCRIPT_EXIT=$?"
    If SCRIPT_EXIT is not 0, stop. Report the last 30 lines of /tmp/mcao-smoke-build.log, and
    mark every test BLOCKED with the reason "build script failed".
    Otherwise, record from the output:
      - "Building <ref> at <sha>": the commit under test, as SHA.
      - "The app is starting on <dir> (log: ...)": the data folder, as DATA_DIR.
0.3 Run:
      APP="${CARGO_TARGET_DIR:-$HOME/cargo-target/motif-mcao}/release/bundle/macos/MCAO.app"
      echo "$APP"
      /usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$APP/Contents/Info.plist"
      /usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$APP/Contents/Info.plist"
    Record the first line as APP. The identifier must be com.agent-orch.desktop.smoke; if it is
    not, stop and mark every test BLOCKED. Record the version as TEST_VERSION.
0.4 Find the test window. Another MCAO app may be open, and both windows may be named "MCAO".
    The test window belongs to the app with the identifier com.agent-orch.desktop.smoke, and its
    bottom-left corner shows "v<TEST_VERSION>". Confirm both before you click anything in it.
    If no such window appears within 2 minutes:
      a. Ask the user to quit the other MCAO app. Do not quit it yourself.
      b. Open the test app again:
           open -n "<APP>" --env AGENT_ORCH_DATA_DIR=<DATA_DIR>
         and look again for up to 2 minutes.
      c. If you still cannot find it, stop and mark every test BLOCKED with the reason "test
         window not controllable". Report every MCAO window you could see.
0.5 To relaunch later: quit the test window with Cmd+Q, wait 2 minutes, then run the open command
    from 0.4b. Never run github-instance.sh again during the run: it empties DATA_DIR.

=== STEP 1: TEST FIXTURES (terminal) ===
1.1 Make a new, empty folder for this run, and a test repository and attachment in it:
      F=$(mktemp -d "$HOME/mcao-smoke.XXXXXXXX") && echo "F=$F"
      mkdir "$F/proj" && cd "$F/proj" && git init -q -b main \
        && printf '# smoke-project\n' > README.md && git add README.md \
        && git -c user.name=smoke -c user.email=smoke@example.invalid commit -qm init
      printf 'ATTACH-MARKER-55K\n' > "$F/smoke-attachment.txt"
    Record F. Record PROJ as the full path of $F/proj.
1.2 Check for an existing test skill:
      test -e ~/.agents/skills/smoke-check && echo EXISTS || echo ABSENT
    If it prints EXISTS, do not create or delete that folder. Record SKILL_CREATED=no, and mark
    K1 to K5 BLOCKED with the reason "smoke-check skill already exists".
    If it prints ABSENT, record SKILL_CREATED=yes and run:
      mkdir -p ~/.agents/skills/smoke-check && cat > ~/.agents/skills/smoke-check/SKILL.md <<'EOF'
      ---
      name: smoke-check
      description: Smoke test skill. Replies with a fixed marker.
      ---
      Reply with exactly the word SKILL-RAN-7Q4 and nothing else. Do not use tools.
      EOF

=== RULES ===
1. Find controls by their exact label. Take a screenshot after every click that opens a page,
   dialog or menu. Save screenshots in $F/shots/ as <TEST-ID>.png.
2. Type text in backticks exactly as shown, without the backticks.
3. Click Create task, send, Approve and Reject once. Do not click again because the app is slow.
4. Waits: 30 s for a screen change, 4 min for a chat reply, 15 min for a task to finish. Check
   the screen every 15 s.
5. Results: PASS (the expected result appeared), FAIL (the app showed a wrong result: save a
   screenshot and quote what you saw), BLOCKED (a precondition was missing, or nothing happened
   in the time limit). If a named control does not exist, the test FAILs; record what you saw.
6. If any page shows "Fixture data", stop. Results from fixture mode do not count.
7. Judge only app facts: states, labels, cards and lists. Judge the model's text only where a
   step asks for an exact marker word.
8. If a notifications dialog appears, click "Not now".

=== TESTS ===
L1 App opens. PASS: the sidebar shows Workspace, Repositories, Local agents, Cloud agents, Skills,
   Review, MCP and Settings; the bottom-left shows v<TEST_VERSION>; no connection error shows.
L2 Click Repositories. PASS: a list or an empty-state message shows. It is not blank and does
   not keep loading.
N1 Click each sidebar item from L1 in order. PASS: each opens its own page, marks its sidebar
   item as current, and shows no error.

P1 Open Settings, then its Repositories page, and click "Add repository". In "Repository folder
   on this computer", type PROJ. Click "Register repository".
   PASS: "Repository registered." appears, and proj is listed.
P2 Click "Add repository", type `https://example.invalid/x.git`, and click "Register repository".
   PASS: an error asks for a folder on this computer, and nothing is added. Close the dialog.
P3 Click Repositories in the sidebar, then proj. PASS: the repository page has a "New task" button.

C1 In Workspace, choose "Global orchestrator" in the target picker. Open the "Model settings"
   chip. Choose the harness and model from the values above. Leave Effort and the permission
   level at their defaults. Close the panel. Type `Reply with exactly: CHAT-OK` and click the
   round send button.
   PASS: your message shows once, an activity block shows, and a reply containing CHAT-OK arrives.
C2 Open Repositories, come back to Workspace, and open Model settings again.
   PASS: it still shows the harness and model you chose.
C3 Click "+ New workstream" (in the sidebar workstream list or on the workstreams page). Name it
   `smoke-ws`, choose proj as its repository, and create it. Choose smoke-ws in the target picker.
   The header reads "Talking to:" and smoke-ws. Choose the same harness and model as in C1. Send
   `Reply with exactly: WS-OK. Do not start tasks.` Switch to Global, then back to smoke-ws.
   PASS: WS-OK shows in the smoke-ws conversation only.

K1 With Global chosen, type `/smo` and do not send. PASS: a "Skills" list shows /smoke-check.
K2 Press Tab. The box reads "/smoke-check ". Type `go` and send.
   PASS: the reply is SKILL-RAN-7Q4. FAIL: the reply ignores the skill or asks what it is.
K3 Type the whole message `/smoke-check go` without the list, and send.
   PASS: the reply is SKILL-RAN-7Q4.
K4 Send `/no-such-skill reply with UNKNOWN-OK`.
   PASS: a normal reply shows, with no error and no SKILL-RAN-7Q4.
(K5 runs after T1.)

M1 Type `line1`, press Shift+Enter, type `line2`, press Enter.
   PASS: one message is sent, with two lines.
M2 Click "Attach", choose $F/smoke-attachment.txt, and check that a chip shows its name and size.
   Send `What marker is in the attached file? Reply with only the marker.`
   PASS: the reply is ATTACH-MARKER-55K.
M3 Attach the file again and click the chip's "×". PASS: the chip goes away. Clear the box.
M4 Send `Count slowly from 1 to 200, one number per line.` While the reply runs, click "Stop".
   PASS: the reply stops within 30 s, Stop goes away, and the message box works again.
M5 Click into the empty message box and press the Up arrow.
   PASS: your last sent message shows. Clear the box.

T1 Open Repositories, then proj, and click "New task". Objective:
   `Read README.md and report its first line. Change no file.`
   Kind Investigate, Agent codex, Delivery ReportOnly. Click "Create task".
   PASS: the task goes Queued, Running, Succeeded, and its report contains "# smoke-project".
K5 Open Local agents, then the T1 task, on its Chat tab. Send `/smoke-check go`.
   PASS: the worker's reply or report contains SKILL-RAN-7Q4.
T2 Click "New task". Objective:
   `Add the line 'Manual test line.' at the end of README.md. Change no other file.`
   Kind Implement, Agent codex, Delivery LocalReview. Click "Create task".
   PASS: the task reaches Verifying or waits for review. Then run
   git -C "<PROJ>" status --porcelain
   It must print nothing: the primary checkout stays unchanged.
T3 Open Local agents, then the T2 task. Open the Chat, Output, Attempts and Event feed tabs.
   PASS: each shows content or a clear empty message.
T4 Click "New task". Objective:
   `Read README.md. Do not create, change or delete any file.`
   Kind Implement, Agent codex, Delivery ReportOnly. Click "Create task".
   PASS: the task ends Failed with "The agent exited without changing any files."
   Click "Retry" on the task page. PASS: a new attempt starts.

R1 Click Review. PASS: the T2 candidate is listed, and the Review sidebar item shows a count.
R2 Open the T2 candidate. PASS: evidence and the README.md change show. Click "Reject" once.
   PASS: the item leaves the waiting list or shows the recorded decision.
R3 Create an Investigate task, Agent codex, Objective:
   `Change no file. Add the line 'needs-decision [key=readme-word] Should the README line say alpha or beta?' to the end of your status file, then end your turn.`
   Expected at the Auto level: the task ends Failed and says that a Codex task at Auto cannot be
   continued at the same level. PASS if that reason shows. If instead it shows "Waiting for a
   reply", answer `alpha` under Needs your decision in Review; PASS if the task resumes. Record
   which one you saw.

S1 Open Settings, then Agents, then "Defaults for new tasks". Set Default provider and Default
   model to the harness and model above. Click "Save changes"; it reads "Saved. New tasks use
   these defaults." Relaunch the app (0.5). PASS: both values are still set.
S2 In Settings, type `repository` in "Find a setting". PASS: "Add repository" is offered.
S3 Click "Pause new dispatch". Create the T1 task again. PASS: it stays Queued for 2 min.
   Click "Resume dispatch". PASS: it starts within 2 min.

F1 Relaunch the app (0.5). PASS: it connects, and earlier chats and tasks are still there.
F2 Quit the test window and wait 2 minutes. Run:
     open -n "<APP>" --env AGENT_ORCH_DATA_DIR=<DATA_DIR> --env AGENT_ORCH_CODEX_PROGRAM=/nonexistent/codex
   Create the T1 task again. PASS: the app says in plain words that Codex cannot be started, and
   does not show the task as Running. Then relaunch normally (0.5).

=== REPORT ===
For each test ID: PASS, FAIL or BLOCKED, and one line of notes. Then: SHA, TEST_VERSION, the
model shown, and the number of chat turns and tasks you caused. For each FAIL: the test ID, step,
expected result, seen result, and screenshot path.

=== CLEANUP (after the report) ===
1. Quit the test window with Cmd+Q and wait 2 minutes.
2. Delete only what this run made: the folder F (with proj, the attachment and the screenshots),
   /tmp/mcao-smoke-build.log, and ~/.agents/skills/smoke-check only if SKILL_CREATED=yes.
3. Leave DATA_DIR and the build cache. The next smoke run replaces DATA_DIR.
4. Report what you deleted.
````

## Notes for the person who starts the run

- The test skill goes in `~/.agents/skills`, a skill folder that Codex, Copilot and OMP all load.
- R3 has two passing outcomes because a Codex task at Auto cannot continue a waiting session at the same level ([Tasks](../tasks.md#task-states)).
- Review the report before you share it. The prompt does not commit any evidence.
