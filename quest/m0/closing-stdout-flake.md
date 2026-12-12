# [S] Fix the closed-stdout CLI test flake

## Goal

`closing_stdout_exits_cleanly_for_reports_and_machine_output` in `tests/cli.rs`
passes every time under the full `just check` run, with the root cause of its
intermittent failure fixed rather than the assertion loosened.

## Plan

It failed once in the full parallel suite while preparing
https://github.com/kixel-ai/token-max/pull/419 (macOS, merge of `d06f33f`
with main at `d352f3c`), which changed no Rust, and passed alone and in 15
isolated reruns. The test runs `doctor` and `sessions` with stdout a pipe whose
reader is already closed and asserts exit 0 with empty stderr. Reproduce it by
slowing the code under test (such as delaying the first stdout write) rather
than loading the host, capture which assertion fails, and fix the write path
that lets a closed pipe surface as an error or a nonzero exit.
