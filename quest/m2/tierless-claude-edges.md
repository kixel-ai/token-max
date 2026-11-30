# [S] Price compaction proxies from the merged reply, keep unknown summary iterations attributed, and name assumed Standard in confirmations

## Goal

An unmatched compaction boundary's proxy is priced from the merged reply's billing metadata, a summary request's iteration of unknown type stays attributed to the summary while unpriced, and doctor's interactive confirmations state when their quoted savings assume Standard rates.

## Plan

Decided 2026-11-30 (maintainer, [comment](https://github.com/kixel-ai/token-max/pull/342#issuecomment-7291961156)): ✅ accept both remaining round-1 findings of [kixel-ai/token-max#342](https://github.com/kixel-ai/token-max/pull/342)'s fresh review, land it, and track both here (rejected: fix both in #342; /quest-advice; accept with no follow-up).

- Proxy metadata: the boundary pricing context in `src/reader.rs` is built from the latest snapshot's top-level and iteration fields. When a later snapshot records Standard on one iteration and omits another iteration's earlier Priority, an unmatched boundary's proxy is priced at Standard even though the merged request keeps Priority, and fast mode recorded only on an iteration is missed, pricing an Opus proxy at half the fast rate. Price the proxy from the merged reply's metadata, leaving it unpriced when a recorded tier has no supported rate.
Decided 2026-11-30 (maintainer, [comment](https://github.com/kixel-ai/token-max/pull/342#issuecomment-7292366456)): ✅ keep #342's 603b895, accept round 2's finding, and track it here (rejected: revert 603b895; fix it now; /quest-advice).

- Unknown summary iterations: since 603b895, tagging a compact or boundary-linked request's parts as summary work (`src/reader.rs`, `src/replay.rs`) relabels only message iterations, so an iteration of unknown type isn't priced at standard. A compact request whose only iteration is of unknown type then loses its summary attribution: sequence matching skips it, so a boundary without a request ID can get a priced `preTokens`/`postTokens` proxy beside its unknown cost, and window replay counts it as a conversation turn and can mark the rest of the session unpriced. Track summary attribution separately from iteration kind, keeping the unsupported cost unknown.
- Confirmation disclosure: when a tierless Claude replay recommends a different auto-compact window (`src/compaction.rs`) or keepalive setting, doctor's confirmation quotes savings without saying they assume Standard rates; `STANDARD_ASSUMED` appears only in the uncertainty lines. Add it to the confirmation evidence when the recommended comparison relies on it, keeping the verdict. This changes doctor's questions, so rerun `assets/demo/walk.tape` and `assets/demo/site.py`.
- Name #342 under `## Caused by`.
