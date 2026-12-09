# [S] Honor Claude Code's managed effort lock

## Goal

Claude Code's `Main-session effort` card reports a managed effort lock as the
owner and withholds a user edit that the lock would override.

## Plan

- [Claude Code 2.1.340](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21340)
  introduces managed `lockedEffortLevel`. `src/effort.rs` currently resolves a
  default through environment and settings with `maxEffortLevel` caps, so
  neither the current level nor the offered edit accounts for a lock.
- Verify supported values and the lock's precedence over per-model levels,
  environment and caps against the shipped Claude Code before encoding it.
  Add the lock to the existing effort resolver and owner reporting when
  `Needs::claude(1, 340)` applies. An unverified install or unavailable
  managed policy leaves the effective level unresolved. Presence in an
  unmanaged settings file cannot establish an organization policy.
- Exercise the changed `vibes` output on synthetic profiles with a lock, a
  cap, and an older install. Document the managed owner and when the card can
  offer an edit.
