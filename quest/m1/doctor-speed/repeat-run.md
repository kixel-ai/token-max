# [M] Reuse T3 attribution across repeat doctor runs

## Goal

An unchanged or slightly updated large history's `doctor` report arrives
sooner than it does now that cache entries are read ahead of the scan, with
the same report, details and exit status, by reusing T3 Code attribution
across runs whose inputs haven't changed.

## Plan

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

[kixel-ai/token-max#412](https://github.com/kixel-ai/token-max/pull/412)
reads and decodes cache entries on three threads ahead of the scan, which
only applies them. On a frozen copy of a 19 GB history (32,986 Claude Code and
Codex transcripts, 697k requests, 18.1M cache effects), pinned to eight
cores, the transcript phase of an unchanged run fell from 9 to 18 s to 6 to
9 s with the host quiet and the entries in the page cache, and from 41 s to
10 s while other work contended for the disk. Analysis, 24 to 35 s, is now most
of an unchanged run.

T3 attribution remains. On that corpus it took about 8 s (5 s of CPU) with
the 10 GB `statev2.sqlite` in the page cache, and 23 to 185 s when other
work had evicted it, reading about 1.5 GB of the database each run, mostly
for provider turn rows and idle guards. T3 writes its database on every
agent turn, so while T3 runs, reuse keyed on the whole database state would
almost never apply.

- Reuse T3's attribution only when the database state and the join's inputs
  both match: the native scan's records and the scan bounds, `--since`
  included. A narrower absolute `--since` on the same database can narrow a
  request from several possible owners to one T3 owner (as
  `t3::tests::subagents_inherit_their_roots_resolution_inside_the_window`
  exercises), so otherwise cache the database-derived facts and rerun
  the join. A key on the database file alone misses commits that are only in
  the WAL, so read one consistent snapshot before defining reuse.

Measure cold, unchanged and one-transcript-append runs, reporting wall time,
pinned instructions and peak RSS. Compare reports, details and exit status
exactly, with time and external inputs fixed: a frozen copy of the history
(reflinked transcripts and a checkpointed copy of the database) and
libfaketime with `NO_FAKE_STAT=1`, since faked file times change every
cache key. Measure on a quiet host and count instructions with the run
pinned to one core type. On an Intel hybrid CPU, E-core instructions are
counted only part of the time when other processes use the counters, so
unpinned totals varied by 10% between identical runs. Pinned to the P-cores
(`taskset -c 0-7`, `cpu_core/instructions/u`), they repeat to within 0.1%.

Relative `--since` windows still skip the cache.
[kixel-ai/token-max#392](https://github.com/kixel-ai/token-max/issues/392)
was closed as not worth the risk of drifting from a fresh scan.

## Waiting

- Maintainer: T3 Code writes its `statev2.sqlite` on every agent turn, so reusing T3 attribution only when the whole database is unchanged would almost never apply while T3 runs. Measured on a frozen 19 GB history with a 10 GB database, attribution took about 8 s with the database in the page cache and 23 to 185 s when it had been evicted. How should this quest continue?
  - Close the quest with the cache read-ahead (Recommended) - reuse keyed on the database would rarely hit, and the other options are new designs worth planning on their own
  - Cache each T3 thread's database facts and reread only threads whose events changed - would hit while T3 runs, but adds a per-thread cache with WAL-consistent validation and its own drift risk
  - Plan a quest to make fresh attribution read less of the database - helps every run, though the maintainer assigned fresh attribution speed outside this quest

## Closes

- [#393](https://github.com/kixel-ai/token-max/issues/393)
