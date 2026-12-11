# [S] Record transcript file times at discovery so caches skip reopening transcripts

## Goal

Discovery records each transcript's modification and change times on its
`Snapshot` from the stat it already takes, and both the scan cache
(`evidence::Key::of`) and the window summary cache (`window::Store`) validate
entries from those fields instead of opening and `fstat`ing every transcript
again, cutting about 12k `open`/`fstat`/`close` calls (~0.15 CPU-s) from every
warm `sessions` and `doctor` run on the maintainer's 12k-transcript corpus,
with identical output.

## Plan

- Add the times to `model::Snapshot` (filled in `src/discovery.rs` where
  `file_key` reads the metadata), build `evidence::Stat` from the snapshot
  alone, and keep the post-read check on the reading handle
  (`Stat::of_file`), so a write between discovery and the read still changes
  the key or leaves the entry unkept.
- Show why the settled check stays sound when the stat comes from discovery
  rather than just before reading, and cover a write between discovery and
  reading in the existing cache tests.
- Measure paired warm `sessions --since` and `doctor` runs before and after
  with `quest gate`.

## Related

- Found while measuring [kixel-ai/token-max#441](https://github.com/kixel-ai/token-max/pull/441)
