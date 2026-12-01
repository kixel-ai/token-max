# [S] Release 0.1.2 with native audit slice and agent ergonomics

## Goal

`token-max` 0.1.2 (shipping native `token-max audit slice` without `jq`, plus
the `m2` agent ergonomics improvements) is published on crates.io and GitHub
Releases and verified through `crabx` so the maintainer can try and promote
`/token-audit` against the published binary.

## Plan

Added during `/quest-review` of the pre-release audit quest plan: native
`audit slice` landed on `main` in
[#355](https://github.com/kixel-ai/token-max/pull/355), but [trying and promoting `/token-audit`](/quest/m2/try-token-audit.md)
installs a published release whose `token-max skill audit` serves the updated
guide. Cutting 0.1.2 publishes `audit slice` before that trial.

Steps:

1. Refresh the bundled `models.dev` price snapshot and bump `Cargo.toml` and
   `Cargo.lock` to `0.1.2` through a reviewed squash PR.
2. Dispatch the **Release** workflow on `main` with `version=0.1.2` and
   `authentication=trusted` (`docs/releasing.md`), and verify all eight
   archives carry crabx attestations.
3. Wait 24 hours after 0.1.2's crates.io `pubtime` for unpinned `crabx` to
   select 0.1.2, and verify from a clean home that
   `npx @kixel/crabx token-max --version` prints `0.1.2` and
   `npx @kixel/crabx token-max audit slice --help` succeeds.

## Required

- [Release 0.1.1](/quest/m1/release-0.1.1.md) - previous release
- [Keep every price row a refresh drops](/quest/m2/retired-prices.md) - the 0.1.2 price refresh must not drop retired models
- [Wait for the dispatched binaries run](/quest/m2/release-dispatch-race.md) - so the release needs no manual rerun
