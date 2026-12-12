# [XS] Name all four harnesses in doctor's prompt and the site copy

## Goal

`token-max doctor`'s opening line (`src/doctor.rs`), the crate docs
(`src/lib.rs`), `flake.nix`'s description, and the site copy
(`site/public/index.html` meta tags, eyebrow, lede and transcript paragraph,
including its copy of doctor's prompt) name Claude Code, Codex, OpenCode and
Antigravity where they now say only Claude Code and Codex, without claiming
checks a harness lacks. A host with only OpenCode or Antigravity history no
longer reads that doctor scans just Claude Code and Codex transcripts.

## Plan

Found by review of [kixel-ai/token-max#460](https://github.com/kixel-ai/token-max/pull/460).
Doctor's prompt is a question wording change, so rerun `assets/demo/social.tape`
with the synthetic demo home and `assets/demo/site.py` per `AGENTS.md`. Leave
the audit and scan-cache sentences alone: they are Claude Code and Codex only.
