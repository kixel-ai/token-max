# [S] Read language server plugins the way Claude Code does

## Goal

The language servers card sees a marketplace plugin as on only when Claude
Code would load it. It sees a project-scoped install as covering a session
whenever Claude Code would match it to that session's checkout.

## Plan

Decided 2026-11-29 (maintainer, /quest-run): ✅ keep (rejected: drop).

Findings from the re-review of
[#218](https://github.com/kixel-ai/token-max/pull/218), verified on main
against the Claude Code 2.1.332 binary:

- `on()` (`src/lsp.rs` ~246) treats an `enabledPlugins` version list as on.
  The binary says "Not enabled because its enabledPlugins entry is a version
  list. Only the value true turns on a marketplace plugin", so the card hides
  an enable step that the plugin needs. Match only `true`, and fix
  docs/reference.md ~2246, which says a list keeps it on.
- `item()` (~745-748) compares `project()`'s result with the raw
  `installed_for` strings. That result is the real path, with a linked
  worktree mapped to its main checkout. Claude Code matches a record by
  checkout, so an install made from a worktree, a subdirectory or a symlinked
  path reads as missing, and the card says to install it. Map each
  `installed_for` entry through `project()` before comparing, and keep the
  raw path for display.
- Lower confidence, same code: `project()` on a non-absolute cwd (a Windows
  home read under WSL) climbs to ".", so it resolves to token-max's own
  working directory. Return such a cwd unchanged, as `real()` already does.
