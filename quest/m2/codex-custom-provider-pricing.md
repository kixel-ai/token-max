# [M] Price custom Codex providers and report unpriced reasons in sessions

## Goal

Codex requests routed through custom OpenAI-compatible `[model_providers.<id>]`
proxies are priced at labelled public OpenAI API equivalents across `doctor`,
`sessions`, and every shared pricing consumer, including on historical sessions
whose current `config.toml` no longer defines that provider. Providers
models.dev knows (such as `azure` and `openrouter`) keep their own catalog
prices. Each `models` entry in `token-max sessions` reports an additive,
deduplicated `unpricedReasons` string list when incomplete (omitted when empty),
with `costUsd` and `complete` keeping their existing meaning.

## Plan

Decided 2026-12-09 (maintainer, /quest-run): ✅ plan this in m2 as size M
(rejected: close). ✅ when a Codex request's provider ID is absent from
models.dev (for example `cliproxy`) and its model exists under `openai`, price
it as a labelled OpenAI-equivalent assumption; providers models.dev knows
(`azure`, `openrouter`) keep their own prices; works on historical sessions
(rejected: only IDs in the current `config.toml`; an opt-in CLI flag). Keep
custom-provider speed ownership unresolved in `src/controls.rs:1921`, mirroring
the `ANTHROPIC_BASE_URL` policy (`quest/m0/README.md:171`,
`docs/semantics.md:136-138`), and keep
[kixel-ai/token-max#34](https://github.com/kixel-ai/token-max/pull/34)'s
conditional service-tier labelling. ✅ add an additive, deduplicated
`unpricedReasons` string list on each model's usage in `token-max sessions`,
omitted when empty, leaving `costUsd` and `complete` unchanged (rejected: also
adding `pricedRequests`; no schema change).

Verified from triage:

- `src/reader.rs:2303` (`session_meta.model_provider`) and
  `src/reader.rs:2572-2574` (`thread_settings_applied.model_provider_id`) store
  the custom provider ID on `Request.provider`. Keep that recorded ID intact so
  provenance and calibration cohorts stay distinct from direct `openai` and
  historical sessions need not read `config.toml`.
- `src/prices.rs:1283-1285` misses `catalog.model("cliproxy", ...)`, and
  `src/prices.rs:251-256` (`service_tier`), `src/prices.rs:1082` (`threshold`),
  and `src/prices.rs:1346` (premium multipliers) require `provider == "openai"`.
  A synthetic repro priced identical rollouts at `$0.058` under `openai` and
  `$0` (`complete: false`) under `cliproxy`.
- `src/sessions.rs:485-521` discards `Cost.unknown` when accumulating
  `ModelUsage`.

Implementation guidance:

- **Custom Codex provider resolution (`src/prices.rs` and callers)**:
  - Add a shared catalog/pricing provider resolution helper for Codex requests:
    when `harness == Harness::Codex` and a non-empty `provider` is absent from
    the catalog's provider table (never when the provider exists in models.dev
    and merely lacks that model), resolve to `"openai"` for pricing lookup and
    OpenAI-specific rules (`catalog.model`, `threshold`, `service_tier`,
    premium multipliers) and record an explicit assumption in
    `Selected.assumptions` naming the custom provider ID and stating that it is
    priced as the public OpenAI API equivalent.
  - Keep `conditional_tier`, `TIER_SENSITIVITY`, and `tier_sensitivity`
    behaving identically for custom Codex providers as for `openai` so missing
    or conflicting effective service tiers remain conditionally labelled per
    [#34](https://github.com/kixel-ai/token-max/pull/34).
  - Route the remaining catalog/tier callers that inspect `provider` through
    the same Codex resolution so `doctor` replays agree with `price_part`:
    `assumed_tier` (`src/prices.rs:200`, called from `src/compaction.rs:219`,
    `src/replay.rs:1354`, `src/fast.rs:29`), `tier_scale` (`src/prices.rs:78`,
    called from `src/compaction.rs:1162,1831`, `src/keepalive.rs:593`),
    `Catalog::tier_sizes` (`src/compaction.rs:2410`, `src/turn_end.rs:199`),
    `Catalog::untiered` (`src/compaction.rs:2449`), and `Catalog::cheapest`
    (`src/subagents.rs:1590`).
  - Leave `src/controls.rs:1921` unchanged so custom-provider speed support and
    ownership stay unresolved.
- **`unpricedReasons` in `token-max sessions` (`src/sessions.rs`)**:
  - Add `#[serde(default, skip_serializing_if = "Vec::is_empty")] pub unpriced_reasons: Vec<String>`
    (`unpricedReasons` under `camelCase`) to `ModelUsage`
    (`src/sessions.rs:309-321`).
  - Collect deduplicated reasons (preserving first-seen order) from each part's
    `cost.unknown`, `server.unknown` (on `index == 0`), and `request_evidence`
    unknowns whenever `complete` becomes `false`, so every incomplete model row
    explains why it could not be fully priced while retaining its known
    `costUsd` subtotal.
- **Docs and CLI help**:
  - Document custom Codex provider pricing in `docs/semantics.md` (beside the
    `ANTHROPIC_BASE_URL` rule at lines 136-138) and `docs/reference.md`
    (`Prices`), and document `models[].unpricedReasons` in `docs/reference.md`
    (`Session export`) and `src/cli.rs:219-227` (`token-max sessions --help`).
- **Tests**:
  - Add synthetic fixture tests covering: (1) an unknown Codex provider
    (`cliproxy`) with an OpenAI model priced at OpenAI rates in `doctor` and
    `sessions` (`complete: true`, `unpricedReasons` omitted), without a current
    `[model_providers.cliproxy]` entry, carrying both the OpenAI-equivalent
    assumption and PR #34 conditional tier labelling when `service_tier` is
    omitted, while `controls` still leaves speed unresolved; (2) an unknown
    Codex provider with a model absent from `openai` staying unpriced with
    `unpricedReasons`; (3) a known models.dev provider (`azure`, `openrouter`)
    keeping its own catalog and never falling back to `openai`; and (4) mixed
    priced and unpriced requests on one `ModelUsage` row keeping the known
    `costUsd` subtotal, `complete: false`, and deduplicated `unpricedReasons`
    (covering part, server, and request-level missing-usage reasons).

## Closes

- [#416](https://github.com/kixel-ai/token-max/issues/416)
