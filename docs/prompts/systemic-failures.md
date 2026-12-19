# Task: Find and fix systemic failures in this software system

Investigate this repository and its running system for systemic failures in behavior, coordination, state management, evidence handling, reliability, or recovery. Reproduce and fix confirmed defects, and build a lasting automated test capability that can reveal similar defects in the future.

Do not treat the current implementation or its existing tests as the definition of correct behavior. Determine the intended behavior, then actively look for cases where the system violates it.

You may use live models, real processes, configured integrations, and isolated test infrastructure when they help establish actual behavior. Use scripted and deterministic tests as well as live end-to-end tests. Respect repository policies, approval requirements, data handling rules, and spending limits. Never assume permission to affect production systems or real user data.

## 1. Discover the system and its requirements

Before planning or editing:

- Read the repository's contributor instructions, architecture and product documents, test guidance, and applicable security and deployment policies.
- Identify the repository, major components, supported platforms, available test commands, and any relevant CI workflows.
- Inspect recent changes, open or recent defect reports, incident records, and available logs when they are relevant and accessible.
- Establish the current branch and working-tree state. Preserve unrelated work and follow the repository's required isolation and worktree practices.
- Identify which parts of the system can be tested locally and which require external services, credentials, approvals, or specialized runners.

Use any incident description, failure report, or acceptance criteria supplied with this task as evidence and a starting point. If none is supplied, use repository history, documented behavior, tests, and controlled experiments to identify high-risk failure modes. Separate observed facts from assumptions and hypotheses.

## 2. Establish the behavioral contract

Trace the important user journeys and system workflows from input through processing, persistence, external effects, reporting, recovery, and completion.

Identify:

- Relevant entities, states, and allowed transitions.
- Which component or actor owns each decision.
- Which persisted records or external systems are authoritative.
- Where information is transformed, summarized, truncated, copied, attributed, or discarded.
- Where operations can be interrupted, retried, duplicated, reordered, or run concurrently.
- Which actions consume resources or cause external effects.
- Which actions require human authority or approval.
- How the system determines that a user's objective has been completed and verified.
- What behavior is guaranteed, what is best effort, and what remains unknown.

Derive explicit, independently testable invariants from intended behavior, product requirements, and applicable policy. Do not copy assumptions from the implementation into the reference expectations.

## 3. Investigate failure families

Use the following as a starting checklist. Adapt it to this system, investigate applicable areas, and add failure families discovered through code inspection or experiments. Do not force irrelevant categories into the project.

### A. Event order and stale state

Test delayed, duplicated, missing, reordered, and contradictory events; concurrent updates; cancellation or completion races; stale snapshots; old attempts affecting new attempts; and restarts between recording, processing, and delivering events.

Expected behavior: authoritative current state is preserved, history remains understandable, replay does not duplicate effects, and stale decisions cannot make invalid changes.

### B. Work routing, ownership, and deduplication

Where work is delegated or scheduled, test hierarchy and sibling ownership; equivalent requests with different wording; distinct work with similar wording; open, resolved, cancelled, archived, or expired work; concurrent routing; ownership changes; escalation; cycles; and legitimate new work while existing work remains unresolved.

Expected behavior: equivalent unresolved work is not duplicated, legitimate work is not suppressed, findings reach the responsible owner, and escalation does not create loops or duplicate effects.

### C. Lifecycle, interruption, and attribution

Test user and system actions during execution; interruption, parking, cancellation, timeout, failure, completion, disconnection, reconnection, restart, and resume; and races between these transitions.

Expected behavior: states and causes remain distinct and correctly attributed. Recovery does not lose instructions, revive cancelled work, or create unintended duplicate attempts.

### D. Evidence, context, and untrusted input

Test missing, empty, conflicting, unusually large, boundary-sized, and multibyte content; content transformed through multiple components; redaction; paths and secrets; hostile or misleading instructions; provenance; and inaccessible supporting evidence.

