# [S] Follow Codex transcripts archived during a scan

## Goal

A Codex session archived while `sessions`, `doctor` or `audit` is scanning no
longer fails the run. Codex moves an ended session's
`sessions/YYYY/MM/DD/rollout-*.jsonl` to `archived_sessions/` under the same
name, and the scan reads it there.

## Plan

Found preparing the 0.2.0 release
([token-max#486](https://github.com/kixel-ai/token-max/pull/486)):
`token-max sessions --since 1d` on a real host exited 2 with
`cannot open snapshotted transcript` for a rollout Codex had moved to
`archived_sessions/` after discovery, and passed when rerun.
`reader::read_lines` (`src/reader.rs`) opens the snapshot's recorded path and
fails when it is gone. Discovery only ever sees one of the two paths, so
reading the moved file counts it once.

When opening a Codex snapshot under `sessions/` fails with `NotFound`, open
`archived_sessions/<file name>` in the same Codex home and accept it only if
its device and inode match the snapshot (a rename keeps them) and it is at
least the snapshot's length; otherwise keep failing loud. Cover it with a
synthetic Codex home whose rollout a test hook renames between discovery and
reading, and see the test fail without the fallback.
