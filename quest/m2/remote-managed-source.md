# [S] Drop the managed settings file for every Claude reader under a remote policy

## Goal

When a profile's `remote-settings.json` (the admin console's cached policy) is
nonempty, Claude Code takes it as its one managed source, so the on-disk managed
settings file applies nowhere. [kixel-ai/token-max#459](https://github.com/kixel-ai/token-max/pull/459)
applied that rule to the `availableModels` allowlist only. Discovery still puts the
managed file in the scopes that resolve the main model, effort, auto memory and
the advisor (`discover_latest_claude_controls` in `src/discovery.rs`), so a
managed `model`, `effortLevel` or `advisorModel` still ranks the cards there.
Leave the managed scope out of those readers too when the cache is nonempty, keep
`effort_lock`'s stale-cache handling consistent with it, and cover it with a
synthetic discovery test.
