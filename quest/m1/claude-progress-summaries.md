# [M] Price Claude Code's subagent progress summaries

## Goal

`token-max doctor` shows the API-priced cost of Claude Code's subagent
progress summaries that the user's transcripts distinguish. It offers the
disable setting when the observed cost justifies losing those summaries.

## Plan

- `CLAUDE_CODE_DISABLE_AGENT_PROGRESS_SUMMARIES=1` is supported from 2.1.318,
  as the [2.1.323 notes](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21323)
  document. [The upstream report](https://github.com/anthropics/claude-code/issues/86879)
  identifies the structural `querySource: agent_summary`. Claude Code moved
  to smaller progress requests at different versions across providers. Use
  the exact recorded request and model, and require matching usage evidence
  before comparing the settings.
- Reuse the Claude request reader and side-request pricing. Sum eligible
  `agent_summary` requests once across a profile, preserving their actual
  cache usage and rate. Hold the user's work and other requests fixed, and
  count each delivered summary as one use when the transcript can identify
  delivery, regardless of whether someone read it. Use the normal
  capability cost-per-use policy when spend and use are both known. Leave
  the line advisory when only spend is known, and report unknown cost when
  coverage is unknown. Avoid double-counting the savings in the `Subagent
  models` line.
- Use `Needs::claude(1, 318)`, existing environment precedence and the
  confirmation flow for the setting. Cover priced, unpriced and already
  disabled profiles with synthetic histories. Update the reference, replay
  semantics and both doctor demos.
- Decided 2026-12-09 (maintainer, /quest-run): ✅ keep (rejected: drop)
