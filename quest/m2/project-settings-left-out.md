# [S] Leave out a broken project settings file instead of failing the scan

## Goal

A malformed or rejected project-level settings file, for any harness (such as
a checkout's `.claude/settings.json` left mid-merge with conflict markers), no
longer fails the scan on any host. The report names the file under "Left out
or assumed", and the scan carries on. User-level, profile, and managed
settings, and the Claude Code state file, still fail loud. Non-goal: repairing
the broken file or reading past the point where it breaks.

## Plan

Decided 2026-12-01 (maintainer, /quest-plan after `/quest-run`): ✅ plan this
in m2 after the 0.1.1 site recording failed with exit 2 on another session's
mid-merge moq checkout on `fedora` (rejected: keep failing loud). ✅ the Goal
above (rejected: skip only files with Git conflict markers; drop).

Decided 2026-12-01 (maintainer, /quest-plan): ✅ mirror the existing OpenCode
exception in `docs/semantics.md` (rejected: leave every request under that
project out of the replay, which lets one stray checkout remove a lot of
measured spend):

- Keep pricing the project's requests from what their transcripts recorded.
- Leave the project's settings-derived values and switches unresolved, and
  never count a feature as unused on that project's evidence.
- Name the file in the report, with its host.

Today `discovery::read_settings` returns `invalid settings file` or `cannot
read settings` for every caller. Only the OpenCode project path degrades. Find
that path, make it the shared behavior for each harness's project settings
reader (Claude Code's `settings.json` and `settings.local.json`, Codex,
Antigravity), and keep the error for the user, profile, and managed files.

Test with synthetic transcripts in a project whose settings file holds
conflict markers. Cover:

- the scan exits 0 and prices that project's requests;
- the file is named under "Left out or assumed";
- no feature reads as never used because of that project;
- a broken user-level file still exits 2.

Update the "rejected file in a project" sentence in `docs/semantics.md`.
