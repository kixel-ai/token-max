# [S] Respect T3 instances' own settings in three more places

## Goal

`doctor` makes no settings edit, and reports no gap, for a T3 instance whose
own settings it couldn't read or that is switched off. It reads an OpenCode
T3 instance's inline config from the instance, not from this shell.

## Plan

Decided 2026-11-29 (maintainer, /quest-run): ✅ keep (rejected: drop).

Findings from the re-review, verified on main:

- [#248](https://github.com/kixel-ai/token-max/pull/248): `subagent_item`
  (`src/report.rs` ~642-705) offers the subagent effort edit whenever the
  effort is past high. It never checks `t3.enabled` or
  `t3.settings_unresolved`, the way `retention_settled` does. That flag is set
  by `--settings` launch args, and on Windows by every instance
  (`managed_policy_unresolved`). When any member's instance is disabled or
  unresolved, withhold the edit and say why, as the window card does.
- [#253](https://github.com/kixel-ai/token-max/pull/253): `state.missing`
  (`src/t3.rs` ~849) counts every named provider whose home is missing,
  whatever its `enabled`. So a Claude-only user with a legacy
  `providers.codex` entry and no `~/.codex` reads "1 T3 instance with a
  missing history home". Count it only when the instance is enabled.
- [#295](https://github.com/kixel-ai/token-max/pull/295): `OPENCODE_LOCATIONS`
  (`src/t3.rs` ~79) leaves out `OPENCODE_CONFIG_CONTENT`. So
  `opencode_instance` keeps the host's value from `options.env`, and
  `opencode::profile` reads it as the top layer. doctor can then offer a
  `cache.ttl` edit that the instance's own inline config overrides. Read it
  from the instance's environment, drop the host's for the instance, and
  make a secret value leave the TTL unknown.

Lower-confidence T3 cases are in [the edges quest](/quest/m2/rereview-edges.md).
