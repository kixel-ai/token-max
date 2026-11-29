# [M] Fix doctor's walk after a failed write, a Vibes-tab write, and across hosts

## Goal

`doctor`'s walk says what it did and didn't do after any write, never offers
a change it just wrote, counts each change once, and names the host of every
change in a card that spans hosts.

## Plan

Decided 2026-11-29 (maintainer, /quest-run): ✅ keep (rejected: drop).

Findings from the re-review, verified on main:

- [#252](https://github.com/kixel-ai/token-max/pull/252): `walk` (`src/cli.rs`
  ~2981) returns early through `settle(...)?`. A write that fails, a file
  that changed during the confirm (`doctor::write`), a cancel while writing,
  or a failed SSH `remote.write()` therefore skips the NOT WRITTEN and STEPS
  BY HAND closing (~2991-2998). Print each host's closing before returning
  the error. List as not written only the edits known to be unapplied. Some
  outcomes are unconfirmed: a file `doctor::write` replaced before its backup
  commit failed, or an SSH write whose reply was lost. Report those as
  unknown.
- [#274](https://github.com/kixel-ai/token-max/pull/274): suppose a card is
  written from doctor's Vibes tab (`v`, check it, Enter, `y`). The same card
  is then counted and offered again when the walk asks whether to show
  `vibes`. `write_planned` records its `Origin::Vibe` in `written`, but
  `vibes::settled` neither drops those items nor applies walked afters whose
  origins were written, so an advisor card rebuilt from a written default
  stays stale. Make `settled` do both.
- [#291](https://github.com/kixel-ai/token-max/pull/291): `Pending::changes`
  (`src/doctor.rs` ~2408) counts a Codex unused-server removal and its
  `mcp_servers.X.enabled` edit as two changes, but `apply` nets them to one
  table deletion. Drop edits under a removal's path in the same file.
- [#263](https://github.com/kixel-ai/token-max/pull/263): a cross-host cache
  TTL card reads "main unset -> 1h, main 5m (default) -> 1h". The reason is
  that `Question::card` passes the host-local profile, which is empty on a
  single-profile host, to `section_value`. Tag each member with its host
  label, as `section_row` does.

Lower-confidence cases in the same code are in
[the edges quest](/quest/m2/rereview-edges.md).
