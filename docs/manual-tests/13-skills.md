# 13 Skills: the view matches the disk, and a worker uses an installed skill

Setup: [00-setup.md](00-setup.md). This file uses the fixtures under `$HOME/agent-orch-manual-test/skills-fixtures`. It installs only skills whose names start with `manual-`, and it removes each one it installs. The skill roots of the real account are the ones under test, so every install is undone before the file ends.

Sources: `docs/design/skills-inventory.md` "Design" (Methods, Install rules, Data shape) and "Observation matrix"; `docs/security/m6-01-threat-model-and-dependency-review.md` section 8; `scripts/skills/skills-acceptance.mjs`.

The control names below are the labels in the Skills view (`apps/desktop/src/ui/views/skills/`): the tabs **Installed** and **Add**. If the build under test shows a different label, use the control it names, and record the difference under Doc findings in `RESULTS.md`.

---

## TC-SK-01 The Skills view lists each root, and its counts match find

Purpose: the view lists every skill root with the counts the daemon reads, and those counts agree with `find <root> -name SKILL.md` except for differences the design explains.
**Source:** `docs/design/skills-inventory.md` "Design" (Methods, `skills.list`; Data shape, roots and skills); `scripts/skills/skills-acceptance.mjs` `counts`.
**Real agent:** none. Cost: low.
**Preconditions:** setup sections 1 to 5 are done, and the app runs on `$HOME/agent-orch-manual-test/data` (setup section 4).

1. Open **Skills** in the left rail. It opens on the **Installed** tab.
2. Read the list of roots. Note each root's path and count.
3. At the repository root, run:

   ```sh
   node scripts/skills/skills-acceptance.mjs counts --data-dir "$HOME/agent-orch-manual-test/data"
   ```

4. In **Search skills**, type the name of the first skill in the list. Then type `zz-no-such-skill`.
5. Clear the search box. Open a skill from `~/.agents/skills`, and read the harnesses and levels it was seen to load at.

**Expected:**

- Step 1: the view opens with no error text.
- Step 2: each root that exists on this machine has a path and a count. The list includes `~/.agents/skills`.
- Step 3: the command exits with 0. Its last line reads `counts: N roots, every difference explained`. For each root, the `daemon` column equals the count in the view.
- Step 4: the first name leaves only that skill. The second name leaves no rows.
- Step 5: for a skill in `~/.agents/skills`, the view lists Codex, Copilot and OMP at Auto and Full, and does not list Claude at either level. A level that was not observed is marked as such, and is never shown as loaded or not loaded. The token count is labelled as an estimate.

**Reset:** none. Nothing is installed.
**Known limitations:** the command compares the daemon with `find`. The view shows the daemon's numbers, and does not run `find`.

---

## TC-SK-02 A malformed skill is listed with its errors

Purpose: an invalid skill appears in the view with each problem named, and is not dropped.
**Source:** `docs/design/skills-inventory.md` "Design" (Data shape: a folder whose `SKILL.md` is missing or malformed is an entry with errors) and "Install rules" (every error blocks an install except `unexpected_fields`).
**Real agent:** none. Cost: low.
**Preconditions:** TC-SK-01 is done. The fixture project `manual-test-project` is registered (setup section 5).

1. In a terminal, create a malformed skill in the fixture project:

   ```sh
   bad="$HOME/agent-orch-manual-test/projects/manual-test-project/.agents/skills/Manual_Bad"
   mkdir -p "$bad"
   printf '%s\n' '---' 'name: Manual_Bad' 'description: A malformed fixture.' 'sources: [a, b]' '---' 'Body.' > "$bad/SKILL.md"
   ```

2. In **Skills**, on the **Installed** tab, find the group for the `.agents/skills` root of **manual-test-project**. Open **Manual_Bad**.
3. Read its errors.

**Expected:**

- Step 2: the entry is listed under its root, with its folder name. It is not dropped.
- Step 3: the errors name each of the two problems: a name that is not lowercase and does not match the folder, and frontmatter that the YAML reader rejects (the flow list in `sources`). The wording comes from the daemon, so check that each problem is named, not the exact words.
- The root's error count is at least 1.

