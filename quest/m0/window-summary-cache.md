# [M] Cache per-transcript window summaries for sessions --since

## Goal

`token-max sessions --since` and `Reach::Window` / `Reach::Replay` scans reuse
cached window-independent per-transcript summaries for settled, unchanged Claude
Code and Codex transcripts instead of re-parsing every transcript on disk, while
selecting the exact same set of transcripts and producing identical session
output across moving `--since` bounds. Non-goals: caching full scan effects
under relative `--since` windows
([kixel-ai/token-max#392](https://github.com/kixel-ai/token-max/issues/392)),
using file `mtime` as a proxy for record timestamps, and storing raw transcript
text or raw identifiers on disk.

## Plan

- Replace `window::Summary { reaches: bool, joins: Vec<u64> }` in
  `src/window.rs` with a window-independent summary
  `{ max_time: Option<Millis>, untimed_matters: bool, joins: Vec<u64> }`:
  - `reaches(since)` is `untimed_matters || max_time.is_some_and(|t| t >= since)`,
    which matches the current `reaches` predicate over parsed records
    (`src/window.rs:133-143`, `255-273`), including untimed Claude records whose
    kind can price or fail (`assistant`, `api-request`, `system`) and all
    untimed Codex records.
  - Switch `window::reads()` from `foldhash::fast::RandomState` to a
    version-stable deterministic 64-bit hash (such as truncated SHA-256 using
    the existing `sha2` crate, or keying entries by `build_info::ANALYZER` plus
    the hasher version) so `joins` hashes never silently drift across dependency
    upgrades and can be combined in memory with freshly parsed transcripts on
    every run.
- Persist summaries under a versioned local cache beside the existing scan cache
  (separate from `ScanOptions.cache`, since `token-max sessions` passes
  `cache: false` at `src/cli.rs:1945` for scan effects and `window::reads()`
  runs before effect caching at `src/reader.rs:2885`). Key each cached entry by
  a digest of the transcript path (never writing raw paths or `agent-*.jsonl`
  filenames into persisted cache keys, keeping raw session IDs off disk) plus
  the same settled-file metadata `src/evidence.rs` validates (`analyzer` /
  summary format version, `harness`, `device`, `inode`, `bytes`, `modified`,
  `changed`, settled at least 2 s before scan start) so any append, truncation,
  replacement, or clock-unsettled write invalidates the entry and falls back to
  live parsing.
- Keep the transitive `joins` closure running in memory on every invocation over
  the combined cached and freshly parsed summaries. Keep the cache bounded
  (pruning stale entries by last use / entry mtime rather than storing raw
  transcript paths on disk), private (`0o700` / `0o600` on Unix), safe to
  delete, and resilient to corrupt or truncated cache files by falling back to
  parsing.
- Coordinate with [Support targeted `--session` selection](/quest/m0/sessions-targeted-selection.md),
  which also edits `src/window.rs`: matching Claude `agent-*.jsonl` fallback IDs
  when records omit `agentId` must work against cached summaries without storing
  raw filenames on disk (either by matching discovered filenames in memory or by
  storing the deterministic hash of the fallback ID in `joins`).
- Verify with synthetic tests covering moving `--since` windows (narrow and
  wide), transcript appends, truncation/replacement, unsettled files, corrupt
  cache entries, untimed priced records, and cross-cutoff parent/subagent joins
  confirming identical selected files and `sessions` output. Measure paired cold
  and warm runs on a large private read-only corpus under both normal and
  background QoS, retaining only aggregate measurements, plus `just check`.

## Closes

- [#432](https://github.com/kixel-ai/token-max/issues/432)

## Related

- [Support targeted `--session` selection in `token-max sessions`](/quest/m0/sessions-targeted-selection.md) - pairs with cached window summaries to locate target session files without a full-corpus pre-scan
