# DPES-1250 chat images: manual test runbook (macOS and Windows)

Status: **NOT RUN.** The manual macOS and Windows runs are still owed. No row below has been observed. Record each row as `PASS` (you saw the expected result), `FAIL` (say what you saw), or `BLOCKED` (name the missing prerequisite). Never write `PASS` for a row you did not run.

| Item | Value |
|---|---|
| Build | Desktop app built from the PR head commit: `<sha>` |
| Daemon | The daemon from the same commit, with an isolated data directory that is not your everyday one |
| Agents | Claude Code (installed and signed in); Codex CLI 0.171.0 (signed in); OMP (installed, with a model); GitHub Copilot (optional) |
| Test images | `small.png` (a solid colour, about 200 KB); `shot.jpg` (a real screenshot saved as JPEG); `large.png` (a real screenshot of about 2.5 MB); `notes.txt` renamed to `fake.png` |

## 1. Rules

1. Use a fresh conversation for each row unless the row says otherwise.
2. Do not put real repository data, credentials, or personal data in the test conversation or in the images.
3. Keep every screenshot and console capture. Name them `<row>-<platform>-<step>.png` and store them in `docs/evidence/manual-tests/DPES-1250-chat-images/`.
4. When you finish, stop the daemon you started and delete its isolated data directory.

## 2. Rows (run each row on macOS and on Windows 11)

### C-01 Paste a screenshot into the composer

- Steps: Copy a screenshot to the clipboard (macOS: Cmd+Ctrl+Shift+4; Windows: Win+Shift+S). Click the workspace composer and press Cmd+V (Windows: Ctrl+V).
- Expected: A thumbnail appears above the composer with a `Remove <name>` button. Pasting plain text still inserts text and stages nothing.

### C-02 Remove a staged thumbnail

- Steps: Press `Remove <name>` on the thumbnail from C-01.
- Expected: The thumbnail disappears. The composer still sends text.

### C-03 Attach through the picker

- Steps: Click "Attach files" and choose `small.png`. Then stage three more images, one at a time.
- Expected: One thumbnail per image. The fourth image is refused with a message that a message takes at most 3 images, and nothing new is staged.

### C-04 Send text with an image (Claude Code)

- Steps: Choose Claude Code. Stage `small.png`, type "What is in this image?", and send.
- Expected: The sent message shows the text and, beneath it, an inline image with the alt text "Attached image 1". The composer clears. The agent's reply describes the image. Record the reply.

### C-05 Send an image alone (Claude Code)

- Steps: Choose Claude Code. Stage `shot.jpg`, leave the text empty, and send.
- Expected: A message with only the image. The agent's reply mentions something visible in the screenshot.

### C-06 Codex receives the image

- Steps: Choose Codex. Stage `small.png`, type "What single colour is this? One word.", and send.
- Expected: The reply names the colour of `small.png`. Record the exact reply.

### C-07 OMP and a large image

- Steps: Choose OMP. Stage `large.png`, type "Describe it in one sentence.", and send.
- Expected: A reply that describes the image. If the reply is missing or the turn fails, record the exact text the app shows. This row answers the open question in the PR's Reviewer Focus about OMP's frame size limit.

### C-08 GitHub Copilot (only if installed)

- Steps: Choose GitHub Copilot. Stage `small.png` and send.
- Expected: Either a reply that describes the image, or the refusal "GitHub Copilot takes images only in a chat session…" under the composer, with the image still staged and removable. Record which one you saw.

### C-09 Refusal state for an agent that cannot take the image

- Steps: Choose GitHub Copilot at the default permission level with its read-only tools offered. A Copilot turn with read-only tools runs one-shot, and the daemon refuses its images there. Stage `small.png` and send. If this combination cannot be set in the app, record `BLOCKED` with what you tried.
- Expected: Nothing is sent. The daemon's refusal shows under the composer in plain words, ending "Remove the images or choose another agent." The image stays staged. "Remove" clears it, and a text-only send then succeeds.

### C-10 Inline after a history reload

- Steps: In conversation A, send `small.png` with some text. Switch to another conversation, then switch back to A.
- Expected: The image is still shown inline under its message.

### C-11 Still shown after a restart

- Steps: Quit the app: Cmd+Q on macOS (or the app menu's Quit, or Dock > Quit), or close the last window on Windows. If the app asks about running work, choose Stop, which shuts the daemon down. Start the app again, which starts the daemon, and open conversation A.
- Expected: The image is shown inline under its message. The app loads the bytes from the daemon again.

### C-12 No Content Security Policy violations

- Steps: Use a debug build of the bundled app (`npm run tauri -- build --debug`), where Tauri enables developer tools by default. A release build has no developer tools, because this repo does not enable Tauri's devtools feature; if you can only run a release build, record C-12 as BLOCKED. Open the developer tools with the platform shortcut (macOS: Cmd+Option+I; Windows: Ctrl+Shift+I or F12) and open the Console tab. Run C-04 through C-11 with it open. Filter the console for "Content Security Policy" or "violates".
- Expected: No CSP violation messages. Keep one console capture per platform.

### C-13 Task window pictures (OMP)

- Steps: Open the task window of an OMP task that is waiting for a reply. Paste `small.png` into its reply box, type "Describe it.", and send. Then open the task window of a Codex task and look at its reply box. Then stage a picture in a task that is running, and read the reply box.
- Expected: The OMP reply box shows a `Remove small.png` thumbnail, and the sent message shows the text with the picture inline under it. The Codex reply box offers no attach control. The running task's reply box says that pictures send when the agent is waiting, and its Queue button is disabled. After a restart or a window reopen the picture is not shown: task messages are not read back from the daemon yet, so the restart check of C-11 does not apply to task windows.

## 3. Windows only

- Run C-01 once with a screenshot copied from Snipping Tool, and once with an image file copied from File Explorer.
- Run C-03 through the Windows file picker.
- Record the WebView2 Runtime version from Windows Settings > Apps > Installed apps: find the Microsoft Edge WebView2 Runtime entry and write down its version.

## 4. Results

| Row | macOS | Windows | What was observed, or why BLOCKED |
|---|---|---|---|
| C-01 | NOT RUN | NOT RUN | |
| C-02 | NOT RUN | NOT RUN | |
| C-03 | NOT RUN | NOT RUN | |
| C-04 | NOT RUN | NOT RUN | |
| C-05 | NOT RUN | NOT RUN | |
| C-06 | NOT RUN | NOT RUN | |
| C-07 | NOT RUN | NOT RUN | |
| C-08 | NOT RUN | NOT RUN | |
| C-09 | NOT RUN | NOT RUN | |
| C-10 | NOT RUN | NOT RUN | |
| C-11 | NOT RUN | NOT RUN | |
| C-12 | NOT RUN | NOT RUN | |
| C-13 | NOT RUN | NOT RUN | |
