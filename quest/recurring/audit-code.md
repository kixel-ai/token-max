# [L] Audit the code

## Goal

Audit the codebase for dead code, test-only helpers, and unnecessary complexity, plan follow-up cleanups, and update the baseline for the next run.

## Plan

Decided 2026-12-20 (advisor, /quest-afk): ✅ roll over `quest/m3/audit-code.md` to `quest/recurring/audit-code.md` on a 4-week cadence with in-place rescheduling (rejected: keep at `quest/m3/audit-code.md`, create `quest/m4/audit-code.md`, or keep the 1-week milestone floor) so `m3` can complete without turning an `[L]` codebase audit into a weekly job.

Recurrence: each run updates this file in place in its own PR — the baseline below, check-first notes, kept-on-purpose list, and `Scheduled` moved 28 days on. The next run stays at this path. The recurrence ends when the maintainer drops this quest.

Baseline: the m3 run (2026-12-20) read `1328243`, about 141k lines of Rust
in `src/` and `build.rs` (149k with `tests/`), up from 121k at the m2 run
(`f882ccf`). Start from `git diff 1328243 -- src build.rs tests`, split by
area: rendering (`report.rs`, `tally.rs`, `rows.rs`, `totals.rs`), commands
and UI (`doctor.rs`, `tui.rs`, `cli.rs`, `vibes.rs`, `owner.rs`, `slice.rs`),
ingestion (`discovery.rs`, `reader.rs`, `t3.rs`, `opencode.rs`,
`antigravity.rs`, `evidence.rs`, `sqlite.rs`, `ssh.rs`, `wire.rs`,
`wire/decoded.rs`), replays (`model.rs`, `replay.rs`, `prices.rs`,
`compaction.rs`, `idle.rs`, `keepalive.rs`, `turn_end.rs`, `context.rs`,
`exposure.rs`, `sessions.rs`) and settings checks.

Check first:

- Dead code the compiler can't see. `src/lib.rs` keeps every module private
  except `cli` (which exports only `main`) and what `tests/` uses, so clippy
  reports unused functions. It can't see a `pub` field of a type `tests/`
  reaches, so search `src/model.rs` for fields written but read only in
  tests. The m3 run removed `T3State.ambiguous_requests`, `Component.owner`,
  and `Component.current`, and filed
  [#511](https://github.com/kixel-ai/token-max/issues/511) for write-only
  `ExposureView`/`Component`/`Invocation` tracking.
- Code only tests use. Build the library without tests (`cargo check --lib`)
  to find whole functions. That won't find a branch only tests reach, such
  as an `Option` parameter every production caller passes as `Some` (the m3
  run tightened `fast::with_speed` and `ReplayTtls::all`), so check every
  production call site's value.
- Helpers written again under a new name. The m3 run removed
  `discovery::opened` (duplicate of `reader::file_identity`), an inline hex
  loop in `evidence.rs` (`safe::hex`), a duplicate `undated_model` closure
  in `controls.rs`, duplicated TTL key formatting in `rows.rs`, and manual
  pluralization in `report::headline`, and filed
  [#512](https://github.com/kixel-ai/token-max/issues/512) to group rows
  directly on typed `SettingOwner`. Search for distinctive bodies such as
  `30.0 *`, `== 1 { "" }`, `:02x`, `total_cmp`, `split_last` and
  `.rev().find_map`.
- Platform-only warnings: CI runs clippy on Linux only. The Windows gate job
  and the macOS run after each merge deny warnings.

Kept on purpose:

- `repository.rs` parses Git config by hand rather than running `git`, so
  `sessions` works without Git on PATH.
- `ssh::Profiles`, `cli::Printed` and `Job::Audit`'s fields mirror their
  `wire` messages and convert in one line at the SSH boundary. Folding them
  into `wire` would change `wire::IDENTITY` and help no reader.
- `cli::JsFormatter::write_string_fragment` escapes as it streams instead of
  calling `safe::terminal_text`, so it allocates nothing.
- keepalive's `median` is an upper median, unlike idle's.
- `fast::difference` and `idle::difference` use different known-cost rules.
- `lsp::expand` returns a `String` built with `discovery::join`, and
  `t3::expand` a `PathBuf`. Merging them would change separators on Windows.
- `skills::absolute` accepts Windows paths on any host; `safe::is_absolute`
  follows the host.
- `fingerprint.rs` repeats `safe::hex` because `build.rs` includes it and a
  build script can't use crate code.
- `lsp::installs` reads `installed_plugins.json` itself so a bad file is a
  message on the card, not a failed scan.
- `window.rs` has a streaming walk and a parsed-`Value` fallback for lines
  the streaming walk rejects.
- `tests/support/mod.rs`'s `allow(dead_code, unused_imports)`: each test
  binary uses part of it.
- The justfile's `run` recipe and the flake's `packages.quest` are for
  people and quest, not the tree.
- `report.rs`'s `summary` and `card` are large, but neither holds a second
  mechanism. Split them only for a reason of their own.

## Role

- advice

## Scheduled

- 2027-01-17 - four weeks after the 2026-12-20 run
