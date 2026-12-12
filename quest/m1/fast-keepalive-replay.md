# [L] Speed up keepalive cap replay in doctor

## Goal

`keepalive::keepalive_checks` no longer dominates repeat `token-max doctor` runs
on large histories: both the super-linear per-session replay cost and single-core
bottleneck are reduced while keeping deterministic ordering, bounded peak RSS,
and byte-identical `doctor` recommendations, evidence, and exit status.
Non-goals: persisting or caching replay results across runs, changing keepalive
billing/simulation semantics, and native transcript or T3 SQLite reading.

## Plan

- On a 1.62M-request / 29,045-session history (measured in
  [kixel-ai/token-max#419](https://github.com/kixel-ai/token-max/pull/419)),
  `keepalive::keepalive_checks` (`src/keepalive.rs:179`) accounts for 59% of
  samples on an unchanged repeat run (500 s total, 85% serial on 1 of 8 cores),
  mostly inside `compaction::Simulator::step` via `Replayer::run` and
  `compaction::replay_windows`. Shifting the frozen clock back six hours cut
  total instructions by ~60%, pointing to super-linear scaling on busy recent
  sessions.
- First profile and count simulator steps, events, and allocations by
  session-size bucket and ping cap on a fixed window, and build a synthetic
  long-session benchmark fixture to explain the super-linear scaling before
  spending extra cores.
- Cut redundant work per session before and alongside parallelizing:
  - Share cap-independent preparation across ping caps (such as sorting/indexing
    recorded requests, events, and idle-summary lookups in `Replayer::expand`,
    `src/keepalive.rs:235-285`, and avoiding O(N^2) scans over
    `options.summaries` / `main` inside loops) without sharing mutable
    cap-dependent simulation state.
  - Replay independent sessions (or profile lines/caps) across a bounded pool of
    scoped worker threads (matching `replay::analyze`'s core budget) and merge
    results in deterministic order so report output is byte-identical.
- Verify identical `doctor` reports, `--details`, and exit codes on all
  synthetic keepalive tests (including idle compaction interactions, multi-cap
  ties, and long sessions) plus a private, read-only frozen real corpus pinned
  to one core type (`taskset -c 0-7`, `perf stat -e cpu_core/instructions/u`,
  `libfaketime` with `NO_FAKE_STAT=1`, live working-directory state frozen),
  reporting only aggregate elapsed time, total user instructions, and peak RSS
  for cold, unchanged, and append runs without retaining transcript excerpts,
  plus `just check`.

## Closes

- [#431](https://github.com/kixel-ai/token-max/issues/431)

## Related

- [Parallelize cold native transcript reading and drop finished pages on Linux](/quest/m1/parallel-transcript-reading.md) - addresses cold transcript reading in the same `doctor` pipeline
- [Make fresh T3 SQLite attribution leaner on evicted caches](/quest/m1/lean-t3-attribution.md) - addresses evicted-cache T3 SQLite attribution in the same `doctor` pipeline
