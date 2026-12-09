# DPES-1298 Finding: Offline Codex Usage Attribution Probe

## Summary and Verdict

- **Probe version:** `1` (`crates/orchestrator-agents/tests/codex_usage_probe/probe.rs:6`)
- **Fixture version:** `1` (`crates/orchestrator-agents/tests/fixtures/codex_usage_probe/v1/`)
- **Primary synthetic verdict (cumulative reporting with current MCAO allowed sources):** **`no`** (`VERDICT_NO_CUMULATIVE_WITHOUT_TRUSTED_BASELINE`, `crates/orchestrator-agents/tests/codex_usage_probe/probe.rs:47-48,565`)
- **DPES-1299 gate status:** **Remains blocked.** This probe runs offline against synthetic fixtures only and does not prove real Codex `exec resume` counter semantics; in addition, the repository currently defines no allowed, versioned pre-resume opening counter source that survives process restart across an interrupted prior attempt.

> **Scope note:** Every verdict below holds for the synthetic fixtures only. No real `codex` binary was executed, and this finding makes no claim about live Codex CLI behavior.

---

## Current Repository Evidence (Why `pre_resume_baseline` Is `absent`)

No definition of an "allowed" pre-resume opening counter source exists anywhere in this repository. Accordingly, the primary synthetic fixture contract (`v1/cumulative/contract.json`) sets `allowed_baseline_sources: []` and `pre_resume_baseline: null`, and the probe reports `pre_resume_baseline.status = "absent"` (`RULE_BASELINE_ABSENT`).

Codebase evidence:

1. **Codex `turn.completed` normalization has no cross-attempt scope or baseline:**
   - `crates/orchestrator-agents/src/usage.rs:67-86` defines `UsageReport` with token counts, optional cost, and Claude-only call telemetry; it carries no cumulative-vs-delta scope or opening counter.
   - `crates/orchestrator-agents/src/usage.rs:118-141` (`codex_turn_usage`) reads `turn.completed.usage`, subtracts `cached_input_tokens` from `input_tokens` with `checked_sub`, and labels the receipt `turn.completed:{turn}` with `model: None` and `cost: None`.
2. **Codex `exec` parsing is per-process and emits usage only on `turn.completed`:**
   - `crates/orchestrator-agents/src/codex_parser.rs:243-257` records `codex_turn_usage` only when `turn.completed` arrives in `Phase::InTurn`.
   - `crates/orchestrator-agents/src/codex_adapter.rs:90-106` constructs a fresh `Parser::new()` for each spawned subprocess, so no counter state persists across process restart.
   - `crates/orchestrator-agents/tests/usage_replay.rs:67-77` confirms that a Codex stream without `turn.completed` (such as an interrupted attempt) yields zero `UsageReport` entries.
3. **Fresh and resumed Codex runs do not record an opening counter:**
   - Fresh `codex exec --json` arguments are constructed in `crates/orchestrator-agents/src/catalog.rs:969-1004` (`CodexAdapter::args_for_task`).
   - Resumed `codex exec resume --json` arguments are constructed in `crates/orchestrator-agents/src/catalog.rs:1026-1073` (`CodexAdapter::args_for_resume`).
   - Interactive `codex app-server` sessions start or resume via `thread/start` and `thread/resume` (`crates/orchestrator-agents/src/codex_app_server_adapter.rs:134-189`) and inherit the empty default `AgentHandle::take_usage` from `crates/orchestrator-agents/src/contract.rs`.
4. **Usage persistence defines no pre-resume baseline source:**
   - `crates/orchestrator-store/migrations/0020_usage_receipts.sql:13-31` creates `usage_receipts` keyed by `(task_id, session_id, source, receipt_key)` with `source IN ('provider_reported', 'estimated')`.
   - `crates/orchestrator-store/migrations/0125_usage_receipt_call_telemetry.sql:9-16` adds nullable Claude-only call-telemetry columns (`api_calls`, `first_prompt_tokens`, `peak_prompt_tokens`).
   - `docs/usage-ledger.md:45-70` documents receipt persistence and does not define any allowed pre-resume opening counter source.
5. **Local usage reader (`codeburn`) is not an allowed pre-resume source:**
   - `crates/orchestrator-local-usage/codeburn-pin.json:1-17` and `crates/orchestrator-local-usage/src/pin.rs:13-53` pin `codeburn` `0.9.28` by SHA-256.
   - `crates/orchestrator-local-usage/src/capture.rs:42-128` runs the reader in a bounded subprocess.
   - `crates/orchestrator-local-usage/src/lib.rs:5-8,28-30` and `docs/usage-ledger.md:174-213` state that `codeburn` is opt-in (default off), reports machine-wide estimates that are never added to MCAO's ledger, and drops session IDs and paths. It cannot provide a trusted, attempt-boundary opening counter for a resumed Codex worker.

---

## Probe Output JSON (Primary Synthetic Scenario: `v1/cumulative`)

Command:

```text
cargo test --locked -p orchestrator-agents --test codex_usage_probe -- --nocapture
```

Fixtures:

