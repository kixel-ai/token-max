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

The bundled `models.dev` prices were refreshed and `Cargo.toml` and
`Cargo.lock` bumped to `0.1.2` in
[#406](https://github.com/kixel-ai/token-max/pull/406). What remains:

1. Dispatch the **Release** workflow on `main` with `version=0.1.2` and
   `authentication=trusted` (`docs/releasing.md`), and verify all eight
   archives carry crabx attestations.
2. Run the post-publication install checks in `docs/releasing.md` (both
   max.kixel.me installers, `npx @kixel/crabx token-max@0.1.2`, `cargo
   binstall`, `cargo install --locked`, and the `/run.sh` and `/run.ps1`
   stubs).
3. Wait 24 hours after 0.1.2's crates.io `pubtime` for unpinned `crabx` to
   select 0.1.2, and verify from a clean home that
   `npx @kixel/crabx token-max --version` prints `0.1.2` and
   `npx @kixel/crabx token-max audit slice --help` succeeds.

## Waiting

- Maintainer (action): dispatch **Release** on `main` with `version=0.1.2` and `authentication=trusted` (`gh workflow run release.yml --ref main -f version=0.1.2 -f authentication=trusted`); it ships whatever is on `main` then, and publishing to crates.io can't be undone. Verify with `gh release view v0.1.2 --repo kixel-ai/token-max` listing eight archives marked latest, each passing `gh attestation verify <archive> --repo kixel-ai/token-max --signer-workflow kixel-ai/crabx/.github/workflows/crabx.yml`.
