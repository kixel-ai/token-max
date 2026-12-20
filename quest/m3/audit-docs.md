# [M] Audit the docs

## Goal

Audit repository documentation, site figures, and demo scripts against the code, plan follow-up fixes, and update the baseline for the next run.

## Plan

Decided 2026-12-20 (maintainer, /quest-run): ✅ move m2 link from Required to Related so m3 audits run while try-token-audit waits (rejected: keep try-token-audit gating m3 audits)

- Baseline: the m2 run read `104ec46`. Start from `git diff 104ec46 -- README.md docs site src/cli.rs src/tui.rs`, then read the pages no change touched.
- Check first: `docs/reference.md`'s `Applying changes` and `The checklist` against `src/cli.rs` and `src/tui.rs`, and `docs/semantics.md` against `src/`. Those had the most stale claims in the m2 run, after a feature PR reshaped the walk.
- The README and `docs/results.md` are one dated snapshot; max.kixel.me is a later run by `assets/demo/site.py` and need not match them. Check the README's figures against `docs/results.md`, and the site's only against themselves.
- Rerun `assets/demo/social.tape` and check the frames when `doctor` changes its questions, since nothing in CI runs it.
- Scope excludes `quest/` and the vendored `.agents/` and `.claude/` skills, which quest ships.
- `#![warn(missing_docs)]` with clippy's `-D warnings` already gates undocumented exports.
- GitHub blob links answer a GET sweep with 429; confirm those through the contents API.

## Role

- advice

## Related

- [m2](/quest/m2/README.md) - runs once per milestone

## Scheduled

- 2026-12-04 - so a fast milestone does not rerun the audit at once
