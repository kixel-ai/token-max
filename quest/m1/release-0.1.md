# [M] Release 0.1.0 and deploy max.kixel.me

## Goal

`token-max` 0.1.0 is on crates.io and is the latest GitHub Release, and
max.kixel.me serves the page from `main` whose demo matches that binary, so
the maintainer can promote the site.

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

What remains, once an unpinned crabx takes 0.1.0 (it runs only a release whose `pubtime` is at
least 24 hours old, and refuses 0.0.1, so main's `/install.sh` fails until then):

1. Deploy main's `site/` with `nix shell nixpkgs#wrangler -c wrangler deploy` from `site/`
   (`docs/releasing.md`'s max.kixel.me section), with Kixel's `cloudflare-admin-token` from
   Bitwarden Secrets Manager as `CLOUDFLARE_API_TOKEN`, which reaches the account
   `site/wrangler.jsonc` names. Check that `curl -sSf https://max.kixel.me/run.sh` no longer
   holds `tag=v0.0.1` and that `/install.sh` answers 200 with `site/public/install.sh` (the
   wrapper that runs crabx's installer for `token-max`) rather than a redirect.
2. Check that `curl -LsSf https://max.kixel.me/install.sh | sh` installs crabx and token-max from
   a clean home with no Rust tools or other `token-max` on `PATH` (a fresh container, or
   `HOME=$(mktemp -d)` with a bare `PATH`), and that the installed binary, run by its path in that
   home, prints `0.1.0` for `--version`; and `install.ps1` the same way on Windows (a temporary
   `on: push` workflow on a throwaway branch, deleted after, is fine).
3. Open a kixel-ai/quest PR dropping "the release's checksums" from `SETUP.md`, since the run
   scripts no longer check any. Decided 2026-11-29 (maintainer, /quest-run): ✅ a step here
   (rejected: a separate quest in kixel-ai/quest; drop).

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

- kixel-ai/crabx: an unpinned crabx runs 0.1.0 only from 2026-11-30T23:35:14Z (15:35 PST), 24 hours after its crates.io `pubtime`; deploy main's `site/` and run the checks above only after it. Verify with `d=$(mktemp -d); HOME=$d XDG_CACHE_HOME=$d/.cache npm_config_cache=$d/.npm npx -y @kixel/crabx token-max --version`, which must print `0.1.0` (before then it takes 0.0.1 and refuses it: `attestation from branch "refs/heads/main" is not signed by the crabx pipeline`), then delete this item.

## Scheduled

- 2026-11-30 - an unpinned crabx takes 0.1.0 from 2026-11-30T23:35:14Z
