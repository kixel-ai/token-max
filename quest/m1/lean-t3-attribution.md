# [M] Make fresh T3 SQLite attribution leaner on evicted caches

## Goal

Fresh T3 attribution in `src/t3.rs` and `src/t3/guards.rs` reads far fewer
SQLite pages and finishes much sooner on a large `statev2.sqlite` (both in page
cache and after cache eviction), producing identical profile ownership, turn
joins, idle guards, and `doctor` output within one consistent read-only WAL
transaction. Non-goals: caching T3 attribution across runs (rejected
2026-12-06), `PRAGMA mmap_size` or multi-connection SQLite reads, `io_uring`,
and keepalive replay
([kixel-ai/token-max#431](https://github.com/kixel-ai/token-max/issues/431)).

## Plan

- Decided 2026-12-09 (maintainer, /quest-plan): ✅ cut cold and evicted-cache
  `doctor` disk-read wait across native transcripts and T3 SQLite without
  `io_uring` (rejected: native transcripts only; T3 SQLite only; drop).
- Decided 2026-12-09 (maintainer, /quest-plan): ✅ profile evicted-cache SQLite
  queries, streamline hot queries/access patterns, and tune `PRAGMA cache_size`
  on one read-only WAL snapshot (rejected: `PRAGMA mmap_size` and/or parallel
  read-only connections due to mmap SIGBUS/truncation and snapshot-coordination
  complexity; revisiting caching immutable T3 thread facts, honoring the
  2026-12-06 rejection because T3 writes `statev2.sqlite` on every turn).
- First profile `t3::enrich` against a checkpointed real `statev2.sqlite` (10 to
  21 GB) both warm and after evicting the OS page cache, breaking down wall
  time, query counts, `EXPLAIN QUERY PLAN`, and physical bytes read per SQL
  statement (`PROVIDER_THREADS`, `OWNER_EVENT`, `ITEM_THREAD`, `FIRST_ITEM`,
  `PROVIDER_TURNS`, `TURN_THREADS`, `THREAD_TURNS`, `TURN_REF`,
  `TURN_ITEM_ROWS`, `THREAD_ITEM_IDS`, `ATTEMPT`, `SELECTIONS`, `TURN`, and
  `guards::events_query` / `guards::projection_query`).
- Eliminate the measured random-I/O hotspots while preserving SQLite's read-only
  allowlist guarantees (`PRAGMA query_only=ON`, `PRAGMA trusted_schema=OFF`,
  `VALUE_BOUND`, never exporting raw prompt, reply, or tool text out of SQLite):
  - Deduplicate or batch `ITEM_THREAD` lookups (currently `src/t3.rs` issues one
    range query per native turn of every unmatched Claude request, including
    non-T3 native sessions), restricting any skip to provably exact primary-key
    range bounds so no existing turn item row can be dropped (never using
    `items_since` / `FIRST_ITEM`'s `updated_at` as a timestamp cutoff, since
    `updated_at` can advance after insertion and miss valid `/clear` ownership).
  - Reduce repeated `orchestration_events` scans and payload parsing across
    `SELECTIONS`, `OWNER_EVENT`, `TURN` (which currently runs four `json_each`
    subqueries per turn on `e.payload_json` after a separate `ATTEMPT` query),
    and `guards::events_query()`. Combine or batch per-thread reads where SQLite
    can walk an index once instead of chasing scattered event pages repeatedly.
  - Tune read-only `PRAGMA cache_size` (above SQLite's 2 MiB default, bounded
    against peak RSS) so B-tree interior pages stay resident across lookups
    within the transaction.
- Verify identical attribution, unresolved/ambiguous counts, idle guards, and
  `doctor` output across all synthetic `t3` tests (including `/clear` item
  ownership, pruned event boundaries, WAL snapshots, oversized payloads, and
  legacy nullable owners) and against an existing private, read-only frozen
  corpus with a checkpointed `statev2.sqlite` pinned to one core type
  (`taskset -c 0-7`, `perf stat -e cpu_core/instructions/u`, clock frozen via
  `libfaketime` with `NO_FAKE_STAT=1`) on both warm and evicted page caches,
  retaining only aggregate measurements and no transcript excerpts, plus
  `just check`.

## Waiting

- Maintainer (PC): Make the private frozen benchmark home available on the
  Intel Linux host and share its location privately. Verify it contains the
  matching native histories and a checkpointed 10–21 GB `statev2.sqlite`
  readable without a live WAL. The earlier benchmark's scratch copy could
  not be located, and the live databases change between trials.

## Related

- [Parallelize cold native transcript reading and drop finished pages on Linux](/quest/m1/parallel-transcript-reading.md) - avoids evicting `statev2.sqlite` during cold transcript scans
