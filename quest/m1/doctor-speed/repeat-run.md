# [L] Shorten repeat doctor runs beyond the scan cache

## Goal

An unchanged or slightly updated large history's `doctor` report arrives
much sooner than with the scan cache from
[kixel-ai/token-max#317](https://github.com/kixel-ai/token-max/pull/317)
alone, with the same report, details and exit status.

## Plan

With the scan cache, an unchanged 30 GB history (34,271 Claude Code and
Codex transcripts, 1.38M requests) used about half the user-mode instructions
of the build before it, but its wall time fell far less. A phase-timed
unchanged run spent about:

- 35 s applying cache entries, decoded and applied on the scan's single thread
- 31 s attributing T3 Code requests from its 20 GB `statev2.sqlite`
- 6 s on OpenCode, Antigravity and controls
- 100-120 s in analysis, which is never cached

Peak RSS on an unchanged run is about 0.4 GiB above the uncached build's.

Decided 2026-12-06 (maintainer, /quest-import): this quest owns reusing
work across runs whose inputs haven't changed: decoding and applying cache
entries, and T3 attribution. The first-run quest owns making analysis and a
fresh T3 attribution faster, which helps both kinds of run, and this quest
measures after it lands. Caching analysis results is out of scope ✅ (rejected:
reusing whole reports), because a clock tick or a price or profile change can
change the output with no transcript rewrite.

The first-run quest ended with
[kixel-ai/token-max#394](https://github.com/kixel-ai/token-max/pull/394), which
overlaps context pricing with the other replay checks; measure against a build
that includes it. No quest now owns a faster fresh T3 attribution.

Candidates:

- Decode cache entries on worker threads ahead of applying them, or apply a
  hit's effects as they decode rather than collecting them first.
- Reuse T3's attribution only when the database state and the join's inputs
  both match: the native scan's records and the scan bounds, `--since`
  included. A narrower absolute `--since` on the same database can narrow a
  request from several possible owners to one T3 owner (as
  `t3::tests::subagents_inherit_their_roots_resolution_inside_the_window`
  exercises), so otherwise cache the database-derived facts and rerun
  the join. A key on the database file alone misses commits that are only in
  the WAL, so read one consistent snapshot before defining reuse.

Merging a file's consecutive Session effects into one was tried and changed
neither instructions nor the cache's size measurably, so it was dropped.

Profile an unchanged run end to end before choosing. Measure cold, unchanged
and one-transcript-append runs, reporting wall time, pinned instructions and
peak RSS. Compare reports, details and exit status exactly, with time and
external inputs fixed. Measure on a quiet host and count instructions with
the run pinned to one core type. On an Intel hybrid CPU, E-core instructions
are counted only part of the time when other processes use the counters, so
unpinned totals varied by 10% between identical runs. Pinned to the P-cores
(`taskset -c 0-7`, `cpu_core/instructions/u`), they repeat to within 0.1%.

Relative `--since` windows still skip the cache.
[kixel-ai/token-max#392](https://github.com/kixel-ai/token-max/issues/392)
was closed as not worth the risk of drifting from a fresh scan.

## Closes

- [#393](https://github.com/kixel-ai/token-max/issues/393)
