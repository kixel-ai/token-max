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

The preparation (version bump, price refresh with the four retired rates the
maintainer kept in [#369](https://github.com/kixel-ai/token-max/pull/369#issuecomment-7320526515),
and the re-recorded page) landed in
[#369](https://github.com/kixel-ai/token-max/pull/369).

Steps:

1. Dispatch the **Release** workflow on `main` with `version=0.1.1` and
   `authentication=trusted` (`docs/releasing.md`), and verify all eight
   archives carry crabx attestations.
2. Immediately after publication, verify pinned `crabx token-max@0.1.1 --version`
   and an interactive `npx @kixel/crabx token-max@0.1.1 doctor` run on the
   zero-network binary. Wait 24 hours after 0.1.1's crates.io `pubtime` for
   unpinned `crabx` to select 0.1.1 (record the exact `pubtime` + 24h
   timestamp under `## Waiting` and `## Scheduled` once published).
3. Quest's `SETUP.md` no longer runs `run.sh`/`run.ps1` since
   [kixel-ai/quest#1115](https://github.com/kixel-ai/quest/pull/1115) merged on 2026-12-01, so
   the deployed stubs can't break its command. Deploy `site/` from `main` with
   `nix shell nixpkgs#wrangler -c wrangler deploy`, verify `https://max.kixel.me`
   opens on `node` with no visible placeholder copy and that `/run.sh` and
   `/run.ps1` serve the retirement stubs, and run clean-home checks for
   `npx @kixel/crabx token-max --version` (printing `0.1.1`), `install.sh`,
   `install.ps1`, `cargo binstall`, and `cargo install --locked`.
