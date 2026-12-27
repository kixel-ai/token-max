# [XS] Regenerate max.kixel.me doctor transcript and og.png without OpenCode

## Goal

Regenerate `site/public/index.html`'s `<!-- doctor -->` and `<!-- results -->`
blocks and `site/public/style.css`'s run timing via `assets/demo/site.py` on
the maintainer's real hosts so the live terminal capture drops OpenCode from
`doctor`'s opening prompt (`line 158`) and removes the recorded OpenCode
findings and `opencode.jsonc` edit section (`lines 229, 250`), and retake
`site/public/og.png` to match the updated three-harness hero copy.

## Plan

Matches the pattern from [#465](https://github.com/kixel-ai/token-max/pull/465):
`assets/demo/site.py` runs `token-max doctor --defaults` against the
maintainer's real hosts over `--ssh` and writes public output into
`site/public/index.html` and `site/public/style.css`, which must be reviewed
for private repository or project names before committing.

- Build the release binary (`cargo build --release --locked`).
- Run `assets/demo/site.py` per its docstring and `docs/releasing.md` against
  the maintainer's hosts.
- Inspect `git diff site/public/` to ensure no private repository, customer, or
  project names appear and `rg -i opencode site/public/` returns no matches.
- Retake `site/public/og.png` (`1200x630`, see `docs/releasing.md`) so the link
  preview reflects the updated three-harness hero text.
- Run `just check`.

## Waiting

- Maintainer (PC): run `assets/demo/site.py` after `cargo build --release --locked` on the maintainer's host with its `--ssh` destinations (see the script's docstring) and review `site/public/index.html` for private names; then retake `site/public/og.png` as `docs/releasing.md` describes and commit `site/public/`. Check that `rg -i opencode site/public/` returns no matches.

## Required

- [Remove OpenCode from docs, demo recording, site copy and quest tracking](/quest/m4/remove-opencode/docs-and-demo.md) - OpenCode code removal and static site hero copy must both land before capturing the new transcript and `og.png`

## Role

- code
