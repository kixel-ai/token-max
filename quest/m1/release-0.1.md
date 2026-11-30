# [M] Release 0.1.0

## Goal

`token-max` 0.1.0 is on crates.io and is the latest GitHub Release, and an
unpinned crabx runs it. [Release 0.1.1](/quest/m1/release-0.1.1.md) deploys
max.kixel.me.

## Plan

Decided 2026-11-24 (maintainer, /quest-run): ✅ release 0.1.0 once the open
m1 feature PRs land, which they all have (rejected: 0.1.0 from main now, leaving the vibes
cards for 0.1.1; 0.0.2 from main now). The only release, 0.0.1 from
2026-11-18, predates `vibes`, the upgrade offer, the splash and the per-host
payment questions, and main's `site/public/index.html` already demos flags
only the unreleased binary has, so main's page cannot be deployed before a
release.

Decided 2026-11-25 (maintainer, /quest-plan): ✅ 0.1.0 waits for
the move to crabx's pipeline and is the first pipeline release
(rejected: 0.1.0 with cargo-dist, then the pipeline from 0.1.1). A cargo-dist 0.1.0 would sign
from a branch, which crabx refuses, and its upgrade offer would look for cargo-dist's asset names
in every later release.

Released 2026-11-29: the version PR,
[kixel-ai/token-max#321](https://github.com/kixel-ai/token-max/pull/321), and the **Release** run
[46323550192](https://github.com/kixel-ai/token-max/actions/runs/46323550192) published 0.1.0 to
crates.io at 2026-11-29T23:35:14Z (the sparse index's `pubtime`) and made the
[v0.1.0 release](https://github.com/kixel-ai/token-max/releases/tag/v0.1.0), with all eight
archives, the latest. max.kixel.me serves `site/` from 7f2a822 with `run.sh`, `run.ps1` and
`_redirects` pinned to `v0.0.1`, deployed just before the publish and never committed.

Decided 2026-11-30 (maintainer, /quest-run): ✅ deploy max.kixel.me only with 0.1.1
(rejected: deploy main's page for 0.1.0 once crabx takes it). The announcement uses
[Release 0.1.1](/quest/m1/release-0.1.1.md), whose last step deploys the page and runs the
clean-home install checks, so this quest no longer does either.

Verified 2026-11-30T23:42Z (coordinator, then agent): an unpinned crabx runs 0.1.0, which the
[crabx tabs](/quest/m1/crabx.md) needed: `d=$(mktemp -d); HOME=$d XDG_CACHE_HOME=$d/.cache
npm_config_cache=$d/.npm npx -y @kixel/crabx token-max --version` printed `0.1.0`.

What remains: [kixel-ai/quest#1115](https://github.com/kixel-ai/quest/pull/1115) replaces
`SETUP.md`'s `run.sh`/`run.ps1` lines (and their "the release's checksums" claim) with
`npx @kixel/crabx token-max doctor`, checked from a clean home first (the `## Waiting` item);
delete this quest once it merges. Decided 2026-11-29 (maintainer, /quest-run): ✅ a step here
(rejected: a separate quest in kixel-ai/quest; drop). Decided 2026-11-30 (maintainer,
/quest-run): ✅ switch to crabx (rejected: drop only the checksums phrase), since the
[crabx tabs](/quest/m1/crabx.md) retire the run scripts into stubs that exit non-zero, which
would break SETUP.md's command for every agent.

The rest passed on 2026-11-29: `gh attestation verify --signer-workflow
kixel-ai/crabx/.github/workflows/crabx.yml` on all eight archives; `npx @kixel/crabx
token-max@0.1.0 --version` on x86_64 glibc Linux (`nixos`), macOS (arm64) and Windows (x86_64
and arm64 GitHub runners); main's `run.sh` on Alpine 3.24 (the musl archive, with a synthetic
priced analysis), on macOS, and main's `run.ps1` on both Windows runners; the released macOS
binary's `doctor --defaults --ssh nixos`, which downloaded and ran
`token-max-v0.1.0-x86_64-unknown-linux-musl` there; and `cargo binstall` (the prebuilt archive)
and `cargo install --locked` from clean `CARGO_HOME`s, each with help, version and a synthetic
priced analysis.

Decided 2026-11-24 (maintainer, /quest-run): ✅ release without the language
servers card (rejected: hold 0.1.0 for it). Its PR,
[kixel-ai/token-max#218](https://github.com/kixel-ai/token-max/pull/218), still
had a malformed plugin registry aborting every command, so it ships in a later
release, where the upgrade offer reaches 0.1.0's users. It merged on
2026-11-25 after all, so 0.1.0 ships it.

Decided 2026-11-25 (maintainer, /quest-run): ✅ 0.1.0 waits for
`advisor-after-default.md`, which finished in
[#257](https://github.com/kixel-ai/token-max/pull/257) and is in git history (rejected: ship 0.1.0 without it). With the
`Main-session default` card landed, accepting it (Sonnet to Opus) and the
advisor card (`opus`) in one walk would write an Opus advisor under an Opus
main.

## Waiting

- kixel-ai/quest: [kixel-ai/quest#1115](https://github.com/kixel-ai/quest/pull/1115) switches `SETUP.md`'s token-max step from the retiring `run.sh`/`run.ps1` to `npx @kixel/crabx token-max doctor`. Check with `gh pr view 1115 -R kixel-ai/quest --json state`; once it or a replacement that drops the run scripts from Quest's `SETUP.md` is `MERGED`, delete this quest. If it closes unmerged, reopen or replace it first, since [Release 0.1.1](/quest/m1/release-0.1.1.md)'s deploy of the run-script stubs would break `SETUP.md`'s current command.
