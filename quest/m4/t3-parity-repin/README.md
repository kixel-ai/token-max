# Audit T3 parity and re-pin SOURCE past c4ce7b0

## Goal

Audit every T3 module cited by `t3::SOURCE` (`src/t3.rs:22`) and `docs/t3.md`
against a current `pingdotgg/t3code` revision, reconcile `IdleCompaction.ts`,
`IdleCompactionService.ts`, and `ClaudeAdapterV2.ts` behavior under the
maintainer's schema-gated older-T3 compatibility policy (explicitly caveating
unobservable in-memory server waits), refresh `test/fixtures/t3-schema.sql`,
and re-pin `t3::SOURCE` and `docs/t3.md`.

## Plan

Settled decisions (from
[kixel-ai/token-max#548](https://github.com/kixel-ai/token-max/issues/548)):

- **Scope:** Full two-quest parity audit and re-pin — audit all non-idle cited
  T3 modules and refresh `test/fixtures/t3-schema.sql` first, then model
  observable `IdleCompaction.ts` / `IdleCompactionService.ts` /
  `ClaudeAdapterV2.ts` rules (caveating unobservable in-memory waits) and
  re-pin `t3::SOURCE` and `docs/t3.md` (rejected: narrow scope keeping drifted
  `IdleCompactionService` guards conservative; skipping for now; closing
  `#548`).
- **Older-T3 compatibility policy:** Gate guard and predicate behavior on
  provable SQLite schema/migration markers (such as
  `orchestration_v2_projection_metadata.schema_version` or new tables/columns)
  paired with provable per-gap migration/event time or sequence bounds where
  sound, and stay conservative (`DRIFTED`/unknown) wherever an in-place
  upgraded database could still hold pre-upgrade events — noting that
  `RETAINED_EVENT_HISTORY` (~24h) is a retention floor with no ceiling, so
  late-pruned or never-pruned DBs can retain pre-upgrade events arbitrarily
  older than 24h (rejected: dropping `c4ce7b0` compatibility to assume the new
  pin; keeping a blanket conservative `DRIFTED`/unknown intersection across all
  old and new pins).
- **Measurement boundary (`AGENTS.md`):** Never guess a number or infer idle
  from an absent required row. Any `IdleCompactionService.ts` in-memory wait
  that could apply to any gap with no SQLite footprint stays an explicit
  conditional assumption on a priced scenario (matching server liveness today),
  while `PeriodStatus::Unknown` (leaving a gap unpriced) is reserved for gaps
  with recorded evidence that a wait may have applied or missing/ambiguous
  persisted state.

Work splits into two sequential `[M]` quests so non-idle parity, the refreshed
and preserved legacy schema fixtures, and the proven schema-marker matrix land
before `IdleCompactionService.ts` modeling and the `t3::SOURCE` re-pin:

1. [Audit non-idle T3 modules, refresh schema fixture, and prove schema markers](/quest/m4/t3-parity-repin/audit-non-idle-and-schema.md)
2. [Audit T3 idle compaction, apply schema-gated compatibility, and re-pin SOURCE](/quest/m4/t3-parity-repin/idle-service-and-repin.md)

## Related

- [Bound t3::guards::Reader::rebuild SQLite I/O and skip dead rebuilds](/quest/m4/t3-guards-rebuild-io.md) - shares `test/fixtures/t3-schema.sql`, `projection_queries_follow_t3_indexes`, and `src/t3/guards.rs` SQLite query plans
- [#548](https://github.com/kixel-ai/token-max/issues/548) - parent tracking issue (closed by `/quest/m4/t3-parity-repin/idle-service-and-repin.md`)