- Contract: `crates/orchestrator-agents/tests/fixtures/codex_usage_probe/v1/cumulative/contract.json`
- Fresh run: `crates/orchestrator-agents/tests/fixtures/codex_usage_probe/v1/cumulative/fresh_run.jsonl` (raw `input_tokens: 1200`, `cached_input_tokens: 400`, `cache_write_input_tokens: 0`, `output_tokens: 150`, `reasoning_output_tokens: 50`)
- Resumed run: `crates/orchestrator-agents/tests/fixtures/codex_usage_probe/v1/cumulative/resumed_run.jsonl` (raw `input_tokens: 2800`, `cached_input_tokens: 1000`, `cache_write_input_tokens: 0`, `output_tokens: 340`, `reasoning_output_tokens: 110`)

Sanitized probe JSON for both runs:

```json
{
  "probe_version": "1",
  "fixture_version": "1",
  "runs": [
    {
      "run_kind": "fresh",
      "counters": {
        "input_tokens": 800,
        "cache_read_tokens": 400,
        "cache_write_tokens": 0,
        "output_tokens": 150,
        "reasoning_tokens": 50
      },
      "label": "cumulative",
      "rule_id": "SCOPE_CUMULATIVE_FRESH",
      "reason": "Fresh run has a valid terminal reading under a declared cumulative scope.",
      "pre_resume_baseline": {
        "status": "not_applicable",
        "source_id": null,
        "rule_id": "BASELINE_NOT_APPLICABLE_FRESH"
      }
    },
    {
      "run_kind": "resumed",
      "counters": {
        "input_tokens": 1800,
        "cache_read_tokens": 1000,
        "cache_write_tokens": 0,
        "output_tokens": 340,
        "reasoning_tokens": 110
      },
      "label": "cumulative",
      "rule_id": "SCOPE_CUMULATIVE_MONOTONIC",
      "reason": "Resumed terminal reading is monotonically higher than the prior reading under a declared cumulative scope.",
      "pre_resume_baseline": {
        "status": "absent",
        "source_id": null,
        "rule_id": "BASELINE_ABSENT"
      }
    }
  ],
  "attempt_delta": null,
  "verdict": "no",
  "verdict_rule_id": "VERDICT_NO_CUMULATIVE_WITHOUT_TRUSTED_BASELINE",
  "verdict_reason": "Resumed terminal reading is cumulative and no trusted pre-resume baseline exists to remove prior usage."
}
```

---

## Explicit Rule Inventory and Fixture Coverage

All rule constants live in `crates/orchestrator-agents/tests/codex_usage_probe/probe.rs`.

### Terminal-Reading Classification Rules

| Rule ID | Code citation (`probe.rs`) | Output label | Fixture / scenario |
| --- | --- | --- | --- |
| `UNSUPPORTED_FIXTURE_VERSION` | lines 15, 331, 366 | `unknown` | `v1/cumulative/*.jsonl` with `fixture_version: "99"` |
| `PARSE_PROTOCOL_VIOLATION` | lines 16, 248 | `unknown` | `v1/invalid/malformed_json.jsonl` |
| `TERMINAL_EVENT_MISSING` | lines 17, 258 | `unknown` | `v1/invalid/missing_terminal.jsonl` |
| `TERMINAL_USAGE_MISSING_OR_INVALID` | lines 18, 269, 280 | `unknown` | `v1/invalid/inverted_usage.jsonl`; a capture with no `cached_input_tokens` (`probe_missing_cached_input_count_stays_unknown_instead_of_reporting_a_reset`) |
| `THREAD_ID_MISMATCH` | lines 19, 379 | `unknown` | `v1/invalid/thread_mismatch.jsonl` |
| `SCOPE_UNDECLARED` | lines 20, 351, 386 | `unknown` | `v1/cumulative/*.jsonl` with `declared_scope: null` |
| `SERIES_MISSING_FOR_SCOPE` | lines 21, 396 | `unknown` | `v1/invalid/missing_terminal.jsonl` (fresh) + `v1/cumulative/resumed_run.jsonl` |
| `SCOPE_CUMULATIVE_FRESH` | lines 22, 341 | `cumulative` | `v1/cumulative/fresh_run.jsonl` (`input: 800, cache_read: 400, output: 150`) |
| `SCOPE_CUMULATIVE_MONOTONIC` | lines 23, 405 | `cumulative` | `v1/cumulative/resumed_run.jsonl` (`input: 1800, cache_read: 1000, output: 340`) |
| `SCOPE_RUN_DELTA_FRESH` | lines 24, 346 | `run_delta` | `v1/run_delta/fresh_run.jsonl` (`input: 800, cache_read: 400, output: 150`) |
| `SCOPE_RUN_DELTA_RESET` | lines 25, 420 | `run_delta` | `v1/run_delta/resumed_run.jsonl` (`input: 400, cache_read: 200, output: 80`) |
| `SCOPE_SERIES_MISMATCH` | lines 26, 411 | `unknown` | `v1/cumulative/contract.json` + `v1/run_delta/*.jsonl` |
| `SCOPE_SERIES_AMBIGUOUS` | lines 27, 426 | `unknown` | `v1/run_delta/contract.json` + `v1/cumulative/*.jsonl` |

