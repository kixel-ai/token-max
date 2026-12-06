# [S] Move report.rs's tests into their own file

## Goal

`src/report.rs` holds only its 1,686 lines of production code. Its roughly
14,300 lines of tests (69 `#[test]`s) move to a sibling file that keeps
private-item access, with no test changed.

## Plan

Follow `src/exposure/scan_tests.rs`: declare the test module from
`report.rs` and move its body unchanged, in one commit so `git log --follow`
and `git blame -C` track it. Check that the test count and names match
before and after the move.

Decided 2026-12-06 (maintainer, /quest-import):

- Move only `report.rs` ✅ (rejected: moving every inline test module). It is
  the one file where tests dominate. In the other large files, such as
  `reader.rs` (3,430 production lines against about 2,000 of tests),
  production code is most of the file.
- No file-size ratchet in `just check` ✅ (rejected: the ratchet the issue
  proposed). A line limit is an arbitrary acceptance criterion, and the code
  audit already reviews file size.

## Closes

- [#402](https://github.com/kixel-ai/token-max/issues/402)
