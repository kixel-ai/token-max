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

0.1.1 is out: [#369](https://github.com/kixel-ai/token-max/pull/369) prepared it
(version bump, price refresh with the four retired rates the
[maintainer kept](https://github.com/kixel-ai/token-max/pull/369#issuecomment-7320526515),
and the re-recorded page), and the
[Release run](https://github.com/kixel-ai/token-max/actions/runs/46733139421)
published it to crates.io (`pubtime` 2026-12-01T20:07:52Z) and to the
[v0.1.1 release](https://github.com/kixel-ai/token-max/releases/tag/v0.1.1), now
latest, whose eight archives verify against crabx's signer workflow. Pinned
`npx @kixel/crabx token-max@0.1.1` passed `--version`, `--help` and an
interactive `doctor` on the synthetic demo home. `site/` was deployed from
`main` (e04d0176): the page opens on `node`, every served file matches `main`,
and `/run.sh` and `/run.ps1` serve the retirement stubs. `install.sh` (macOS),
`install.ps1` (Windows), `cargo binstall` and `cargo install --locked` each
passed version, help and a synthetic priced analysis from a clean home, the
installers with `CRABX_MINIMUM_RELEASE_AGE=0s`.

What remains: once 0.1.1 is a day old, from a clean home without
`CRABX_MINIMUM_RELEASE_AGE`, check that `npx @kixel/crabx token-max --version`
prints `0.1.1`, then delete this quest and its links.

## Scheduled

- 2026-12-02 - 0.1.1 turns one day old at 2026-12-02T20:07:52Z

## Waiting

- crabx: unpinned `crabx` skips releases younger than its default one-day minimum release age, so it selects 0.1.1 only after 2026-12-02T20:07:52Z (crates.io `pubtime` 2026-12-01T20:07:52Z + 24h); after that, from a clean home without `CRABX_MINIMUM_RELEASE_AGE`, `npx @kixel/crabx token-max --version` should print `0.1.1`
