# [XS] Remove OpenCode from AGENTS.md

## Goal

Update `AGENTS.md:3` to say `Claude Code, Codex and Antigravity` instead of
`Claude Code, Codex, OpenCode and Antigravity`, keeping repository instructions
accurate after OpenCode support is removed.

## Plan

- Edit `AGENTS.md:3` to drop `OpenCode` from the opening summary sentence.
- Kept separate from [Remove OpenCode from docs, demo recording, site copy and quest tracking](/quest/m4/remove-opencode/docs-and-demo.md)
  because changing `AGENTS.md` modifies repository instructions and requires
  maintainer confirmation (`ask_human` at merge), so the rest of the docs/demo
  cleanup can land unblocked.
- Run `just check` and verify `rg -i opencode AGENTS.md` returns no matches.

## Required

- [Remove OpenCode harness support from the CLI, library and tests](/quest/m4/remove-opencode/code.md) - `AGENTS.md` should match the codebase once OpenCode support is gone

## Role

- code
