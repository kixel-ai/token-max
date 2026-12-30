# [S] Follow archived Codex rollouts in audit slice

## Goal

Allow `token-max audit slice` (both locally and over `--ssh`) to resolve a
missing Codex `sessions/.../*.jsonl` path printed by an earlier `token-max
audit` to the unique discovered snapshot of the same basename in that Codex
profile's `archived_sessions/`, while continuing to refuse any path outside a
selected Codex `sessions` history, any `..` or symlink traversal escape, any
deleted/unmatched rollout, and any ambiguous multi-profile target. Keep
`audit`'s `Pointer` JSON schema and `audit slice`'s CLI flags and JSONL output
format unchanged.

## Plan

Extend [#540](https://github.com/kixel-ai/token-max/pull/540)'s same-home
`archived_sessions/<basename>` fallback across commands from `audit` to `audit
slice`, avoiding extra retry turns or schema churn in `Pointer`
(`src/audit.rs:78-95`).

Verified code paths:

- `src/slice.rs:103-147` (`slice::read`): when `realpath(&request.file)` returns
  `ErrorKind::NotFound`, line 120 currently runs
  `realpath(dirname(&request.file))` and only looks up `s.file == canonical` in
  `discovery.snapshots` (covering only mid-scan archival within one `Discovery`).
- `src/cli.rs:2083-2126` (`slice`) and `src/ssh.rs:1262-1293` (`serve_slice`):
  both local `audit slice` and `--ssh` destinations run a fresh
  `discover(&discovery)?` and call `crate::slice::read`, so handling the
  fallback in `slice::read` covers both paths.
- `src/discovery.rs:3109` (`CODEX_ARCHIVE = "archived_sessions"` — widen to
  `pub(crate)` so `src/slice.rs` shares the constant), `src/discovery.rs:3146`
  (`Found::archived`), `src/discovery.rs:3445` (`&["sessions", CODEX_ARCHIVE]`),
  and `src/discovery.rs:4084-4090` (walks and registers `archived_sessions` in
  `profile.histories` once present).
- `src/reader.rs:695-720` (`open_snapshot`): mid-scan move follow from
  [#540](https://github.com/kixel-ai/token-max/pull/540) remains intact and
  still validates `(device, inode)` and frozen byte length when opening the
  matched snapshot.

Changes:

1. **Missing Codex path resolution in `src/slice.rs:103-147`:**
   - Keep the existing `realpath(&request.file)` + `inside` + exact
     `s.file == canonical` lookup first (including the existing `NotFound`
     parent-`realpath` check for a mid-scan move already in
     `discovery.snapshots`).
   - When `realpath(&request.file)` returns `ErrorKind::NotFound` and no
     snapshot matches directly (including when `dirname(&request.file)` was
     removed after archiving the last rollout in a `sessions/YYYY/MM/DD` date
     directory):
     - Refuse if `request.file` contains any `Component::ParentDir` (`..`),
       ends with a path separator, or has a final component that is not a
       normal filename ending in `.jsonl`.
     - Walk up ancestor directories from `request.file` to the deepest existing
       ancestor, collecting only `Component::Normal` missing tail segments,
       canonicalize that existing ancestor with `realpath`, and rejoin the
       collected tail segments. Canonicalizing the deepest existing ancestor
       ensures any symlink inside `sessions/` pointing outside it resolves
       outside `sessions/` and is refused, while rejecting `..` prevents
       lexical traversal bypasses.
     - Find every selected Codex profile (`profile.harness == Harness::Codex`)
       whose `sessions` history strictly contains that resolved missing path
       (using component-wise `Path::starts_with`, and ensuring the resolved path
       is strictly below that `sessions` directory rather than equal to it):
       use the canonical `sessions` directory if it exists (covering symlinked
       `sessions` directories as in `src/reader/test.rs:424-450`), or lexical
       `join(&[&profile.root, "sessions"])` if `sessions/` itself was pruned.
       Never match `archived_sessions/`, non-Codex profiles, or paths directly
       under `profile.root`.
     - For each matching Codex profile, check its canonical archive directory
       (`<profile.root>/archived_sessions` registered in `profile.histories`)
       for a discovered snapshot whose canonical `s.file == join(&[&archive, basename])`
       and `Path::new(&s.file).starts_with(&archive)` (verifying `inside` and
       refusing any archive symlink that resolves outside `archived_sessions`).
     - Deduplicate candidate snapshots by canonical `s.file` and accept ONLY
       when exactly one unique snapshot matches. Refuse with
       `FailureKind::NotTranscript` when zero snapshots match or when two or
       more distinct profiles' archives match (ambiguous multi-profile target).
     - Open the resolved snapshot via `crate::reader::open_snapshot(snapshot)`
       unchanged so post-discovery swaps, truncations, or removals still fail
       with `ChangedTranscript` / `UnreadableTranscript`.
2. **Documentation:**
   - Update `docs/reference.md:1737-1748` (`### Reading a finding's lines`) to
     document that a missing Codex `sessions/.../*.jsonl` path resolves to the
     unique discovered rollout of the same filename in that profile's
     `archived_sessions/`, while continuing to refuse deleted rollouts,
     non-Codex or outside-`sessions` paths, symlink/`..` escapes, and ambiguous
     multi-profile matches.
   - Update `docs/semantics.md:43-46` (and cross-reference under
     `## Transcript audit` at `docs/semantics.md:1757` if appropriate) to note
     that cross-command `audit slice` follows the same-home
     `archived_sessions/<basename>` move without changing `Pointer` paths.
3. **Tests & verification:**
   - Add local tests (in `src/slice.rs` / `src/reader/test.rs:406-518` and
     `tests/cli.rs:3577-3740`) and an `--ssh` test (in `tests/ssh.rs:2504-2556`)
     covering:
     - Codex rollout archived after `audit` before a fresh `audit slice` (local
       and `--ssh`) returns identical redacted lines.
     - Pruned empty `sessions/YYYY/MM/DD` date subdirectory (and pruned empty
       `sessions/`) resolves cleanly.
     - Deleted rollout (absent from both `sessions/` and `archived_sessions/`)
       is refused with `FailureKind::NotTranscript`.
     - Non-Codex paths (Claude `projects/` with a fabricated
       `archived_sessions/`), paths outside `sessions/`, `..` traversal
       (`sessions/missing/../../archived_sessions/...`,
       `sessions/2026/../archived_sessions/...`), and symlink traversal
       (symlink inside `sessions/` pointing outside, or symlink inside
       `archived_sessions/` pointing outside) are all refused.
     - Ambiguous multi-profile case (two selected Codex profiles sharing a
       symlinked `sessions` directory where both contain
       `archived_sessions/<basename>`) is refused; single-profile match when
       only one profile archived it succeeds.
   - Run `just check`.

## Closes

- [#547](https://github.com/kixel-ai/token-max/issues/547) - audit slice refuses a path audit printed once Codex archives the rollout

## Role

- code
