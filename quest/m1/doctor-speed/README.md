# Faster doctor scans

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
100× expresses the ambition. There is no required multiplier. Once both
changes land, measure the combined release with an empty token-max scan cache,
an unchanged history and a small update to an active session.