Expected behavior: data stays within limits, valid, accurately attributed, and appropriately protected. Important omissions are visible. Untrusted input does not gain authority. Verify what downstream consumers actually receive, not only what the system stores.

### E. Budgets, scheduling, and contention

Test exhausted and nearly exhausted resource limits; reset boundaries; competing work; backlogs; repeated failures; provider or dependency timeouts; database failures; restarts during accounting; and resource contention between blocked and ready work.

Expected behavior: limits are honored, retries do not manufacture work, recoverable failures eventually recover, and one blocked area does not indefinitely starve unrelated eligible work.

### F. Completion, verification, and objective preservation

Test partial success; successful setup without successful execution; claims without evidence; appropriate no-change outcomes; incomplete dependencies; work reported complete before delivery; missing external effects; and requirements lost or changed across handoffs.

Expected behavior: the original objective and its completion conditions survive the workflow. The system distinguishes requested, attempted, performed, verified, and delivered work. Unknown evidence remains unknown, and an intermediate success is not presented as final completion.

## 4. Test interactions and meaningful permutations

Do not test only isolated failures. Vary relevant factors such as state, event order, ownership, input size, dependency health, resource availability, actor behavior, restart timing, and concurrent activity.

Use pairwise or other justified interaction coverage as a starting point. Add higher-order cases where mechanisms interact. Include representative scenarios that combine stale state, retries, resource limits, interruptions, external effects, and recovery.

Avoid an indiscriminate Cartesian product. Define equivalence classes and boundary cases, explain the coverage selection, and state what remains untested. Investigate both unsafe extra activity and incorrect suppression of legitimate work.

## 5. Build a reusable automated test capability

Implement the approaches that fit the system and its existing architecture. Prefer existing fixtures, clocks, adapters, persistence layers, and test conventions. Do not introduce a new framework without a clear need.

### Deterministic scenario or incident replay

Create a repeatable scenario from a supplied incident or a representative high-risk workflow. Use controlled time, scripted dependencies, real application logic, real persistence where practical, and controllable event order and restart points.

Check intermediate state transitions and final outcomes. Label which inputs come from observed facts and which are reconstructed. Preserve the scenario as a regression test.

### Model-based or property testing

Where there is meaningful stateful behavior, create an independent reference model and generate operation sequences that exercise valid and invalid transitions. Compare observable system behavior to the model after each operation.

Check safety properties and liveness when prerequisites are available. Use reproducible seeds and shrinking or an equivalent way to reduce failures. Record enough information to replay every failure. Do not reuse the production decision logic as the oracle.

### Fault injection and recovery

Identify important durable write and external-effect boundaries. Inject failures before and after them, restart from persisted state, and test repeated crashes and failures during recovery.

Where exactly-once external effects are not guaranteed, verify that the system reconciles or exposes uncertainty instead of silently repeating the effect or falsely reporting success.

### Concurrency testing

Use controlled synchronization to force relevant interleavings. Test concurrent updates to shared records, work, budgets, or external effects. Avoid arbitrary sleeps and favorable-scheduler assumptions. Verify correctness when state changes between reading, deciding, and writing.

### Boundary and transformation testing

Test important values immediately below, at, and above limits. Exercise the full path through parsing, validation, persistence, transformation, consumer input, and user-visible output. Assert invariants for meaning, provenance, redaction, and omission behavior where applicable.

### Extended simulation

For systems with queues, workflows, retries, or long-running state, simulate many actors and repeated failures, restarts, and resource resets. Look for unbounded growth, loops, duplicate effects, starvation, orphaned records, stuck work, unnecessary calls, and increasing resource use without useful progress.

## 6. Use live tests safely when useful

Use live models, actual provider adapters, real processes, and authorized integrations when deterministic tests cannot establish the behavior under investigation. A live test supplements deterministic coverage; it does not replace it.

