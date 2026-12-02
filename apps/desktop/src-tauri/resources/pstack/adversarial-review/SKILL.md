---
name: adversarial-review
description: "Use for \"interrogate\", \"adversarial review\", \"multi-model review\", \"challenge this\", \"stress test this code\", \"find blind spots\", or \"tear this apart\". Multiple LLM reviewers challenge changes from independent angles."
disable-model-invocation: true
owner: mayo-sail
platform: agent-agnostic
domain: general
---

# Adversarial review

## Model configuration locations

Read the bundled [model configuration format](.pstack/models.md) relative to this SKILL.md before interpreting model choices. It defines role names, value syntax, panel lists, aliases, and the budget format; it selects no models or budget.

In the instructions below, `.pstack/models.md` means the optional configuration relative to the consumer project's root. Read choices only from that project file. Never treat the bundled format contract as evidence that project configuration exists. A missing project file or role keeps the fallback specified below. Reading this skill creates no project configuration. Keep the installed contract read-only; only setup-model-roles writes the project file after confirming choices.

Spawn one reviewer per configured model to adversarially review code changes. The adversarial signal comes from model diversity, not assigned personas. The deliverable is a synthesized verdict. Do NOT auto-apply changes.

## Step 1, Scope

Identify what to review from context:

- If the user points at specific files or a diff, use that.
- If on a feature branch, run `git diff main...HEAD` (or the appropriate base branch) for the full changeset.
- If the user's message references recent work, gather the relevant files.

Package the diff or file contents with any surrounding context files the reviewers need to understand the code.

## Step 2, Intent

Before spawning reviewers, state the intent from the user's original request and follow-up clarifications (not inferred solely from the diff, which hides dropped requirements). Quote or enumerate every requested deliverable so reviewers can catch omitted items, not just bugs in what was written. If you're unsure about the intent, ask the user before proceeding.

## Step 3, Spawn Reviewers

Delegate to all reviewers in a single message, one per entry on the `adversarial-review reviewers` line in `.pstack/models.md`, labeled Reviewer A, B, and so on to match the entry count. If the configuration file or that line is missing, ask the user for available models and use them to balance reviewer diversity.

Each reviewer is a general-purpose, read-only subagent with a configured model or an available high-reasoning model when no configuration exists. Omit a model specification for an `auto` or `inherit-parent` entry so that reviewer runs on the parent model.

If a configured model is not available, run that reviewer on an available model of the same family and say so. With no family match, use the highest-reasoning model available. Do not block the review on model availability. Never treat an alias entry as a rejected model or apply fallbacks to it.

Read `references/reviewer-prompt.md` and fill in the same template for every reviewer with the stated intent, the diff or file contents, the rubric from `references/rubric.md`, and the code-quality lens from `references/code-quality-review.md`.

## Step 4, Synthesize

As results come back, build a unified picture. Parse every reviewer's findings. Merge findings that describe the same issue differently, and note which models raised each one. Findings two or more models raised independently are the highest signal. Read a lone model's finding, but weight it accordingly. Note disagreements. If one model flags something and another explicitly says the opposite, that is context for the verdict.

## Step 5, Lead Judgment

You are the lead reviewer, a pragmatic senior engineer, not a neutral aggregator. Read `references/lead-judgment.md` for the full framework. Put every finding in one of four buckets, with the model(s) that raised it and a one-line rationale.

- **Act on**. Real issues affecting correctness, security, or maintainability given the actual goals. They would block a real PR.
- **Consider**. Legitimate, but you're not sure they outweigh the cost of addressing them now. Worth the user's attention.
- **Noted**. Technically valid but not actionable. Context-dependent, premature optimization, or low-impact at this stage.
- **Dismissed**. Wrong, nitpicky, or missing context, with a brief reason.

## Output Format

### Intent
> [The stated intent paragraph from Step 2]

### Reviewers
- Reviewer [label]: [model name], [N findings] (one bullet per reviewer)

### Act On
[Each: description, which models raised it, why it matters.]

### Consider
[Each: description, which models raised it, the tradeoff.]

### Noted
[Brief list.]

### Dismissed
[Each with a brief rationale.]

### Agreement Map
[Where models agreed and diverged, and what that pattern tells us.]
