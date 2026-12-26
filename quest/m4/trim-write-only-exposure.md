# [S] Trim write-only exposure tracking and audit equivalent()

## Goal

Delete write-only exposure tracking fields in `src/exposure.rs` and
`src/model.rs` without weakening `context::hidden_use` nonuse-proof safety,
after auditing whether `ExposureView.deferred` and `ExposureView.references`
in `exposure::equivalent()` still guard any real copied-history divergence.

Boundaries:

- Do not touch `Request.{client, version}` or `Boundary.{client, version}`
  (`src/replay.rs`, `src/cache.rs`), which are actively used.
- Preserve `context::hidden_use` coverage (`src/context.rs:166`,
  `src/context.rs:174`, `src/memory.rs:341`) so deleting `ExposureView.removed`
  (or `ExposureView.deferred`) cannot turn unproven nonuse into a red `Off`
  verdict, and account explicitly for the `"Component coverage: N revisions"`
  count (`src/report.rs:2663`).
- Keep `deferred` or `references` if a concrete copied-history divergence case
  depends on it, even if only tests assert it today.

## Plan

Write-only fields to delete and retention side effects to preserve (verified
against `main`):

- `Component.first_seen` (`src/model.rs:3013`) and `ExposureView.inherited`
  (`src/model.rs:3333`), computed in `src/exposure.rs:2791-2794` and
  `src/exposure.rs:2901-2914`: never read outside tests (its only production
  read is `ExposureAccumulator::finish`'s `used` retention loop, where every
  entry is already in `components` or `candidates`).
- `ExposureView.removed` (`src/model.rs:3332`) and `ExposureReader.pending_removed`
  (`src/exposure.rs:234`): no consumer reads `ExposureView.removed` directly,
  but `finish()`'s `used` loop (`src/exposure.rs:3050-3065`) retains components
  referenced only via `v.removed` (and their `members`) in
  `ExposureScan.components`. Two production readers walk all of
  `scan.components`:
  - `context::hidden_use` (`src/context.rs:166` for synced-skill short names
    and `src/context.rs:174` for auto-memory directories, also used by
    `src/memory.rs:341`). A synced-skill listing or memory file replaced before
    the window's first request currently survives only through `v.removed`;
    dropping those names without preserving them for `hidden_use` could let
    `hidden_use` return `None` and turn `Consider` into a red `Off` (exit 1)
    verdict on unproven nonuse.
  - `src/report.rs:2663`, which prints `exposure.components.len()` in
    `"Component coverage: {} revisions; ..."`.
  Recommendation: delete `ExposureView.removed`, `pending_removed`, and
  `removed`-only `Component` retention in `ExposureScan.components`, while
  carrying the observed synced-skill short names and auto-memory directories
  needed by `hidden_use` directly on `ExposureScan` (independent of per-view
  `removed` lists) so nonuse safety is strictly preserved. Explicitly document
  and test the resulting `"Component coverage: N revisions"` count change
  (including `src/exposure.rs:4511`, which is a behavioral change to
  `scan.components.len()`, not a test-only trim).
- `ExposureView.reasons` (`src/model.rs:3343`) and the `reasons` interning
  tables/constants in `ExposureReader` / `ExposureAccumulator`
  (`src/exposure.rs:1573`, `src/exposure.rs:2141`, `src/exposure.rs:2967-2974`),
  along with `ExposureReader.{invalidated, uncertain}` (`src/exposure.rs:245`,
  `src/exposure.rs:270`, `src/exposure.rs:1567-1571`) once verified to feed
  only `reasons` (keep `invalidate()`'s state-clearing behavior that resets
  active context so `linkage`/`coverage` become `Unknown`).
- `Invocation.{sessions, client, version}` (`src/model.rs:3078-3084`) and
  `ExposureReader.{client, version}` (`src/exposure.rs:243-244`,
  `src/exposure.rs:665-672`, `src/exposure.rs:1035`, `src/exposure.rs:1546-1547`,
  `src/exposure.rs:3040-3048`), populated across transcript lines only for
  fields never read outside tests.

Audit before deleting `deferred` and `references`:

- `ExposureView.deferred` (`src/model.rs:3334`) is read in both
  `exposure::equivalent()` (`src/exposure.rs:3300`) and `finish()`'s `used`
  retention loop (`src/exposure.rs:3059`), so removing it also affects
  `scan.components` (which `context::hidden_use` and `src/report.rs:2663`
  read, and `src/exposure.rs:4511` asserts). `ExposureView.references` /
  `struct References` (`src/model.rs:3106-3111`, `src/model.rs:3337`) is read
  in `exposure::equivalent()` (`src/exposure.rs:3303`) and tests
  (`src/exposure.rs:4334-4395`).
- Explicitly check all copied/inherited-history semantics and tests to see
  whether two copies of one request can agree on `components`, `candidates`,
  `linkage`, `coverage`, `complete_characters`, and `wire_model` while
  disagreeing on `deferred` or `references` in a way that must invalidate
  equivalence, and verify whether any `deferred` component can feed
  `hidden_use` (synced skills or memory) or needs to be preserved in the same
  `hidden_use` name/directory set.
- Keep either field only if a concrete copied-history divergence case requires
  it (and document + cover that case in a test); otherwise delete it along with
  `struct References` and any now-unused `ExposureReader.{deferred, digests}`
  bookkeeping, and account for the `scan.components.len()` / revision count
  change.

Cache, wire, and test notes:

- `ExposureView`, `Component`, and `Invocation` are cached locally via
  `crate::exposure::Lookups` (`src/evidence.rs:461`) and are not part of the
  SSH `wire` protocol (`src/wire.rs`).
- `src/evidence.rs:396` keys cached entries by `build_info::ANALYZER`, which
  hashes all `src/` files plus `build.rs`, `Cargo.toml`, `Cargo.lock`, and
  `skills/token-audit/SKILL.md` (`src/fingerprint.rs`). Removing fields from
  these serialized structs invalidates prior scan caches cleanly without a
  manual version bump.
- Trim test-only assertions on deleted fields without weakening behavioral
  coverage of exposure attribution, component retention, invalidation handling,
  or copied-history equivalence.
- Verify with `just check`.

## Closes

- [#511](https://github.com/kixel-ai/token-max/issues/511) - trim write-only exposure tracking and audit equivalent() checks

## Related

- [Audit the code](/quest/recurring/audit-code.md) - m3 code audit that filed #511
