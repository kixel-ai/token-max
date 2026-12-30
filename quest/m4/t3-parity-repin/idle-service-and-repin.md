# [M] Audit T3 idle compaction, apply schema-gated compatibility, and re-pin SOURCE

## Goal

Audit current `IdleCompaction.ts`, `IdleCompactionService.ts`, and
`ClaudeAdapterV2.ts` against `src/t3/guards.rs` and `src/idle.rs` up to the
audited `pingdotgg/t3code` revision, apply the maintainer's schema-gated
older-T3 compatibility policy to recover provably sound `DRIFTED` guards while
keeping unprovable upgraded-DB spans unknown and unobservable in-memory waits
explicitly caveated, and re-pin `t3::SOURCE`, `docs/t3.md`, and
`docs/reference.md`.

## Plan

Verified code paths (`main` at `f4c835a`):

- `src/t3.rs:22`: `pub const SOURCE` pinned to
  `https://github.com/pingdotgg/t3code/tree/c4ce7b0fd74f6beb37ed6034f5c8416e5aa7e165 (2026-11-08)`,
  surfaced in `T3IdleCheck.base.sources` at `src/idle.rs:2492`.
- `src/t3/guards.rs:9-12, 35, 37-143`: `SOURCE` vs `3dbb3cf` guard comment,
  `DRIFTED` constant ("T3 records no version"), `THREAD` / `ENTITIES` /
  `IGNORED` event-type allowlists (including the post-`c4ce7b0` comments at
  lines `37-39` and `78-81`), and `VALUE` SQL reduction.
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
  (`c4ce7b0`), `ClaudeAdapterV2.ts` (`c4ce7b0`), post-`c4ce7b0` event-type
  commit links (`docs/t3.md:270-276`), and predicate-drift / server-liveness
  caveats.
- `docs/reference.md:2117-2143`: user-facing `t3-idle-compaction` description
  (currently states that `onReturn` only assumes the SDK resume dialog and
  "needs no T3 lifecycle guard").

Steps:

1. **Audit `IdleCompaction.ts`, `IdleCompactionService.ts`, and `ClaudeAdapterV2.ts` through the target SHA:**
   - Use the target `pingdotgg/t3code` commit SHA and marker matrix recorded in
     the non-idle audit section of `docs/t3.md`, and verify
     `test/fixtures/t3-schema.sql`'s header SHA matches that same target commit
     (if advancing to a newer SHA or reconciling a concurrent update from
     `/quest/m4/t3-guards-rebuild-io.md`, re-verify all 14 non-idle modules and
     `test/fixtures/t3-schema.sql` so the entire adapter pins cleanly to one
     audited commit).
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
2. **Implement schema-marker probes and apply the older-T3 compatibility policy:**
   - Implement the read-only SQLite schema/migration marker probe helpers from
     the marker matrix proven in the non-idle audit section of `docs/t3.md` directly
     alongside their guard callers in `src/t3.rs` / `src/t3/guards.rs` (running
     within the existing read-only snapshot transaction, respecting
     `VALUE_BOUND`, and keeping any post-`c4ce7b0` table optional so `c4ce7b0`
     DBs never fail with `Unavailable::Schema`).
   - Apply the marker matrix's ancestry rule per gap. A server-clocked arm with
     `occurredAt > effect_sql_migrations.created_at` was evaluated by at least
     that migration revision and its ancestors. Keep same-second ties,
     downgrade spans, and gaps observed while an older server process still runs
     conservatively. Codex's held-turn path copies the provider-supplied
     `payload.turn.completedAt` without a server-clock comparison, so those gaps
     need an independent timestamp bound before using the rule.
   - Update the 4 currently `DRIFTED` guards (`workflow_step`,
     `lost` / `restartCancelledBackgroundWork`, `modelSelection`, and
     `Tasks::Some` / `self.live` background tasks and session crons vs
     subagents/commands/monitors) plus any newly discovered predicate/service
     deltas:
     - Where the DB markers paired with a **per-gap** migration/event time or
       sequence bound soundly prove a gap was evaluated by a post-change T3
       revision (ruling out a pre-upgrade binary), apply that revision's
       predicate deterministically instead of emitting `DRIFTED`.
     - Remember that `RETAINED_EVENT_HISTORY` (~24h) is a retention **floor**
       with no upper bound (`Boundary.since` is `None` when never pruned):
       whenever an in-place upgraded DB could still hold pre-upgrade
       events/runs (including events older than 24h in a late-pruned or
       never-pruned DB), or whenever the evaluating revision cannot be proven
       for that gap, stay conservative and emit `DRIFTED` / unknown.
     - **Databases newer than the audited target SHA:** any unknown
       `event_type` continues to leave guards `UNSUPPORTED` (unknown) from then
       on; for supported event types and schemas whose markers are at or above
       the audited target SHA, apply the pinned target revision's predicate and
       state explicitly in `T3IdleCheck.base.assumptions` and `docs/t3.md` that
       databases newer than `t3::SOURCE` are assumed to follow the pinned
       predicate.
     - Preserve the rule that a hold every applicable revision shares (such as
       a settled/archived/deleted thread or pending runtime request) stays
       known alongside any `DRIFTED` state.
