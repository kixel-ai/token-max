# [L] Shorten the first doctor scan

## Goal

A large history produces the same measured recommendations, evidence and
exit status sooner on the first run. Measure both the full noninteractive
report and time to recommendations in the terminal.

## Plan

[The first attempt](https://github.com/kixel-ai/token-max/pull/313) landed
no code. Start from its measurements (aggregates only):

- Baseline. The epic's noninteractive run took 272 s wall, 176 s user CPU,
  67 s system CPU and 6.0 GiB peak RSS over 1,352,444 requests on desktop.
  On fedora, 13.61 GB across 23,074 Claude Code and Codex files gave
  470,968 requests. Over five interleaved pairs, main's full report took a
  median 133 s wall (111-176 s), 85 s user CPU, 22 s system CPU and
  1.7 GiB peak RSS. Time to the first terminal recommendation was 195 s
  (94-247 s).
- CPU split. Per-thread sampling put about 41 s of the 85 s user CPU in
  transcript reading and normalization, and most of the rest in the main
  thread from the end of T3 attribution through replay.
- Pipelined reader. Decoding JSON on one thread while another normalized
  it in order raised median full-report user CPU to 98 s and
  reading/normalization to 59 s, while cutting the main thread from
  attribution through replay from 46 s to 33 s. Decoded values were
  allocated on one thread and freed on the other: mimalloc's `mi_free`
  rose from about 1% to 4.9% of sampled user cycles, and voluntary context
  switches rose from about 39,000 to 66,000. Paired wall-time differences
  ranged from -41 s to +49 s in the full report and -73 s to +34 s in the
  walk, so neither direction cleared the spread. A cross-thread design
  should hand off borrowed or arena-allocated data, or split files across
  threads, rather than move owned JSON trees.
- Micro-optimizations. Reusing the read buffer, passing parsed timestamps
  through, and caching per-profile sources and scratch collections in
  context pricing gave about 1.03x (~3%) on a 1.36 GB subset. At fedora's
  scale, single unpaired runs (161 s full, 136 s walk) showed no clear gain,
  so they were dropped; the context pricing work overlaps
  [the restructure in PR 317](https://github.com/kixel-ai/token-max/pull/317).
- Host noise. Wall time varied more than 2x between runs of one binary,
  tracking physical reads, major faults and host swapping. Control it by
  checking `free -h` and `vmstat` before starting and choosing a host that
  isn't paging; pinning file identities and byte boundaries, a price
  catalog, explicit native roots (excluding the live T3 database) and the
  billing answers; using release builds without a derived scan cache;
  discarding one warm-up per binary and running at least five interleaved
  pairs per mode; checking `pgrep -fa token-max` before each run and
  discarding pairs another scan overlaps; and recording wall time, user and
  system CPU, peak RSS, bytes read, major faults and host swap per run.

[The second attempt](https://github.com/kixel-ai/token-max/pull/346)
profiled a release build on desktop with 30.23 GB
across 34,402 Claude Code and Codex files pinned by identity and byte
boundary. The full report counted 1,366,914 requests. A cycles-only
profile placed JSON decoding and exposure collection early, followed
by scan finalization and replay. In the first 120 s, JSON symbols
accounted for 26% of sampled performance-core cycles and exposure
collection and escaping for 12%. Context pricing was concentrated
in the final 35 s. The largest individual symbols were generic data
movement and hashing, which this profile could not assign to callers.

The scratch prototype overlapped context calibration and pricing with
historical pricing and replay. One scoped worker borrowed the
normalized scan and joined before the auto-memory check. On a fixed
clock, 12 synthetic cases matched byte for byte across full reports,
detailed evidence and terminal walks. Exit codes matched too.

`desktop` and `fedora` showed paging in the preflights, including the
check after the diagnostics. One diagnostic pair per mode ran on
desktop in baseline-then-prototype order. The full report took
257 s versus 207 s and peaked at 4.62 GiB versus 4.72 GiB RSS.
The plain walk used `TERM=dumb` to disable progress. Its first prompt after
billing, which can be the offer to see advice if doctor offered no
changes, arrived at 233 s versus 200 s. The walk peaked at 4.72 GiB
versus 4.71 GiB RSS. The two full reports incurred 383,768 versus
156 major faults, while host swap-outs fell from 1,428,385 to 10,951
pages. The terminal runs used nearly the same total CPU time and
read 16.88 versus 14.53 GiB. These diagnostics leave the size of
any speedup unresolved.

### Measurements after the scan cache

The new baseline includes the scan cache. Every comparison used an empty
derived cache and included the cost of writing it. The filesystem cache was
warm for the paired runs. Billing was fixed to plan, the price catalog was
pinned, and the corpus used native transcript roots and excluded the live T3
database. [Scan cache PR](https://github.com/kixel-ai/token-max/pull/317)

The NixOS diagnostic read 7.93 GB in 9,339 pinned files, covering 330,085
requests. The full report took 80.0 s across two pinned CPUs. Native reading
took 45.8 s, and context calibration and pricing took 7.8 s. Paging prevented
a comparable terminal measurement on that host.

On the Mac mini, 7,735 files pinned by identity and byte boundary contained
4.00 GB and yielded 144,216 requests. Each run wrote 7,735 cache entries.
A baseline diagnostic took 16.4 s for the full report and 15.2 s to the first
recommendation before the paired measurements.
Five interleaved comparisons per mode followed a discarded warm-up group.
One group ran again after an overlapping scan invalidated the attempt.

| Variant | Full report, median and range | First terminal recommendation, median and range |
| --- | ---: | ---: |
| Current `main` | 15.17 s (14.93–15.28) | 15.41 s (15.23–15.74) |
| Scoped context-pricing worker | 13.08 s (12.93–13.58) | 13.29 s (13.15–13.39) |
| Direct escaped-character count in the serial reader | 15.09 s (14.78–15.35) | 15.27 s (15.13–15.43) |

The scoped worker saved a paired median of 2.10 s (1.59–2.21) on the full
report and 2.15 s (2.08–2.36) to the first recommendation. It covered the
serial pricing phase's 2.09 s median and was done when replay joined it.
Full-report median user CPU went from 14.65 s to 14.72 s, system CPU from
1.70 s to 1.67 s, and peak RSS from 618 MiB to 616 MiB. Every measured run
had 11 major faults and zero host swap-outs. The direct count saved paired
medians of 0.05 s on the full report and 0.16 s to the first recommendation.

The proposed code confirmed the prototype in separate warm-filesystem pairs.
The full report went from 14.82 s to 13.10 s and the first recommendation
from 15.44 s to 13.41 s. The first post-build full-report pair was discarded
because filesystem reads differed by about 4 GB.

A separate 10 ms stack sample on the same corpus captured 1,168 main-thread
stacks. JSON parsing appeared in 257 stacks, exposure collection in 236,
and context pricing in 160. JSON parsing accounted for 48 of the 89 samples
ending in `memcpy` or `memmove`. Replay accounted for 48 of the 56 samples
ending in foldhash's long-input function, including 22 in context pricing.
The native read took about 9.0 s in the baseline, and replay took 5.6 s.

The proposed worker and both scratch variants produced byte-identical full
reports, detailed evidence, and terminal walks at a fixed clock across seven
synthetic histories. Exit codes matched, including on a priced wire-context
case. The worker also runs after a cache hit. Repeat-run benchmarks and cache
work belong to [issue 393](https://github.com/kixel-ai/token-max/issues/393).

## Waiting

- Maintainer: Should doctor overlap context pricing with the other replay checks, or keep replay serial and pursue a larger change to native reading?
  - Use the scoped worker (Recommended) - the proposal saves about 2.1 s in both modes on the pinned Mac corpus with similar CPU and memory use. It adds one worker per analysis.
  - Keep replay serial and pursue native reading - reading accounts for about 9 s on that corpus. The direct escaped-character count tested so far gives a small improvement.
