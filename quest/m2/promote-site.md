# [S] Try and promote max.kixel.me

## Goal

The maintainer has tried [max.kixel.me](https://max.kixel.me) on a desktop
and a phone and shared it where they choose to announce token-max.

## Plan

Kept 2026-11-17 (maintainer, /quest-run, at the review of
[kixel-ai/token-max#140](https://github.com/kixel-ai/token-max/pull/140)): ✅
keep this follow-up (rejected: drop it).

Decided 2026-11-22 (maintainer, /quest-run): moved from m1 so the maintainer's
promote step no longer holds back the m2 audits. ✅ move to m2 (rejected: keep
it gating m2)

The page is `site/public/index.html`; `docs/releasing.md` says how to preview
and deploy it. Its link preview is `og.png`, so a shared link shows the logo,
the headline and the run line. The redesign from
[kixel-ai/token-max#191](https://github.com/kixel-ai/token-max/pull/191), with
`og.png` retaken, was deployed on 2026-11-22 by
[kixel-ai/token-max#194](https://github.com/kixel-ai/token-max/pull/194).

Tried 2026-11-22 (maintainer, /quest-run): the page "looks nice". The
requested tweaks, including the move to max.kixel.me, landed with the
personal-site quest's PR; promote the page once max.kixel.ai redirects to it.

Decided 2026-11-24 (maintainer, /quest-run): promote only after 0.1.0. The
redirect is live, but the deployed page still demos 0.0.1's flags, and main's
page demos flags only an unreleased binary has, so the release quest deploys
the page that matches what the installers serve.

Decided 2026-11-24 (maintainer, /quest-plan): ✅ promotion also waits for
[the crabx tabs](/quest/m1/crabx.md) (rejected: promoting without them).

Decided 2026-11-29 (maintainer, /quest-plan after pre-release audit): ✅
promotion also waits for [Release 0.1.1](/quest/m1/release-0.1.1.md) (zero-network
with bundled prices and no HTTP client, `crabx`-only upgrades and SSH, and
pre-launch security hardening) so the launch page can highlight zero-network
(except `--ssh`) as a selling point (rejected: promote 0.1.0 first). The 0.1.1
deploy keeps the zero-network stub hidden in an HTML comment in
`site/public/index.html`; the maintainer writes the final copy, redeploys
`site/` with `wrangler deploy`, and verifies the live page before announcing.

## Waiting

- Maintainer (action): once 0.1.1 is released and https://max.kixel.me is deployed with the crabx tabs (opening on `node`), replace the zero-network HTML comment stub in `site/public/index.html` with your own marketing copy, redeploy `site/` (`nix shell nixpkgs#wrangler -c wrangler deploy` from `site/`), verify the live page on a desktop and a phone, and promote it; report anything to change as a new quest. Only the maintainer can judge the page and post as themselves.

## Required

- [Release 0.1.0](/quest/m1/release-0.1.md) - publishes the binary the page's demo shows and deploys the page
- [crabx tabs](/quest/m1/crabx.md) - the page's `node` and `crabx` tabs, retiring `run.sh`/`run.ps1`, and the zero-network HTML comment stub
- [Release 0.1.1](/quest/m1/release-0.1.1.md) - ships the zero-network binary, `crabx`-only flow, and security fixes before promotion
