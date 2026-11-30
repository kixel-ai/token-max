# [S] Trim redundant dependencies and low-risk dead code and duplication

## Goal

`Cargo.toml` drops redundant dependencies (`toml`, `terminal_size`) and unused
`jiff` default features, and low-risk dead code and duplication across
`tui.rs`, `doctor.rs`, `cli.rs`, and `terminal.rs` are removed with no
intended behavior change beyond fixing `tui.rs` grapheme width measurement.

## Plan

Decided 2026-11-29 (maintainer, /quest-plan after pre-release audit): ✅ land
low-risk dependency and code simplifications in `m2`, deferring major module
splits (`report.rs`, `doctor.rs`, `build.rs` wire DTO extraction) as
non-goals for now.

Implementation details:

- **Drop `toml`**: replace the 3 call sites (`src/discovery.rs:545-585`,
  `src/context.rs:37`, `src/doctor.rs:1752`) using existing `toml_edit`.
- **Drop `terminal_size`**: replace the 3 `src/cli.rs` call sites with
  `crossterm::terminal::size()`, verifying piped-stdout / TTY-stderr behavior.
- **Trim `jiff` default features**: switch `jiff` in `Cargo.toml` to
  `default-features = false` with only the needed std/tz features, dropping
  `jiff-static` (proc-macro) and `log`.
- **Review `Cargo.toml` `include` and `rust-version`**: verify whether
  `/tests` and `/test/fixtures` can stay out of the crates.io tarball (already
  smaller once `run.sh`/`run.ps1` are retired) and whether `rust-version` can
  be lowered from `1.99` to widen `cargo install` compatibility.
- **Dead code & duplication**:
  - Delete dead `DiffPreview.backups` (`src/tui.rs:130, 2190-2218`, where all
    callers pass `vec![]`).
  - Collapse `remove_json` and `remove_toml` (`src/doctor.rs:4966-5021`) into
    `apply_json` and `apply_toml`, which already handle `Op::Remove`.
  - Move ANSI measurement and wrapping helpers (`src/tui.rs:3004-3125`) into
    `src/terminal.rs`, replacing per-`char` width (`char_cells`) with
    `terminal::cells` grapheme width.
  - Deduplicate `preview_measured_events`/`preview_vibes_events`
    (`src/cli.rs:3106-3223`), the two remote host-cleanup loops
    (`src/cli.rs:3041, 3474`), and `MINOR_THRESHOLD_USD`/`ASKED_USD`.

## Required

- [Zero-network binary](/quest/m1/zero-network.md) - edits `Cargo.toml` and `src/cli.rs`
