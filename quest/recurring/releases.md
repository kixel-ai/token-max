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

Baseline checked 2026-12-26: Claude Code 2.1.358, codex-cli 0.180.0,
OpenCode 2.6.7 and agy 1.6.4. Read stable notes since 2.1.340, 0.175.0, 2.4.6
and 1.5.27 respectively. `agy changelog` on 1.6.1 included 1.6.4.
`code.claude.com` was unreachable from the host, so the Claude Code references
came from web archive captures: settings and model configuration from
2026-12-25, and environment variables, fast mode and MCP from 2026-12-24, all
after 2.1.358. The advisor page's latest capture is from 2026-12-21, hours before
2.1.354.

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

Survey, 2026-12-26. Five quests proposed in
[token-max#546](https://github.com/kixel-ai/token-max/pull/546), where the
maintainer picks which to keep: Opus 5.6 and Sonnet 5.6 effort with Kixel's
pick, current Claude models in the fast mode and advisor checks, skills from
Claude Code MCP servers, OpenCode's managed config, and the new form OpenCode
2.6.0 stores its Code Mode catalog in, which hides MCP servers from `doctor`.
OpenCode 2.6.0's context caps went into the
[parked OpenCode replays](/quest/parked/opencode-replays.md).

Watch:

- Claude Code's built-in Claude Platform plugin (2.1.349), on by default for Pro,
  Max and Ultra in terminal sessions. `/plugin` turns it off. Too few sessions
  here mention it to show what its tools or skills cost, or whether their lines
  name that switch.
- Codex 0.180.0 sends approval requests in a workspace-write sandbox to an
  automatic reviewer (`approvals_reviewer`) unless a setting says otherwise.
  Reviews run on `codex-auto-review`, which has no public price, and no 0.180.0
  history exists on the host to show how rollouts record them. Plan a line
  once one does.
- Codex's [`wait` polling](https://github.com/openai/codex/issues/38495) is still
  not user-controllable: the issue is open and the 0.180.0 config schema adds no
  such key. `codex debug models` on 0.177.4 still shows `code_mode_only` for
  GPT-6.x. Keep the rejection of a general `features.code_mode` recommendation,
  whose tool-surface change the transcript can't price.
- Codex's grouped skill catalog (`skills.catalog_layout`): every 0.180.0 model
  leaves it unset. Grouped lines would not match the listing reader in
  `src/exposure.rs`, so plan a fix if a model or default turns it on.
- Whether Claude Code moves the cache breakpoint ahead of a subagent's per-spawn
  brief. [#112089](https://github.com/anthropics/claude-code/issues/112089) was
  closed as a duplicate of
  [#108628](https://github.com/anthropics/claude-code/issues/108628), which is
  open; watch that one.
- Claude Code's `CLAUDE_CODE_WEB_SEARCH_MODEL` (2.1.349) picks the model that runs
  web searches. The docs recommend no value, so there is no advice to quote in a
  card, and no search request showed up in the messages of 1,500 recent
  transcripts. Plan a line if transcripts start recording them.
- Codex 0.178.0 made GPT-6.3 Astra its default model. token-max follows the
  recorded model, so only Kixel's Codex pick could change, and no guidance
  compares it with Sol 6.2 yet.

Rejected, unless a later release changes them:

- Codex: `features.omit_skill_descriptions`, on by default since 0.176.0, already
  the cheaper value. Skill lines still parse without descriptions, and one that
  turns it off pays for them on each skill's own line.
- Codex: persistent effort on GPT-6.3 Astra (no guidance or price), per-run
  `codex exec` flags, and features that are off or under development.
- OpenCode: a subagent depth of 2 by default (capability, no cost advice),
  middle truncation of tool output, `idle_compaction` (added in 2.6.0, gone by
  2.6.7), and the Console workspace config, which is held only in memory.
- agy: subagent nesting down to 5, reads without line numbers, subagents on any
  Gemini model, and display or shared server settings.
- Claude Code: up to 64 subagents at once, and `/usage` display changes.
- From the 2026-12-08 survey: prices for gateways, the invalid-thinking probe and
  the short system prompt for custom IDs (Claude Code); the reasoning summary
  picker, deferred MCP startup and legacy Vertex tool updates (Codex); the title
  model and `compatibility.requireSignature` (OpenCode); eager ACP MCP tools
  (agy).

Unchanged:

- The eight typed-language LSP entries match the table's commands and extension
  keys, and none sets `defaultEnabled`.
- agy 1.6.1 still ignores the custom extension fields, so the
  [extension quest](/quest/parked/antigravity-plugin-extensions.md) stays parked.
- The price refresh accepted one confirmed zero rate, OpenRouter's cache reads
  for GLM 5.3. Empty `accepted.json` before the next refresh, as the
  [price reference](/docs/reference.md#prices) specifies.

Decided 2026-11-25 (maintainer, /quest-plan over three posts):

- Subagent spawns rewriting start-up context to cache (#112089, now #108628, filed on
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

- 2027-01-04 - two weeks after the 2026-12-21 scheduled run
