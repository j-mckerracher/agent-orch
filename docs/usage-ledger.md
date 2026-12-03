# Usage ledger and `usage.summary` (M7-06)

Plan: /Users/mckerracher.joshua/Code/agent-orch-worktrees/mckerracher-joshua-mclm-friendly-guide/docs/technical-implementation-plan.md
(gap analysis D-11: cost is shown as unknown until reported, never as zero).

## What adapters report (spike)

| Adapter | Tokens | Cost | Source of the figures |
| --- | --- | --- | --- |
| Codex (`exec --json`) | yes: `turn.completed.usage` (`input_tokens` includes `cached_input_tokens`; `cache_write_input_tokens`, `output_tokens`, `reasoning_output_tokens`) | never | recorded runs in `docs/evidence/m1-05-macos/` |
| Claude Code (`stream-json`) | yes: terminal `result.usage` (`input_tokens` excludes cache) | yes: `result.total_cost_usd`, a list price computed by the CLI, not provider billing | recorded run `docs/evidence/m4-02-macos/20261107T215309-0700.stdout.jsonl` |
| OMP RPC (`--mode rpc` / `rpc-ui`) | yes: per-turn `message_end.message.usage` and cumulative `get_session_stats` (`tokens.{input,output,reasoning,cacheRead,cacheWrite}`) | yes: `usage.cost` / `get_session_stats.cost` (marked estimated) | Models are recorded as `provider/model`; `usage_prices::canonical_model` strips the `provider/` prefix when estimating costs from the native table. |

Before M7-06 every adapter discarded this data.

## Normalization

`UsageReport` (crate `orchestrator-agents`, `usage.rs`) is taken from an
adapter with `AgentHandle::take_usage()`. `input_tokens` is fresh input only
(Codex cached tokens are subtracted), `cache_read_tokens` and
`cache_write_tokens` are separate, `output_tokens` includes reasoning and
`reasoning_tokens` is informational. Cost is an integer in nano-units of a
currency. A report with no tokens and no cost is dropped. A zero cost or an
all-zero token count is treated as unknown, because a runtime that has no price
or no figures cannot be told apart from a free call.

Claude Code reports `total_cost_usd` as the session's running total on every
`result`, so a long-lived chat session stores each turn's cost as its rise over
the previous total. A total below the previous one means the CLI restarted its
count, so the whole total is that turn's cost. Receipts written before this
change are not rewritten and keep the running total they stored.

No price table exists in the agents crate. Estimated cost is derived in the
store crate at summary time (see "Estimated cost" below); `estimated` receipts
written by something else are still supported by the schema and summary.

Claude Code also reports call telemetry for each turn on its `UsageReport`.
`api_calls` counts the turn's API calls: its top-level assistant messages that carry
usage, each counted once by message id. `first_prompt_tokens` is the prompt size of
the first call, which holds the startup context (hooks, skill listing, instructions).
`peak_prompt_tokens` is the largest prompt size of any call, which shows growth. A
prompt size is input plus cache reads plus cache writes of one call. A call missing
one of those counts leaves its size unknown, and so does the peak. No other adapter
reports these fields. Like the cost, they arrive with the `result` event, so a run that
ends before its result has none. A result with no usage figures writes no receipt, so
its calls stay unknown too. Claude Code's own notices (model `<synthetic>`) are not calls.

## Persistence

Migration `0020_usage_receipts.sql` adds `usage_receipts`. A receipt is unique
per `(task_id, session_id, source, receipt_key)`. Replaying the same
observation is a no-op; a revision replaces it only when its `reported_at_ms`
is strictly newer. A receipt is attributed to the day of its `window_end_ms`, so
a receipt that arrives late lands in the day it belongs to. The migration only
adds a table, so existing data directories upgrade in place.

Migration `0125_usage_receipt_call_telemetry.sql` adds nullable `api_calls`,
`first_prompt_tokens` and `peak_prompt_tokens` columns to `usage_receipts`, each
checked to be `NULL` or non-negative. They hold the call telemetry above and are
`NULL` on every other receipt, including receipts written before the migration.
The record and read paths carry them. `usage.summary` does not sum them yet, and
chat receipts (`conversation_usage_receipts`) do not store them.

The daemon executor records receipts while it supervises the agent: after every
event, at session exit, when the event stream ends or fails, and after a
cancellation, so a canceled run keeps whatever it had already reported (for
Claude Code, the cost on its `result` event only appears if the run got that
far; otherwise the cost stays unknown, never zero). Model text is stored cut to
128 bytes.

