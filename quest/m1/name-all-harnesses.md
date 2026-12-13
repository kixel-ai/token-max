# [XS] Regenerate the site's doctor transcript with all four harnesses

## Goal

`site/public/index.html`'s doctor transcript (between its `<!-- doctor -->`
markers, plus the results and run timing `assets/demo/site.py` writes) is real
output of `token-max doctor` from the maintainer's hosts, so its prompt names
Claude Code, Codex, OpenCode and Antigravity. Its prompt line was edited by
hand to match doctor's new wording; the rest of the transcript predates it.
`site/public/og.png`, the link preview, is retaken to match the page's new
hero.

## Plan

Found by review of [kixel-ai/token-max#460](https://github.com/kixel-ai/token-max/pull/460);
the prompt, crate docs, flake description, site prose and README recording
were done in [kixel-ai/token-max#465](https://github.com/kixel-ai/token-max/pull/465).
Run `assets/demo/site.py` per its docstring on the maintainer's real hosts and
read the result before committing, since it names their projects.

## Waiting

- Maintainer (PC): run `assets/demo/site.py` after `cargo build --release` on the maintainer's host with its `--ssh` destinations (the usage line in the script's docstring) and review the transcript for private names; then retake `site/public/og.png` as `docs/releasing.md` describes and commit `site/public/`. Check that `index.html`'s prompt line is the one doctor prints.
