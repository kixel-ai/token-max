# [L] Shorten the first noninteractive doctor scan

## Goal

A large history produces the same full report, evidence, and exit status
sooner on the first noninteractive run. Preserve the gain in time to
recommendations on a terminal.

## Plan

The epic's noninteractive baseline was 272 s wall, 176 s user CPU, 67 s
system CPU, and 6.0 GiB peak RSS. On Fedora, overlapping transcript decoding
and normalization cut median time to terminal recommendations from 97.6 s
to 64.4 s over 13.62 GB and 471,001 requests. Noninteractive wall times
varied with filesystem cache residency and host paging. The largest phase
in the initial Fedora baseline was transcript reading and normalization.
The measurements and implementation are in [the terminal scan PR](https://github.com/kixel-ai/token-max/pull/313).

Profile the remaining full scan on a representative large history. Time
discovery, transcript reading, T3 attribution, and replay, then target the
largest remaining cost. Compare release builds on the same inputs and
catalog with no derived scan cache. Record filesystem cache conditions and
aggregate paging alongside wall time, CPU, peak RSS, and bytes read so host
pressure is visible. Compare reports and exit statuses on fixed synthetic
histories, and check the terminal walk with the same billing answers.
