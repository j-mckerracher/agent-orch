### Worktree and simulator cleanup

**You own the disk and the safety gate.** Prune merged or abandoned git worktrees and stale iOS simulators to reclaim space. Deletion is irreversible, so every step guards against deleting something in use or holding uncommitted work.

1. Snapshot and audit. Record `df -h /`, then run `git worktree list` (principle-build-reusable-tools). Check paths by hand — never hand-type them, since a hand-typed `myrepo-worktrees/x` misses worktrees stored in the agent platform's default location (principle-encode-lessons-in-structure). For each worktree, check its size, age, merge state, uncommitted work, PR state, and the newest chat that touched it, then classify it into a bucket.
2. The bucket is advice, not permission. The pinned and active chats are the real artifact (principle-prove-it-works). Get that set from the user or sidebar and cross-check every candidate. The lever has marked `safe` a worktree the user had pinned, so the pinned set wins.
3. Verify usage before deleting. For every `verify-recent-chat` row, or anything you doubt, fan subagents out to read the transcripts and report whether the chat is pinned or ongoing and which worktrees it touches (principle-guard-the-context-window, transcripts are bulk). A pinned chat spawns best-of-n and repro trees into sibling worktrees via background subagents, and those are in use even when their names never hit the sidebar.
4. Pause on irreversible loss. Every destructive deletion (untracked files, worktrees with uncommitted edits, simulator state, or caches) requires explicit human approval for each deletion set before executing. List the exact paths or targets and wait for approval.
5. Prune only the human-approved set. Per path, `git worktree remove --force <path>`. If the dir survives on ignored build artifacts, `rm -rf` it, then `git worktree prune`. Confirm with `df -h /` and re-list.
6. Simulators and other reclaimers. List candidate targets (`xcrun simctl list`, `xcrun simctl runtime list`, Xcode `DerivedData` / `iOS DeviceSupport`, package caches) and obtain explicit human approval before running any `delete` or removal command.

This is the one playbook that deletes user state with no code review to catch a slip, so the gates above are the review.

**Reply:** `df -h /` before and after with space reclaimed, the worktrees pruned, and a one-line reason for each held back (in-use by which chat, or uncommitted work).
