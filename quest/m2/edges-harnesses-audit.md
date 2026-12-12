# [M] Fix OpenCode, Antigravity, audit, and skill-install edges

## Goal

OpenCode config layering, Antigravity skill/MCP/step parsing, project-level
Claude provider overrides, forked transcript audit ranges, and partial
`token-max skill install` runs handle edge cases cleanly instead of clobbering
settings, mispricing, or aborting, with synthetic regression tests for each
case.

## Plan

Split from the re-review backlog ([kixel-ai/token-max#318](https://github.com/kixel-ai/token-max/pull/318));
each item below was verified present on `main` (2026-12-10). Name the
originating PRs under `## Caused by`.

- **OpenCode config layering and DB resilience** ([#283](https://github.com/kixel-ai/token-max/pull/283)):
  - Appending a skill deny rule to `opencode.json`'s `permissions` array
    (`src/opencode.rs:206-212, 997-1010`) replaces any `permissions` list in
    legacy `config.json` instead of preserving it (or leaving it by hand when
    `config.json` defines `permissions`).
  - `outranking_files` (`src/opencode.rs:971-977`) and `skills_reallowed`
    (`src/opencode.rs:461-469`) use `skip_while(|l| l.file != settings_file)`,
    which skips `OPENCODE_CONFIG` whenever no global file exists yet.
  - One out-of-range integer in `opencode.db` (`src/opencode.rs:1137-1153`)
    aborts the whole scan instead of marking that step unpriced/unreadable.
- **Antigravity skills, MCP attribution, and step parsing** ([#294](https://github.com/kixel-ai/token-max/pull/294),
  [#298](https://github.com/kixel-ai/token-max/pull/298)):
  - Read legacy global `~/.agent/skills` alongside `~/.agents/skills` in
    `src/antigravity.rs:2245-2258` (workspace `DOT_DIRS` already includes both).
  - Do not credit an MCP tool to a single prefix match (`src/antigravity.rs:2159-2161`)
    when that server's cached tools exist and do not list it (preserving
    cache-only `mcp/<dir>` entries for client-supplied servers such as T3 Code's
    `t3-code`, per `src/report.rs:6042-6045` and `docs/reference.md:618-620`).
  - Decode `tool_calls` (`src/antigravity.rs:582-598`) with a tolerant selective
    deserializer that still reads only `name` and `args.Path` and skips all
    other tool arguments unread (preserving `docs/semantics.md:1390-1394` and
    the transcript privacy rule), so an unexpected `tool_calls` or `args` shape
    does not drop a priced step.
  - Handle missing `cache_read_tokens` (`src/antigravity.rs:833-841`) explicitly
    (deciding unknown vs zero without silently dropping priced steps when
    `input_tokens` is present).
- **Project-level `CLAUDE_CODE_USE_*` price catalog** ([#260](https://github.com/kixel-ai/token-max/pull/260)):
  `src/discovery.rs:2918-2931` resolves `profile.provider` from user/managed/env
  only, and `src/reader.rs:3180-3203` ignores project-level `CLAUDE_CODE_USE_*`
  overrides when selecting the price catalog. Propagate per-directory provider
  overrides into request pricing.
- **Audit forks and `skill install` partial conflict** ([#275](https://github.com/kixel-ai/token-max/pull/275),
  [#329](https://github.com/kixel-ai/token-max/pull/329)):
  - In `src/audit.rs:1044, 1207-1210, 1304-1310`, prefer the session's own file
    location over `r.locations.first()` on forked transcripts.
  - In `src/skill/audit.md:30`, guard `previous..at` slicing against
    cross-file ranges (`previous.file != at.file`).
  - In `src/skill.rs:132-143, 491-511`, when Codex is missing `token-audit` and
    Claude Code's copy is user-edited, do not recommend a bare
    `token-max skill install` that aborts the whole run; scope the suggested
    command or skip unchanged/user-edited targets cleanly. (Save the prior
    released stub under `src/skill/released/` and list it in `src/skill.rs` if
    the installed stub changes.)
- Verify with synthetic unit/CLI tests and `just check`.