A failure to record is only logged to stderr and never fails the run. The
receipt is then lost with no durable signal and no counter; the summary shows
that session as unknown, not as zero, when none of its token receipts is left.
Losing only some of them is a known gap (see Known gaps).

## `usage.summary`

Params: `timezone` (label echoed back), `utc_offset_seconds` (-43200 to 50400),
optional `now_unix_ms`, and optionally both `window_start_unix_ms` and
`window_end_unix_ms` (at most 26 hours) to pin a DST day. The daemon has no
timezone database, so the client supplies the offset, which is applied as fixed
for the window.

Result: `window`, `totals`, `providers[]`. A bucket has `sessions`,
`sessions_with_tokens`, `sessions_with_cost`, `token_status` and `cost_status`
(`unknown`, `partial`, `complete`), and separate `reported` and `estimated`
figures. A token figure that nothing reported is `null`. Costs are
`[{currency, amount}]` decimal strings and are never merged across currencies;
an empty list means unknown. Sessions are counted from their `session.created`
event, so sessions created before the journal existed are not counted.

Chat turns (Global, workstream and project conversations, user and wake turns)
are counted too. Each turn with a receipt in `conversation_usage_receipts` is one
session of its provider, attributed to the day of its `reported_at_ms`. Migration
`0128_chat_usage_receipt_provider.sql` stores the turn's runtime name on each
receipt as `provider`, so a history clear, which deletes the turn, keeps the
attribution. Receipts whose turn was already gone at the backfill are summed
under the provider `unknown`. A turn that has not reported yet is not counted.

Method scope: gated by the `agents` capability.

### Estimated cost (M7-26)

A receipt with tokens but no cost (Codex always; Claude or Pi when the cost is
absent) is priced from a small native table, `usage_prices.rs` in
`orchestrator-store`, when the summary is computed. Nothing is written back:
stored receipts keep their cost, source and model, and a reported cost is never
replaced or recomputed. The estimate goes into `estimated.costs` (USD) only;
the tokens are not repeated there, because they are already in `reported`.

* Table: integer nano-USD per token for input, cache read, cache write and
  output, for the Codex/OpenAI and Claude/Anthropic models in our adapters.
  `version` (currently `2026-11-11.1`) changes with any price edit; `basis` is
  `list_price_standard_tier`; `source` names where the prices were taken.
  Prices are list prices, not a bill. Batch, flex, priority and long-context
  tiers are not modeled, and Anthropic cache writes use the 5-minute rate.
  An estimate may therefore understate. Prices are not refreshed at runtime
  (no network); a new table means a new version.
* Unknown stays unknown: a model that is absent or not in the table, or a
  count the price needs that is `null`, gives no estimate. Never 0. A model
  with no cache-write price accepts a cache-write count of `null` or 0 only.
* A session is estimated whole or not at all: if any cost-less token receipt
  of it in the window cannot be priced, the session contributes nothing, so a
  partial sum is never shown as complete. A session that has a stored
  `estimated` cost receipt is not estimated again.
* Model names are matched case-folded, without a `[context]` tag or a trailing
  `-YYYYMMDD`, with `.` read as `-` for `claude-*`. A Codex stream names no
  model, so the daemon records the model the run was **requested** with
  (`model_selection.model`) on Codex receipts that name none. A Codex run
  started without a model selection has no model and stays unknown. This is a
  requested model, not one the provider reported.

Additive fields (a client must ignore unknown fields and tolerate their
absence, as an older daemon does not send them): each bucket adds
`sessions_needing_estimate` (sessions with a cost-less token receipt),
`sessions_with_estimated_cost`, `sessions_with_known_cost` (reported or
estimated), `estimated_cost_status` (estimated vs. needing) and
`known_cost_status` (known vs. all sessions). The result adds
`price_table: {version, basis, source, currency, models}`. `cost_status` keeps
its meaning, reported only.

## Known gaps

* The CLI workflow path does not record usage.
* Pi usage parsing is unverified (see the spike table).
* Claude cost is a client-side list price and may differ from the bill.
* Estimated cost is a standard-tier list price; Codex runs without a model
  selection have no model and stay unknown.
* A receipt that failed to record (see Persistence) is missing from the sums
  while its session keeps other receipts. If those all report a metric,
  `exceeded` can read `false` while the true count is higher.

## Daily token warnings (DPES-747)

An operator can optionally put `usage-token-warnings.json` in the daemon data
directory. An absent file disables warnings. The file is read on each
`usage.summary` request, so a change takes effect on the desktop's next usage
refresh, on focus, or at local midnight. Example:

