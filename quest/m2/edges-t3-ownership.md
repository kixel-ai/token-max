# [M] Fix T3 ownership and unsettled attribution edges

## Goal

Unsettled T3 requests, T3-injected environment variables, and symlinked T3
instance roots never leak into native memory recommendations, version gates,
subagent tips, or skill install paths, with synthetic regression tests for each
case.

## Plan

Split from the re-review backlog ([kixel-ai/token-max#318](https://github.com/kixel-ai/token-max/pull/318));
each item below was verified present on `main` (2026-12-10). Name the
originating PRs under `## Caused by`.

- **Unsettled T3 requests on the native memory line** ([#217](https://github.com/kixel-ai/token-max/pull/217)):
  `src/memory.rs:88-92, 175-192, 369-382` checks `line.covers(&r.profiles)`
  without filtering `t3::UNSETTLED` or splitting via `t3::Split`, so unsettled
  T3 requests can drive a native memory recommendation. Exclude unsettled
  requests or add `Memory` to `t3::Control` (`src/t3.rs:2935-2988`).
- **Missing advisor toggle in `t3::ENVIRONMENT`** ([#217](https://github.com/kixel-ai/token-max/pull/217)):
  add `"CLAUDE_CODE_DISABLE_ADVISOR_TOOL"` to `t3::ENVIRONMENT`
  (`src/t3.rs:46-74`).
- **Unreadable `CLAUDE_CODE_SUBAGENT_MODEL_FORCE`** ([#248](https://github.com/kixel-ai/token-max/pull/248)):
  `src/subagents.rs:412, 438-462` leaves `controls.force = false` when
  `controls.unresolved` is set, and `src/subagents.rs:1542-1552` checks only
  `!controls.force`, so `explore_item` (`src/report.rs:2735-2742`) still offers
  the Explore `model: haiku` step. Gate on `controls.unresolved.is_none()`.
- **Shared subagent row effort display** ([#248](https://github.com/kixel-ai/token-max/pull/248)):
  `src/subagents.rs:1527-1540` reads `settings_text` only from
  `sharing.first()`. Report all distinct efforts across sharing profiles.
- **Unsettled T3 requests in `version::installs`** ([#248](https://github.com/kixel-ai/token-max/pull/248)):
  `src/version.rs:67-121` matches `r.profiles.contains(&p.id)` without excluding
  `t3::UNSETTLED` requests.
- **`--codex-dir` attributing `T3 Code` requests as native** ([#259](https://github.com/kixel-ai/token-max/pull/259)):
  `owned_by` (`src/discovery.rs:1249-1260`) checks only T3 profile IDs and
  `t3::UNSETTLED`, ignoring `r.client == Some("T3 Code")` when `--codex-dir`
  skips T3 discovery (`src/discovery.rs:266-272`).
- **Skill card reading T3's injected `CODEX_HOME`** ([#278](https://github.com/kixel-ai/token-max/pull/278)):
  `src/t3.rs:919-925` injects `CODEX_HOME` for the instance, which
  `src/discovery.rs:3117-3129` passes as `homes.active` to `skill::found`
  (`src/skill.rs:281-285, 321-328`). Keep T3 instance roots distinct from the
  user's active installer home.
- **Symlinked `antigravity-acp` Gemini directory** ([#298](https://github.com/kixel-ai/token-max/pull/298)):
  `antigravity_instance` (`src/t3.rs:1248-1261`) passes canonicalized `root` as
  an alias alongside `native`, so `src/reader.rs:1636-1640` reads the symlink
  target's parent as a Gemini directory. Pass only the pre-symlink `native`
  alias.
- Verify with synthetic unit/CLI tests and `just check`.
