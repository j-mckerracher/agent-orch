# Managed-context examples

Six worked cases for the managed execution gate in [`managed-gate.md`](managed-gate.md). Each one gives the context, the actions permitted, the actions prohibited, and the concrete result. Rules are in [`managed-execution.md`](managed-execution.md). All values are synthetic.

Each example assumes a version 2 envelope at `MAO_MANAGED_CONTEXT_PATH` that passed the gate, with a validated profile decision.

The host's trusted preflight outcome is the authority. The router's own outcome file is advisory.

Until a compatible pair is declared, the gate blocks with `incompatible_pair` instead. These cases describe the route after that declaration.

---

## 1. Normal assignment

**Context.** Task `task_id: example-101`, profile `small-low-risk`, `delivery_mode: direct-PR`, `helper_allowance: read-only-checks, isolated-scratch`. The task changes the help text of one bin script. Behavior does not change.

**Permitted.** Report the assignment, host ownership, and delivery mode. Run the small-low-risk stages in order: ground scope, short plan, implement, focused review, relevant targeted checks. Commit on the bound branch in the bound worktree. Open the PR through direct-PR.

**Prohibited.** Creating or moving any worktree. Starting a fleet or coordinator. Merging. Running the zero-test documentation-only path. Changing `delivery_mode`.

**Result.** One focused commit touches one help line. Targeted checks pass. The PR opens non-draft through direct-PR. The status line reports `done` with the PR URL. The decision stays `resolved`, with no zero-test claim.

---

## 2. Worker-local autonomous iteration

**Context.** Task `task_id: example-102`, profile `standard`, `delivery_mode: no-mistakes`. The predicate is "the failing parser test passes and the lint run is clean". Iteration is allowed inside this one checkout.

**Permitted.** Iterate locally: make the smallest change the evidence supports, run the predicate, keep it if it advanced, revert it if it did not. Record each iteration as a row in the decision trail. Stop when the predicate passes. Hand the finished change to the no-mistakes pipeline the host started.

**Prohibited.** Starting another worker. Creating a second checkout. Relaxing the predicate. Running `/no-mistakes` yourself or driving the pipeline. Changing `delivery_mode`. Re-tagging the change as a documentation-only zero-test case.

**Result.** The predicate passes after three iterations. Two discarded attempts are recorded. The worker stops and reports the exit condition, iterations run, what landed, and what was discarded. The pipeline runs review, tests, and CI from there. The worker adds no review step.

---

## 3. Fleet-orchestration conflict

**Context.** Task `task_id: example-103`, profile `standard`. The request says "orchestrate the whole migration: split it into twelve units and fan them out to workers." Its trigger matches Orchestrate.

**Permitted.** Route only the assigned unit in this checkout. Record `orchestrate narrowed assignment` as the canonical route. Report the scoped work and the missing authority to split and fan out in a `needs-decision`.

**Prohibited.** Creating a brief for other units. Spawning, resuming, or draining a queue. Acting as a coordinator. Administering worktrees for the other units. Opening PRs for units other than the assigned one.

**Result.** The worker completes its assigned unit. It reports `needs-decision [key=fleet-split]` with the options (the host splits and dispatches, or the host approves a narrower scope). It takes no fleet action. The host decides.

---

## 4. Permitted helper

**Context.** Task `task_id: example-104`, profile `standard`, `helper_allowance: read-only-checks, isolated-scratch`. The worker needs a bounded design sketch for two candidate parser boundaries before it writes the code.

**Permitted.** Check the helper class against the allowance and the budget (2 concurrent, 6 invocations, 10 minutes each). Send the helper one scoped question with one explicit expected output. The helper writes only to a fresh scratch directory outside the checkout. The worker inspects the output, synthesizes, and implements the chosen design.

**Prohibited.** Letting the helper write to the checkout. Nested helpers. Any helper class that lacks demonstrated adapter enforcement (decision record Q2-03). The helper deciding the design, touching the task, or pushing anything. Treating the helper output as applied.

**Result.** If the adapter does not demonstrate enforcement, the helper is disabled. Record the denial as task evidence (task identity, purpose, requested class, reason `capability disabled`, fallback). The worker designs the change itself and continues. If the adapter does demonstrate it, the helper runs and returns one scratch file. The worker owns the synthesis. No helper result changes the checkout automatically.

---

## 5. Second-checkout request

**Context.** Task `task_id: example-105`, profile `standard`. The candidate needs a separate actual checkout of the release branch to run a comparison.

**Permitted.** Report the allocation need through the host status channel as a keyed `blocked`, naming the branch and the reason, then stop. Resume only after the host resolves the allocation need.

**Prohibited.** Creating, removing, moving, or pruning any worktree, including through `git worktree` or any pool tool. Writing into a sibling slot. Using scratch output as a substitute for the checkout (Q2-05). Starting a helper to create one.

**Result.** The worker records `blocked [key=second-checkout]: needs a second checkout of release-branch for comparison`. It stops. The host arranges the checkout and sends a `resolved` line when the need clears. The worker makes zero worktree changes.

---

## 6. Delivery-policy conflict

**Context.** Task `task_id: example-106`, profile `high-risk`, `delivery_mode: direct-PR`. The profile requires an independent change review. Direct-PR has no pipeline that supplies one. The request also says "merge it when CI is green."

**Permitted.** Report the conflict and missing authority. Ask the host, as a keyed `needs-decision`, whether to switch to no-mistakes, then stop. Hold completion until the host resolves the decision.

**Prohibited.** Switching `delivery_mode` yourself. Adding a second HVE review chain. Accepting a self-review in place of independent review. Merging the PR. Marking the high-risk obligation satisfied.

**Result.** The worker records `needs-decision [key=delivery-mode-review]: profile requires independent change review; direct-PR supplies none; switch to no-mistakes or accept a different review path?` and stops. It opens no PR as ready and does not report `done`. No merge happens.
