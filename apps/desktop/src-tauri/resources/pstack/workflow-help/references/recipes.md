# Prompts worth copying

Swap in the real paths, skills, and done checks. Informal wording works.

## Understand

- `invoke workflow-router. read <thread>. restate the underlying issue in your own words, in plain english.`
- `invoke workflow-router. investigate why <symptom>. give me what we know, what data you used, and your best hypotheses. don't change any code yet.`
- `use how to understand <subsystem>.`
- `use recall-my-work for my work on <topic> from last week, then read <issue>.`
- `use teach. why did you implement it this way and not <other way>? what did you trade off?`
- `invoke workflow-router. take over this branch. read the decision log, find what's done, and continue. don't redo finished work.`

## Build

- Bug: `invoke workflow-router. <symptom>. repro first, then fix and verify.`
- Bug in an app: `invoke workflow-router. repro this with verify-<app>. if it repros on main, fix it and show me a video as proof.`
- Bug with a cheap test: `invoke workflow-router. repro <bug> first. if there's a cheap test path, use tdd. then fix and rerun.`
- Feature: `invoke workflow-router. add <behavior>. <current output> stays byte-identical. verify both.`
- Refactor: `invoke workflow-router. move <code> into one module, zero behavior change. record the current output first and prove it's unchanged after.`
- Perf: `invoke workflow-router. <operation> takes <time> on <fixture>. trace it, fix the measured cause, show me before and after.`

## Design and plan

- `invoke workflow-router. prototype a few options for <feature>. take screenshots or videos for me to compare.`
- `invoke workflow-router. we need <feature>. use architect first, and answer open questions with prototypes. let me review before proceeding.`
- `invoke workflow-router. write a tutorial for how i would use <new package> first. then use teach. why does it beat the current one?`
- `ask best-of-n for a second opinion on this thread and our approach.`
- `invoke workflow-router. turn this design into a plan. small verifiable PRs, each with its own verification steps.`
- `invoke workflow-router. plan the migration of <library> to <target>. small verifiable PRs. the result must match the original exactly, bugs included.`

## Review and ship

- `use adversarial-review on the whole branch, but skeptically. don't change anything yet. no nitpicks unless it's a real bug or regression.` Read the dismissals too.
- `use parallel-workers. check every package under <dir> against its check script. one worker per package. one report.`
- `invoke workflow-router. open the pr. small ordered commits, evidence in the description.`
- `invoke workflow-router. babysit this pr. get it green.` For status only: `invoke workflow-router. check on pr <number>. anything outstanding?`
- `invoke workflow-router. land the stack.`

## Away and back

- `invoke workflow-router. im going to bed. <goal> in a fresh worktree off <base>. done means <checks>. keep a decision log. don't ask me before committing. repeat the checks until done. if you're truly stuck after a few hours, stop and write up why.`
- `invoke workflow-router. full autopilot on this queue. each item is independent.`
- `invoke workflow-router. autopilot these changes but stack them, don't ship. i'll land the stack.`
- `use plain-english. restate the last reply in plain words.
