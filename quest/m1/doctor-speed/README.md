# [S] Faster doctor scans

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
largest remaining cost. Repeat-run work is tracked in
[issue 393](https://github.com/kixel-ai/token-max/issues/393).

Measure the combined release with an empty token-max scan cache, an unchanged
history and a small update to an active session.
