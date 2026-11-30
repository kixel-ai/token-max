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

Next, target the largest remaining cost the profile shows. Wall time well
above one core's work and the desktop run's 6 GiB RSS point at
single-threaded reading and holding the whole history in memory. Compare
the full report, evidence, and exits on synthetic histories before and
after.
