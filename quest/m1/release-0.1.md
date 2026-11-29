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

Follow `docs/releasing.md`'s Publish section, as the switch rewrote it. The version PR,
[kixel-ai/token-max#321](https://github.com/kixel-ai/token-max/pull/321), set 0.1.0 after an end
to end `doctor` run on `nixos` and reran `assets/demo/site.py` and `walk.gif` with 0.1.0. What
remains is dispatching **Release** on `main` with version `0.1.0` (authentication `trusted`),
deploying `site/`, and the post-publication installer checks. Also:

- before the crates.io publish, the Release run uses the pipeline's consumer dry run on its own
  commit, the one the crate will name, and publishes only if every target builds. Decided
  2026-11-25 (maintainer, this quest's planning review): ✅ gate on a consumer dry run that crabx
  adds (rejected: fixing a post-publish build failure forward). The pipeline's real run after the
  publish builds the same commit, and a flaky job reruns alone;
- before the publish, deploy a site pinned to `v0.0.1`: the deployed run scripts ask the
  latest release for cargo-dist's archive names and its `/install.sh` redirects to cargo-dist's
  installers, none of which 0.1.0 has. From `site/` at 7f2a822 (the last commit before the
  switch), make `run.sh` and `run.ps1` use the tag `v0.0.1` instead of asking `/releases/latest`,
  point `_redirects` at `/releases/download/v0.0.1/`, and deploy that without committing it. Once
  the pipeline has uploaded every 0.1.0 archive, the Release run's `binaries` job marks the release
  latest, since the pipeline creates releases with `make_latest` false and 0.0.1 is latest today.
  Check that `/releases/latest` redirects to `v0.1.0`. Deploy main's `site/` only once an
  unpinned `crabx install token-max` picks 0.1.0: crabx waits a day after a release before an
  unpinned run takes it, and refuses 0.0.1, so main's `/install.sh` fails until then. Decided
  2026-11-25 (maintainer, this quest's planning review): ✅ mark it latest here (rejected:
  accepting the risk);
- right after deploying main's `site/`, open a kixel-ai/quest PR dropping "the release's
  checksums" from `SETUP.md`, since the run scripts no longer check any. Decided 2026-11-29
  (maintainer, /quest-run): ✅ a step here (rejected: a separate quest in kixel-ai/quest; drop);
- check that `gh attestation verify` on each archive names crabx's pipeline workflow as signer;
- run `npx @kixel/crabx token-max@0.1.0 --version` on x86_64 glibc Linux, on macOS and on Windows
  (CI legs are fine), and `run.sh` on Alpine, which picks the musl archive;
- run `doctor --ssh` to a host of another platform, so it downloads the new archives;
- after that deploy, check that `curl -LsSf https://max.kixel.me/install.sh | sh` installs
  crabx and token-max.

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