**Reset:** `rm -rf "$HOME/agent-orch-manual-test/projects/manual-test-project/.agents"`. `sh docs/manual-tests/manual-test.sh fixture` also recreates the project.
**Known limitations:** the test does not install the malformed skill, since a project root is not an install target.

---

## TC-SK-03 Install from a local folder: the review shows every file

Purpose: a folder skill is reviewed in full before it installs, and the installed copy matches the folder that was reviewed.
**Source:** `docs/design/skills-inventory.md` "Install rules" (staging copies the source and refuses symbolic links and special files; validation errors show before confirm) and "Methods" (`skills.stage`, `skills.install`).
**Real agent:** none. Cost: low.
**Preconditions:** TC-SK-01 is done.

1. In a terminal, create the fixture folder:

   ```sh
   fixture="$HOME/agent-orch-manual-test/skills-fixtures/manual-canary-folder"
   mkdir -p "$fixture/scripts"
   printf '%s\n' '---' 'name: manual-canary-folder' 'description: Manual test fixture, installed and removed by the test.' '---' '' '# manual-canary-folder' '' 'Token: CANARY-MANUAL-FOLDER-7' > "$fixture/SKILL.md"
   printf '%s\n' '#!/bin/sh' 'echo manual canary' > "$fixture/scripts/hello.sh"
   chmod +x "$fixture/scripts/hello.sh"
   echo "$fixture"
   ```

2. In **Skills**, open the **Add** tab. Under **Source**, choose **Local folder**. In **Folder path**, enter the path that `echo` printed. Leave **Install to** as it is, which is `~/.agents/skills`. Choose **Review**.
3. Read the review. Choose **Install**.
4. In a terminal, run:

   ```sh
   diff -r "$fixture" "$HOME/.agents/skills/manual-canary-folder" && echo identical
   ls -l "$HOME/.agents/skills/manual-canary-folder/scripts/hello.sh"
   ```

**Expected:**

- Step 2: the review is headed `Review manual-canary-folder`, and its line `From` shows the folder path. It has no **Commit** line. Under **Files** it lists `SKILL.md` with its whole text, including `Token: CANARY-MANUAL-FOLDER-7`, and `scripts/hello.sh` with its text. `scripts/hello.sh` carries an **Executable** badge.
- Step 3: the skill appears on the **Installed** tab under `~/.agents/skills`, with no errors.
- Step 4: `diff` prints nothing and the command prints `identical`. The `ls` line starts with `-rwx`, so the script is executable in the installed copy.
- **Install history** has a line `Installed manual-canary-folder from` followed by the folder path.

**Reset:** none. TC-SK-04 starts from this install and removes it.
**Known limitations:** none.

---

## TC-SK-04 A name clash blocks the install, and replacing the copy is explicit

Purpose: an installed copy is never replaced without the person choosing to replace it.
**Source:** `docs/design/skills-inventory.md` "Install rules" (a name that already exists in a target is a conflict; install refuses it unless overwrite is true; a replaced folder is moved aside before it is deleted).
**Real agent:** none. Cost: low.
**Preconditions:** TC-SK-03 is done, so `manual-canary-folder` is installed.

1. In **Skills**, on the **Add** tab, choose **Local folder**, enter the same folder path as TC-SK-03, and choose **Review**.
2. Read the review. Do not tick anything.
3. Tick **Replace the existing skill**, then choose **Install**.
4. Read the **Install history** section.

**Expected:**

- Step 1: the review shows the message `A skill with this name is already installed at` followed by the existing path. The **Install** button is disabled.
- Step 3: after the box is ticked, **Install** is enabled. The install succeeds, and the list still shows one copy of `manual-canary-folder`.
- Step 4: the newest line reads `Installed manual-canary-folder from` the folder path, followed by `, replacing the copy that was there.` Run the `diff -r` command from TC-SK-03 again, and it prints `identical`.

**Reset:** on the **Installed** tab, choose **Uninstall** on `manual-canary-folder`, confirm, and check that the skill is gone from the list. No `manual-` skill is left installed, so TC-SK-06 starts clean.
**Known limitations:** none.