### Pre-Resume Baseline Rules

| Rule ID | Code citation (`probe.rs`) | Baseline status | Fixture / scenario |
| --- | --- | --- | --- |
| `BASELINE_NOT_APPLICABLE_FRESH` | lines 30, 590 | `not_applicable` | Fresh run in `v1/cumulative/fresh_run.jsonl` |
| `BASELINE_ABSENT` | lines 31, 444 | `absent` | `v1/cumulative/contract.json` (`pre_resume_baseline: null`) |
| `BASELINE_UNTRUSTED_NOT_BOUNDARY` | lines 32, 455 | `untrusted` | `v1/cumulative_trusted_baseline` with `captured_at_interrupted_boundary: false` |
| `BASELINE_UNTRUSTED_NO_RESTART_PERSISTENCE` | lines 33-34, 465 | `untrusted` | `v1/cumulative_trusted_baseline` with `survives_process_restart: false` |
| `BASELINE_UNTRUSTED_SOURCE_NOT_ALLOWED` | lines 35-36, 479 | `untrusted` | `source_id: "codeburn"` with `allowed_baseline_sources: []` |
| `BASELINE_UNTRUSTED_VERSION` | lines 37, 489 | `untrusted` | `version: "99"` |
| `BASELINE_UNTRUSTED_COUNTERS_INVALID` | lines 38, 502 | `untrusted` | Opening `input_tokens: 9999` exceeding closing `1800` |
| `BASELINE_UNTRUSTED_BELOW_PRIOR_READING` | lines 39-40, 512 | `untrusted` | `v1/cumulative_trusted_baseline` with every opening counter set to `0`, below the prior fresh reading |
| `BASELINE_TRUSTED` | lines 41, 521 | `present` | `v1/cumulative_trusted_baseline/contract.json` (`source_id: "synthetic_boundary_counter"`, opening `input: 1100, cache_read: 600, output: 210, reasoning: 70` -> `attempt_delta` `input: 700, cache_read: 400, output: 130, reasoning: 40`) |

### Attribution Verdict Rules

| Rule ID | Code citation (`probe.rs`) | Verdict | Condition |
| --- | --- | --- | --- |
| `VERDICT_YES_RUN_DELTA` | lines 44, 553 | `yes` | Resumed label is `run_delta` (`v1/run_delta`) |
| `VERDICT_YES_CUMULATIVE_WITH_TRUSTED_BASELINE` | lines 45-46, 559 | `yes` | Resumed label is `cumulative` and baseline is `present` (`v1/cumulative_trusted_baseline`) |
| `VERDICT_NO_CUMULATIVE_WITHOUT_TRUSTED_BASELINE` | lines 47-48, 565 | `no` | Resumed label is `cumulative` and baseline is `absent` or `untrusted` (`v1/cumulative` and all untrusted cases) |
| `VERDICT_UNKNOWN_UNRESOLVED_READING` | lines 49, 571 | `unknown` | Resumed label is `unknown` (all invalid/conflicting cases) |

---

## Synthetic Verification vs. Live Capture Requirements

### What the synthetic fixtures verify

1. The probe parses synthetic Codex `exec --json` captures through the real `orchestrator_agents::Parser` and `codex_turn_usage` without spawning `codex`, reading the home directory, using the clock, or accessing the network.
2. Versioned contracts and counter series cleanly separate `cumulative`, `run_delta`, and `unknown` readings, and fail closed to `unknown` on protocol violations, missing `turn.completed`, inverted counters (`cached_input_tokens > input_tokens`), missing `cached_input_tokens`, thread ID mismatch, missing prior reading, undeclared scope, scope-series disagreement, ambiguous monotonic `run_delta`, and unsupported versions.
3. Baseline trust evaluation enforces all four trust requirements (interrupted-boundary capture, survival across process restart, contract allowlisting, and recognized version), rejects an opening reading below the prior reading, and uses non-underflowing counter subtraction.
4. Probe output emits sanitized counter metadata only (`probe.rs:300-321`) and drops all free text, thread IDs, and contract notes (`probe_output_contains_no_free_text_from_fixtures`).

### What still requires a real Codex capture (outside this sandbox)

1. **Live `codex exec` + `codex exec resume` behavior:** A real capture on the pinned Codex CLI version is needed to observe whether `turn.completed.usage` on a resumed run after an interrupted attempt reports cumulative thread totals or a per-run delta.
2. **Interrupted-attempt boundary behavior:** A real interrupted attempt (process killed before `turn.completed`) must be observed to verify whether Codex writes any durable, versioned, machine-local boundary counter that survives process restart and can be explicitly allowlisted by MCAO.
3. **DPES-1299 unblocking condition:** Until a live capture establishes either (a) consistent `run_delta` reporting on `codex exec resume`, or (b) an allowed, versioned, restart-safe opening counter for cumulative reporting, DPES-1299 must remain blocked.
