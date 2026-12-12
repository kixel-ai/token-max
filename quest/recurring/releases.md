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
daily and Codex weekly, and a newer token-max release only helps once
token-max itself has caught up.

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
- Runs `just prices` and commits the refreshed price snapshot
  (`src/prices/`) if `models.dev` added models or changed public API prices.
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

Baseline checked 2026-12-08: Claude Code 2.1.340, codex-cli 0.175.0,
OpenCode 2.4.6 and agy 1.5.27. Read stable notes since 2.1.322, 0.167.1,
2.4.1 and 1.5.20 respectively. `agy changelog` on 1.5.26 included 1.5.27.

Keep the earlier survey's rejections unless changed: Claude Code
`includeGitInstructions: false` (right only
for users with their own git workflow), spend caps (`workflowSizeGuideline:
small`, Codex `goals.max_goal_token_budget`), telemetry opt-outs (privacy, not cost or capability),
`CLAUDE_CODE_IDLE_COMPACT_MIN_TOKENS` tuning (decided 2026-11-17, rejected
replaying modeled thresholds; in `quest/m0/README.md` git history).

OpenCode and agy coverage, decided 2026-11-29 (maintainer, `/quest-plan`
asking which Antigravity and Gemini settings token-max misses):
✅ track both from now, without waiting for the OpenCode/Antigravity harness
epic to finish (rejected: agy only). Keep the earlier rejections unless changed: agy's `showThinking`,
`agentMode`, `trustedWorkspaces`, themes and
telemetry (not cost or capability); the Antigravity IDE and desktop app
(`~/.gemini/antigravity`, out of the epic's scope); a `Main-session default`
card for agy, since Kixel has no agy pick yet.

Survey, 2026-12-08:

- Check again whether Codex makes its code-mode `wait` polling
  [user-controllable](https://github.com/openai/codex/issues/38495). The
  [0.175.0 handler](https://github.com/openai/codex/blob/rust-v0.175.0/codex-rs/core/src/tools/code_mode/wait_handler.rs)
  still takes a model-chosen yield or its fixed fallback. The existing
  `features.code_mode.default_exec_yield_time_ms` and
  `background_terminal_max_timeout` control `exec` and nested `write_stdin`,
  respectively. Both were already in the 0.167.1 schema. `codex debug models`
  on 0.174.0 still showed `code_mode_only` for GPT-6.2 Sol and Astra, and
  no catalog override for GPT-5.5. Keep the rejection of a general
  `features.code_mode` recommendation. The transcript can't price the
  tool-surface change where the switch is available.
- Keep watching whether Claude Code moves the cache breakpoint ahead of a
  subagent's per-spawn brief or adds a setting. The
  [upstream issue](https://github.com/anthropics/claude-code/issues/112089)
  remains open and the notes do not identify a fix. The separate change
  to progress summaries affects side requests after spawning.
- The Claude Code notes extend configurable prices for gateways, add a
  switch for the invalid-thinking retry probe, and expand the short system
  prompt default for some custom IDs. The first changes harness-side
  estimates, the second is a gateway recovery workaround, and the last
  changes instructions and tool descriptions. Skip new advice. The plan-mode
  compaction model change is already priced from the linked summary request;
  the VS Code expansion of prompt suggestions remains an unmeasured client.
- Codex's reasoning summary picker governs what is displayed. Deferred
  startup for cached optional stdio MCP servers does not remove their
  recorded tool definitions. Skip cost advice for those changes and for
  disabling incremental tool updates on legacy Vertex, whose release
  recommends the default behavior. Custom provider pricing landed in
  [token-max#427](https://github.com/kixel-ai/token-max/pull/427).
- OpenCode 2.4.5's pinned-only Code Mode catalog still records namespace
  counts and visible tool lines in the shape `token-max` reads. The title
  model picker exposes the existing `agents.title.model` key, whose side
  requests are outside the observed message reader. Skip advice for its
  model choice and for `compatibility.requireSignature`, an endpoint
  compatibility override that changes retained reasoning. The removed
  `model_speeds` experiment had no token-max check.
- agy 1.5.26 lazily loads client-supplied ACP MCP tools by default. Its eager
  overrides are client launch metadata, outside the on-disk MCP settings
  this tool reads, so skip a card. A synthetic 1.1.0 plugin still got each
  custom extension field ignored in `agy plugin validate` on 1.5.26. Keep
  the [extension quest](/quest/parked/antigravity-plugin-extensions.md)
  parked. The 1.5.21 direct Gemini continuation fix describes context
  reporting, with no separately documented change to transcript billing
  fields.
- The eight official typed-language LSP entries still match the table's
  commands and extension keys, and none sets `defaultEnabled`. Leave the
  table as is. The price refresh accepted the two confirmed zero-rate
  changes for SubQ Savant 1.4 from Kilo and Vercel. Empty `accepted.json`
  before the next refresh, as the [price reference](/docs/reference.md#prices)
  specifies.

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
  effort switch, which the 2026-11-17 no-habit-lines decision in
  `quest/m0/README.md` git history rules out: take only what changes a setting
  token-max can measure or cite).
  token-max has no switch-cost line to caveat, models.dev already lists
  `gpt-6.2-astra` and `gpt-6.2-sol`, and no card offers effort `none`.

## Scheduled

- 2026-12-21 - two weeks after the 2026-12-07 scheduled run
