# [XS] Pass the cli tests when the target directory is a symlink

## Goal

`nix develop -c just check` passes on macOS when `target` is a symlink into the
shared mbx build cache, with no `CARGO_TARGET_DIR` workaround.

## Plan

Kept 2026-12-01 (maintainer, /quest-run, at the end of release 0.1.1): ✅ plan
it (rejected: keep pointing `CARGO_TARGET_DIR` at the real path).

During release 0.1.1, 15 tests in `tests/cli.rs` failed when run through the
symlinked `target`, and passed when given the cache's real path. They compare a
temporary or target-relative path that token-max reports resolved against one
the test built unresolved.

Reproduce it first. Every one of those paths comes from `Workspace::new`
(`tests/cli.rs`), which joins `CARGO_TARGET_TMPDIR` without resolving it. Fix
it there: after `create_dir_all`, canonicalize `home` and build the other
paths from it, so future tests inherit the fix. Don't loosen any assertion.
