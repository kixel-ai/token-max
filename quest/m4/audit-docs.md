# [M] Audit the docs

## Goal

Audit repository documentation, site figures, and demo scripts against the code, plan follow-up fixes, and update the baseline for the next run.

## Plan

- Baseline: the m3 run read `1328243`. Start from `git diff 1328243 -- README.md docs site src/cli.rs src/tui.rs`, then read the pages no change touched.
- Check first: `docs/reference.md`'s `Applying changes`, `The checklist`, `Backups`, `Prices`, `Harness upgrades`, `Savings against the defaults`, and `Subagent models`, plus `docs/semantics.md` and `src/cli.rs` help text against `src/`. In the m3 run, new harnesses (OpenCode, Antigravity) and behavioral fixes (backup commit order, project-level Claude provider pricing, bundled prices) left stale claims in older sections even when newer sections were updated.
- The README and `docs/results.md` are one dated snapshot; max.kixel.me is a later run by `assets/demo/site.py` and need not match them. Check the README's figures against `docs/results.md`, and the site's only against themselves.
- Rerun `assets/demo/social.tape` and check the frames when `doctor` changes its questions, since nothing in CI runs it.
- Scope excludes `quest/` and the vendored `.agents/` and `.claude/` skills, which quest ships.
- `#![warn(missing_docs)]` with clippy's `-D warnings` already gates undocumented exports.
- GitHub blob links answer a GET sweep with 429; confirm those through the contents API.

## Role

- advice

## Required

- [m3](/quest/m3/README.md) - runs once per milestone

## Scheduled

- 2026-12-27 - so a fast milestone does not rerun the audit at once