```json
{
  "schema_version": 1,
  "rules": [
    { "provider": "codex", "metric": "output_tokens", "limit": 100000 }
  ]
}
```

Each rule names the exact provider ID returned by `usage.summary`, one of
`input_tokens`, `cache_read_tokens`, `cache_write_tokens`, or `output_tokens`,
and a positive unsigned 64-bit integer limit. Input means fresh input; output
already includes reasoning. Categories are evaluated separately. Duplicate
provider/category rules, unknown configuration fields or versions, invalid
limits, more than 32 rules, nonregular files and files over 16 KiB are refused.
Replace the file atomically when editing it to avoid a temporarily incomplete
configuration.

The optional `token_warnings` result has `schema_version: 1`, a `state` of
`off`, `ok`, `invalid_configuration`, or `unavailable`, and `rules`. Each result
rule contains `provider`, `metric`, decimal-string `limit` and nullable
decimal-string `observed`, and nullable boolean `exceeded`. Strings preserve
the complete counter range. Unknown counts produce nulls. The desktop shows
configuration/read failures without hiding the usage figures.

A warning appears only when a recorded count is strictly greater than its
limit. Equality does not exceed. `exceeded` is `false` only when the count is
at or below the limit and, for every session of that provider in the window,
every provider-reported receipt, a cost-only one included, reports the rule's
own metric; otherwise it is `null`. A partial count is a lower bound over
actual stored receipts in the same reporting window as the usage summary, so an
unexceeded partial count does not establish that usage stayed under the limit.
The existing client supplies the local-day window, including DST boundaries. No
separate billing day is inferred.

Each refresh recomputes current deduplicated receipts. Replays do not add
tokens; later receipt revisions replace earlier values in their original day.
Corrections can raise or clear a warning. The UI renders one row per rule and
does not append repeated notifications or journal events. The warning opens
the usage details and shows provider, category, count, threshold and the
window. It never blocks execution, admission, verification or merging.

This token-only warning uses MCAO-started runs. Other local tools remain a
separate source. A harness with no recorded count remains unknown, with no
invented monetary value. Optional spend alerts still require the approved
pricing, currency, threshold and delivery contract described in DPES-747;
they are not enabled by this configuration. Repository enablement remains
subject to its existing review gate.

## AI usage from local tools (DPES-1105)

`usage.summary` covers only runs MCAO started. `usage.localTools` (with
`usage.localTools.setEnabled` and `usage.localTools.refresh`) reports the
usage that Claude Code, Codex and GitHub Copilot recorded on this machine in
their own session files. It is a separate source and is never added to the
figures above.

* Opt-in and default off. Turning it on is consent to read the session files;
  installing the reader is a separate matter. Turning it off stops every read,
  kills a running reader and drops the cache.
* Turning it on checks for the reader at once. A build with no reader reports
  why straight away, with no figures and no reader process started: `not_bundled`
  for a release build without the bundle, `not_installed` for a development
  build with no codeburn at the override or on `PATH`. The control then says
  what to do (install a release build, or install the pinned codeburn for a
  development build).
* The control is disabled only while a change is being saved; the popover then
  says "Saving the setting." It is never disabled because of the reader.
* While the reader is starting or running, the popover re-reads the daemon
  every second; otherwise every 15 seconds. A read only returns the cache.
* The top bar pill shows the reported cost. When none is reported and no
  session started in the window, it says "nothing recorded yet". When sessions
  started but none carried a cost, or the daemon's answer could not be read, it
  says "not available". Neither is drawn as `$0`: a missing cost is not zero.
  The popover keeps the full reason and the window.
* Estimates only. Costs are list-price estimates from the reader's price table
  (`basis` is not provider billing). A model without a price is counted as
  unpriced and makes the total a lower bound; it is never zero.
* Reader: codeburn, pinned to one version in `crates/orchestrator-local-usage/codeburn-pin.json`
  with the SHA-256 of the files it runs. Locations, in order: the bundle beside
  the daemon executable (`codeburn/node[.exe]`, `codeburn/pkg/dist/cli.js`);
  then, in debug builds only, `AGENT_ORCH_CODEBURN_BIN` and `PATH`. Release
  builds never use `PATH`.
* Only usage counters leave the reader's output. Model names, repository names,
  paths and session ids are dropped by the parser and never stored or logged.
* Offline: the reader is started with `CODEBURN_PRICING_SNAPSHOT_ONLY=1`,
  `CODEBURN_FX_NO_FETCH=1`, a cache directory inside the daemon data directory,
  and an allowlisted environment with no proxy variables.
