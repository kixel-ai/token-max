# [S] Explain the CLI test child killed by a signal

## Goal

The macOS flake in `tests/cli.rs::arguments_follow_strict_parse_args`, where
a `token-max` child exited by a signal instead of with a code, is explained
and fixed at its root, or shown to be a host-level kill outside token-max.
From now on, any abnormal child exit in the CLI tests names its case.

## Plan

Decided 2026-12-03 (maintainer, /quest-import): ✅ `m0` on macOS, per the
guide's rule for filed flakes (rejected: `m1` diagnostics only; close as
unreproducible).

Seen once at the head of
[#379](https://github.com/kixel-ai/token-max/pull/379) (price tooling only,
so not the culprit) during `nix develop -c just check` on Darwin 25.6. It
passed alone and in a second full run.

Done in [#390](https://github.com/kixel-ai/token-max/pull/390): `run`, `tty_with`
and every other helper in `tests/cli.rs` that read `status.code()` now fail with
the arguments, the `ExitStatus` (signal name and core dump on Unix) and stderr.

Not reproduced on kixtop (Darwin 25.6, arm64) on 2026-12-03 under background
QoS (`taskpolicy -b`): 135 full `cli` runs (95 with 16 test threads) and 300
runs of the test alone. No token-max crash report or jetsam event exists near
the failure (2026-12-02 14:28 PST), which points away from a crash in the
binary; the unified log no longer reaches that time.

Remaining: on the next occurrence, read the signal the new message names,
correlate it with `~/Library/Logs/DiagnosticReports` and memory pressure, and
fix the root cause. No retries or looser assertions.

## Hosts

- macos - the only failure seen was on Darwin

## Closes

- [#382](https://github.com/kixel-ai/token-max/issues/382)
