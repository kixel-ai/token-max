# [S] Read an Agent Plugins plugin's Antigravity extensions

## Goal

token-max finds the skills, agents, rules and hooks an Agent Plugins
`plugin.json` lists under `extensions["com.google.antigravity"]`, once a
shipped `agy` loads them, as its `agy plugin validate` shows.

## Plan

`agy` 1.5.17's and 1.5.20's validators ignore `skills`, `agents`, `rules` and
`hooks` under `extensions["com.google.antigravity"]` ("unknown field ... is
ignored"), and 1.5.17's rejects the 1.1.0 `$schema`. 1.6.1 accepts that
`$schema` and still ignores all four fields. Decided 2026-11-29
(maintainer, /quest-run): ✅ defer until a shipped agy reads them (rejected:
implement now; drop)
- Decided 2026-11-30 (maintainer, /quest-run): ✅ keep this parked follow-up
  (rejected: drop)

- Check with a synthetic plugin: `agy plugin validate <dir>` counts the
  listed items instead of warning that the field is ignored.
- Then read them in `src/antigravity.rs`'s plugin reading, and record the
  release in `docs/semantics.md`.

## Waiting

- Antigravity: until `agy plugin validate` reads these fields - each agy release can be
  checked with the synthetic plugin above
