# [S] Antigravity vibes cards: window cap and size limits

## Goal

`token-max vibes` gives Antigravity profiles two kinds of card. Every
Antigravity compaction line gets an `Auto-compact window cap` card at 400K
tokens, Kixel's pick, as Claude Code's and Codex's lines do. Each rule file
or skill past Antigravity's documented size limit gets a card citing Google's
documentation, since agy silently cuts off the end of an oversized rule
every turn.

## Plan

Decided 2026-11-29 (maintainer, `/quest-plan` asking which Antigravity and
Gemini settings token-max misses):

- ✅ Full parity for agy, including `vibes` cards for Google's guidance
  (rejected: measured lines and sources only; release tracking only; drop).
  This lifts the harness epic's "no Antigravity cards yet" boundary for
  these cards.
- ✅ A 400K cap (rejected: 240K like Codex's; no cap card). That is below the
  default near 512K observed here. A threshold set above the cap is
  advised the cap, through the same step by hand the compaction line uses
  (`doctor::agy_window`). An unset one compacts at a default agy's server
  sends, which no record shows, so it gets a card that advises nothing, as
  an unset Codex limit does; so does a percentage the catalog can't resolve.
  `vibes::window_cap` returns None for Antigravity until this quest. Gemini 4's 1M
  window matches Claude Code's native-1M models, whose cap is 400K. Cite
  Google's long-context guidance if it says how output quality changes with
  context length; otherwise the card rests on Kixel's pick alone and says so,
  as Codex's does.

Size limits, from `agy changelog` through 1.5.20: `/learn` "checks the
documented size limits" for rule files, because past them "their endings were
silently cut off on every turn". `agy plugin validate` warns about a
`SKILL.md` body over 24 KB. Find the limits Google publishes for rule files
and skills. A card names whose advice it is, so a limit with no public
source gets no card. Card text names the file and its size, never its
contents.

## Required

- [Sources](/quest/m1/harnesses/antigravity-sources.md) - finds every rule
  file and skill whose size the cards check
