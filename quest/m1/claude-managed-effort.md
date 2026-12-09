# [S] Honor Claude Code's managed effort lock

## Goal

The `doctor` line `Main-session effort` names Claude Code's managed effort
lock as the owner. The `vibes` card `Main-session default` withholds a user
edit that the lock would override.

## Plan

- [Claude Code 2.1.340](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21340)
  introduces managed `lockedEffortLevel`. `src/effort.rs` currently resolves a
  default through environment and settings with `maxEffortLevel` caps, so
  neither the current level nor the offered edit accounts for a lock.
- Verify supported values and the lock's precedence over per-model levels,
  environment and caps against the shipped Claude Code before encoding it.
  Add the lock to the existing effort resolver and owner reporting when
  `Needs::claude(1, 340)` applies. An unverified install with a lock set or
  a known managed policy token-max cannot read leaves the effective level
  unresolved. A missing managed file or a readable policy without the key
  keeps the existing precedence. Presence in an unmanaged settings file
  cannot establish an organization policy.
- Exercise both surfaces on synthetic profiles with a lock, a cap, an older
  install and no managed policy. Document the managed owner and when the card
  can offer an edit.
- Decided 2026-12-09 (maintainer, /quest-run): ✅ keep (rejected: drop)
