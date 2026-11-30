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

Decided 2026-11-30 (maintainer, /quest-run): ✅ 0.1.1 also waits for
[#336](https://github.com/kixel-ai/token-max/pull/336) (doctor's walk fixes),
[#331](https://github.com/kixel-ai/token-max/pull/331) (version gates),
[#330](https://github.com/kixel-ai/token-max/pull/330) (Antigravity compaction) and
[#332](https://github.com/kixel-ai/token-max/pull/332) (spend-share labels), beside
[#338](https://github.com/kixel-ai/token-max/pull/338) (zero-network, merged) and
[#339](https://github.com/kixel-ai/token-max/pull/339) (security hardening) (rejected: only
#339 beyond those already queued; also [#317](https://github.com/kixel-ai/token-max/pull/317),
the repeat-run cache, which has open measurement work and ships in a later release).

Steps:

1. Once the PRs above are on `main`, refresh the bundled `models.dev` price
   snapshot and bump `Cargo.toml` and `Cargo.lock` to `0.1.1`, then run
   `cargo build --release` and re-record the page's terminal with
   `assets/demo/site.py` on `nixos` (`docs/releasing.md`'s max.kixel.me
   section), since #338 and #332 change the report it shows and the demo must
   show the 0.1.1 binary and prices. Read the result for private repository,
   customer or project names, and land it all through one reviewed squash PR.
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

## Waiting

- kixel-ai/token-max: [#336](https://github.com/kixel-ai/token-max/pull/336), [#331](https://github.com/kixel-ai/token-max/pull/331), [#330](https://github.com/kixel-ai/token-max/pull/330) and [#332](https://github.com/kixel-ai/token-max/pull/332) merge (the Plan's 2026-11-30 decision). Verify with `gh pr view <n> --repo kixel-ai/token-max --json state` for each, and delete this item once all four are `MERGED`.

## Required

- [Release 0.1.0](/quest/m1/release-0.1.md) - finishes the 0.1.0 release wait first
- [SSH via crabx](/quest/m1/ssh-crabx.md) - replaces unverified remote `curl` with `crabx` and hardens SSH
- [Security hardening](/quest/m1/security-hardening.md) - fixes query-token leak, ReDoS, untrusted reads, git fsmonitor, and secret masking
- [crabx tabs and retiring run scripts](/quest/m1/crabx.md) - updates `site/` tabs, retires `run.sh`/`run.ps1`, and adds the zero-network stub
