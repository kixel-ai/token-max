# [M] Support targeted --session selection in sessions

## Goal

`token-max sessions` accepts repeatable `--session <id>` flags (both locally and
over `--ssh`) that use the `joins` graph to read only the transcripts needed for
those sessions and emit only the exact requested native session/thread IDs
(omitting unmatched IDs like `--since` and `--repo`), leaving unfiltered output
unchanged. Non-goals: changing `doctor`, `vibes`, or `audit`, and treating a
join-graph hash collision as a session match.

## Plan

- Decided 2026-12-09 (maintainer, /quest-import): ✅ plan repeatable
  `--session <id>` as an `m0` quest matching exact native session IDs (using the
  `joins` graph only to select input transcripts, never as authority to emit
  other connected sessions), silently omitting unmatched IDs like `--since` and
  `--repo`, and carrying `--session` over `--ssh` `Job::Sessions` (rejected:
  dropping `--session`; rejecting `--session` with `--ssh`; erroring on missing
  IDs; closing #433).
- Add repeatable `--session <id>` parsing to `token-max sessions` in
  `src/cli.rs` (rejecting empty IDs), allow `--session` in the `--ssh-scan`
  exemption for `Options::Sessions` (`src/cli.rs:1351-1375`), and pass target
  session IDs to remote destinations as `--ssh-scan` arguments into
  `ssh::serve` (`src/cli.rs:1916`) so the remote filters transcripts before
  scanning (`src/ssh.rs:1578-1585`), while keeping `--session` in
  `Job::Sessions` for export filtering and response validation.
- For Claude Code and Codex, extend `window::reads()` (`src/window.rs`) so when
  target session IDs are given, it seeds the selection with transcripts matching
  any requested ID via either record `joins` hashes OR the exporter's
  filename-derived Claude subagent fallback (`agent-*.jsonl` when records omit
  `agentId`), then closes transitively over `joins` to pull in parent sessions,
  subagents, forks, and cross-file deduplicated requests while skipping
  full-parsing of all unrelated transcripts. When `--since` is also passed, seed
  only from `--session` matches (never taking the union with all in-window
  transcripts), close transitively over `joins`, and let `--since` filter
  selected requests/windows within that closure so `--since 30d --session <id>`
  never scans unrelated sessions from the 30-day window and still preserves
  cross-cutoff parent/child attribution. When the window summary cache from
  `/quest/m0/window-summary-cache.md` is present, seed selection reads from
  cached summaries without re-parsing unchanged history.
- Filter exported rows in `sessions::export()` (`src/sessions.rs`) by exact
  native session/thread ID (scoped to the selected `--harness` set when given),
  so a 64-bit `joins` hash collision or a connected sibling/parent session
  pulled in for deduplication/attribution is never falsely emitted. For backends
  that do not use JSONL `window::reads()` (OpenCode and Antigravity), apply
  exact session ID filtering (skipping unrelated SQLite sessions/files where
  supported) and keep `--harness` able to skip them entirely.
- Verify with synthetic tests (local and `--ssh`) covering single and multiple
  `--session` IDs, Claude subagents whose native ID comes from `agent-*.jsonl`
  with no `agentId` record field, `--session` combined with a wide `--since`
  window (confirming unrelated in-window transcripts are not full-parsed),
  parent/subagent attribution, Codex forks, distinct sessions sharing a
  directory, duplicate IDs across harnesses with and without `--harness`, a
  simulated `joins` hash collision, unmatched IDs returning an empty/omitted
  result cleanly, and identical totals vs. an unfiltered scan. Update
  `docs/reference.md` and run `just check`.

## Required

- [Apply repeatable `--harness` filtering before scanning in `token-max sessions`](/quest/m0/sessions-prescan-harness.md) - establishes the repeatable harness set and `Job::Sessions` wire update

## Closes

- [#433](https://github.com/kixel-ai/token-max/issues/433)

## Related

- [Cache per-transcript window summaries for `sessions --since`](/quest/m0/window-summary-cache.md) - removes full-corpus pre-scan cost when locating target session transcripts
