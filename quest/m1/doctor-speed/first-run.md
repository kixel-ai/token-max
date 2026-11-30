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

Next, use the host-noise procedure above to profile transcript
reading, scan finalization and replay separately. Attribute data
movement and hashing to their callers and target the largest
remaining cost. If context pricing remains on the critical path,
rebuild the overlap prototype from the description above and
include it in the paired comparison. Compare the full report,
evidence, and exits on synthetic histories before and after.
