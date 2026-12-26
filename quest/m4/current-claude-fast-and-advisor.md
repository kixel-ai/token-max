# [S] Know the current Claude models in fast mode and advisor checks

## Goal

The fast mode check and the advisor pairing check recognize every Claude model
the current docs list: fast Fable 5.2 requests are priced, Opus 5.6 is no
longer reported as unable to run fast where it can, Opus 4.8 no longer counts
as fast, and an advisor on Opus 5.6 or Sonnet 5.6 gets a pairing answer.

## Plan

What the code does today:

- `claude_fast_support` (`src/controls.rs`) allows Opus 5.5, 5 and 4.8. It
  calls `claude-opus-5-6` unsupported, so a saved `fastMode` reads as inactive
  and `src/fast.rs` estimates zero premium. It returns None for Fable.
- `fast_opus` (`src/prices.rs`) already prices fast Opus 5.6 at twice standard,
  through its `5` prefix. A fast Fable 5.2 request goes unpriced ("fast speed
  lacks verified model/context rates").
- `accepts` (`src/advisor.rs`) has no row for a 5.6 main model and returns None.

What the docs say:

- [Fast mode](https://code.claude.com/docs/en/fast-mode) lists $16/$80 for
  Fable 5.2, twice its standard $8/$40, from Claude Code 2.1.321. On Fable 5.2
  a saved `fastMode` alone does nothing until the user runs `/fast` there, so
  a saved setting can't prove fast is on: price recorded fast requests, and
  leave the current Fable preference unresolved with that reason.
- The same page says fast mode was removed from Opus 4.8 on 2026-11-30, after
  which fast requests fail. Keep pricing the recorded ones.
- Claude Code 2.1.354 added fast Opus 5.6 on both Google Cloud providers at
  double the price, and keeps new fast sessions on Opus 5.5 "where Opus 5.6
  can't run fast".

Before coding, read the live fast mode and
[advisor](https://code.claude.com/docs/en/advisor#choose-an-advisor-model)
pages: the planning run could only read captures older than the 5.6 release.
Settle from them whether the Anthropic API runs Opus 5.6 fast, which model the
`opus` alias means for a saved `fastMode`, and the 5.6 advisor rows. A row the
docs don't list stays None. `docs/reference.md` and `docs/semantics.md` follow.

Tests: one case per model in `fast_support_follows_documented_models`, a fast
Fable 5.2 request priced at twice standard, a fast Fable 5.1 request still
unpriced, and each new advisor row at its oldest accepted version and one below.

## Role

- code

## Related

- [Opus 5.6 effort and pick](/quest/m4/opus-5-6-effort-and-pick.md) - the effort table and the default card
