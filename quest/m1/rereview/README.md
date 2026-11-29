# Fix what the re-review of PRs merged under quest v0.27-v0.29 found

## Goal

Every bug that the 2026-11-29 re-review of PRs merged under `quest`'s flat
review policy found and verified on `main` is fixed, with a test, or shown
not to reach users.

## Plan

[kixel-ai/token-max#318](https://github.com/kixel-ai/token-max/pull/318)
reviewed each PR again with the seats of its `quest` `v0.30.0` rung (Sol
`xhigh`, plus Opus at rung 3 and up). It then checked each high and medium
finding against `main` at 57c7af7. Each child quest lists the findings it
owns and the PR that caused each one. Line numbers there are from main at
57c7af7.

Each fixing PR lists the originating PR under `## Caused by`, found by
reviewer, since Quest's breakage tracker reads it there. Before fixing, check
`main` again, since a later PR may have rewritten the code.
