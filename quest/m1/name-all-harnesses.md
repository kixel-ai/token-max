# [XS] Regenerate the site's doctor transcript with all four harnesses

## Goal

`site/public/index.html`'s doctor transcript (between its `<!-- doctor -->`
markers, plus the results and run timing `assets/demo/site.py` writes) is real
output of `token-max doctor` from the maintainer's hosts, so its opening
reads the prompt naming Claude Code, Codex, OpenCode and Antigravity and lists
each harness profile those hosts have. Its prompt line was edited by hand to
match doctor's new wording; the rest of the transcript predates it.

## Plan

Found by review of [kixel-ai/token-max#460](https://github.com/kixel-ai/token-max/pull/460);
the prompt, crate docs, flake description, site prose and README recording
were done in [kixel-ai/token-max#465](https://github.com/kixel-ai/token-max/pull/465).
Run `assets/demo/site.py` per its docstring on the maintainer's real hosts and
read the result before committing, since it names their projects.

## Waiting

- Maintainer (PC): run `assets/demo/site.py` after `cargo build --release` on the maintainer's host with its `--ssh` destinations (the usage line in the script's docstring), review the transcript for private names, and commit `site/public/` and `site/public/style.css`; check that the opening lists the OpenCode and Antigravity profiles those hosts have.
