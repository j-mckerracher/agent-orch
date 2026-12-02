# Managed execution

Route rules for a managed-context launch. The gate, its eight checks, the version 2 envelope, the advisory outcome file and reason codes, and the failure behavior live in [`managed-gate.md`](managed-gate.md) under "Managed execution gate". The host's trusted preflight outcome is authoritative. The router's outcome file can stop a run but never grants authority. Worked cases live in [`managed-context-examples.md`](managed-context-examples.md).

This file states the route. It does not enforce it. Enforcement belongs to the host and the adapter (decision record section 16).

## Report first

Before routing any work, state three things, one line each:

- assignment: `task_id` from the envelope (or the block, without `MAO_MANAGED_CONTEXT_PATH`);
- host ownership: the `ownership` field of `managed_context`. Motif owns worker identity, worktree allocation, and delivery policy;
- delivery mode: `managed_context.delivery_mode`.

## Profile stages

The validated profile decision selects one stage list. Run its stages in order.

| Profile | Stages |
| --- | --- |
| documentation-only | ground scope; edit; review content diff; applicable non-test checks; zero tests |
| small-low-risk | ground scope; short plan; implement; focused review; relevant targeted checks |
| standard | ground scope; design affected boundaries; implement; review; relevant verification |
| high-risk | ground scope and risk; explicit design alternatives; adversarial design review; implement; independent change review; risk-focused verification |

Every profile also runs actual-change reassessment, the selected delivery handoff, and evidence tied to the final change identity.

- Independent change review is satisfied by the selected delivery pipeline. Do not run a second reviewer.
- Bounded design critique is assistance. It is not a release gate.
- A provisional decision with an unresolved status takes the effective profile high-risk. Completion stays blocked until the status resolves.
- Documentation-only work runs zero tests. Do not run tests to hide a gap.

## Actual-change reassessment

Before completion, reassess the full change set: committed changes against the pinned comparison base, tracked working-tree changes, untracked files, renames, and deletions.

- Escalation only raises obligations. There is no downgrade.
- Newly required stages run now. Earlier evidence does not satisfy them.
- If the pinned base no longer resolves, or the worker cannot run this reassessment, completion is blocked and the gap is reported. Do not approximate it. The algorithm belongs to DPES-765.

## Trigger routing

A managed route keeps only the worker's own assignment. The triggers below change nothing else.

- **Orchestrate.** No coordinator, sub-coordinator, queue, unit fan-out, or worker launch. Route only the assigned task. Record `orchestrate narrowed assignment`.
- **Autopilot-full, Autopilot-stack.** No queue, no landing, no merge. One assignment, delivered through the selected mode.
- **Shipping.** No landing and no merge. Hand the work to the selected delivery mode and stop there. A request to merge or land records `merge authority missing`.
- **Autonomous run.** Allowed for the assigned predicate. Commit on the worker's own branch in its own checkout. Fixes outside the assignment are reported, not done.
- **Architect, best-of-n, parallel-workers, adversarial-review, or any other subagent spawn.** Follow Helpers below. Candidate git worktrees are prohibited.

## Helpers

Helpers are the only subagent use a managed route can allow. A helper never owns the assignment. The worker synthesizes every helper result.

Approved classes: grounding, design critique, design sketch, candidate scratch output, bounded check execution. The allowance tokens are `read-only-checks` and `isolated-scratch`.

Every invocation follows these rules (decision record Q2-01 to Q2-04):

- one scoped question or one candidate assignment, one explicit expected output, and only the tools it needs;
- writes go only to a fresh, exclusive scratch directory outside the worker checkout; the project is read-only to the helper;
- no nested helpers, no task ownership transfer, no worktree administration, no fleet or delivery authority;
- no unrestricted shell and no unauthorized network access, unless the host's system prompt names the helper's tools and states that they include `execute` and network reach; that statement authorizes exactly those tools and that reach, and every other rule here still holds;
- no credential access;
- the worker inspects the output and applies any change itself. Helper output never changes the checkout automatically.

Budget per assignment (B-01): 2 concurrent helpers; 6 invocations including retries; 10 minutes maximum per invocation; no nested delegation. A relaunch keeps the consumed budget, with no automatic reset.

- When the budget is exhausted, disable further helpers. The worker continues alone and reports blocked if completion needs more.
- Never start a seventh invocation, relabel a helper to get past the limit, or reset the budget.
- If required independence is unavailable, do not self-review. Block completion and report the missing review (B-02).

Capability gating (Q2-03): a helper class runs only where the adapter demonstrates enforcement for it. This repository supplies no such demonstration, so treat each class as disabled unless the host states otherwise. An allowance token is a ceiling, not enablement. Never approximate isolation with prompt wording.

A host states enablement by granting the class through its spawn mechanism, giving the worker the spawn tools, and naming the enabled classes in the worker's system prompt; no envelope field is needed, and the prompt names the class without standing in for the host's enforcement of it.

Denied helper request (R-01, R-02):

1. Record the denial in task evidence: task identity, purpose, requested class, reason `capability disabled`, and fallback.
2. Do the scoped work in the worker checkout. If that is not possible, report blocked.

A denial with a worker-only fallback goes to task evidence and does not wake the host.

## Second checkout

If the work needs a second actual checkout, neither the worker nor any helper creates, removes, moves, prunes, or administers a worktree. That covers `git worktree` commands and every pool tool. Scratch output is not a substitute for allocation (Q2-05).

Report the need through the host status channel as a keyed `blocked`, then stop. The host arranges the checkout.

## Delivery

- **no-mistakes.** Finish local work and hand it to the pipeline the host started. The pipeline owns review, tests, docs, push, PR, and CI. Add no review gate of your own.
- **direct-PR.** Push the worker branch and open the PR. Add no independent reviewer. Do not merge.
- **Action outside the mode's authority.** Stop and report the missing authority. Do not invent authority.
- **direct-PR cannot meet a required obligation.** Stop and ask the host, as a keyed `needs-decision`, whether to switch to no-mistakes. Never switch modes yourself (P-09).
- Delivery mode, merge authority, and yolo posture belong to the host. Never change them.
- Required change review comes from the selected delivery pipeline. Reuse qualifying pipeline review evidence. Add no parallel HVE review chain.

## Reporting

Use the host status channel that the brief names: `working`, `needs-decision`, `blocked`, `paused`, `done`, `failed`. Keep every decision and blocker keyed as `[key=<slug>]`, so the matching `resolved` line can close it.

A `blocked` or `needs-decision` report ends the turn. It names the specific missing input, authority, or capability.
