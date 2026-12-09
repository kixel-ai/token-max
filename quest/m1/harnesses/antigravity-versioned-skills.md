# [S] Discover the agy skill version that can load

## Goal

The Antigravity skill check lists the `SKILL.md` that shipped `agy` would
load from a versioned skill directory. A known use belongs to the chosen
skill version without counting inactive versions as offered.

## Plan

- `agy changelog` for 1.5.21 says skill discovery under
  `<package>/<version>/SKILL.md` now chooses `stable`, else the highest
  SemVer. `src/antigravity.rs` probes direct skill children, so a package with
  only version subdirectories is absent from the inventory.
- Reproduce the affected discovery roots, exact SemVer rules and precedence
  with a synthetic directory on a shipped CLI. Extend the existing bounded
  skill inventory only for those roots. Keep ordinary skills and explicit
  manifest entries working and preserve the existing read-path evidence for
  older sessions. Use `Needs::antigravity(5, 21)` where version-specific
  guidance is necessary.
- Exercise the inventory and skill usage with a direct skill, a `stable`
  directory, numeric SemVer ordering and excluded versions, without changing
  plugin discovery. Update `docs/semantics.md`.
- Decided 2026-12-09 (maintainer, /quest-run): ✅ keep (rejected: drop)
