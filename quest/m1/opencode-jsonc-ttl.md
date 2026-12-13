# [S] Group OpenCode cache lifetimes shared through JSONC

## Goal

When native OpenCode and an enabled, resolved T3 instance read the same
Anthropic cache TTL from one `opencode.jsonc`, `doctor` replays their requests
together and reports one recommendation, just as it does for `opencode.json`.
Keep independent overrides and unresolved instances separate.

## Plan

Review of [token-max#482](https://github.com/kixel-ai/token-max/pull/482)
found that `src/replay.rs` groups OpenCode profiles by `rows::ttl_owner`,
but `rows::file_prefix` recognizes only `.json` and `.toml`. Use the resolved
file and key for grouping so the display string need not identify the file.
Exercise both extensions with synthetic native and T3 requests and compare
the combined evidence with the case where T3 sets its own inline TTL.
