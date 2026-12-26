# [S] Price pre-2027 Gemini Flash requests at their dated rates

## Goal

Price dated pre-2027 Google and Google Vertex Gemini Flash requests at their verified promotional rates by request timestamp (following `ULTRAFAST_LIST_FROM` in `src/prices.rs`), with documented official source citations, boundary tests, and protection against mis-scaling older `--prices-file` snapshots.

## Plan

- **Caused by:** [kixel-ai/token-max#519](https://github.com/kixel-ai/token-max/pull/519) (`94b3969`) refreshed `src/prices/models.json` from `$0.75 / $3.75 / $0.075` to `$1.50 / $7.50 / $0.15` for `google/{gemini-3.6-flash, gemini-3.7-flash, gemini-3.8-flash, gemini-flash-latest, gemini-2.5-pro}` and `google-vertex/{gemini-3.6-flash, gemini-3.7-flash, gemini-3.8-flash}` without a dated-rate rule for pre-2027 requests.
- **Official source verification:**
  - Verify Google's official published effective date, timezone, and exact token/cache rates (including `input_audio` where present) for each changed model (`gemini-3.6-flash`, `gemini-3.7-flash`, `gemini-3.8-flash`, `gemini-flash-latest`, and `google/gemini-2.5-pro`) on both `google` and `google-vertex`.
  - Apply dated pre-transition rates only to models and providers with verified official schedules; do not guess dates for unverified models or apply Google's promotional schedule to third-party resellers (such as `kilo` or `nano-gpt`).
- **Pricing implementation (`src/prices.rs`):**
  - Follow the `ULTRAFAST_LIST_FROM` precedent (`src/prices.rs:1256-1308`, `:1500-1515`), selecting rates by request timestamp for `google` and `google-vertex` (used by `src/antigravity.rs:45-49` and `src/opencode.rs:1299`).
  - **Critical `--prices-file` guard:** Never apply a blind `0.5x` multiplier to the catalog rate, because an older `--prices-file` snapshot already listing `$0.75 / $3.75 / $0.075` would be halved to `$0.375`. Select exact verified pre-transition rates (or gate explicitly on bundled/post-2027 rates) so older and newer catalog snapshots price historical requests identically.
  - Verify interaction with `Catalog::cheapest()` (`src/prices.rs:419`) and undated/current-setting estimates so current recommendations use the pricing/report date rather than pre-2027 promotional rates after the cutoff.
  - Record an assumption note on dated pre-2027 charges, add the verified Google/Vertex pricing source URLs and check dates to `PRICE_SOURCES` (`src/prices.rs:21-30`), confirm `Catalog::revision()` (`src/prices.rs:367-396`) reflects the rule change via `PRICING_RULES`, and update `docs/` where dated pricing rules are documented.
- **Tests (`src/prices/test.rs`):**
  - Add boundary tests immediately before, at, and after `2027-01-01T00:00:00Z` (or the verified official timezone), a session spanning the transition, and unaffected providers.
  - Add a regression test loading an older `--prices-file` snapshot with `$0.75 / $3.75 / $0.075` rates to prove it is never double-halved.

## Role

- code

## Closes

- [#520](https://github.com/kixel-ai/token-max/issues/520) - prices: Gemini Flash requests before 2027 are priced at the January 2027 rates
