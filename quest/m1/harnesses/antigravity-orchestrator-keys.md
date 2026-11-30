# [S] Read Antigravity's Orchestrator role settings

## Goal

An Antigravity profile whose saved `model` is an Orchestrator one, such as
`Orchestrator (Neon)`, gets a `Main-session effort` line naming the
`settings.json` keys under `"orchestrator"` that choose its planner's and
executor's models and efforts, and the efforts they set, instead of going
unknown once `orchestrator` is set.

## Plan

- agy's changelog (1.5.14, 1.5.15) says `/model` saves both roles' models and
  efforts under `"orchestrator"` and defaults both efforts to `high`; neither
  its docs nor its settings schema
  (https://antigravity.google/schemas/v1/settings.json, checked 2026-11-30)
  names the keys inside. Strings in the 1.5.17 binary include `planner`,
  `executor`, `modelId` and `effort`, which suggests the shape but doesn't
  settle it, so read nothing until a real file shows it.
- `antigravity::effort` in `src/antigravity.rs` names `orchestrator` today and
  leaves the line unknown when it is set; read the roles there, and keep the
  line's recorded pairs, which already show both roles' requests.
- Maintainer decision (2026-11-30, [PR #343](https://github.com/kixel-ai/token-max/pull/343)): ✅ keep this follow-up (rejected:
  drop it); the PR lands with the line unknown while `orchestrator` is set
  (rejected: hold it until the keys are captured).

## Waiting

- Maintainer (PC): on a host where `agy` is signed in to Google AI Pro or
  Ultra, run `/model`, pick the Orchestrator row with a planner and an effort
  for each role, then run `jq -c '.orchestrator | paths(scalars)' ~/.gemini/antigravity-cli/settings.json`
  and paste the key paths it prints (no values needed) into this quest's Plan.
  A scratch `HOME` doesn't work: agy keeps its sign-in in the macOS keychain
  under the real home, and agy 1.5.17 ignores `GEMINI_HOME`.

## Related

- [Antigravity's GEMINI_HOME](/quest/m1/harnesses/antigravity-gemini-home.md) - why a scratch profile can't be used
