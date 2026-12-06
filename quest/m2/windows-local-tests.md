# [M] Pass the test suite on a local Windows host

## Goal

`quest gate cargo test` passes on a Windows host whose `target/` is an mbx
symlink, run from Git Bash, as it already does on CI's `windows-2025`. A
lost Ctrl-C fails the cancel test quickly instead of hanging for ten minutes.

## Plan

Two failures on `main` (c5689a1), both missing on CI:

- 9 tests in `tests/cli.rs` fail when `target/` is a symlink. `Workspace::new`
  canonicalizes `home` only under `#[cfg(unix)]`, so the expected paths keep
  the unresolved `target\tmp` while the CLI prints the resolved
  `D:\mbx\targets\...` path.
  [kixel-ai/token-max#380](https://github.com/kixel-ai/token-max/pull/380)
  fixed the same mismatch on macOS. Normalize the way the CLI does:
  `discovery::realpath` maps `\\?\UNC\` back to `\\` and drops `\\?\`
  otherwise. It is `pub(crate)`, so `tests/cli.rs` can't call it; mirror
  it in `tests/support`, never stripping `\\?\` alone (that would change
  a UNC path).
  Keep the exact output assertions and the scratch cleanup.
- `tests/ssh_windows.rs`'s `cancelling_stops_every_destination` hangs until
  the fake `slow` destination's `exec sleep 600` ends, then fails with
  "invalid SSH audit stream". It was seen under `quest gate` from Git Bash on
  Windows 11, and it takes most of the local suite's time (621 s against about
  25 s). Run the same compiled test directly and under `quest gate`, and
  record separately whether the helper and the child share a console, whether
  the coordinator's handler fired, and when the destination exited. Fix the
  cause, then bound the wait on the test's own process tree so a lost event
  fails within seconds. Keep the separate process group from
  [kixel-ai/token-max#181](https://github.com/kixel-ai/token-max/pull/181)
  and the existing exit, no-direct-interrupt and reap assertions.

## Hosts

- windows - both failures happen only on a local Windows host

## Closes

- [#398](https://github.com/kixel-ai/token-max/issues/398)
- [#399](https://github.com/kixel-ai/token-max/issues/399)
