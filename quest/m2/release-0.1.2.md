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
[#406](https://github.com/kixel-ai/token-max/pull/406).

Done:

1. The maintainer picked the dispatch on 2026-12-06. **Release** run
   [47744343357](https://github.com/kixel-ai/token-max/actions/runs/47744343357)
   on `main` at `1550744` passed every job. crates.io has 0.1.2 (published
   2026-12-07T03:49:00Z), and GitHub Release `v0.1.2` is latest with all eight
   archives, each passing `gh attestation verify <archive> --repo
   kixel-ai/token-max --signer-workflow
   kixel-ai/crabx/.github/workflows/crabx.yml`.
2. The post-publication install checks in `docs/releasing.md` passed on
   2026-12-07 UTC: `install.sh` (Linux) and `install.ps1` (Windows) from a
   clean home with no Rust toolchain on `PATH` and
   `CRABX_MINIMUM_RELEASE_AGE=0s` (crabx 0.3.1 chose 0.1.2),
   `npx @kixel/crabx token-max@0.1.2`, `cargo binstall token-max` (GitHub
   archive only, quick-install and compile disabled) and `cargo install
   --locked token-max` from a clean `CARGO_HOME` each printed `0.1.2`, ran
   `--help` and `audit slice --help`, and priced a synthetic
   `assets/demo/home.py` home with `doctor` ($276 at API prices, exit 1 for
   its recommendation). `/run.sh` and `/run.ps1` serve the retirement stubs.

What remains:

3. Unpinned `crabx` waits 24 hours after 0.1.2's crates.io `pubtime`, so from
   2026-12-08T03:49Z (2026-12-07 19:49 PST). Then verify from a clean home
   that `npx @kixel/crabx token-max --version` prints `0.1.2` and
   `npx @kixel/crabx token-max audit slice --help` succeeds, and delete this
   quest.

## Scheduled

- 2026-12-08 - unpinned crabx selects 0.1.2 only from 2026-12-08T03:49Z, 24 hours after its crates.io pubtime
