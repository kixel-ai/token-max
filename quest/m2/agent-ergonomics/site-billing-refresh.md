# [XS] Regenerate max.kixel.me's terminal with --billing

## Goal

The site's recorded `doctor --defaults` run and its results come from the
`--billing` flow that `assets/demo/site.py` now uses. The page's first step is
the opening that lists what doctor read, the typed command shows the
`--billing` answers, and no billing question appears.

## Plan

Decided 2026-12-01 (maintainer, /quest-run, at the pick of
[kixel-ai/token-max#356](https://github.com/kixel-ai/token-max/pull/356)): ✅
keep this follow-up (rejected: drop it).

Run after the non-interactive doctor controls land on `main`, because site.py
needs the new `--billing` flag in the release build. The command, with
`PROFILE=plan|api` answers, is in `docs/releasing.md`.

## Waiting

- Maintainer (PC): on `nixos`, from an up-to-date `main` checkout after `cargo build --release`, run the site refresh command in `docs/releasing.md` (`python3 assets/demo/site.py site/public ~/.claude=plan ... --since "$(date -u -d '29 days ago' +%F)" --ssh desktop --ssh fedora`). Read the diff of `site/public/index.html` and `site/public/style.css` for private names before committing it. Then open the page and check that the opening shows first, then the report, and that the typed command fits the run box. This needs the maintainer's real transcripts on their hosts, which an agent cannot reach.
