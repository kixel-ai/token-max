# [S] Handle inconsistent Claude cache-write lifetimes

## Goal

A Claude assistant record with a positive cache-write total and both lifetime
counts zero currently aborts the whole scan in `reader::usage`. This blocked
two baseline runs in [the T3 benchmark](https://github.com/kixel-ai/token-max/pull/452).
Keep the distinction between unmeasured lifetimes and malformed counters
explicit, without inventing an allocation.

## Plan

Use synthetic records for the all-zero split, conflicting nonzero splits,
and compacted subagent tails. Check the scan, cache round trip and report
against the chosen interpretation.

## Waiting

- Maintainer: How should a positive total with two zero lifetime counts affect a scan?
  - Keep the total and mark both lifetimes unknown (Recommended) - preserves measured usage and lets unrelated checks run.
  - Continue rejecting the record - preserves strict validation but blocks every check on the host.
