# [M] Audit non-idle T3 modules, refresh schema fixture, and prove schema markers

## Goal

Audit every non-idle T3 module cited by `t3::SOURCE` and `docs/t3.md` against
one chosen current `pingdotgg/t3code` revision, refresh
`test/fixtures/t3-schema.sql` from a current migrated T3 database while
preserving the `c4ce7b0` schema fixture for backward-compatibility tests
(keeping `projection_queries_follow_t3_indexes` passing on both), and
mechanically establish and document the exact SQLite schema/migration markers
and per-gap time/sequence boundaries that provably lower-bound a T3 revision
versus where in-place upgraded databases can still retain pre-upgrade events.
Keep `t3::SOURCE` pinned at `c4ce7b0` until
`/quest/m4/t3-parity-repin/idle-service-and-repin.md` finishes auditing idle
compaction and re-pins the adapter as a whole.

## Plan

Verified code paths (`main` at `f4c835a`):

- `src/t3.rs:22`: `pub const SOURCE` is pinned to
  `https://github.com/pingdotgg/t3code/tree/c4ce7b0fd74f6beb37ed6034f5c8416e5aa7e165 (2026-11-08)`.
  Do NOT change `SOURCE` or the top-level pin in `docs/t3.md:3-5` in this
  quest.
- `src/t3.rs:24-84, 247-1190`: text-generation defaults (`DEFAULT_TEXT_MODEL`,
  `TEXT_FALLBACK`), driver defaults (`DEFAULT_DISABLED_DRIVERS`), allowlisted
  env vars (`ENVIRONMENT`, `SUBAGENT_ENVIRONMENT`), managed-policy detection
  (`managed_policy_unresolved`), `launch_flags`, `agy_environment`,
  `text_generation`, `discover_with_policy` (which resolves `settings.json`
  defaults such as unset `idleCompaction` before SQLite is read,
  `docs/t3.md:58-60`), and Antigravity home/override handling
  (`antigravity_home`, `antigravity_instance`).
- `src/t3.rs:1536-1652, 1914-1945`: allowlisted SQLite queries
  (`PROVIDER_THREADS`, `OWNER_EVENT`, `PROVIDER_TURNS`, `TURN_THREADS`,
  `TURN_REF`, `THREAD_ITEM_IDS`, `ITEM_TURN`, `ITEM_THREAD`, `FIRST_ITEM`,
  `ATTEMPT`, `SELECTIONS`, `TURN`) and required-table schema check
  (`orchestration_v2_projection_metadata` at `src/t3.rs:1932`).
- `src/t3.rs:3074, 5156-5198`, `src/t3/guards.rs:1411`, and
  `test/fixtures/t3-schema.sql:1-64`: both test harnesses load
  `test/fixtures/t3-schema.sql`, and `projection_queries_follow_t3_indexes`
  enforces indexed query plans against the synthetic `c4ce7b0` column subset
  plus verbatim indexes copied from a T3 `649aa65` (migration 146) database;
  `orchestration_v2_projection_metadata` is declared at
  `test/fixtures/t3-schema.sql:16` with
  `(projection_name TEXT PRIMARY KEY, schema_version INTEGER, last_sequence INTEGER, updated_at TEXT)`.
- `src/t3/guards.rs:23-24, 235-256`: `RETAINED` (24h `RETAINED_EVENT_HISTORY`,
  a minimum retention floor with no upper bound — `Boundary.since` is `None`
  when T3 has never pruned) and `BOUNDARY` / `boundary(tx)` reading
  `event-log-pruned-through` from `orchestration_v2_projection_metadata`.
- `docs/t3.md:14-161, 247`: 14 non-idle `pingdotgg/t3code` files currently
  cited (13 at `c4ce7b0` plus `antigravityAuthSupport.ts` at `5a563f8`):
  1. `apps/server/src/config.ts` (`docs/t3.md:14`)
  2. `apps/server/src/provider/Drivers/ClaudeHome.ts` (`docs/t3.md:18`)
  3. `apps/server/src/provider/Drivers/CodexHomeLayout.ts` (`docs/t3.md:21`)
  4. `apps/server/src/provider/antigravityAuthSupport.ts` (`docs/t3.md:28`)
  5. `packages/shared/src/cliArgs.ts` (`docs/t3.md:52`)
  6. `packages/contracts/src/settings.ts` (`docs/t3.md:58, 146`)
  7. `apps/server/src/claudeModelOptions.ts` (`docs/t3.md:72`)
  8. `apps/server/src/codexModelOptions.ts` (`docs/t3.md:74`)
  9. `apps/server/src/serverSettings.ts` (`docs/t3.md:147`)
  10. `packages/contracts/src/model.ts` (`docs/t3.md:150`)
  11. `packages/shared/src/serverSettings.ts` (`docs/t3.md:152`)
  12. `apps/server/src/textGeneration/CodexTextGeneration.ts` (`docs/t3.md:159`)
  13. `apps/server/src/textGeneration/ClaudeTextGeneration.ts` (`docs/t3.md:160`)
  14. `apps/server/src/orchestration-v2/ProjectionMaintenance.ts` (`docs/t3.md:247`)

