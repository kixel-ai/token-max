# [M] Audit dependencies

## Goal

Audit Cargo crates, pinned GitHub Actions, pipeline pins, Nix toolchains, and site config for outdated or vulnerable versions, plan follow-up upgrades, and update the baseline for the next run.

## Plan

Baseline: the m3 run covered releases through 2026-12-20.

Scope: the crates in `Cargo.toml`, the GitHub Actions pinned in
`.github/workflows`, crabx's pipeline pin (a `pipeline-v` release's commit) in
`binaries.yml` and `release.yml`'s `check` job, the Rust toolchain
the Nix dev shell provides, and the Cloudflare compatibility dates in
`site/wrangler.jsonc` (static assets with no Worker code) and
`site/redirect/wrangler.jsonc` (a 301 redirect Worker using `URL` and
`Response.redirect`). The flake's nixpkgs, flake-utils and quest inputs are
commit pins, so they are skipped. There is no vendored code or fork.

Check first: whether a pinned action's comment names a release tag (the m1 run
found the Nix installer pinned to an untagged `main` commit), whether a
crate turns on default features nothing uses (the m2 run dropped crossterm's
`derive-more`/`bracketed-paste`; the m3 run dropped sha2's `oid`/`alloc` and
rusqlite's `cache`/`ffi-sqlite-wasm-rs`), whether any locked crate is yanked or
has an open RustSec/OSV advisory (the m3 run found `serde_json 1.0.154` hit by
three RustSec advisories and `serde 1.0.229` / `sha2 0.11.2` yanked), and
whether transitive crates (`ctrlc`, `mio`, `rustix`, `winapi-util`, `errno`)
have moved off `windows-sys 0.61` so the Windows dev-dependency can bump to
`0.101+` without duplicating the crate.

## Role

- advice

## Required

- [m3](/quest/m3/README.md) - the audit runs once per milestone, after m3's work

## Scheduled

- 2026-12-27 - a week after the m3 run, so a fast m3 does not rerun it at once
