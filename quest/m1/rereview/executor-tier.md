# [S] Price Claude requests that record no service tier

## Goal

A Claude request whose transcript records no service tier, as through some
gateways, is priced, or its line says why it can't be. Today only its
advisor iterations are priced.

## Plan

Decided 2026-11-29 (maintainer, /quest-run): ✅ standard when nothing shows
Priority (rejected: keep it unpriced). This is the rule #282 applies to
advisor iterations, so a whole gateway session is priced, with the
assumption stated on its line.

Finding from the re-review of
[#282](https://github.com/kixel-ai/token-max/pull/282), verified on main.
`prices::service_tier` (~136-175) prices a tierless advisor iteration at the
standard tier. A tierless message or compaction iteration still returns
"effective service tier is not recorded", since the reader inherits only the
top-level tier (`src/reader.rs` ~457-459). A gateway session with no tier
anywhere therefore stays incomplete, with its executor unpriced. This was the
goal of the deleted `advisor-tier` quest, and no quest tracks it now.

Lower confidence, same function: `executor_tiers(r).flatten()` drops a
tierless iteration. So one standard message wins, and a Priority compaction
iteration is never checked. Check every part when any tier is missing.
