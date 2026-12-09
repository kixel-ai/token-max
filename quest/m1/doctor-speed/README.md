# [S] Measure the faster doctor scans

## Goal

Shorten the wait for the same recommendations on a large local history, both
the first time someone runs `doctor` and when they come back after more work.

## Plan

The November 28, 2026 release-build baseline for `token-max doctor --plain`,
on cached prices, was 272.23 s elapsed and 6.0 GiB peak RSS for 1,352,444 requests
across 16,849 sessions. This was a noninteractive full report. Use it for
scale. Compare releases on the same inputs, price catalog (`--prices-file`
pins one across builds that bundle different prices), options and host,
and report wall time, peak memory and the speedup actually achieved. Record
only aggregate measurements from real histories.

The maintainer chose both first and repeat runs because people wait on both.
100× expresses the ambition. There is no required multiplier.

Both changes have landed: [the scan cache](https://github.com/kixel-ai/token-max/pull/317)
for repeat runs, and [a context-pricing worker overlapping the other replay
checks](https://github.com/kixel-ai/token-max/pull/394) for the first run. On
a pinned 4.00 GB Mac mini corpus with an empty cache, the worker cut the median
full report from 15.17 s to 13.08 s and the first terminal recommendation from
15.41 s to 13.29 s, with median peak RSS of 618 MiB before and 616 MiB
after. Native transcript reading, about 9 s of that run, is the
largest remaining cost.

[Reading scan cache entries ahead of the
scan](https://github.com/kixel-ai/token-max/pull/412) followed for repeat
runs. On a frozen copy of a 19 GB history (32,986 transcripts, 697k
requests) pinned to eight cores, an unchanged run's median fell from 52 s to
47 s, its transcript phase from 9 to 18 s to 6 to 9 s, and its peak RSS
went from 3.68-3.71 GB to 3.70-3.77 GB. Analysis, 24 to
35 s and never cached, is now most of an unchanged run; T3 attribution took
about 8 s with its 10 GB database in the page cache and 23 to 185 s once
evicted. Decided 2026-12-06 (maintainer, on that PR): ✅ stop at the
read-ahead (rejected: caching each T3 thread's facts; planning a quest for a
leaner fresh T3 attribution now), because T3 writes its database on every
agent turn, so reuse would rarely hit. Fresh T3 attribution is now owned by
[Make fresh T3 SQLite attribution leaner on evicted caches](/quest/m1/lean-t3-attribution.md)
and cold native transcript reading by
[Parallelize cold native transcript reading and drop finished pages on Linux](/quest/m1/parallel-transcript-reading.md);
this quest's combined-release measurement does not wait on them.

Measure the combined release with an empty token-max scan cache, an unchanged
history and a small update to an active session.

To compare reports exactly, fix time and external inputs: a frozen copy of
the history (reflinked transcripts and a checkpointed T3 database), the
recorded working directories and their project settings, which `doctor`
reads live, and
libfaketime with `NO_FAKE_STAT=1`. Without it, libfaketime also fakes file
times, which changes every scan cache key and silently makes every run cold.
Count instructions with the run pinned to one core type: on an Intel hybrid
CPU, E-core instructions are counted only part of the time when other
processes use the counters, so unpinned totals varied by 10% between
identical runs, while runs pinned to the P-cores (`taskset -c 0-7`,
`cpu_core/instructions/u`) repeat to within 0.1%.
