# [S] Follow Codex rollouts archived during a scan

## Goal

Follow a Codex rollout moved from `sessions/` to `archived_sessions/` in the same Codex home during discovery (matching the same rollout basename in that home's archive, deduplicated by `FileKey`) or between discovery and reading (accepting the archived file only when its real `(device, inode)` matches the snapshot and its byte length did not shrink), keeping fail-loud errors for any other disappearance, replacement, or truncation.

## Plan

- **Caused by:** Existing behavior from initial Codex snapshot discovery and reading (`src/discovery.rs`, `src/reader.rs`); no single PR caused this.
- **Handle both rename races:**
  - **Discovery race (`src/discovery.rs`, `Walk::history` at lines 3112-3184):** Codex walks `&["sessions", "archived_sessions"]` (`src/discovery.rs:3357-3360`). When `fs::metadata` or `realpath` on a `.jsonl` entry under `sessions/` fails with `ErrorKind::NotFound`, check `<codex_home>/archived_sessions/<file_name>` in the same Codex home (since the failing stat/realpath had not yet supplied a device/inode, discovery accepts the same rollout basename in that home's archive, or matches directory-entry inode where available). Existing `FileKey` deduplication in `self.files` (`src/discovery.rs:3073-3101`, `:3155-3180`) ensures a rollout seen at both paths during a walk counts once.
  - **Archive directory created mid-scan (`src/discovery.rs:3361-3368`):** Because `profile()` adds `archived_sessions` to `histories` only if it already exists, re-check `<codex_home>/archived_sessions` after walking `sessions/` when it was absent initially so a first-ever archive created mid-scan is not silently dropped.
  - **Read race (`src/reader.rs`, `read_lines` at lines 716-745, and `src/slice.rs:131`):** Carry the Codex home's resolved archive directory from discovery to the reader (instead of deriving it by walking up from `snapshot.file`, which breaks when `sessions/` is a symlink to another directory). Extract a shared open helper used by both `read_lines` and `audit slice` (`src/slice.rs:131`): when opening `snapshot.file` fails with `ErrorKind::NotFound` for a Codex snapshot under `sessions/`, open `<archive_dir>/<file_name>` with `open_regular` and accept it only when `file_identity(&handle)` matches `(snapshot.device, snapshot.inode)` and `info.len() >= snapshot.bytes`; otherwise keep failing loud.
- **Identity guard and path determinism:**
  - Guard against fallback identity `(0, 0)` (such as Windows `file_key` fallback `(0, 0, canonical)` at `src/discovery.rs:3093` or platforms without device/inode): never accept an `archived_sessions/` fallback during reading when `(snapshot.device, snapshot.inode) == (0, 0)`.
  - Keep `snapshot.file` deterministic for cache keys and `Location.file`: define and preserve a single canonical path choice (without introducing duplicate or nondeterministic cache keys when a rollout is archived mid-scan).
- **Tests:**
  - Add synthetic Codex home tests with a test hook that renames a rollout from `sessions/YYYY/MM/DD/rollout-*.jsonl` to `archived_sessions/rollout-*.jsonl` during `Walk::history` discovery (including when `archived_sessions/` did not exist before the walk), between discovery and `read_lines` (including symlinked `sessions/`), and for `audit slice`, verifying identical parsed output and no double counting.
  - Add negative tests confirming fail-loud errors when the file is deleted with no archived copy, replaced by a different inode with the same basename, shrunk below `snapshot.bytes`, or has fallback identity `(0, 0)`.

## Role

- code

## Closes

- [#502](https://github.com/kixel-ai/token-max/issues/502) - Follow Codex transcripts archived to archived_sessions/ during a scan
