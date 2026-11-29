# [L] Shorten the first doctor scan

## Goal

A large history produces the same measured recommendations, evidence and
exit status sooner on the first run. Measure both the full noninteractive
report and time to recommendations in the terminal.

## Plan

The epic's noninteractive baseline was 272 s wall, 176 s user CPU, 67 s
system CPU, and 6.0 GiB peak RSS. The Fedora comparison used 13.61 GB of
transcripts and 470,968 requests. It kept the reused read buffer, parsed
timestamps, and context pricing work from the first round. Moving fully
decoded JSON between threads increased CPU in reading and normalization.
The wall-time gains varied with filesystem cache residency and host paging.
See [the first-round measurements](https://github.com/kixel-ai/token-max/pull/313).

Profile the scan on a representative large history. Time discovery,
transcript reading and normalization, T3 attribution, and replay, then
target the largest remaining cost. Compare release builds on fixed inputs
and a pinned catalog without a derived scan cache. Discard a warm-up for
each binary and alternate their order. Record wall time, CPU, peak RSS,
bytes read, major faults, and host paging. Compare the full report,
evidence, and exits on synthetic histories, and use the same billing
answers when timing the terminal walk.
