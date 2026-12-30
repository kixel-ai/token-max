# [M] Bound t3::guards::Reader::rebuild SQLite I/O and skip dead rebuilds

## Goal

Reproduce `t3::guards::Reader::rebuild`'s excessive SQLite read I/O (~284 GB /
1h 43m on a multi-GiB `statev2.sqlite` + WAL) using `token-max`'s bundled
SQLite, eliminate dead guard rebuilds for commands and threads that do not
consume T3 idle guards (`sessions`/`audit`, Codex threads, and turns outside
the retained idle window), and bound `Reader::rebuild` I/O for `doctor` while
preserving exact output equality across `doctor`, `sessions`, and `audit`.

## Plan

Verified code paths:

- `src/reader.rs:3277-3290`: `scan` calls `crate::t3::enrich` unconditionally
  without passing `options.reach` (`Reach::History` for `doctor`/report,
  `Reach::Window` for `sessions`, `Reach::Replay` for `audit`;
  `src/reader.rs:67-80`, `src/ssh.rs:318-322`).
- `src/t3.rs:2204-2263`: `metadata` builds `by_thread` and `guards::Candidate`
  for every uniquely matched turn across all harnesses (Claude and Codex) and
  all timestamps, running `Selections::read` (`SELECTIONS`,
  `src/t3.rs:1612-1620`), `TURN` (`src/t3.rs:1622-1652`), and
  `guards.rebuild(&candidates)` (`src/t3.rs:2254`) for every thread.
  `src/t3.rs:2406` sets `PRAGMA cache_size=-32768;` (32 MiB).
- `src/t3/guards.rs:143-215, 262-276, 312-406`: `Reader::rebuild` runs
  `events_query` (`LEFT JOIN json_each` over `orchestration_events`),
  `projection_query` (7-way `UNION ALL` with `LEFT JOIN json_each`), and
  `IDLE_RUNS` per thread.
- `src/idle.rs:2328, 2624-2628, 2664, 2736`: `T3Request.guards` is read ONLY
  in `idle::t3_comparison` during `Reach::History` (`doctor`/report), ONLY for
  Claude T3 profiles (`p.harness == Harness::Claude && p.t3.is_some()`,
  matching `src/t3.rs:818`), and never for gaps with `r.end_time < retained_since`
  or `end < since`.
- `src/sessions.rs:648-770` and `src/prices.rs:221-291`: `sessions::export`
  never reads `r.t3`; `prices::service_tier` only reads `r.requested_speed`
  (`src/prices.rs:277`, populated from `SELECTIONS` + `TURN` at
  `src/t3.rs:2584-2603`, independent of `guards`). `audit` uses owner
  attribution, `r.requested_speed`, and `r.mark_compaction(true)`
  (`idle_mode`), never `r.t3.guards`.
- `src/t3.rs:4508-4545` (`a_window_follows_a_nested_subagent_through_its_earlier_parent_to_the_root_owner`
  asserts `window.requests == history.requests` on a Codex fixture) and
  `src/t3.rs:5156-5198` + `test/fixtures/t3-schema.sql`
  (`projection_queries_follow_t3_indexes`, refreshed against the non-idle audit
  target SHA and migration 191, with a preserved c4ce7b0 fixture).

Steps:

1. **Reproduce and profile with bundled SQLite:**
   - Reproduce on a frozen read-only copy of a large `statev2.sqlite` (+ WAL)
     using `token-max`'s bundled SQLite (not system `sqlite3`, whose query
     planner and `json_each` behavior can differ).
   - Capture `EXPLAIN QUERY PLAN`, SQLite statement/page counters, and
     per-query logical/physical read bytes and latency across `events_query`,
     `projection_query`, `IDLE_RUNS`, and `SELECTIONS` (plus `PROVIDER_THREADS`
     and turn-item lookups if material).
   - Compare live `statev2.sqlite` indexes against
     `test/fixtures/t3-schema.sql` (target SHA in `docs/t3.md`) to check for upstream T3
     migration index drift.
2. **Skip dead `Reader::rebuild` work (preserving library contracts):**
   - Pass `options.reach` into `crate::t3::enrich` (`src/reader.rs:3282-3290`)
     and `metadata`:
     - Under `Reach::Window` (`sessions`) and `Reach::Replay` (`audit`), skip
       preparing and calling `guards::Reader::rebuild` completely while keeping
       owner attribution, `requested_speed`, and compaction marking intact.
       Verify before changing that no library caller or test expects
       `Request.t3.guards` under `Reach::Window` or `Reach::Replay` (note
       `src/t3.rs:4542` tests Codex, which skips guards in all reaches so
       `window.requests == history.requests` still holds), and keep
       `T3Request.guards`'s doc comment (`src/model.rs:1610-1612`) accurate.
     - Under `Reach::History` (`doctor`), skip `guards::Reader::rebuild` for
       non-Claude threads (e.g., Codex — T3 idle compaction drives Claude
       sessions only, `src/t3.rs:818`, `src/idle.rs:2328`) and for Claude
       threads/candidates that cannot enter `idle::t3_comparison` (for example,
       turns strictly outside the retained idle window `boundary.since`; take
       care not to skip a pre-`--since` turn whose gap `end` lands at or after
       `--since`, since `src/idle.rs:2625` checks `end < s`).
   - If profiling also implicates `SELECTIONS` (`src/t3.rs:1612-1620`),
     `TURN`'s runs/messages joins (`src/t3.rs:1650-1651`), or other per-thread
     SQL in `metadata` (such as reading oversized/cold `payload_json` overflow
     pages for unrelated rows), fix those measured queries too.
3. **Fix measured `Reader::rebuild` SQLite I/O for `doctor`:**
   - Eliminate the profiled query-plan, index-drift, or per-thread
     `payload_json` overflow-page reread bottleneck inside `Reader::rebuild`
     (`events_query`, `projection_query`, `IDLE_RUNS`) so `doctor` stays
     bounded on multi-GiB `statev2.sqlite` + WAL databases.
   - If upstream T3 migrations drifted past the target SHA, re-copy the migrated
     indexes verbatim into `test/fixtures/t3-schema.sql` and keep
     `projection_queries_follow_t3_indexes` (`src/t3.rs:5156-5198`) enforcing
     indexed plans.
   - **Escalation boundary:** Do NOT introduce a persistent SQLite
     cursor/checkpoint cache unless profiling proves bounded active-Claude
     queries cannot stay fast; escalate to the maintainer before changing a
     breaking `Scan` library contract or adding a persisted cursor format
     (which needs a proven prune/concurrency invalidation contract).
4. **Verification:**
   - Verify exact output equality (before vs after) for `doctor`, `sessions`,
     and `audit` against the frozen representative `statev2.sqlite` copy, and
     record before/after logical and physical read bytes, page misses, and
     wall-clock timings in PR `## Validation`.
   - Keep and extend synthetic tests for pruned, oversized, reordered, and
     unsupported events, snapshot boundaries, `Reach::Window`/`Reach::Replay`
     skipping guard rebuilds while preserving `requested_speed`/ownership, and
     Codex threads skipping guard rebuilds under `Reach::History`.
   - Run `just check`.

## Closes

- [#567](https://github.com/kixel-ai/token-max/issues/567) - t3: Reader::rebuild reads ~284 GB / 1h 43m on large statev2.sqlite

## Related

- [Keep codex sessions --since fast on multi-GiB histories](https://github.com/kixel-ai/token-max/issues/568) - `sessions --harness codex --since` currently also triggers `t3::enrich` and `guards::Reader::rebuild` on large `statev2.sqlite`

## Role

- code