3. **Model observable `IdleCompactionService.ts` rules and separate conditional assumptions from unknown guards:**
     - Model every `IdleCompactionService.ts` rule observable from
     `statev2.sqlite` (using the scheduled-task tables and columns in
     `test/fixtures/t3-schema.sql`, kept
     optional on `c4ce7b0` databases): scheduled-task warm-cache compaction in
     non-`off` modes when the next run misses cache expiry (`0923c44`),
     scheduled-task warm-cache reuse holds (`f4b9d9a`, `137283e`), and any
     persisted interrupted-`/compact` retry or return-compaction skip rules
     (`0aac38f`, `0a80af2`), gated by the same compatibility policy where older
     revisions lacked the rule.
   - Explicitly separate how unobservable in-memory waits are surfaced per
     `AGENTS.md` ("Say plainly when a cost can't be measured; never hide the
     setting or guess a number"):
     - **Conditional assumption on a priced scenario:** Any in-memory wait that
       could apply to *any* gap with no SQLite footprint (such as an unsettled
       in-flight checkpoint capture, a live session owing a background wake, or
       an in-memory background compaction prep lock when SQLite records no
       marker for it) is stated explicitly in `T3IdleCheck.base.baseline` /
       `assumptions`, `docs/t3.md`, and `docs/reference.md:2117-2143` — matching
       how server liveness is handled today (`docs/t3.md:295-300`), rather than
       marking every eligible gap unpriced.
     - **`PeriodStatus::Unknown` (gap left unpriced):** Reserved strictly for
       gaps where `statev2.sqlite` holds recorded evidence that a wait or
       unresolved state may have applied (or lacks required persisted records
       such as pruned/oversized/reordered/drifted state), while never inferring
       idle/clear from an absent required record.
   - Update `docs/t3.md` and `docs/reference.md:2117-2143`
     (`t3-idle-compaction`, including updating the claim that `onReturn` "needs
     no T3 lifecycle guard" if `0923c44` triggers warm-cache scheduled-task
     compaction under `onReturn`).
4. **Re-pin `t3::SOURCE`, file citations, and stale prose, and verify with synthetic tests:**
   - Re-pin `t3::SOURCE` (`src/t3.rs:22`), the top-level pin in
     `docs/t3.md:3-5`, and all file-blob links in `docs/t3.md` (including
     `IdleCompaction.ts`, `IdleCompactionService.ts`, `ClaudeAdapterV2.ts`, and
     `antigravityAuthSupport.ts`) to the single audited `pingdotgg/t3code`
     commit SHA and date.
   - Do **not** blindly rewrite historical commit links (`docs/t3.md:270-276`:
     `0597b9e`, `5f6bbfe`, `d19467a`, `2770bf3`) to the new pin SHA: drop the
     superseded "four added since" / `3dbb3cf` post-pin prose once those events
     and predicate changes are part of the pinned revision, and update every
     stale comment or user-facing string claiming T3 records no version or
     treating those events as newer than the pin (`src/t3/guards.rs:9-12, 35,
     37-39, 78-81` and `docs/t3.md:268-287`).
   - Keep and extend synthetic unit and integration tests in
     `src/t3/guards.rs`, `src/t3.rs`, and `src/idle.rs` (running against both
     `test/fixtures/t3-schema.sql` and the preserved `c4ce7b0` fixture)
     covering:
     - Current-T3 (marker-proven) resolution of all 4 previously `DRIFTED`
       guards and every modeled `IdleCompactionService.ts` rule.
     - Older-T3 (`c4ce7b0`) fixtures and mixed / in-place upgraded-DB boundary
       fixtures — specifically including pre-upgrade events **older than 24h**
       in a never-pruned or late-pruned database — proving conservative
       `DRIFTED`/unknown behavior whenever pre-upgrade events could survive,
       plus all `#541` held-out and negative regression cases.
     - Conditional-assumption vs recorded-evidence-`Unknown` and absent-row
       cases confirming truthful output in `T3IdleCheck`, `report`, and
       `doctor`.
     - Privacy sentinels (no prompt, message text, tool arguments, or task
       descriptions leave SQLite) and `projection_queries_follow_t3_indexes`.
   - Run `just check`.

## Closes

- [#548](https://github.com/kixel-ai/token-max/issues/548) - Audit T3 idle-compaction parity and re-pin SOURCE past c4ce7b0

## Related

- [Bound t3::guards::Reader::rebuild SQLite I/O and skip dead rebuilds](/quest/m4/t3-guards-rebuild-io.md) - coordinates changes in `src/t3/guards.rs`

## Role

- code
