# [S] Specific CLI arg errors, clean BrokenPipe, relative --since, sessions filters, and contributor docs

## Goal

Invalid CLI flags name what failed and hint at the right flag or subcommand,
piped output exits cleanly on `BrokenPipe`, `--since` accepts relative
durations (`24h`, `7d`, `14d`, `30d`), `token-max sessions` supports `--repo`,
`--harness`, and `--limit`, and contributor docs (`AGENTS.md`,
`docs/reference.md`, `docs/semantics.md`) are easy for agents to navigate.

## Plan

Decided 2026-11-29 (maintainer, /quest-plan after pre-release audit): ✅ full
agent ergonomics set in `m2`.

Implementation details:

- Change `cli::parse()` (`src/cli.rs:1126-1174`) from `Option<Values>` to
  `Result<Values, ScanError>` naming the offending flag or conflict and
  hinting at the right command (for example, `--json` points to `sessions` and
  `audit`), and accept `--version` consistently across every subcommand.
- Handle `io::ErrorKind::BrokenPipe` on stdout writes (`src/cli.rs:3695-3734`)
  as a clean early exit (`0`) instead of printing `analysis failed; no report
  produced` and exiting `2`.
- Support relative durations (`24h`, `7d`, `14d`, `30d`) in `--since`
  (`src/cli.rs:1177-1216`) across `doctor`, `vibes`, `sessions`, and `audit`.
- Add `--repo DIR`, `--harness <name>`, and `--limit N` filters to
  `token-max sessions` so callers don't have to stream ~12 MB unfiltered.
- Contributor ergonomics (non-code / small docs):
  - Add a brief pipeline map, the `#![warn(missing_docs)]` and
    `#[expect(..., reason = "...")]` rules, and `nix develop -c just check` to
    `AGENTS.md`, and clarify that `assets/demo/site.py` runs on the
    maintainer's real hosts while `assets/demo/walk.tape` is synthetic.
  - Add a `test *args` recipe to `justfile` and compact Tables of Contents to
    `docs/reference.md` and `docs/semantics.md`.
  - Refresh stale "Claude Code and Codex" copy in `Cargo.toml:6` and
    `docs/reference.md:1790`.

## Required

- [Zero-network binary](/quest/m1/zero-network.md) - edits `src/cli.rs` flags and docs
