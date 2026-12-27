# Remove OpenCode support

## Goal

Remove OpenCode support completely from `token-max`: drop `Harness::OpenCode`,
all OpenCode CLI flags, environment variables, discovery, database reading,
replays, `doctor`/`vibes` checks, T3 OpenCode integration, docs, demo/site
references, and OpenCode tracking in `quest/recurring/releases.md`.

## Plan

Settled maintainer goal and audit findings (2026-12-27):

- **Downstream check (`kixel-ai/quest`, `kixel-ai/dotfiles`):**
  - `kixel-ai/quest` reads only `claude`, `codex`, and `antigravity` from
    `token-max sessions` (`TOKEN_MAX_HARNESSES` in
    `packages/cli/src/telemetry/sessions.ts`). Its only `"opencode"` mentions
    are a test fixture for ignored harnesses (`packages/cli/test/sessions.test.ts`),
    a retired reviewer fixture (`packages/cli/test/review-accept.test.ts`), a
    historical decision note, and `models.dev` catalog entries in
    `packages/cli/assets/prices/{models,retired}.json`. No follow-up issue in
    `kixel-ai/quest` is needed.
  - `kixel-ai/dotfiles` has zero `opencode` references. No follow-up issue in
    `kixel-ai/dotfiles` is needed.
- **Dependencies:**
  - `jsonc-parser` is **not** OpenCode-only: `src/antigravity.rs:1247` calls
    `crate::opencode::parse_config` to parse JSONC Antigravity configs (comments
    and trailing commas). Move `parse_options` and `parse_config` into
    `src/antigravity.rs` and drop the OpenCode-only `"cst"` feature from
    `jsonc-parser` in `Cargo.toml`, keeping `features = ["serde"]`.
  - `rusqlite` stays: `src/sqlite.rs` (Antigravity `conversation_summaries.db`),
    `src/t3.rs`, `src/t3/guards.rs`, and `src/test_support.rs` all still use it.
- **Bundled `models.dev` prices:** Leave `src/prices/models.json` and
  `src/prices/retired.json` untouched; `"opencode"` and `"opencode-go"` there
  are `models.dev` API provider IDs refreshed by `just prices`.
- **T3 Code schema constants:** Keep `"opencode"` in `TEXT_FALLBACK`,
  `DEFAULT_DISABLED_DRIVERS`, and the `text_generation` fallback model arm
  (`"opencode" => "opencode/big-pickle"`) in `src/t3.rs`, alongside other
  unsupported T3 drivers (`cursor`, `grok`, `fx`, `kiro`, `muse`, `pi`), so
  T3 text-generation fallback resolution stays accurate while an enabled T3
  `opencode` instance is reported as unsupported and excluded.
- **Parked quests:** `quest/parked/opencode-replays.md` was already removed in
  [#561](https://github.com/kixel-ai/token-max/pull/561); nothing remains in
  `quest/parked/` to touch.

The remaining work covers docs, the demo, `AGENTS.md` and a maintainer-host site capture.

1. [Remove OpenCode from docs, demo recording, site copy and quest tracking](/quest/m4/remove-opencode/docs-and-demo.md)
2. [Remove OpenCode from AGENTS.md](/quest/m4/remove-opencode/agents-md.md)
3. [Regenerate max.kixel.me doctor transcript and og.png without OpenCode](/quest/m4/remove-opencode/regenerate-site.md)
