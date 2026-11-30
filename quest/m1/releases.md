# [M] Check new harness releases for settings to measure or suggest

## Goal

Every two weeks, read the Claude Code, Codex, OpenCode and Antigravity CLI
(`agy`) release notes since the versions the last run checked, and open a PR
that plans what they mean for
token-max: a quest for each new or changed setting `doctor` can measure, a
`vibes` card quest for each worth suggesting that it can't, and an edit or
fix quest for each existing check a release changes, such as a new default,
a renamed key or a new version gate. A run that finds nothing still opens
the PR, carrying the next run.

## Plan

Decided 2026-11-23 (maintainer, /quest-plan): ✅ a recurring release check
every two weeks (rejected: weekly, where most runs would find nothing;
monthly, which leaves advice stale for a month). Claude Code ships almost
daily and Codex weekly, and
doctor's upgrade offer for newer token-max releases only helps once token-max
itself has caught up.

Each run:

- Reads, from the last checked versions up: Claude Code's changelog
  ([anthropics/claude-code](https://github.com/anthropics/claude-code)
  `CHANGELOG.md`) and settings and environment variable references;
  Codex's releases ([openai/codex](https://github.com/openai/codex)), config
  reference and `codex features list`; OpenCode's releases
  ([anomalyco/opencode](https://github.com/anomalyco/opencode)) and
  [config docs](https://opencode.ai/docs/config); and `agy changelog`,
  which prints notes for releases newer than the installed `agy`, with
  `agy --help`.
- Once [zero-network](/quest/m1/zero-network.md) bundles the `models.dev`
  price snapshot, refreshes the committed price snapshot if `models.dev`
  added new models or changed public API prices.
- Sorts each change that touches cost or capability: measurable from
  transcripts goes to `doctor`, not measurable to `vibes`, and anything an
  existing check reads gets checked against that check. Skips what an earlier
  run rejected, listed below, unless the release changed it.
- Plans a new version gate through `Needs` in `src/version.rs`, so its line
  or card recommends the upgrade as the others do.
- Diffs the Code intelligence card's `SERVERS` table (`src/lsp.rs`) against
  the language server entries of
  [anthropics/claude-plugins-official](https://github.com/anthropics/claude-plugins-official)'s
  `.claude-plugin/marketplace.json`: each entry's `lspServers` command and
  `extensionToLanguage`, and any `defaultEnabled` it sets, since the card
  assumes none does. A renamed binary, a new typed language or a changed
  extension is a fix quest.
- Plans through `/quest-plan` rules, so the maintainer picks which new
  quests to keep when the PR lands.
- Finishes by updating this file in its own PR: the baseline below, the
  rejected list, and `Scheduled` moved 14 days on. The next run stays at this
  path.

The recurrence ends when the maintainer drops this quest.

Baseline, from the 2026-11-23 survey that planned the
[vibes cards](/docs/reference.md#vibes): Claude Code 2.1.322, codex-cli
0.167.1. Rejected then, so not to propose again unless changed: Codex
`features.code_mode` (the model catalog already forces code mode on for every
OpenAI model, T3's included), `includeGitInstructions: false` (right only
for users with their own git workflow), spend caps (`workflowSizeGuideline:
small`, Codex `goals.max_goal_token_budget`), telemetry opt-outs (privacy,
not cost or capability), `CLAUDE_CODE_IDLE_COMPACT_MIN_TOKENS` tuning
(decided 2026-11-17 in [m0](/quest/m0/README.md)).

Baseline for OpenCode and agy, decided 2026-11-29 (maintainer,
`/quest-plan` asking which Antigravity and Gemini settings token-max misses):
✅ track both from now, without waiting for
[the harness epic](/quest/m1/harnesses/README.md) to finish (rejected: agy
only). OpenCode 2.4.1, the source
[the OpenCode replays quest](/quest/m1/harnesses/opencode-replays.md) read;
agy 1.5.20, whose changelog that plan surveyed into the Antigravity quests
under the harness epic. Rejected then, so not to propose again unless
changed: agy's `showThinking`, `agentMode`, `trustedWorkspaces`, themes and
telemetry (not cost or capability); the Antigravity IDE and desktop app
(`~/.gemini/antigravity`, out of the epic's scope); a `Main-session default`
card for agy, since Kixel has no agy pick yet.

Check first: whether Codex's catalog still forces code mode, and whether
code mode's `wait` polling
([openai/codex#38495](https://github.com/openai/codex/issues/38495)) became
user-controllable, which would make it a `doctor` line. Then whether Claude
Code moved a subagent's cache breakpoint before its per-spawn brief
([anthropics/claude-code#112089](https://github.com/anthropics/claude-code/issues/112089)),
or added a setting for it; a fix needs nothing.

Decided 2026-11-25 (maintainer, /quest-plan over three posts):

- Subagent spawns rewriting start-up context to cache (#112089, filed on
  2.1.332): ✅ watch it here (rejected: evidence on the `Subagent models`
  lines with a replay of a breakpoint before the brief; drop it). No setting
  changes it, and on the maintainer's host a spawn's first request writes a
  median 12K tokens, not the issue's 67K, so the cost depends on each
  user's start-up context.
- ✅ Drop an advisor recommendation beyond the `Advisor model` card from
  [#217](https://github.com/kixel-ai/token-max/pull/217) and doctor's
  `Advisor model` line, which `advisor-accounting.md` planned there and
  [#258](https://github.com/kixel-ai/token-max/pull/258) restored (rejected: quoting the
  advisor-strategy blog's BrowseComp figure on the card). The advisor page
  the card cites already says toggling it keeps the cache.
- ✅ Drop a caveat for GPT-6.2's `configuration_update` effort changes
  (rejected: a line pricing cache rebuilds after a mid-session model or
  effort switch, which m0's 2026-11-17 no-habit-lines decision rules out).
  token-max has no switch-cost line to caveat, models.dev already lists
  `gpt-6.2-astra` and `gpt-6.2-sol`, and no card offers effort `none`.

## Scheduled

- 2026-12-07 - two weeks after the baseline survey
