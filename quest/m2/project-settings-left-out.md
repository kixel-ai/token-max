# [S] Leave out a broken project settings file instead of failing the scan

## Goal

A malformed or rejected project-level settings file for Claude Code or Codex
(such as a checkout's `.claude/settings.json` left mid-merge with conflict
markers) no longer fails the scan on any host, with or without `--defaults`.
The report counts it under "Left out or assumed". `--details` names the file
and its host under "Coverage limit", as it does for OpenCode today. The scan
carries on. User-level, profile and managed settings, and the Claude Code
state file, still fail loud. Non-goal: repairing the broken file or reading
past the point where it breaks.

## Plan

Decided 2026-12-01 (maintainer, /quest-plan after `/quest-run`): ✅ plan this
in m2 after the 0.1.1 site recording failed with exit 2 on another session's
mid-merge moq checkout on `fedora` (rejected: keep failing loud). ✅ the Goal
above (rejected: skip only files with Git conflict markers; drop).

Decided 2026-12-01 (maintainer, /quest-plan): ✅ treat the broken file as the
OpenCode project exception does, scoped to that project (rejected: leave every
request under that project out of the replay, which lets one stray checkout
remove a lot of measured spend):

- Keep pricing the project's requests from what their transcripts recorded.
- Leave that project's settings-derived values and switches unresolved, and
  never count a feature as unused on that project's evidence.
- Don't copy OpenCode's profile-wide clear. When any OpenCode project is
  unresolved, `src/reader.rs` clears all of the profile's MCP servers and
  leaves every skill unresolved. Here, a checkout that is mid-merge must not
  stop `doctor` from offering switches elsewhere in the profile.

Where the change goes:

- **Error mapping:** `discovery::read_settings` doesn't know a file's scope,
  and its user, managed and state callers must keep failing. Do the mapping
  at the project call sites, which propagate the error with `?` today:
  - `src/discovery.rs`, in the Claude Code project reads (`project`,
    `legacy` and `local` in the loop over unread checkouts) and the Codex
    project config read;
  - `src/subagents.rs`, the project agent read that propagates with `?`;
  - `--defaults`' pretend path: `pretend_t3_projects_on`'s
    `project_layers(...)?` and `pretend_on`'s `settings(file, harness)?`.
    This path stops the scan even for OpenCode project files today.
- **Leave alone:** a few callers already continue past a bad file:
  `doctor::outranked` and its `outranking` callers, the Claude `.mcp.json`
  read, the Codex role file read in `src/subagents.rs`, and the Antigravity effort read. Antigravity reads
  no project settings file, so it is out of scope.
- **Report:** add a "Left out or assumed" count with the noun "unreadable
  project settings files", and push each file and its host into
  `coverage.issues` as the OpenCode exception does.

Test with synthetic transcripts in a project whose settings file holds
conflict markers. Cover:

- the scan exits 0 and prices that project's requests;
- the count appears under "Left out or assumed", and `--details` names the
  file and host under "Coverage limit";
- no feature reads as never used because of that project, and another
  project's switches are still offered;
- `--defaults` exits 0 on the same transcripts;
- a broken user-level file still exits 2.

Update the "rejected file in a project" sentence in `docs/semantics.md`.
