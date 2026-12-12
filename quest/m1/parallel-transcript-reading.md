# [L] Parallelize cold native transcript reading and drop finished pages on Linux

## Goal

Cold and cache-miss native transcript scans in `token-max doctor` read, parse,
and normalize Claude Code and Codex transcripts across worker threads in bounded
memory, and drop finished transcript pages on Linux when cache-backed, while
producing byte-identical recommendations, evidence, cache entries, and exit
status. Non-goals: `io_uring`, replacing `serde_json::Value` with a streaming
parser, keepalive replay
([kixel-ai/token-max#431](https://github.com/kixel-ai/token-max/issues/431)),
`sessions --since` window summary caching
([kixel-ai/token-max#432](https://github.com/kixel-ai/token-max/issues/432)),
and caching whole reports.

## Plan

- Decided 2026-12-09 (maintainer, /quest-plan): ✅ cut cold and evicted-cache
  `doctor` disk-read wait across native transcripts and T3 SQLite without
  `io_uring` (rejected: native transcripts only; T3 SQLite only; drop;
  `io_uring`, which is Linux-only, seccomp-sensitive, and does not parallelize
  CPU-bound JSON parsing).
- Decided 2026-12-09 (maintainer, /quest-plan): ✅ speculative parallel
  `Normalizer` workers reusing `Effect` and `exposure::Lookups` (rejected: raw
  byte prefetch only, which leaves JSON parsing serial; parallel workers plus
  replacing `serde_json::Value` with a streaming typed parser, which rewrites
  `Normalizer` with higher edge-case risk).
- Decided 2026-12-09 (maintainer, /quest-plan): ✅ drop finished transcript
  pages on Linux via `posix_fadvise(POSIX_FADV_DONTNEED)` when reading
  transcripts during cached scans, verified by measurement (rejected: skip
  `posix_fadvise`).
- Extend the read-ahead pipeline in `src/reader.rs` and `src/evidence.rs` (or
  add a bounded worker pool for cache misses) so worker threads read, parse, and
  normalize cold or missed transcripts speculatively into `(Counts, Lookups,
  Vec<Effect>)` without sharing mutable `Reader` state or handing owned
  `serde_json::Value` trees across threads (earlier profiling in
  [kixel-ai/token-max#313](https://github.com/kixel-ai/token-max/pull/313) showed
  cross-thread `Value` frees regressed `mi_free` overhead).
- Deliver worker outputs to the main thread in deterministic discovery order.
  Speculative workers must always record cross-transcript lookups
  (`exposure.lookups.replies` in `Normalizer::reply`, removing the `self.keep`
  gate at `src/reader.rs:1766`, alongside `exposure` lookups) so `--no-cache`
  and unsettled transcripts are checked the same way as cached ones. Validate
  each speculative result with `reader.holds(&lookups)` before applying its
  effects; whenever cross-transcript lookups disagree with state built by
  earlier transcripts, discard the speculative result and re-normalize that
  transcript once on the main thread against live `Reader` state, preserving
  exact sequential semantics and error locations.
- Keep the existing scan-cache file format unchanged and preserve `Cache::store`
  validation (checking `Key::of` before and after reading so a transcript
  changed mid-scan is never cached). Bound worker concurrency and channel depth
  (similar to `window::THREADS` and `evidence::AHEAD`) to control peak RSS, and
  keep live `Reading` progress updates working smoothly.
- On Linux (`#[cfg(target_os = "linux")]`), call
  `libc::posix_fadvise(fd, 0, 0, libc::POSIX_FADV_DONTNEED)` after finishing a
  transcript read only for settled transcripts that the scan stores in the scan
  cache (skipping `--no-cache` runs and unsettled active transcripts so repeat
  runs keep their pages warm). Measure cold scan wall time, evicted-cache T3
  attribution latency, and repeat runs (unchanged history and a small update to
  an active session), and keep the hint only if the measurements justify it.
- Verify with synthetic tests covering cross-transcript lookup invalidation
  (including a non-kept `--no-cache` or unsettled transcript whose reply id was
  already applied by an earlier transcript, exercising the main-thread
  re-normalization fallback), deterministic error reporting on malformed or
  shrinking transcripts, byte-identical reports and cache entries against
  sequential scanning, and clean worker shutdown on early errors. Measure before
  and after on an existing private, read-only frozen corpus pinned to one core
  type (`taskset -c 0-7`, `perf stat -e cpu_core/instructions/u`, clock frozen
  via `libfaketime` with `NO_FAKE_STAT=1`), reporting only aggregate wall time,
  user/system CPU, pinned instructions, peak RSS, and repeat/evicted-cache T3
  impact without retaining transcript excerpts, plus `just check`.

## Related

- [Make fresh T3 SQLite attribution leaner on evicted caches](/quest/m1/lean-t3-attribution.md) - pairs with `POSIX_FADV_DONTNEED` to cut evicted-cache `doctor` disk wait
