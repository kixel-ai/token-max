# [S] Price Codex requests on the model that made them

## Goal

`token-max` attributes and prices each Codex sampling and compaction request
on its recorded model, including after a model change within a turn.

## Plan

- [Codex 0.174.0](https://github.com/openai/codex/releases/tag/rust-v0.174.0)
  adds optional `model` to its persisted `TokenUsageRecord`
  ([implementation](https://github.com/openai/codex/pull/64804)). It is the
  sampling model for each response, or the turn-start model for compaction.
  `src/reader.rs` builds the request and billing part from the current turn
  model, so a newer rollout can be priced on a different model from the one
  the usage record names.
- Prefer the validated record's model on that request and part, leaving the
  turn's settings and the provider resolution intact. Missing model fields
  and old `token_count` records keep their current attribution. Keep the
  existing duplicate suppression and compaction association.
- Exercise `sessions` with two models within one turn, a compaction on the
  turn-start model, and a legacy record with no model. Use distinct synthetic
  rates so swapped attribution fails independently of the usage totals.
  Describe the fallback in `docs/semantics.md`.
- Decided 2026-12-09 (maintainer, /quest-run): ✅ keep (rejected: drop)
