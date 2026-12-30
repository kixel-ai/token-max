# [M] Keep codex sessions --since fast on multi-GiB histories

## Goal

Profile `token-max sessions --harness codex --since <recent>` on a
representative multi-GiB `~/.codex/sessions` (both with and without T3 state)
to isolate why Codex `--since` scans exceed 60s/600s despite `src/window.rs`'s
summary cache, and reduce cold, interrupted/resumed, and warm `--since` runs to
bounded low latency without weakening `docs/semantics.md`'s exact record-time
window contract.

## Plan

Verified baseline and invariants:

- Per-file window summary caching **already exists** in `src/window.rs`
  ([#441](https://github.com/kixel-ai/token-max/pull/441) /
  [#451](https://github.com/kixel-ai/token-max/pull/451)): `sessions` passes
  `cache: false` (`src/cli.rs:1994`),
  `summaries: Some(cache_dir()?.join("window"))` (`src/cli.rs:2826`), and
  `reach: Reach::Window` (`src/cli.rs:2829`), which calls
  `crate::window::reads` (`src/reader.rs:2988-2997`) before reading full
  transcripts.
- `docs/semantics.md:84-88` and `docs/reference.md:1540-1553` explicitly forbid
  pruning transcripts by file `mtime` or `YYYY/MM/DD` directory names because
  clock skew, copies, or rewrites can leave file metadata older than records
  inside; `sessions --since` must print the exact same lines as reading every
  transcript.

Verified code paths and candidate bottlenecks to measure:

- `src/cli.rs:1932-2041, 2819-2845` (`sessions` CLI wiring and `ScanOptions`).
- `src/discovery.rs:3445, 4077-4091` (`~/.codex/sessions` and
  `~/.codex/archived_sessions` discovery walk).
- `src/reader.rs:2988-2997` (`crate::window::reads` snapshot filtering).
- `src/window.rs:38-56, 81-158, 171-271, 275-456, 460-480, 524-550`:
  - **All-or-nothing persistence (`src/window.rs:81-115`):** `select()` runs
    `summarize()` across every snapshot and calls `store.save()` only once at
    line 114 after all snapshots finish. If a cold multi-GiB run hits a caller
    timeout (such as `quest records flush`'s 600s limit) or is cancelled, zero
    summaries are written and every retry restarts from cold.
  - **Monolithic cache serialization and pruning (`src/window.rs:283, 337-456`):**
    `Store` loads and rewrites one `summaries-<ANALYZER>` file (`postcard` +
    checksum, 7-day `UNUSED` prune at line 283) on any change.
  - **Codex `untimed_matters` over-seeding (`src/window.rs:45-55, 460-475`):**
    `Found::new` sets `untimed_matters: harness == Harness::Codex` (line 472),
    assuming every Codex record carries a timestamp. Any Codex JSONL line
    without a top-level `timestamp` sets `untimed_matters = true` and forces
    `Summary::reaches(since)` (line 54) to read that old transcript whole on
    every warm `--since` scan.
  - **Codex `joins` bloat and transitive-closure fanout (`src/window.rs:140-158, 524-550`):**
    `CODEX` hashes `id`, `session_id`, `parent_thread_id`, `forked_from_id`,
    `turn_id`, `response_id`, `call_id`, `compaction_response_id`,
    `window_id`, and `source.subagent.thread_spawn.parent_thread_id`. Check
    whether non-joining or overly generic/per-call IDs inflate
    `summaries-<ANALYZER>` or cause `close()` (`src/window.rs:140-158`) to pull
    large numbers of historical rollouts into `reader::scan`.
  - **Cold summarization throughput (`src/window.rs:171-271, 559-578`):**
    8-thread `pick` deserialization and fallback parsing overhead across
    multi-GiB JSONL histories.
- `src/t3.rs:791, 1965-1991, 2254`: `--harness codex` still discovers T3 Codex
  instances and runs `PROVIDER_THREADS` + `guards::Reader::rebuild` on
  `statev2.sqlite` (coordinate with
  [Bound t3::guards::Reader::rebuild SQLite I/O and skip dead rebuilds](/quest/m4/t3-guards-rebuild-io.md),
  which removes `guards::Reader::rebuild` from `Reach::Window`).

Steps:

1. **Profile phase breakdown on a representative multi-GiB Codex history:**
   - Measure `token-max sessions --harness codex --since <recent>` both with T3
     state and with T3 excluded so `~/.codex/sessions` time is cleanly
     separated from `statev2.sqlite` time (noting what
     `/quest/m4/t3-guards-rebuild-io.md` removes).
   - Capture per-phase wall time, CPU time, bytes read, and counts for:
     `discover`, `window::Store::load`, `window::summarize` (hits vs misses),
     `window::Store::save` (cache bytes and `joins` counts), `window::close`
     (seeded count, untimed-seeded count, transitive fanout count, selected
     files and bytes), `reader::scan`, and `t3::enrich`.
2. **Fix the measured Codex bottlenecks while preserving exactness:**
   - Persist summarized entries incrementally or per batch/time slice (keeping
     atomic on-disk safety on interruption or concurrent scans) so a cancelled
     or timed-out cold scan preserves progress instead of losing 100% of work
     at `src/window.rs:114`.
   - Fix any measured over-seeding or bloat in `src/window.rs` / `src/reader.rs`:
     - If untimed non-priced Codex records trigger `untimed_matters`, tighten
       Codex's untimed check (analogous to Claude's `priced(kind)` at
       `src/window.rs:478-480`) to only records the reader can price or fail on
       without a timestamp.
     - If `CODEX` (`src/window.rs:524-550`) collects IDs that never join across
       files or cause excessive cache size / `close()` fanout, narrow `CODEX`
       joins to the exact identifiers `reader::scan`, `sessions`, and `t3`
       actually join across transcripts.
     - Optimize cold summarization parsing or `Store` I/O / serialization if
       profiling shows them dominating cold or warm latency.
   - Update `docs/reference.md:1568-1595` if the window summary cache's
     persistence or on-disk behavior changes.
   - **Contract & escalation boundary:** Preserve `docs/semantics.md:84-88`'s
     exact record-time window contract (no unproved `mtime` or `YYYY/MM/DD`
     directory pruning). Escalate to the maintainer ONLY if profiling proves
     exact record-time summarization cannot meet the latency bar on multi-GiB
     histories.
3. **Verification:**
   - Add synthetic multi-file Codex tests (in `src/window.rs` and
     `tests/cli.rs`) covering cold `--since`, interrupted/resumed
     summarization (verifying partial progress persists and the resumed run
     reuses cached summaries), warm `--since`, untimed non-priced Codex lines
     (if applicable), and cross-file Codex joins (parent/subagent, fork,
     resumed session, duplicate response/turn, T3 join), proving `sessions
     --since` output is byte-for-byte identical to full-history scans even when
     file `mtime` and `YYYY/MM/DD` paths predate `--since`.
   - Record before/after cold and warm timings and selected-file counts in PR
     `## Validation`.
   - Run `just check`.

## Closes

- [#568](https://github.com/kixel-ai/token-max/issues/568) - token-max sessions --harness codex --since times out (>600s) on multi-GiB ~/.codex/sessions

## Related

- [Bound t3::guards::Reader::rebuild SQLite I/O and skip dead rebuilds](/quest/m4/t3-guards-rebuild-io.md) - `sessions --harness codex --since` also incurs `t3::enrich` / `guards::Reader::rebuild` on large `statev2.sqlite`

## Role

- code
