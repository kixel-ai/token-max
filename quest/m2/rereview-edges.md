# [L] Settle the re-review's lower-confidence edge cases

## Goal

Each edge case below is fixed with a test, or dropped with a one-line
reason in the fixing PR. The reason might be that the input never occurs,
or that the fix costs more than the harm.

## Plan

Decided 2026-11-29 (maintainer, /quest-run): ✅ keep in m2, and prune and split it with
`/quest-plan` before starting (rejected: drop).

[kixel-ai/token-max#318](https://github.com/kixel-ai/token-max/pull/318)
re-reviewed PRs merged under `quest`'s flat review policy. These findings
trace to a real path on main at 57c7af7, but each needs an unusual setup: a
symlinked settings file shared by profiles, a T3 instance with a secret or
a moved home, a hostile `--ssh` destination, or a record shape no fixture
shows. Split this quest by area before starting it, and fix the cheap ones
first. Each fixing PR names the originating PR under `## Caused by`.

Advisor and default cards across profiles:

- [#257](https://github.com/kixel-ai/token-max/pull/257),
  [#265](https://github.com/kixel-ai/token-max/pull/265): an advisor card is
  rebuilt only when its own profile offered the default edit
  (`src/report.rs` ~9035). Another profile's edit that writes the same file
  leaves it stale. `vibes::fixes` rechecks conflicts only on rebuilt
  cards. Match cards to edits by the file and model key they resolve to.
- [#265](https://github.com/kixel-ai/token-max/pull/265): `advisor_item`
  checks only the lead profile's `availableModels`, not the profiles that
  inherit the file. `claude_effort` resolves `sonnet` to the newest recorded
  Sonnet, not to what the allowlist narrows it to. `allowlist::control`
  merges the remote and on-disk managed sources, though Claude Code uses
  one. `shared()` misses `env.ANTHROPIC_MODEL` precedence across files.
- [#252](https://github.com/kixel-ai/token-max/pull/252): a TTL row owned
  by `env.ENABLE_PROMPT_CACHING_1H` names that flag, while the edit writes
  `promptCacheTtl`. A plugin server's removal names every profile on the
  file, not only the launchers that carried it.

T3 ownership:

- [#217](https://github.com/kixel-ai/token-max/pull/217): unsettled T3
  requests land on the native memory line, which can recommend a change
  (`memory::check`). `CLAUDE_CODE_DISABLE_ADVISOR_TOOL` is missing from
  `t3::ENVIRONMENT`.
- [#248](https://github.com/kixel-ai/token-max/pull/248): an unreadable
  `CLAUDE_CODE_SUBAGENT_MODEL_FORCE` still allows the Explore `model: haiku`
  step. A shared subagent row shows only the first profile's effort.
  `version::latest_where` counts requests T3 couldn't settle.
- [#259](https://github.com/kixel-ai/token-max/pull/259): with
  `--codex-dir`, a `T3 Code`-labelled request counts as native in
  `owned_by`.
- [#261](https://github.com/kixel-ai/token-max/pull/261),
  [#218](https://github.com/kixel-ai/token-max/pull/218): the IDs of owners
  outside the home are dropped (`t3.rs` ~2668), so `memory::places` and
  `lsp_use` can't credit a moved instance.
- [#278](https://github.com/kixel-ai/token-max/pull/278): the skill card
  reads a T3 instance's injected `CODEX_HOME` as the installer's home.
- [#298](https://github.com/kixel-ai/token-max/pull/298):
  `antigravity_instance` passes the resolved root as an alias, so a
  symlinked `antigravity-acp` reads its target's parent as `GEMINI_HOME`.

Version gates, settled with [the version gates quest](/quest/m1/rereview/version-gates.md):

- [#247](https://github.com/kixel-ai/token-max/pull/247): `version::latest`
  ignores an older SDK client. Three lookups see only the window, so a
  profile with no request after `--since` goes unchecked: `doctor::gate`,
  the subagent card (`report.rs` ~668, ~690) and the compaction cap's
  `unmeasured`.

OpenCode and Antigravity:

- [#283](https://github.com/kixel-ai/token-max/pull/283): a skill switch
  appended to `opencode.json`'s `permissions` shadows a list in the legacy
  `config.json`. With no global file yet, `outranking_files` skips the
  `OPENCODE_CONFIG` layer. One out-of-range number in `opencode.db` fails
  the whole scan.
- [#295](https://github.com/kixel-ai/token-max/pull/295): the TTL version
  gate sees only Anthropic and summary requests.
- [#290](https://github.com/kixel-ai/token-max/pull/290): the upgrade card
  takes the newest session among requests, so a newer session with no usage
  yet is missed. This needs a version for each session.
- [#298](https://github.com/kixel-ai/token-max/pull/298): skills are read
  only from `.agents/skills`, not the legacy `.agent/skills`. An MCP tool is
  credited to the one prefix match even when that server's cached tools
  don't list it. `tool_calls` is parsed strictly, so a different shape
  drops a priced step. Cache-only MCP folders are listed as configured.
- [#294](https://github.com/kixel-ai/token-max/pull/294): a step with no
  `cache_read_tokens` goes unpriced. Any cache read is taken as proof that a
  step with no model ran on the conversation's model.
- [#292](https://github.com/kixel-ai/token-max/pull/292): a turn-end summary
  is priced at the next request's time, which matters only across the
  ultrafast price change.
- [#260](https://github.com/kixel-ai/token-max/pull/260): a project's
  `CLAUDE_CODE_USE_*` override is ignored when choosing the price catalog.

Audit skill and privacy:

- [#275](https://github.com/kixel-ai/token-max/pull/275): `audit.rs` takes a
  fork's location before the session's own, and `audit.md` reads
  `previous`..`at` as one range across files. (The `slice.jq` quoting leaks
  and missing PowerShell-over-SSH recipe are superseded by
  [native `audit slice`](/quest/m2/agent-ergonomics/audit-slice.md).)
- [#329](https://github.com/kixel-ai/token-max/pull/329)'s review: when
  Codex is missing the token-audit skill and the Claude Code copy is
  user-edited, the card's bare `token-max skill install` also writes that
  Claude Code home, so it refuses the whole run instead of installing
  Codex's copy (`skill.rs` `item`). Decided 2026-11-29 (maintainer,
  /quest-run): ✅ track it here (rejected: its own S quest in m1; drop).
- [#273](https://github.com/kixel-ai/token-max/pull/273):
  `repository::canonical` cuts at the last `@` across the path. An `ext::`
  remote keeps its helper text, which is printed in `scope.remotes` and sent
  to `--ssh` destinations. (`repository::url` stripping `?query` and
  `#fragment` is handled in
  [security hardening](/quest/m1/security-hardening.md).)

Other:

- [#258](https://github.com/kixel-ai/token-max/pull/258): the keepalive and
  idle replays still bill an advisor call on a summary request they remove.
- [#270](https://github.com/kixel-ai/token-max/pull/270): `Limit::SESSIONS`
  bounds wire bytes, not decoded memory, against a hostile destination.
- [#242](https://github.com/kixel-ai/token-max/pull/242): the live tally
  counts legacy Codex copies unmerged until reading ends. This affects the
  progress display only.
