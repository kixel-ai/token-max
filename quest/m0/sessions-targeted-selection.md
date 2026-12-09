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
  `src/cli.rs` (rejecting empty IDs) and carry it through `ScanOptions` and
  `Job::Sessions` in `src/ssh.rs`.
- For Claude Code and Codex, extend `window::reads()` (`src/window.rs`) so when
  target session IDs are given, it seeds the selection with transcripts whose
  `joins` hashes contain any requested ID (combining with `--since` if also
  passed), closes transitively over `joins` to pull in parent sessions,
  subagents, forks, and cross-file deduplicated requests, and skips full-parsing
  all unrelated transcripts. When the window summary cache from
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
  `--session` IDs, parent/subagent attribution, Codex forks, distinct sessions
  sharing a directory, duplicate IDs across harnesses with and without
  `--harness`, a simulated `joins` hash collision, unmatched IDs returning an
  empty/omitted result cleanly, and identical totals vs. an unfiltered scan.
  Update `docs/reference.md` and run `just check`.

## Required

- [Apply repeatable `--harness` filtering before scanning in `token-max sessions`](/quest/m0/sessions-prescan-harness.md) - establishes the repeatable harness set and `Job::Sessions` wire update

## Closes

- [#433](https://github.com/kixel-ai/token-max/issues/433)

## Related

- [Cache per-transcript window summaries for `sessions --since`](/quest/m0/window-summary-cache.md) - removes full-corpus pre-scan cost when locating target session transcripts
