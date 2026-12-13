# [M] Expose typed unpricedCodes and catalogRevision on sessions JSON

## Goal

Expose stable, machine-readable pricing-failure codes (`unpricedCodes`) on each `ModelUsage` row and a deterministic `catalogRevision` on each `Session` row of `token-max sessions` JSON (locally and over `--ssh`), keeping pricing completeness cleanly separated from transcript read completeness (`skippedLines`, `deferredBytes`), so `kixel-ai/quest` can distinguish repriceable rate-table gaps from unrecoverable transcript gaps without matching prose strings.

Non-goals: estimating or guessing missing usage, merging read completeness (`skippedLines`, `deferredBytes`) into pricing codes, removing `unpricedReasons`, changing `doctor`, or adding turn-level exports.

## Plan

- Decided 2026-12-12 (maintainer, `/quest-plan`): ✅ add typed `unpricedCodes` on `ModelUsage` (additive alongside existing `unpricedReasons`) and `catalogRevision` on `Session`, keeping `skippedLines` and `deferredBytes` separate at session level (rejected: replacing `unpricedReasons` in place; rolling pricing and transcript-read failures into one session-level `incompleteReasons` array).
- Context: downstream `kixel-ai/quest`'s `incomplete-pricing-reason` quests are waiting on [kixel-ai/token-max#467](https://github.com/kixel-ai/token-max/issues/467). Note that PR [#427](https://github.com/kixel-ai/token-max/pull/427) added prose `unpricedReasons` and PR [#466](https://github.com/kixel-ai/token-max/pull/466) made zeroed Claude cache-write lifetimes unknown (an example repricing alone cannot fix).
- **Typed failure codes at the pricing source (`src/model.rs`, `src/prices.rs`):**
  - Define an `UnpricedCode` enum (`#[serde(rename_all = "snake_case")]`) and emit it directly at every unpriced branch in `src/prices.rs` (`selected_rates`, `price_components`, `charge`, `ordinary_charge`, `server_cost`, `request_evidence`) instead of parsing prose strings back into codes.
  - Distinguish catalog/rule gaps recoverable by a `token-max`/catalog update from transcript/usage gaps that repricing alone cannot recover:
    - Catalog/rule gaps: `missing_catalog_rate`, `unknown_model_provider`, `unsupported_catalog_tiers`, `unsupported_service_tier`, `unsupported_speed`, `unsupported_region`, `unknown_write_billing_rules`, `unsupported_server_tool`.
    - Transcript/usage gaps: `missing_usage`, `missing_input_for_tier`, `unknown_cache_lifetime`, `unverified_cumulative_delta`, `unknown_iteration_kind`, `missing_server_tool_coverage`.
  - Carry `codes: Vec<UnpricedCode>` on `Cost` alongside `unknown: Vec<String>`, deduplicating in first-seen order in `add_costs` / `Sum` and preserving `known_usd` subtotals.
- **Sessions export (`src/sessions.rs`, `src/prices.rs`, `src/ssh.rs`):**
  - Add `#[serde(default, skip_serializing_if = "Vec::is_empty")] pub unpriced_codes: Vec<UnpricedCode>` to `ModelUsage`, keeping `unpriced_reasons`, `complete`, `skipped_lines`, and `deferred_bytes` semantics unchanged.
  - Compute a deterministic `catalog_revision: String` on `Catalog` (short hex SHA-256 over the loaded catalog's normalized model rate entries plus `PRICE_SOURCES`, so both bundled and `--prices-file` runs yield a stable revision and `--ssh` destinations receiving the coordinator's catalog emit the same revision) and serialize it as `catalogRevision` on `Session`.
- **Verification:** add synthetic unit and CLI tests (local and `--ssh`) exercising every `UnpricedCode` variant — including unknown model rate (`missing_catalog_rate`), missing usage (`missing_usage`), `#466` zeroed Claude cache-write lifetimes (`unknown_cache_lifetime`), unverified Codex cumulative delta (`unverified_cumulative_delta`), and nonzero `skippedLines`/`deferredBytes` on an otherwise priced session keeping `unpricedCodes` empty — plus deterministic `catalogRevision` stability and change when `--prices-file` changes. Update `docs/reference.md` and run `just check`.

## Closes

- [#467](https://github.com/kixel-ai/token-max/issues/467)
