# [S] Fix the closed-stdout CLI test flake

## Goal

`closing_stdout_exits_cleanly_for_reports_and_machine_output` in `tests/cli.rs`
passes every time under the full `just check` run, with the root cause of its
intermittent failure fixed rather than the assertion loosened.

## Plan

It failed once in the full parallel suite while preparing
https://github.com/kixel-ai/token-max/pull/419 (macOS, merge of `d06f33f`
with main at `d352f3c`), which changed no Rust, and passed alone and in 15
isolated reruns. The failure's message, which prints the child's exit status,
was not kept.

https://github.com/kixel-ai/token-max/pull/478 found no fault on Linux: the
child's one stdout write gets `EPIPE`, `cli::main` maps `BrokenPipe` to the
report's exit code, and nothing reaches stderr. The test stayed green with that
write delayed 300-500 ms, in the full parallel `cli` suite and with the suite
pinned to one core, while breaking the `BrokenPipe` arm fails it every run with
exit 2 and a diagnostic. A write-path fault would fail every time, so the one
failure fits an outside kill instead: exit status `signal: 9` with empty stderr,
as [cli-test-sigkill](/quest/m0/cli-test-sigkill.md) records for other CLI tests
on the same macOS host the same day (`main` at `5a1118b`, minutes before
`d352f3c`).

Once the wait below confirms that, delete this quest as covered by the SIGKILL
fix; if the status is anything else, fix the path it names.

## Hosts

- macos

## Waiting

- Maintainer (PC): on a Mac, loop `cargo test --locked --test cli` until `closing_stdout_exits_cleanly_for_reports_and_machine_output` fails (or alongside the cli-test-sigkill investigation), and record the `status` its assertion message prints; `signal: 9 (SIGKILL)` with empty stderr confirms it is the cli-test-sigkill flake

## Related

- [cli-test-sigkill](/quest/m0/cli-test-sigkill.md) - the macOS SIGKILL of CLI test children this failure most likely is
