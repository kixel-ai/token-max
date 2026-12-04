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

1. Make `run` and `tty_with` in `tests/cli.rs` (every helper that unwraps
   `status.code()`) fail with the arguments, the full
   `ExitStatus` (`ExitStatusExt::signal()` and core dump on Unix) and the
   captured stderr instead of unwrapping `code()`, keeping Windows working.
2. Try to reproduce on a Mac by slowing only the code under test (one core,
   injected delays), never by loading the host. Correlate any recurrence with
   macOS crash reports (`~/Library/Logs/DiagnosticReports`) and memory
   pressure.
3. Fix the root cause. If it can't be reproduced, land step 1, then ask the
   maintainer whether to delete this quest (accepting the risk) or keep it
   waiting on the next occurrence. No retries or looser assertions.

## Hosts

- macos - the only failure seen was on Darwin

## Closes

- [#382](https://github.com/kixel-ai/token-max/issues/382)
