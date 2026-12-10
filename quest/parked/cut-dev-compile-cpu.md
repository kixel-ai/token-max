# [M] Cut dev and test compile CPU with rust2 crates and panic=abort

## Goal

Cut dev and test compile CPU for `token-max` by adopting `kixel-ai/rust2`'s
dev-erased `HashMap`/`HashSet` crate, its zero-`syn` static `FieldDesc` JSON
codec, and aligned `panic = "abort"` dev/test builds once those crates and
toolchain support are available, without regressing release performance, panic
sanitization, or test coverage.

## Plan

Decided 2026-12-10 (maintainer, /quest-plan backlog audit): ✅ import
[kixel-ai/token-max#436](https://github.com/kixel-ai/token-max/issues/436) under
`quest/parked/` waiting on `kixel-ai/rust2` (rejected: start `panic = "abort"`
immediately in `m0` without aligned test builds; close
[kixel-ai/token-max#436](https://github.com/kixel-ai/token-max/issues/436)). Move this quest
to `quest/m0/` (development velocity priority) as soon as the upstream wait
clears.

- All three levers from
  [kixel-ai/token-max#436](https://github.com/kixel-ai/token-max/issues/436)
  (from the 2026-12-09 `rust-lite` spike, `kixel-ai/rust2#1554`) depend on
  upstream `kixel-ai/rust2` deliverables:
  1. **500 `HashMap`/`HashSet` sites**: adopt `rust2`'s dev-erased container
     crate (zero-cost `std` alias in release).
  2. **53 `serde` derives**: adopt `rust2`'s zero-`syn` static `FieldDesc`
     reflection JSON codec where compatible with `serde_json` / `postcard`
     serialization boundaries.
  3. **`panic = "abort"`**: requires aligned dev/test panic strategy
     (`vango` or stabilized `-Z panic-abort-tests`) so `cargo test` does not
     compile dependencies twice.
- **Required code prerequisite for `panic = "abort"`**: `token-max` currently
  has 11 `should_panic`/`catch_unwind` sites, 8 of which are **production**
  privacy and SSH wire-error boundaries (`src/cli.rs:2662, 2709, 2763, 4078,
  4107` and `src/ssh.rs:1216, 1537, 1735`), plus 3 unit tests
  (`src/prices.rs:2519-2520`, `src/controls.rs:2552`). Before enabling
  `panic = "abort"`, replace the production `catch_unwind` guards with a custom
  panic hook (restoring TUI state, writing the sanitized `ScanError` or SSH
  `Outcome::Error` frame, and exiting 2) and convert the 3 unit tests to
  non-panicking assertions or subprocess checks.
- Measure before and after with pinned `perf stat` user instructions and wall
  time on cold and incremental `cargo test --no-run` builds, retaining only
  aggregate build metrics, plus `just check`.

## Waiting

- kixel-ai/rust2: publish the dev-erased `HashMap`/`HashSet` crate, zero-`syn`
  `FieldDesc` JSON codec, and aligned `panic = "abort"` test runner (`vango` or
  stabilized `-Z panic-abort-tests`) from `kixel-ai/rust2#1554`; verify crate
  availability and move this quest to `quest/m0/` once ready

## Closes

- [#436](https://github.com/kixel-ai/token-max/issues/436)
