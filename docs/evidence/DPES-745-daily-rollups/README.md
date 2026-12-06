# DPES-745 daily rollups: acceptance re-verification

Board item DPES-745 (Jira DPES-745, parent DPES-735), checked against origin/main `aa7874df`
on 2026-12-06. No DPES-745 evidence document existed on origin/main; this is the single one.

Merged slices:

- 745-1, pure daily rollup builder: [PR #1054](https://github.com/mc-innersource/motif-mcao/pull/1054)
- 745-2, per-home rollups with the join key and `home_id`: [PR #1976](https://github.com/mc-innersource/motif-mcao/pull/1976)

Held slices:

- 745-3, gh-aw activity source: waits on the gh-aw owner.
- 745-4, SIEM rollup event: waits on the contracts owner (CC-1, CC-2).

Join key: the lowercased GitHub login and the UTC day `YYYY-MM-DD`, with `home_id` on every row.
The gh-aw side of the join is not in this repository.

Evidence here is local and offline. The Rust tests run in CI. No row has deployed or live evidence.

## Verdicts

| Criterion | Verdict | Local offline coverage | Deployed or live evidence |
| --- | --- | --- | --- |
| Board: a day with no PR still yields a rollup | Met | `tests/daily_rollups.rs::a_day_without_a_pull_request_still_yields_a_rollup`; `src/daily_rollup.rs` test `rollup_for_day_without_pr_has_zero_pr_events`; `tests/daily_rollups.rs::pull_request_changes_count_on_their_own_day_and_a_day_without_one_has_none` | None |
| Board: rollup joins gh-aw by human/date | Blocked on held slice 745-3 | The key is emitted and tested: `tests/daily_rollups.rs::two_homes_for_one_human_keep_their_own_rows_and_their_totals_are_not_summed` asserts one shared (login, day) key across two homes; `src/daily_rollup.rs` test `a_login_is_keyed_lowercased_and_anything_else_is_refused` | None. The join itself is not in this repository |
| Jira AC1: zero-PR day joins gh-aw on user/date | Partly met | The zero-PR half is the first row above | Join blocked on 745-3 |
| Jira AC2: two homes, many PR runs, each home identifiable, totals not multiplied | Met locally for identity and totals; join blocked | `two_homes_for_one_human_keep_their_own_rows_and_their_totals_are_not_summed`; `pull_request_changes_count_on_their_own_day_and_a_day_without_one_has_none`; `a_history_longer_than_one_store_page_is_folded_in_full` | None |
| Jira AC3: delayed replay lands in the approved original day; idempotent correction | Blocked on the approved late-arrival contract (Jira marks it BLOCKING) | Current rule: a row's day is its `observed_at` append instant, the same instant the SIEM envelope uses as `ts` (`siem_spool.rs`, `project_row`). `tests/daily_rollups.rs::the_append_instant_sets_the_day_and_a_row_without_one_falls_back_to_created_at` pins it. `a_day_without_events_has_no_row_and_reading_writes_nothing` shows a read repeats and writes nothing. No replay writer exists in this repository | None |
| Jira T1: contract fixture, agent work without PR plus same-user gh-aw work | Partly met | Agent work without a PR: first row. gh-aw work: none | Blocked on 745-3 |
| Jira T2: many-home, many-run fixture asserts cardinality and totals | Met locally for homes and PR runs | As in AC2 | None |
| Jira T3: replay across midnight under the approved timezone and day rules | Blocked on the approved day contract | UTC midnight: `tests/daily_rollups.rs::each_utc_day_with_activity_gets_one_row_oldest_first_and_midnight_starts_the_new_day`; `src/daily_rollup.rs` test `midnight_boundary_assigns_exact_midnight_to_new_day_and_one_second_before_to_previous_day` | None |
| Edge: UTC day boundary | Met | As in T3 | None |
| Edge: DST-free days | Met by construction. The store path always uses the UTC zone (`ROLLUP_TIME_ZONE`). The DST test covers only the generic builder | `src/daily_rollup.rs` test `dst_spring_forward_day_in_america_new_york_spans_23_hours` | None |
| Edge: same human on two homes | Met | `two_homes_for_one_human_keep_their_own_rows_and_their_totals_are_not_summed` | None |
| Edge: login case folding | Met | `src/daily_rollup.rs` test `a_login_is_keyed_lowercased_and_anything_else_is_refused`; the two-homes test passes `Octo-Cat` and `OCTO-CAT` | None |
| Edge: empty days | Met | `a_day_without_events_has_no_row_and_reading_writes_nothing`; `a_home_with_no_journal_rows_has_no_rollups`; `src/daily_rollup.rs` test `an_empty_journal_folds_to_no_rollups` | None |
| Edge: very large history | Met locally | `a_history_longer_than_one_store_page_is_folded_in_full` runs the real SQL cursor over histories of one row past a page, exactly two pages, and one row past two pages. Memory is per day, per kind, and per distinct task on a day, not per event | None |
| Edge: stable ordering | Met | Days are kept in a `BTreeMap`; `src/daily_rollup.rs` test `rollups_are_sorted_ascending_by_day_and_kind_counts_sum_to_event_count`; kinds are kept in a `BTreeMap` | None |
| Edge: no content in a rollup | Met by query shape and by test | The page query reads `sequence`, `observed_at` or `created_at`, `task_id`, and `kind`. It never reads `payload`. `a_rollup_carries_counts_and_kind_names_and_no_payload_text` | None |
| Jira completeness: expose completeness; never treat missing source as zero | Not met. Blocked on the approved completeness rule (Jira BLOCKING) | None. Rows removed by `rotate_audit_chain` are absent from rollups with no marker. No product caller of rotation exists today | None |
| Jira aggregate key `user.id` | Diverges: the key is the GitHub login | Join-key decision recorded on 2026-12-04 (PR 1976) | None |
| Jira repo and PR linkage (optional scope) | Not implemented; optional | None | None |
| Jira Pi extension criteria; Pi compatibility | N/A: no Pi extension files or harness code changed | None | None |

## Defects

No defect found in the rollup code on origin/main, so no fix commit is part of this change.
The gaps were missing offline tests: pages through the real SQL cursor, two homes, PR change
counting, empty homes and days, and the no-content check.

## Residual risks and held decisions

- Human at read time: the `human` on every row is the login `gh` reports when the command runs,
  applied to the whole journal. The journal stores no actor per event, so after a login change
  earlier days carry the new login. Owner decision: store the actor per event, or accept the key.
- Completeness: rows deleted by rotation are silently absent. Needs the approved completeness rule.
- Late events: a row's day is its append instant. An event recorded after it occurred lands on its
  append day. Needs the approved late-arrival rule; the occurrence time is not stored today.
- One snapshot per read: a read holds one transaction across all pages, so a rotation cannot mix
  counts. On a very large WAL journal that transaction delays checkpoints. Chunked reads would give
  up that guarantee, so the single snapshot is kept.
- Legacy rows: rows written before migration 0091 have no `observed_at`. Their `created_at` is
  whole-second write time, which always falls on the same UTC day as the write, so the fallback
  picks the right day.

Rust tests run in CI only. Static checks and the trivy scan are recorded in the pull request body.

## Live proof remaining

- A run of `agent-orch daily-rollups` against a real signed-in GitHub login on a deployed home.
- The gh-aw join (slice 745-3) and the SIEM rollup event (slice 745-4).