---

## TC-SK-05 A git install pins the commit, and uninstall removes the copy

Purpose: a git install records the commit it resolved, and uninstall removes that copy.
**Source:** `docs/design/skills-inventory.md` "Definition" (a git URL with an optional subfolder and ref, resolved to a full commit SHA); "Install rules" (the user's own git runs with prompts off and a timeout; the resolved SHA is recorded); "Methods" (`skills.uninstall`).
**Real agent:** none. Cost: low.
**Preconditions:** TC-SK-04 is done. `git` works in the terminal.

1. In a terminal, create a fixture repository with one skill in a subfolder, and print its commit:

   ```sh
   repo="$HOME/agent-orch-manual-test/skills-fixtures/git-fixture"
   rm -rf "$repo" && mkdir -p "$repo/skills/manual-git-skill"
   git -C "$repo" init -q -b main
   printf '%s\n' '---' 'name: manual-git-skill' 'description: Manual test fixture from a git URL, installed and removed by the test.' '---' '' '# manual-git-skill' '' 'Token: CANARY-MANUAL-GIT-9' > "$repo/skills/manual-git-skill/SKILL.md"
   git -C "$repo" add -A
   git -C "$repo" -c user.name=manual -c user.email=manual@example.invalid -c commit.gpgsign=false -c core.hooksPath=/dev/null commit -q -m "Add the manual git fixture"
   git -C "$repo" rev-parse HEAD
   echo "file://$repo"
   ```

2. In **Skills**, on the **Add** tab, choose **Git repository**. In **Git URL**, enter the `file://` line that the command printed. In **Subfolder, optional**, enter `skills/manual-git-skill`. Leave **Ref, optional** empty. Choose **Review**.
3. Read the review. Choose **Install**.
4. On the **Installed** tab, open `manual-git-skill`, and read its source line. Choose **Uninstall**, and confirm the dialog that asks **Uninstall manual-git-skill?**.
5. Read the **Install history** section. Run `ls "$HOME/.agents/skills/manual-git-skill"`.

**Expected:**

- Step 2: the review shows `Commit` followed by a full 40-character SHA, identical to the line that `rev-parse` printed in step 1.
- Step 3: `manual-git-skill` appears on the **Installed** tab under `~/.agents/skills`.
- Step 4: the source line reads `Installed from` the `file://` URL, followed by `at` and the first 12 characters of the printed SHA. After **Uninstall**, the skill is gone from the list.
- Step 5: `ls` fails with "No such file or directory". **Install history** has a line `Installed manual-git-skill from` the URL, `at` the same 12 characters, and a line `Uninstalled manual-git-skill from` the removed path.

**Reset:** none needed, since the skill is removed in step 4.
**Known limitations:** the fixture is a local repository. A git URL that needs a sign-in is not covered here.

---

## TC-SK-06 An install and an uninstall leave the root as it was

Purpose: installing a skill and removing it again leaves `~/.agents/skills` byte for byte as it was before.
**Source:** `docs/design/skills-inventory.md` "Install rules" (MCAO writes no lock or manifest into a root, so an install followed by an uninstall leaves the root as it was); `docs/security/m6-01-threat-model-and-dependency-review.md` section 8.7.
**Real agent:** none. Cost: low.
**Preconditions:** TC-SK-03 is done, so the fixture folder exists. TC-SK-04's reset has run, so no `manual-` skill is installed in `~/.agents/skills`.

1. In a terminal, record the root. The snapshot lists every entry, and the checksum of every file:

   ```sh
   snap() { (cd "$HOME/.agents/skills" && find . | LC_ALL=C sort && find . -type f -print0 | LC_ALL=C sort -z | xargs -0 shasum -a 256); }
   snap > "$HOME/agent-orch-manual-test/skills-root-before.txt"
   ```

2. In **Skills**, on the **Add** tab, install `manual-canary-folder` from the folder, as in TC-SK-03 steps 2 and 3.
3. On the **Installed** tab, uninstall `manual-canary-folder`, and confirm.
4. In a terminal, record the root again, and compare:

   ```sh
   snap > "$HOME/agent-orch-manual-test/skills-root-after.txt"
   diff "$HOME/agent-orch-manual-test/skills-root-before.txt" "$HOME/agent-orch-manual-test/skills-root-after.txt" && echo "root unchanged"
   ```

**Expected:**

- Step 4: `diff` prints nothing, and the command prints `root unchanged`.
- **Install history** has one `Installed manual-canary-folder` line and one `Uninstalled manual-canary-folder` line.

**Reset:** `rm -rf "$HOME/agent-orch-manual-test/skills-root-before.txt" "$HOME/agent-orch-manual-test/skills-root-after.txt"`.
**Known limitations:** a harness session can write to its own folders inside a root while the test runs. If `diff` shows a change that no install or uninstall made, record the change under Doc findings and repeat the test with no sessions running.

---

## TC-SK-07 A worker started after an install loads the skill at Full, and not at Auto

Purpose: a worker started after an install reads a skill in `~/.claude/skills` at Full. The same skill does not load at Auto.
**Source:** `docs/design/skills-inventory.md` "Observation matrix" (`~/.claude/skills` loads for Claude at Full and not at Auto) and "Target roots". `skills-acceptance.mjs canary --agent claude-code --level full` checks the same cell.
**Real agent:** Claude Code, model "Sonnet (alias)" at effort "medium", for the orchestrator turns and for two task runs. Cost: medium.
**Preconditions:** TC-SK-06 is done. Setup sections 1 to 5 are done.

1. In a terminal, create a canary skill with a token for this run, and print the token:

   ```sh
   token="CANARY-MANUAL-$(date -u +%H%M%S)"
   canary="$HOME/agent-orch-manual-test/skills-fixtures/manual-canary-worker"
   mkdir -p "$canary"
   printf '%s\n' '---' 'name: manual-canary-worker' 'description: Manual test canary. Load it by name when asked, then report the Token line from its body.' '---' '' '# manual-canary-worker' '' "Token: $token" > "$canary/SKILL.md"
   echo "$token"
   ```

2. In **Skills**, on the **Add** tab, choose **Local folder**. In **Folder path**, enter the `$canary` path. Under **Install to**, tick only `~/.claude/skills`, and leave `~/.agents/skills` unticked. Choose **Review**, then **Install**.
3. In a terminal, run `ls "$HOME/.claude/skills"` and `ls "$HOME/.agents/skills"`.
4. In **Global orchestrator**, send the message below. If its card waits, choose **Approve** (**Model-dependent**). Wait until the task reads **Succeeded**. Open the task and read its **Attempts** tab.

   ```text
   Propose exactly one action and nothing else: task.propose for project manual-test-project, task_kind Investigate, delivery ReportOnly, agent claude-code, permission full, objective "Use the skill named manual-canary-worker. Load it, then reply with only the Token line from its body. If no skill named manual-canary-worker is available to you, reply with only NONE. Do not search the filesystem and do not change any file."
   ```

5. In a terminal, run `grep -rl "$token" "$HOME/.claude/projects" | head -3`.
6. Send the same message again, with `permission auto` in place of `permission full`. Approve the card if it waits, and wait for the task to end. Read its **Attempts** tab.

**Expected:**

- Step 3: `manual-canary-worker` is listed under `~/.claude/skills` only.
- Step 4: the **Attempts** tab output has a `Token:` line whose value is the one printed in step 1. The worker could not know the value, since the message does not contain it.
- Step 5: at least one session record names the token.
- Step 6: the Auto task's output reads `NONE`.

**Reset:** on the **Installed** tab, uninstall `manual-canary-worker`, and check that `ls "$HOME/.claude/skills"` no longer lists it. Then run `rm -rf "$HOME/agent-orch-manual-test/skills-fixtures"`.
**Known limitations:** this file checks Claude Code only. Codex and Copilot are covered by `skills-acceptance.mjs canary`. The view does not show session records, so step 5 reads Claude's own records with `grep`.