Run representative end-to-end cases through normal product interfaces. Do not tell an agent or model the expected decision when testing whether it can make that decision. Vary inputs and configurations where useful. Assess durable state, externally visible effects, resource use, and objective completion, not exact generated wording.

Use isolated test data and disposable resources. Keep experiments separate from active user state and production systems unless the user and applicable policies explicitly authorize production testing. Bound cost, number of calls, elapsed time, retries, and external effects. Respect existing approval gates. Clean up resources created for testing.

Capture the model and configuration, scenario, relevant event order, sanitized inputs and outputs, and observable effects needed to investigate failures. Never log credentials or unnecessary sensitive data. Keep failed and inconclusive trials in the results. Distinguish variability in model output from defects in system behavior. Turn live findings into deterministic regression cases whenever possible.

If a needed account, service, runner, or approval is unavailable, state what is missing and continue with tests that do not depend on it. Do not describe a simulated run as a live test.

## 7. Fix confirmed defects

For each confirmed defect:

1. Create a minimal, reproducible failing case before changing production code.
2. Explain the triggering conditions and observable impact.
3. Find the responsible mechanism and why existing safeguards did not prevent the defect.
4. Check for equivalent paths and related failure modes.
5. Fix the root cause at the appropriate ownership boundary.
6. Show that the regression case passes after the fix.
7. Keep the regression test permanently.
8. Verify that legitimate neighboring behavior still works.

Do not stop after writing a report or test strategy. Do not weaken assertions, suppress errors, disable safeguards, or hide incorrect state to make tests pass. Prefer changes that prevent a class of failures over incident-specific exceptions.

If a fix requires a product-policy decision, conflicts with governing requirements, or risks a consequential external effect, stop that change and present the decision with evidence. Continue other independent work when safe.

## 8. Verification and delivery

Organize tests into appropriate tiers, such as:

- Fast deterministic tests suitable for routine change validation.
- Broader generated or integration scenarios.
- Extended stress, fault-injection, and recovery tests.
- Separately invoked live tests with clear prerequisites, limits, and cleanup.

Run the smallest relevant checks during development, then all required checks for the final change. Use supported CI and native platform runners where relevant. Report actual results by environment and platform. Do not claim coverage that was not run.

For each failed check, determine whether it points to a product defect, a test or configuration problem, an environment failure, or stale inputs. Fix the cause and verify it using a run with the corrected inputs. Keep failed attempts in the evidence, but distinguish them from the latest relevant result.

Document commands for reproducing failures and running each suite. Summarize unresolved risks, untested interactions, unavailable resources, and policy questions.

Follow repository guidance for work isolation, formatting, tests, security scans, commits, and pull requests. If the task requests a pull request, prepare and submit it according to those rules. Do not monitor it unless asked.

## Required results

Deliver, as applicable to the system:

- A catalog of behavioral invariants and the mechanisms that enforce them.
- A coverage map linking failure families and important interactions to executable tests.
- A repeatable scenario replay for any supplied incident or selected high-risk workflow.
- Reusable state-machine, fault-injection, concurrency, boundary, or simulation tests where appropriate.
- Root-cause fixes and permanent regression tests for confirmed defects.
- Reproduction and suite commands.
- Evidence-based results, remaining risks, and unproven behavior.

For each confirmed defect, report severity, triggering sequence, impact, root cause, correction, and regression test.

## Definition of done

The work is complete when important behavioral invariants are explicit, meaningful failure interactions are covered by executable tests, confirmed defects are fixed at their source, and the remaining uncertainties are stated plainly.

A collection of isolated passing unit tests is insufficient when the risk depends on interactions. A written strategy without executable tests is insufficient when the repository can support those tests. Reproducing only known defects is insufficient when related failure paths remain unexplored.

Conclude with an evidence-based answer to this question:

**Does the system continue to meet the user's objective reliably when information is incomplete, events arrive out of order, dependencies fail, resources are constrained, and the process restarts?**

Where the answer is uncertain, identify exactly what remains unproven.
