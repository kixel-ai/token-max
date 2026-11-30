# [S] Fix the token-audit skill's install step, cause names and npx fallback

## Goal

The skill card's install step works when only Claude Code lacks the skill.
The audit guide describes a cache miss's cause only as precisely as
`token-max audit` knows it. The skill never runs a checkout's own code
without a prompt.

## Plan

Decided 2026-11-29 (maintainer, /quest-run): ✅ keep (rejected: drop).

Findings from the re-review, verified on main:

- [#278](https://github.com/kixel-ai/token-max/pull/278): when only Claude
  Code profiles lack the skill, `item` (`src/skill.rs` ~331-353) still
  suggests a bare `token-max skill install`. That also targets
  `~/.agents`, and `install` refuses the whole run when the copy there
  differs, which a stub from an older release does. Its suggested fix,
  `--force`, then overwrites Codex's copy. Give `--claude-dir <root>` for
  each Claude Code profile that lacks it.
- [#275](https://github.com/kixel-ai/token-max/pull/275): `src/skill/audit.md`
  ~45 defines `prefix_bust` as "the prompt's prefix changed". But
  `audit.rs` ~1066-1071 assigns it as the fallback: no control change and a
  gap under the TTL, which also covers provider eviction. So the agent blames
  nearby edits with no evidence. Describe it as an unexplained loss within
  the TTL, and ask for evidence before naming a cause.
- [#280](https://github.com/kixel-ai/token-max/pull/280), security, lower
  confidence: `skills/token-audit/SKILL.md`'s `allowed-tools` approves both
  `npx @kixel/crabx token-max ...` forms. npx resolves through the
  checkout's `node_modules/.bin` and `.npmrc`. On a host with no `token-max`
  on PATH, a hostile checkout can therefore run its own code without a
  prompt. Drop the npx entries from `allowed-tools`, and say to run the
  fallback from the home directory.

Lower-confidence cases in the skill's filter and guide are in
[the edges quest](/quest/m2/rereview-edges.md).