Steps:

1. **Select one target `pingdotgg/t3code` SHA and audit all 14 non-idle modules:**
   - Pick a single current `pingdotgg/t3code` `main` commit SHA and record the
     full 40-character SHA and date explicitly in `docs/t3.md` (alongside the
     updated non-idle file citations), in `test/fixtures/t3-schema.sql`'s
     header comment, and in PR `## Validation`, so
     `/quest/m4/t3-parity-repin/idle-service-and-repin.md` audits idle
     compaction against that exact target SHA (or newer).
   - Diff each of the 14 non-idle cited files between its current citation
     (`c4ce7b0` or `5a563f8`) and the target SHA, updating `src/t3.rs` and
     `docs/t3.md` for every verified behavioral change while preserving
     compatibility with `c4ce7b0` databases and settings:
     - Discovery, homes, CLI flags, env allowlist, Antigravity directories, and
       machine policy (`config.ts`, `ClaudeHome.ts`, `CodexHomeLayout.ts`,
       `antigravityAuthSupport.ts`, `cliArgs.ts`, `settings.ts`).
     - Model option compilers and `run.updated` / `modelSelection.options`
       shapes (`claudeModelOptions.ts`, `codexModelOptions.ts`, `SELECTIONS`,
       `TURN`).
     - Text-generation resolution, defaults, driver fallback order, and
       ephemeral/no-session-persistence behavior (`settings.ts`,
       `apps/server/src/serverSettings.ts`,
       `packages/shared/src/serverSettings.ts`, `model.ts`,
       `CodexTextGeneration.ts`, `ClaudeTextGeneration.ts`).
     - Event-log pruning and metadata retention (`ProjectionMaintenance.ts`,
       `RETAINED`, `BOUNDARY`).
     - V2 projection table columns, `ITEM_PREFIX` / native turn-item key
       derivation, and join queries in `src/t3.rs:1425-1652`.
   - **Rule for changed settings defaults:** Because discovery resolves
     `settings.json` before reading `statev2.sqlite`, check explicitly whether
     any omitted-key default (`DEFAULT_TEXT_MODEL`, `TEXT_FALLBACK`,
     `DEFAULT_DISABLED_DRIVERS`, or unset `idleCompaction`) changed between
     `c4ce7b0` and the target SHA:
     - If an unmeasured text-generation default changed, adopt the audited
       target revision's default and note the assumed revision in `docs/t3.md`
       and the text-generation report card.
     - If the unset `idleCompaction` default changed (which changes the current
       baseline mode every saving is measured against), do not silently assume
       the new default for an older T3: either resolve it from the state's
       proven DB schema markers during `enrich` or leave the current mode
       advisory/unresolved when the state's revision cannot be established, and
       document that behavior in `docs/t3.md`.
   - Leave `t3::SOURCE` (`src/t3.rs:22`) and the top-level adapter pin in
     `docs/t3.md:3-5` at `c4ce7b0`; re-pinning happens only after idle
     compaction is audited in
     `/quest/m4/t3-parity-repin/idle-service-and-repin.md`.
