# [M] Audit T3 idle compaction, apply schema-gated compatibility, and re-pin SOURCE

## Goal

Audit current `IdleCompaction.ts`, `IdleCompactionService.ts`, and
`ClaudeAdapterV2.ts` against `src/t3/guards.rs` and `src/idle.rs` up to the
audited `pingdotgg/t3code` revision, apply the maintainer's schema-gated
older-T3 compatibility policy to recover provably sound `DRIFTED` guards while
keeping unprovable upgraded-DB spans and unobservable in-memory server waits
explicitly conservative/unknown, and re-pin `t3::SOURCE` and `docs/t3.md`.

## Plan

Verified code paths (`main` at `f4c835a`):

- `src/t3.rs:22`: `pub const SOURCE` pinned to
  `https://github.com/pingdotgg/t3code/tree/c4ce7b0fd74f6beb37ed6034f5c8416e5aa7e165 (2026-11-08)`,
  surfaced in `T3IdleCheck.base.sources` at `src/idle.rs:2492`.
- `src/t3/guards.rs:9-12, 35, 37-143`: `SOURCE` vs `3dbb3cf` guard comment,
  `DRIFTED` constant, `THREAD` / `ENTITIES` / `IGNORED` event-type allowlists,
  and `VALUE` SQL reduction.
- `src/t3/guards.rs:635-637, 719-725, 940-970, 1050-1077`: the four currently
  `DRIFTED` guards:
  1. `workflow_step` (`agreed(!s.workflow_step)` at `src/t3/guards.rs:943`).
  2. `lost` / `restartCancelledBackgroundWork` (`self.lost` populated with
     `DRIFTED` at `src/t3/guards.rs:721`, checked at `src/t3/guards.rs:964`).
  3. `modelSelection` (`agreed(run.model.is_some() && run.model == thread.model)`
     at `src/t3/guards.rs:966-969`).
  4. `Tasks::Some` (`tasks == Tasks::Some` at `src/t3/guards.rs:1058`) and
     `self.live` non-`dynamic_tool` items (running subagents, commands, and
     monitors vs `background_task` / `claude-session-cron:*` / `dynamic_tool`
     at `src/t3/guards.rs:1060-1068`).
- `src/t3/guards.rs:1810-1945`: existing `#541` synthetic drift tests
  (`background_work_newer_revisions_compact_over_leaves_the_guard_unknown`,
  `state_only_newer_revisions_hold_the_timer_for_leaves_the_guard_unknown`).
- `src/idle.rs:2321-2959`: `t3_idle_checks`, `t3_fire`, `t3_comparison`,
  `T3IdleCheck.base.baseline` / `assumptions` / `uncertainty` / `sources`, plus
  `src/report.rs:4028, 4504-4562` (`t3_idle_unresolved`) surfacing caveats and
  unresolved reasons in `doctor` and report output.
- `docs/t3.md:3-5, 215-227, 268-309`: top-level `c4ce7b0` pin,
  `IdleCompaction.ts` (`c4ce7b0` and `3dbb3cf`), `IdleCompactionService.ts`
  (`c4ce7b0`), `ClaudeAdapterV2.ts` (`c4ce7b0`), and post-`c4ce7b0` event-type
  and drift documentation.

Steps:

1. **Audit `IdleCompaction.ts`, `IdleCompactionService.ts`, and `ClaudeAdapterV2.ts` through the target SHA:**
   - Use the target `pingdotgg/t3code` commit SHA recorded by
     `/quest/m4/t3-parity-repin/audit-non-idle-and-schema.md` (if advancing to
     a newer SHA, re-verify all 14 non-idle modules and `t3-schema.sql` against
     that SHA so the whole adapter pins cleanly to one single audited commit).
   - Audit `apps/server/src/orchestration-v2/IdleCompaction.ts` from `c4ce7b0`
     through the target SHA, including `9cc4018`, `4b840c7`, `3dbb3cf`,
     `0aac38f` (retry interrupted `/compact` and send queued messages after a
     restart), `0a80af2` (skip a return compaction the thread no longer needs),
     and anything newer, plus any newly added `orchestration_events` types for
     `THREAD` / `ENTITIES` / `IGNORED` (`src/t3/guards.rs:40-103`).
   - Audit `apps/server/src/orchestration-v2/IdleCompactionService.ts` from
     `c4ce7b0` through the target SHA, including:
     - `0923c44` (scheduled tasks compact while the cache is warm when the next
       scheduled continuation falls past cache expiry, in any mode except `off`)
     - `c894ec5` (waiting for a background copy/compaction still being prepared)
     - `199d693` (waiting for the turn-end checkpoint capture inside the
       two-minute lead window)
     - `a6acf15` (turn-item / pending-work lookup changes)
     - `f4b9d9a` and `137283e` (waiting when another scheduled task on the same
       thread will reuse the warm cache)
     - anything newer through the target SHA (including live-session
       background-wake obligations, timer arm/wake/re-arm rules, and
       expiry-triggered compaction).
   - Audit `apps/server/src/orchestration-v2/Adapters/ClaudeAdapterV2.ts`
     (`docs/t3.md:222, 302`) for `promptCacheExpiresAt` dating, `resume_return`
     behavior, and `/compact` message/run attribution (`IDLE_RUNS`, `TURN`).
   - Coordinate with `/quest/m4/t3-guards-rebuild-io.md` on `src/t3/guards.rs`
     so `Reader::rebuild` stays bounded and index-backed under
     `projection_queries_follow_t3_indexes`.
