# [S] Price Antigravity's Claude and GPT-OSS requests

## Goal

Antigravity requests on the non-Gemini models agy offers
(`claude-opus-5-5-*`, `claude-sonnet-5-5-*` and `gpt-oss-120b-*`) are
priced at the Google Cloud catalog that serves them, instead of being left
unpriced.

## Plan

Decided 2026-11-29 (maintainer, `/quest-plan` asking which Antigravity and
Gemini settings token-max misses): ✅ full parity for agy (rejected: measured
lines and sources only; release tracking only; drop). `agy models` lists
these models beside Gemini's, but `antigravity::PROVIDER` prices every
request in models.dev's `google` catalog, which lacks them.

Agent decisions, for review:

- Price them in models.dev's `google-vertex` catalog, which lists
  `claude-opus-5-5@default`, `claude-sonnet-5-5@default` and
  `openai/gpt-oss-120b-maas`, mapping agy's names to those IDs and
  splitting off the effort suffix as Gemini's are. A model with no entry
  stays unpriced, as now.
- First record one real request (`agy -p --model claude-sonnet-5-5-low`
  with a one-line prompt on a maintainer host) and check how its counts
  split. Claude on Vertex bills cache writes, but agy records only input,
  cache-read and output counts. If writes hide in `input_tokens`, price
  them as the docs then say and state the assumption.

The maintainer's host has no such requests today: all 3,776
`PLANNER_RESPONSE` steps ran Gemini. Update the Prices section of
`docs/reference.md` and `docs/semantics.md#antigravity`.
