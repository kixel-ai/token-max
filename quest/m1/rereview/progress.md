# [S] Keep doctor's reading figures and billing savings on the progress bar

## Goal

While doctor reads, the one-line progress bar shows this host's reading
figures before other hosts' savings. The loading panel shows the "found
... by billing" savings at 80 columns, with its margin.

## Plan

Decided 2026-11-29 (maintainer, /quest-run): ✅ keep (rejected: drop).

Findings from the re-review, verified on main:

- [#256](https://github.com/kixel-ai/token-max/pull/256): `Shown::tally`
  (`src/cli.rs` ~466) returns remote hosts' totals once any host settles,
  while this host is still reading. `tallies` ranks those above spend,
  requests and "left to read", which goes against docs/reference.md
  ~1151-1153. This happens on the one-line bar only: `--plain`, no UTF-8, or
  a terminal under 65 columns or 14 rows. Leave tally pieces out, or demote
  them, while `reading()` holds the line.
- [#303](https://github.com/kixel-ai/token-max/pull/303): at 80 columns,
  `piggy_progress` fits each row to 44 cells. `"found up to ~$200/mo ± $7.52
  more by billing"` is 44 cells, plus 2 for the separator, so `fit` drops it
  even when it is shown alone. An extrapolated figure keeps its margin, and
  dropping " more" alone doesn't fit `~$10,000/mo ± $12,000`. Shorten the
  label instead, or give the figure a spare panel row, and test the widest
  figures at room 80.
