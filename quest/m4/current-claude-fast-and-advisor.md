# [S] Know the current Claude models in fast mode and advisor checks

## Goal

Fast Fable 5.2 requests are priced at the documented fast rate, and Claude
requests on Google Cloud's Agent Platform are priced at all, fast or not. A saved fast preference on Opus 4.8 no longer counts as
working, and an advisor on Opus 5.6 or Sonnet 5.6 gets a pairing answer.

## Plan

The [fast mode page](https://code.claude.com/docs/en/fast-mode), read as archived
on 2026-12-24:

- Fable 5.2 runs fast at $16/$80, twice its standard price, from Claude Code
  2.1.321. `fast_opus` in `src/prices.rs` rejects it, so those requests are
  unpriced. A saved `fastMode` alone does nothing on Fable 5.2 until the user
  runs `/fast` there. So price recorded fast requests, but keep Fable requests
  out of the current-setting estimate in `src/fast.rs`: a profile on Opus 5.5
  with `fastMode` on and some standard-speed Fable requests must gain no premium.
- The Anthropic API doesn't generally run Opus 5.6 fast. It runs at standard
  speed when picked by ID, and new sessions on the `opus` alias start on Opus
  5.5 instead. `claude_fast_support` in `src/controls.rs` already answers both
  correctly. Pin that with a test and a comment, so 5.6 isn't added by mistake.
- Both Google Cloud providers run Opus 5.6 and Fable 5.2 fast at twice standard,
  and the Anthropic-managed one also runs Opus 5.5. They fail differently:
  - Claude Models on Google Cloud is priced as `anthropic`, so fast Opus already
    doubles, 5.6 included (`fast_opus` takes it through its `5` prefix). Only
    Fable 5.2 is missing, and the fix above covers it.
  - Google Cloud's Agent Platform is priced as `google-vertex-anthropic`, whose
    catalog IDs end in `@default` or `@<date>`. `Catalog::model` looks up the
    recorded `claude-opus-5-6` exactly, so those requests are unpriced at any
    speed. Resolve the ID to its catalog row first, as `catalog_entry` in
    `src/antigravity.rs` does, then apply the fast rate, which `selected_rates`
    reads only for `anthropic`. Test against the bundled catalog, since a
    synthetic one without the suffix would hide the gap.
- Fast mode was removed from Opus 4.8 on 2026-11-30, after which fast requests
  fail. Stop treating a saved preference on it as active, and keep pricing the
  fast requests already recorded.

The [advisor page](https://code.claude.com/docs/en/advisor#choose-an-advisor-model)
had no capture newer than the 5.6 release. Read it live, then add the rows for a
5.6 main model to `accepts` in `src/advisor.rs`. A model it doesn't list stays
None. Test each new row at its oldest accepted version and the one below.

Update `docs/reference.md` and `docs/semantics.md` to match.

## Role

- code

## Related

- [Opus 5.6 effort and pick](/quest/m4/opus-5-6-effort-and-pick.md) - the effort table and the default card