2. **Refresh `test/fixtures/t3-schema.sql` past `649aa65` and preserve a `c4ce7b0` fixture:**
   - Preserve the existing `c4ce7b0` / `649aa65` schema as a second legacy
     fixture (e.g., `test/fixtures/t3-schema-c4ce7b0.sql`) so backward
     compatibility with older T3 databases stays mechanically tested after the
     refresh.
   - Inspect upstream T3 SQLite migrations through the target SHA — including
     where T3 persists scheduled-task state (tables, columns, indexes, or
     `orchestration_events` types needed by `0923c44`, `f4b9d9a`, and `137283e`
     in `/quest/m4/t3-parity-repin/idle-service-and-repin.md`).
   - Re-copy the synthetic subset of consumed columns (including any
     scheduled-task columns/tables identified above) plus every index over
     those columns verbatim from a real migrated T3 database at the target SHA
     into `test/fixtures/t3-schema.sql` (as `test/fixtures/t3-schema.sql:1-5`
     mandates; never hand-assemble from individual `CREATE INDEX` statements
     because migrations drop and replace indexes). Stamp the header comment
     with the exact target SHA and migration number.
   - Ensure any post-`c4ce7b0` table or column stays **optional** (never added
     to the hard-required table list at `src/t3.rs:1921-1937`) so `c4ce7b0`
     databases never fail with `Unavailable::Schema`.
   - Coordinate cleanly with `/quest/m4/t3-guards-rebuild-io.md` if it has
     already modified `test/fixtures/t3-schema.sql` or `t3::guards` queries.
   - Run `projection_queries_follow_t3_indexes` (`src/t3.rs:5156-5198`) and
     query-compatibility tests against **both** `test/fixtures/t3-schema.sql`
     and the preserved `c4ce7b0` fixture, verifying zero unexpected full table
     scans and covering-index-only `THREAD_ITEM_IDS`.
3. **Prove DB schema/migration markers and in-place upgrade boundaries:**
   - Settled compatibility policy (from `#548`): gate on provable SQLite
     schema/migration markers where sound, and stay conservative
     (`DRIFTED`/unknown) wherever an in-place upgraded DB could still hold
     pre-upgrade events.
   - Audit T3's SQLite migration table/runner,
     `orchestration_v2_projection_metadata` (`projection_name`,
     `schema_version`, `last_sequence`, `updated_at`), `sqlite_master` tables,
     columns, and indexes, and event/projection timestamps between `c4ce7b0`
     and the target SHA.
   - Prove mechanically — never assume — which markers lower-bound the T3
     revision that created or migrated `statev2.sqlite`, and explicitly
     separate:
     - **Provable post-migration cases:** exact markers paired with a provable
       **per-gap** timestamp or sequence lower bound (for example, a durable
       monotonic migration timestamp/sequence if T3 records one, or
       post-change-only persisted evidence at or before the gap) that soundly
       prove an individual turn/gap was evaluated by a post-change T3 revision.
     - **In-place upgrade uncertainty (no 24h ceiling):** `RETAINED_EVENT_HISTORY`
       (~24h, `src/t3/guards.rs:23, 239-241`) is a **minimum retention floor
       with no upper bound**, and `Boundary.since` is `None` when T3 has never
       pruned. Upgrading a database in place bumps `schema_version` and adds
       tables/columns/indexes immediately while `orchestration_events` can
       still retain pre-upgrade events arbitrarily older than 24h (and
       projection rows even longer). Therefore, never infer that a gap is
       post-upgrade from elapsed wall-clock time since migration alone; always
       compare each gap's own time/sequence against a proven migration time or
       sequence, and classify every unprovable pre-upgrade or indeterminate gap
       as requiring conservative `DRIFTED`/unknown handling.
   - Record the complete proven marker matrix, scheduled-task storage location,
     and in-place upgrade boundary proof in `docs/t3.md` for
     `/quest/m4/t3-parity-repin/idle-service-and-repin.md`. Do NOT add unused
     private marker-probe helpers in `src/t3.rs` / `src/t3/guards.rs` in this
     quest (`cargo clippy --locked --all-targets -- -D warnings` rejects dead
     code in private modules); land the probe helpers in
     `/quest/m4/t3-parity-repin/idle-service-and-repin.md` alongside their
     guard callers.
4. **Verification:**
   - Add synthetic tests covering all audited non-idle deltas,
     `projection_queries_follow_t3_indexes` and query execution on both the
     refreshed `test/fixtures/t3-schema.sql` and the preserved `c4ce7b0`
     fixture, and schema/query compatibility when post-`c4ce7b0` tables are
     absent on `c4ce7b0` databases.
   - Run `just check`.

## Related

- [#548](https://github.com/kixel-ai/token-max/issues/548) - parent tracking issue (closed by `/quest/m4/t3-parity-repin/idle-service-and-repin.md`)
- [Bound t3::guards::Reader::rebuild SQLite I/O and skip dead rebuilds](/quest/m4/t3-guards-rebuild-io.md) - shares `test/fixtures/t3-schema.sql` and `t3::guards` query plans

## Role

- code
