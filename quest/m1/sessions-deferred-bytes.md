# [XS] Export deferred bytes in token-max sessions

## Goal

Each `token-max sessions` record carries `deferredBytes`: the bytes of
deferred trailing JSONL lines in that session's files, from the same snapshot
as its totals. A consumer can then tell that a snapshot left out a line,
even if the writer finishes the line before the consumer checks.
`skippedLines` and `complete` keep their meaning.

## Plan

Decided 2026-12-03 (maintainer, /quest-import): ✅ add an additive
`deferredBytes` field (rejected: close, which leaves Quest's post-hoc mid-line
check racing the writer).

`sessions::export` already sums `deferred_bytes` per session for `complete`.
Add it to `Session` and document the field wherever `sessions` output is
described (`docs/reference.md`). Tests: a split write gives a nonzero count on
the first export, and the count stays the same if the writer completes the
line after the snapshot; the next scan clears it; an unknown-priced session
with a fully read transcript reports `0`. Downstream,
[kixel-ai/quest#1257](https://github.com/kixel-ai/quest/pull/1257) should
treat an absent field as an older exporter, not as zero.

## Closes

- [#378](https://github.com/kixel-ai/token-max/issues/378)
