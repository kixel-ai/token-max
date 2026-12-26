# [S] Price pre-2027 Gemini Flash requests at their dated rates

## Goal

Price dated pre-2027 Google and Google Vertex Gemini Flash requests at their verified promotional rates by request timestamp (following `ULTRAFAST_LIST_FROM` in `src/prices.rs`), with documented official source citations, boundary tests, and protection against mis-scaling older `--prices-file` snapshots.

## Plan

- **Caused by:** [kixel-ai/token-max#519](https://github.com/kixel-ai/token-max/pull/519) (`94b3969`) refreshed `src/prices/models.json` from `$0.75 / $3.75 / $0.075` to `$1.50 / $7.50 / $0.15` for `google/{gemini-3.6-flash, gemini-3.7-flash, gemini-3.8-flash, gemini-flash-latest, gemini-2.5-pro}` and `google-vertex/{gemini-3.6-flash, gemini-3.7-flash, gemini-3.8-flash}` without a dated-rate rule for pre-2027 requests.
- **Official source verification:**
  - Verify Google's official published effective date, timezone, and exact `input`, `output`, `cache_read`, and `cache_write` rates (the fields `rates()` reads at `src/prices.rs:496-508`) for each changed model (`gemini-3.6-flash`, `gemini-3.7-flash`, `gemini-3.8-flash`, `gemini-flash-latest`, and `google/gemini-2.5-pro`) on both `google` and `google-vertex`.
  - Apply dated pre-transition rates only to models and providers with verified official schedules; do not guess dates for unverified models or apply Google's promotional schedule to third-party resellers (such as `kilo` or `nano-gpt`).
- **Pricing implementation (`src/prices.rs`):**
  - Follow the `ULTRAFAST_LIST_FROM` precedent (`src/prices.rs:1256-1308`, `:1500-1515`), selecting rates by request timestamp for `google` and `google-vertex` (used by `src/antigravity.rs:45-49`; note that OpenCode Google steps from `CONTEXT_SIZED_SINCE` onward in `src/opencode.rs:1299` are context-sized, so their input and cache usage remain unknown while output and reasoning are still billed).
  - **Critical `--prices-file` guard:** Never apply a blind `0.5x` multiplier or unconditionally overwrite custom catalog rates (which would either double-halve an older `$0.75 / $3.75 / $0.075` snapshot or override a user-edited `--prices-file` against `src/cli.rs:78`). Apply the dated pre-transition rates only when the loaded catalog's rates equal the known post-transition rates (`$1.50 / $7.50 / $0.15`), otherwise keeping the catalog's own rates.
  - Update `Catalog::cheapest()` (`src/prices.rs:419`) to accept the pricing/report date (matching how current-setting estimates choose dated rates) so pre-cutoff reports rank Gemini Flash at its pre-cutoff rate and post-cutoff reports rank it at the post-cutoff list rate.
  - Record an assumption note on dated pre-2027 charges, add the verified Google/Vertex pricing source URLs and check dates to `PRICE_SOURCES` (`src/prices.rs:21-30`), confirm `Catalog::revision()` (`src/prices.rs:367-396`) reflects the rule change via `PRICING_RULES`, and update `docs/` where dated pricing rules are documented.
- **Tests (`src/prices/test.rs`):**
  - Add boundary tests immediately before, at, and after `2027-01-01T00:00:00Z` (or the verified official timezone), a session spanning the transition (using Antigravity or direct `prices` requests so input and cache reads are priced on both sides of the cutoff), `Catalog::cheapest()` on both sides of the cutoff, and unaffected providers.
  - Add regression tests loading an older `--prices-file` snapshot with `$0.75 / $3.75 / $0.075` rates (proving it is never double-halved) and a custom `--prices-file` with edited rates such as `$1.00 / $5.00` (proving user overrides are preserved).

## Role

- code

## Closes

- [#520](https://github.com/kixel-ai/token-max/issues/520) - prices: Gemini Flash requests before 2027 are priced at the January 2027 rates
