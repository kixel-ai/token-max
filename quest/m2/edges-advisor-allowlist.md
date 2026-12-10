# [M] Fix multi-profile advisor, allowlist, and TTL display edges

## Goal

Multi-profile `vibes` advisor/default cards, `availableModels` allowlists, and
shared-file TTL/plugin-removal lines resolve settings and ownership across all
profiles sharing a settings file, with synthetic regression tests for each
case.

## Plan

Split from the re-review backlog ([kixel-ai/token-max#318](https://github.com/kixel-ai/token-max/pull/318));
each item below was verified present on `main` (2026-12-10). Name the
originating PRs under `## Caused by`.

- **Advisor rebuild across profiles** ([#257](https://github.com/kixel-ai/token-max/pull/257),
  [#265](https://github.com/kixel-ai/token-max/pull/265)): `offered` in
  `src/report.rs:9386-9389` still gates on `ids.contains(&lead.id)`, leaving an
  advisor card stale when another profile writes the same settings file and
  model key. Match cards to edits by resolved settings file and model key.
- **Conflict recheck in `vibes::fixes`** ([#257](https://github.com/kixel-ai/token-max/pull/257),
  [#265](https://github.com/kixel-ai/token-max/pull/265)): `src/vibes.rs:354-356`
  skips non-rebuilt cards (`if walked.is_empty() { continue; }`), so a card
  previously blocked by a now-replaced card stays non-editable. Recheck
  conflicts on all remaining cards when a walked edit changes.
- **Inherited `availableModels` in `advisor_item`** ([#265](https://github.com/kixel-ai/token-max/pull/265)):
  `src/report.rs:9384-9385` and `6347-6506` pass only `lead` to `advisor_item`,
  missing allowlists on profiles inheriting the same file (unlike `default_item`
  at `508-555`).
- **Allowlist-aware alias resolution in `claude_effort`** ([#265](https://github.com/kixel-ai/token-max/pull/265)):
  `src/effort.rs:224-256` resolves `sonnet` to the newest recorded Sonnet
  without applying `availableModels`. Pass the resolved allowlist so pinned
  aliases resolve within permitted models.
- **Managed allowlist source precedence** ([#265](https://github.com/kixel-ai/token-max/pull/265)):
  `allowlist::control` (`src/allowlist.rs:23-66`) falls through from `remote` to
  on-disk `managed` when `remote` is non-empty without an allowlist key, even
  though Claude Code takes one managed source. Stop at `remote` when
  `!remote.config.is_empty()`.
- **Cross-file `env.ANTHROPIC_MODEL` precedence in `shared()`** ([#265](https://github.com/kixel-ai/token-max/pull/265)):
  `src/report.rs:531-538` applies cross-file rank comparison only when
  `l == "model"`, missing `env.ANTHROPIC_MODEL` overriding a lower-precedence
  file's `env.ANTHROPIC_MODEL`.
- **TTL owner vs edit key & plugin-removal launchers** ([#252](https://github.com/kixel-ai/token-max/pull/252)):
  `src/doctor.rs:1211-1219` writes `promptCacheTtl` for a row whose owner text
  names `env.ENABLE_PROMPT_CACHING_1H` (`src/report.rs:8049, 8434`); align the
  displayed key or edit explanation. For plugin MCP server removal
  (`src/context.rs:1577-1587`, `src/doctor.rs:554-557`), pass only the
  profiles that carried the server (`c.shares`) rather than every profile on the
  shared settings file.
- Verify with synthetic unit/CLI tests and `just check`.
