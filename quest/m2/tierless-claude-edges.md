# [S] Price compaction proxies from the merged reply and name assumed Standard in confirmations

## Goal

An unmatched compaction boundary's proxy is priced from the merged reply's billing metadata, and doctor's interactive confirmations state when their quoted savings assume Standard rates.

## Plan

Decided 2026-11-30 (maintainer, [comment](https://github.com/kixel-ai/token-max/pull/342#issuecomment-7291961156)): ✅ accept both remaining round-1 findings of [kixel-ai/token-max#342](https://github.com/kixel-ai/token-max/pull/342)'s fresh review, land it, and track both here (rejected: fix both in #342; /quest-advice; accept with no follow-up).

- Proxy metadata: the boundary pricing context in `src/reader.rs` is built from the latest snapshot's top-level and iteration fields. When a later snapshot records Standard on one iteration and omits another iteration's earlier Priority, an unmatched boundary's proxy is priced at Standard even though the merged request keeps Priority, and fast mode recorded only on an iteration is missed, pricing an Opus proxy at half the fast rate. Price the proxy from the merged reply's metadata, leaving it unpriced when a recorded tier has no supported rate.
- Confirmation disclosure: when a tierless Claude replay recommends a different auto-compact window (`src/compaction.rs`) or keepalive setting, doctor's confirmation quotes savings without saying they assume Standard rates; `STANDARD_ASSUMED` appears only in the uncertainty lines. Add it to the confirmation evidence when the recommended comparison relies on it, keeping the verdict. This changes doctor's questions, so rerun `assets/demo/walk.tape` and `assets/demo/site.py`.
- Name #342 under `## Caused by`.
