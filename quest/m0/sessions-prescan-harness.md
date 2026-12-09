# [S] Apply repeatable --harness filtering before scanning in sessions

## Goal

`token-max sessions` accepts repeatable `--harness <name>` flags and skips
discovering and reading unselected harnesses (including OpenCode's SQLite
database and Antigravity transcripts) before scanning, both locally and over
`--ssh`, while leaving unfiltered output and selected-harness identities and
totals unchanged. Non-goals: targeted `--session <id>` selection (owned by the
follow-up quest) and changing `doctor`, `vibes`, or `audit` discovery.

## Plan

- Decided 2026-12-09 (maintainer, /quest-import): ✅ split
  [kixel-ai/token-max#433](https://github.com/kixel-ai/token-max/issues/433)
  into two `m0` quests, shipping repeatable pre-scan `--harness` first and
  repeatable `--session <id>` second, carrying both over `--ssh`
  `Job::Sessions` (rejected: `--harness` only; local-only without `--ssh`;
  closing #433).
- Update `src/cli.rs` so `token-max sessions` allows repeating `--harness`
  (preserving validation that each value is `claude`, `codex`, `opencode`, or
  `antigravity`), thread the selected harness set into `DiscoveryOptions` and
  `ScanOptions` / `reader::scan` (`src/discovery.rs`, `src/reader.rs`), and skip
  root discovery, transcript snapshotting, `reader.opencode()`, and
  `reader.antigravity()` for unselected harnesses rather than filtering only in
  `sessions::export()` (`src/sessions.rs:477`).
- Pass the repeatable `--harness` set to remote destinations as `--ssh-scan`
  command-line arguments (allowing `--harness` in the `ssh_conflict` exemption
  for `Options::Sessions` at `src/cli.rs:1351-1375` and passing it into
  `ssh::serve` at `src/cli.rs:1916`), because `ssh::serve` runs `scan()`
  (`src/ssh.rs:1578-1585`) before reading `Incoming::Request`
  (`src/ssh.rs:1586-1589`). Keep the harness set in `Job::Sessions` for export
  filtering and response validation (`src/ssh.rs:1096-1100`, `1605-1618`).
- Verify with synthetic CLI and SSH tests confirming that selecting one or
  multiple harnesses skips reading unselected backends (for example, an
  unreadable or corrupt `opencode.db` or Antigravity directory does not run or
  fail a `--harness claude --harness codex` scan), rejects invalid harness
  names, and produces byte-identical rows and totals for the selected harnesses
  compared to filtering after scanning. Update `docs/reference.md` and `just
  check`.

## Related

- [Support targeted `--session` selection in `token-max sessions`](/quest/m0/sessions-targeted-selection.md) - builds on repeatable pre-scan `--harness` filtering and closes [#433](https://github.com/kixel-ai/token-max/issues/433)
