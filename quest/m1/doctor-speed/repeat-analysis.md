# [L] Shorten repeat doctor runs beyond the scan cache

## Goal

An unchanged or slightly updated large history's doctor report arrives much
sooner than the scan cache alone makes it, with the same report, details and
exit status.

## Plan

With the scan cache, an unchanged 30 GB history (34,271 Claude Code and Codex
transcripts, 1.38M requests) runs about half the user-mode instructions of
main, but its wall time falls far less. A phase-timed unchanged run on desktop
spent about 35 s applying cache entries, 31 s attributing T3 Code requests from
its 20 GB `statev2.sqlite`, 6 s on OpenCode, Antigravity and controls, and
100-120 s in analysis, which is never cached. Decoding and applying entries
runs on the scan's single thread. Peak RSS on an unchanged run is about
0.4 GiB above main's.

Profile an unchanged run end to end before choosing what to change. Candidates
include the following:

- Reuse analysis results whose inputs did not change.
- Key T3's attribution on the database's state.
- Decode entries on worker threads ahead of applying them.
- Apply a cache hit's effects as they decode, rather than collecting them
  first.

Merging a file's consecutive Session effects into one was tried and changed
neither instructions nor the cache's size measurably, so it was dropped.

Measure on a quiet host, and count instructions with the run pinned to one core
type. Desktop's Intel hybrid CPU counts E-core instructions only part of the
time when other agents use the counters, so unpinned totals varied by 10%
between identical runs; pinned to the P-cores (`taskset -c 0-7`,
`cpu_core/instructions/u`) they repeat to 0.1%.

## Related

- [Faster doctor scans](/quest/m1/doctor-speed/README.md) - the epic this continues
