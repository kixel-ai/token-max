# [S] Release 0.1.1 and deploy max.kixel.me

## Goal

`token-max` 0.1.1 (zero-network with bundled prices, `crabx`-only upgrades and
SSH provisioning, and pre-launch security hardening) is published on crates.io
and GitHub Releases, verified through `crabx`, and `max.kixel.me` is deployed
from `main` matching 0.1.1 so site promotion can proceed.

## Plan

Decided 2026-11-29 (maintainer, /quest-plan after pre-release audit): ✅ cut
0.1.1 in `m1` gating [site promotion](/quest/m2/promote-site.md) so the public
launch ships with the security fixes, `crabx`-only flow, and zero-network
guarantee (rejected: promote 0.1.0 first and ship hardening in `m2`).

Steps:

1. Refresh the bundled `models.dev` price snapshot and bump `Cargo.toml` and
   `Cargo.lock` to `0.1.1` through a reviewed squash PR.
2. Dispatch the **Release** workflow on `main` with `version=0.1.1` and
   `authentication=trusted` (`docs/releasing.md`), and verify all eight
   archives carry crabx attestations.
3. Immediately after publication, verify pinned `crabx token-max@0.1.1 --version`
   and an interactive `npx @kixel/crabx token-max@0.1.1 doctor` run on the
   zero-network binary. Wait 24 hours after 0.1.1's crates.io `pubtime` for
   unpinned `crabx` to select 0.1.1 (record the exact `pubtime` + 24h
   timestamp under `## Waiting` and `## Scheduled` once published).
4. Deploy `site/` from `main` with
   `nix shell nixpkgs#wrangler -c wrangler deploy`, verify `https://max.kixel.me`
   opens on `node` with no visible placeholder copy and that `/run.sh` and
   `/run.ps1` serve the retirement stubs, and run clean-home checks for
   `npx @kixel/crabx token-max --version` (printing `0.1.1`), `install.sh`,
   `install.ps1`, `cargo binstall`, and `cargo install --locked`.

## Required

- [Release 0.1.0](/quest/m1/release-0.1.md) - finishes the 0.1.0 release wait first
- [Zero-network binary](/quest/m1/zero-network.md) - bundles prices, removes `ureq` and `src/upgrade.rs`, proves zero-network in CI
- [SSH via crabx](/quest/m1/ssh-crabx.md) - replaces unverified remote `curl` with `crabx` and hardens SSH
- [Security hardening](/quest/m1/security-hardening.md) - fixes query-token leak, ReDoS, untrusted reads, git fsmonitor, and secret masking
- [crabx tabs and retiring run scripts](/quest/m1/crabx.md) - updates `site/` tabs, retires `run.sh`/`run.ps1`, and adds the zero-network stub
