# [S] Mid-range compaction window candidates for untiered models

## Goal

A compaction window line on a model whose price has no long-context tier,
such as every Gemini 4 model Antigravity runs, compares windows between its
resumed-prefix candidates and the current threshold, so its verdict is not
limited to keeping the current window or compacting at about the size of a
resumed prefix.

## Plan

Kept 2026-11-30 (maintainer, /quest-run, at the pick of
[kixel-ai/token-max#330](https://github.com/kixel-ai/token-max/pull/330)): ✅
keep this follow-up in m2 (rejected: drop it).

Found while replaying Antigravity's threshold on the maintainer's host
(2026-11-29): with no tier boundary in the catalog, `src/compaction.rs`'s
candidates for a Gemini profile reduce to the current threshold and the
cohort median resumed prefix plus ordinary input (8,852 and 15,698 tokens
there), a window that would compact nearly every turn. Codex's GPT models get
a mid candidate from their 272K tier; Gemini gets none.

- Pick candidates from measured geometry, not a fixed list: for example the
  percentiles of the context sizes the affected requests reached, or the
  points where the replayed saving changes sign. Keep the search finite and
  say in the docs what it covers.
- The [Compaction window](/docs/reference.md#compaction-window) docs and
  [semantics](/docs/semantics.md#compaction-windows) name the candidate
  family; update both.
- Test on a synthetic untiered model whose best window lies between the two
  current candidates.
