# [XS] Remove OpenCode from AGENTS.md

## Goal

Update `AGENTS.md:3` to say `Claude Code, Codex and Antigravity` instead of
`Claude Code, Codex, OpenCode and Antigravity`, keeping repository instructions
accurate after OpenCode support is removed.

## Plan

- Edit `AGENTS.md:3` to drop `OpenCode` from the opening summary sentence.
- Run `just check` and verify `rg -i opencode AGENTS.md` returns no matches.

## Role

- code
