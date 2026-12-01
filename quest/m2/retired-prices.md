# [S] Keep every price row a models.dev refresh drops

## Goal

`just prices` keeps every model row that the bundled snapshot has and the new
models.dev fetch lacks. The row keeps its last published rates, is marked
`deprecated`, and records its source date. Transcripts that use a retired
model stay priced after any refresh, not just for the four IDs 0.1.1
preserved by hand.

## Plan

Kept 2026-12-01 (maintainer, /quest-run, at the end of release 0.1.1): ✅ plan
a general retention policy for 0.1.2 (rejected: add retired IDs case by case).

[#369](https://github.com/kixel-ai/token-max/pull/369) added
`src/prices/retired.json`, which `just prices` merges in only where models.dev
omits an ID, plus a replay test that fails if a refresh drops one of those
four. That PR's review suggested the general form, keeping every row an
earlier snapshot priced, but the maintainer's decision there covered only the
four.

Generalize it. The repository keeps no raw copy of the previous fetch, and
`src/prices/models.json` already contains the merged `retired.json` rows. But
each row in `models.json` is that ID's last known rates: a fresh row if
models.dev listed it last time, otherwise the retired copy. So for each ID in
`models.json` that the new fetch lacks, carry its `models.json` row into
`retired.json`, forced to `deprecated`:

- If `retired.json` already holds identical rates, keep its stamp.
- Otherwise write the row, stamped with the previous `src/prices/fetched` date
  (rows have no date of their own).

Fresh models.dev data wins whenever an ID comes back. When an ID that has
returned is dropped again, its new carried row overwrites the stale
`retired.json` entry, so replays never price it at rates two snapshots old.

Guard against a bad fetch. Fail the refresh loudly, rather than retaining or
accepting the change, when compared with the current snapshot:

- a whole provider vanishes;
- an unusually large share of rows vanishes;
- a row's paid rate *changes to* zero, as happened to 13 Baseten models during
  0.1.1's refresh. Rows already at zero are fine: the snapshot has hundreds
  with `"input":0`.

A genuine upstream change passes through a checked-in accept list, for example
`src/prices/accepted.json` naming the provider or row and the change, so the
refresh PR's reviewer sees each acceptance in the diff. An accepted removal is
not retained, and an accepted zeroing replaces the old rate. Document the
policy and the accept list beside the price catalog in `docs/`.
