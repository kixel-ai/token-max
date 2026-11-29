# [L] Shorten the first doctor scan

## Goal

A user with a large history sees the full measured report sooner on their
first run, with the same recommendations, evidence and exit status.

## Plan

The full report took 272 s wall, 176 s user CPU and 67 s system CPU in the
epic's baseline. No single named function dominated the sampled core cycles.
Time discovery, transcript reading, T3 attribution and replay end to end
before choosing what to change. Measure bytes read and repeated work in the
expensive phases. For example, interactive doctor discovers profiles before
the billing questions, a path the noninteractive baseline did not exercise.

Ship the improvement the measurements justify. Compare release binaries with
no derived scan cache, record filesystem cache conditions, and check time to
recommendations through the terminal walk with the same billing answers.
Compare full reports and exit statuses on fixed synthetic histories and
include before/after measurements on a representative large local history.