2. **Apply the maintainer's schema-gated older-T3 compatibility policy:**
   - Using the provable SQLite schema/migration markers and upgrade-window
     boundaries established by
     `/quest/m4/t3-parity-repin/audit-non-idle-and-schema.md`, update the 4
     currently `DRIFTED` guards (`workflow_step`,
     `lost` / `restartCancelledBackgroundWork`, `modelSelection`, and
     `Tasks::Some` / `self.live` background tasks and session crons vs
     subagents/commands/monitors) plus any newly discovered predicate/service
     deltas:
     - Where the DB markers soundly prove a gap was evaluated by a post-change
       T3 revision (ruling out a pre-upgrade binary), apply that revision's
       predicate deterministically instead of emitting `DRIFTED`.
     - Where an in-place upgraded DB could still hold pre-upgrade events/runs
       within the retention window (or where older-vs-newer revision cannot be
       proven), keep conservative `DRIFTED`/unknown handling — never silently
       assume the new pin for an unidentifiable or mixed-upgrade database.
     - Preserve the rule that a hold every applicable revision shares (such as
       a settled/archived/deleted thread or pending runtime request) stays
       known alongside any `DRIFTED` state.
3. **Model observable `IdleCompactionService.ts` rules and caveat unobservable in-memory waits:**
   - Model every `IdleCompactionService.ts` rule observable from
     `statev2.sqlite` (such as scheduled-task warm-cache compaction in non-`off`
     modes when the next run misses cache expiry, scheduled-task warm-cache
     reuse holds, and any persisted interrupted-`/compact` retry or
     return-compaction skip rules) in `src/t3/guards.rs` and `src/idle.rs`,
     gated by the same compatibility policy where older revisions lacked it.
   - Explicitly represent and document every unobservable in-memory server wait
     (for example: unsettled in-flight checkpoint capture inside the lead
     window when not pinned by persisted events, a live session owing a
     background wake, or in-memory background compaction preparation):
     - Never infer idle/clear from an absent row or hide an unmeasurable gap.
     - Surface unobservable waits as explicit conditional/unknown status and
       caveats in `T3Guards` / `T3IdleCheck` (`baseline`, `assumptions`,
       `uncertainty`, and `doctor` / report output) per `AGENTS.md` ("Say
       plainly when a cost can't be measured; never hide the setting or guess a
       number"), and document the exact observable-vs-unobservable boundary in
       `docs/t3.md`.
4. **Re-pin `t3::SOURCE` and `docs/t3.md`, and verify with synthetic tests:**
   - Re-pin `t3::SOURCE` (`src/t3.rs:22`) and every `pingdotgg/t3code` citation
     in `docs/t3.md` (`docs/t3.md:3-5` and all cited file links across the
     document, folding in the superseded `5a563f8` and `3dbb3cf` notes) to the
     single audited `pingdotgg/t3code` commit SHA and date.
   - Keep and extend synthetic unit and integration tests in
     `src/t3/guards.rs`, `src/t3.rs`, and `src/idle.rs` covering:
     - Current-T3 (marker-proven) resolution of all 4 previously `DRIFTED`
       guards and every modeled `IdleCompactionService.ts` rule.
     - Older-T3 (`c4ce7b0`) fixtures and mixed / in-place upgraded-DB boundary
       fixtures proving conservative `DRIFTED`/unknown behavior where
       pre-upgrade events could survive, plus all `#541` held-out and negative
       cases.
     - Unobservable in-memory wait and absent-row cases confirming explicit
       conditional/unknown output in `T3IdleCheck`, `report`, and `doctor`.
     - Privacy sentinels (no prompt, message text, tool arguments, or task
       descriptions leave SQLite) and `projection_queries_follow_t3_indexes`.
   - Run `just check`.

## Required

- [Audit non-idle T3 modules, refresh schema fixture, and prove schema markers](/quest/m4/t3-parity-repin/audit-non-idle-and-schema.md) - non-idle modules, refreshed schema fixture, and provable schema-marker boundaries must land before re-pinning `t3::SOURCE`

## Closes

- [#548](https://github.com/kixel-ai/token-max/issues/548) - Audit T3 idle-compaction parity and re-pin SOURCE past c4ce7b0

## Related

- [Bound t3::guards::Reader::rebuild SQLite I/O and skip dead rebuilds](/quest/m4/t3-guards-rebuild-io.md) - coordinates changes in `src/t3/guards.rs`

## Role

- code
