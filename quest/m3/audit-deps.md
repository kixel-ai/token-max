# [M] Audit dependencies

## Goal

Audit Cargo crates, pinned GitHub Actions, pipeline pins, Nix toolchains, and site config for outdated or vulnerable versions, plan follow-up upgrades, and update the baseline for the next run.

## Plan

Decided 2026-12-20 (maintainer, /quest-run): ✅ move m2 link from Required to Related so m3 audits run while try-token-audit waits (rejected: keep try-token-audit gating m3 audits)

Baseline: the m2 run covered releases through 2026-11-27.

Scope: the crates in `Cargo.toml`, the GitHub Actions pinned in
`.github/workflows`, crabx's pipeline pin (a `pipeline-v` release's commit) in
`binaries.yml` and `release.yml`'s `check` job, the Rust toolchain
the Nix dev shell provides, and `site/wrangler.jsonc`'s compatibility date.
The flake's nixpkgs, flake-utils and quest inputs are commit pins, so they are
skipped. There is no vendored code or fork. The site serves static assets with
no Worker code, so a new compatibility flag matters only if it changes how
assets are served.

Check first: whether a pinned action's comment names a release tag (the m1 run
found the Nix installer pinned to an untagged `main` commit), and whether a
crate added since the last run turns on default features nothing uses (the m2
run found crossterm's `derive-more` feature pulling in six unused crates).

## Role

- advice

## Related

- [m2](/quest/m2/README.md) - runs once per milestone

## Scheduled

- 2026-12-04 - a week after the m2 run, so a fast m2 does not rerun it at once
