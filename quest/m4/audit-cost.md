# [L] Audit build and CI cost

## Goal

Audit build, test, and CI cost across the repository, propose concrete reductions or file follow-up issues for regressions, and update the baseline for the next run.

## Plan

Scope: the `Check` workflow (the merge gate), the `macOS` workflow (after each
push to `main`), `Windows` (reusable `public-windows` candidate workflow),
`Release`, `Binaries` (crabx pipeline), the release archives and installers,
and the crate. The repository is public, so GitHub-hosted minutes cost no money;
what CI costs is gate latency and the org's runner concurrency, which macOS hits
first, since every kixel-ai repository shares its macOS runners.

Baseline from the m3 run (2026-12-20, main at 1328243; PR #497 splitting
`check.yml`'s platform matrix into explicit jobs landed right after at 6758f38,
and PR #510 wiring `quest-queue/main/candidate` onto `windows.yml@main` was open),
before its fixes:

- CI, from each job's own timing over all 979 Check runs from 2026-11-27 11:08
  to 2026-12-20 17:32 UTC (23.27 days, after m2's PR #284): 1,988.4 runner
  minutes (85.5/day vs m2's 397/day; `ubuntu-24.04` 1,095.6, `windows-2025`
  888.2, `macos-15` 4.6 from two pre-merge branches); 1,223.6 on pull requests
  and 764.7 in the merge queue. 529 draft runs spent 81.0 ubuntu minutes on
  `Plan` + `Check`, and 72 quest-only runs spent 36.0 minutes (`Source` p50
  21 s, p90 23 s; `Install locked Quest`, added 2026-12-19, added 10-15 s). No
  run retested a head on the same event. Successful full jobs: `Source` p50
  147.5 s (p90 191 s, Dec 6+ p50 153 s / p90 196 s), `Tests (windows-2025)` p50
  145 s (p90 168 s, down from m2's 184 s / 216 s). Gate latency from
  `run_started_at` to the last test job on full runs: p50 169 s and p90 209 s
  on pull requests (max 516 s), p50 169 s and p90 210 s in the merge queue
  (max 718 s; zero 60-minute timeouts, down from m2's p90 1,918 s and two
  timeouts).
- Runner waits on the gate: `ubuntu-24.04` p90 3 s (max 509 s, 3 waits >5 m),
  `windows-2025` p90 3 s (max 484 s, 1 wait >5 m).
- Signal: `Source` caught 8 failures (5 PR, 3 merge queue); `Tests (windows-2025)`
  caught 10 Windows-only failures where Linux passed (all 10 on PRs, 0 in the
  queue).
- `macOS` workflow on `main`: 133 runs (126 completed, 7 cancelled by
  concurrency), **0 failures** (`Report` skipped 126/126 times, no issue filed).
  Total 259.6 `macos-15` minutes (11.2/day vs m2's 104.6/day, a 9.3x drop);
  duration p50 123 s (p90 152.5 s), queue wait p50 3 s, p90 225 s, max 5,384 s
  (89.7 min, safely off the gate).
- `Binaries` workflow: 166 runs (141 push, 20 schedule, 5 dispatch), 144.4
  runner minutes total; 162 no-op runs spent 41.3 `ubuntu-24.04` minutes in
  `release / discover` (p50 15 s on push, 17 s on schedule).
- `Release` workflow: 7 dispatch runs (4 releases `v0.1.0`-`v0.2.0` plus 3 dry
  runs), 217.2 runner minutes total, all green (including 4 `validate / Tests
  (macos-15)` runs, p50 129 s, 0 failures).
- `Source` is now the gate's critical path (finished last in 196 of 338 = 58.0%
  of successful full runs; Windows last in 142 = 42.0%). In a median Dec 20
  `Source` run (149 s; 219 s on a slow p90 runner), `Install locked Quest` took
  7-12 s, `nix develop` 10-11 s, `cargo clippy --all-targets` 41 s (60 s slow),
  `cargo test` compile 54 s (81 s slow), and tests + `zero-network` 25.6 s
  (42.9 s slow).
- Windows `lib` tests regressed from 5.9 s right after m2's #284 back to
  22.3 s (Dec 20 run) because 25+ new SQLite test fixtures across `opencode`,
  `t3`, `antigravity`, `sessions`, and `cli` omitted `PRAGMA synchronous=OFF`.
  And `bundled_providers()` parsed the full 2.33 MiB `src/prices/models.json`
  at runtime on every `--prices-file` run and a second time on every bundled
  `Catalog::revision()` call (~312 ms debug, ~28.7 ms release per subprocess),
  pushing `tests/cli.rs` to 6.6-11.5 s and `tests/ssh.rs` to 13.4-21.1 s in
  `Source`. The m3 PR fixed both (`sqlite_writer` with `PRAGMA synchronous=OFF`
  and build-time `BUNDLED_PROVIDERS`).
- Build, on `azure-arm` (64-core Neoverse-V3, load 4 to 6, `~/.cargo/config.toml`
  with incremental off and `debug = false`, mbx warm on deps): `cargo test
  --no-run` 31.15 s wall (`token_max` lib test unit 30.43 s, lib 18.48 s; 114
  mbx hits in 0.7 s); incremental touch of `src/report.rs` 41.29 s (`token_max`
  lib test unit 41.06 s). Since m2 (`104ec46`), `src/` grew 21.6% (116,035 to
  141,128 lines) and `#[test]` functions grew 22.5% (855 to 1,047; 1,046 run on
  Linux).
- Tests, `cargo test --locked` at the dev profile on `azure-arm` (1,046 tests):
  before m3 fixes: lib 0.95 s (13.43 s serial; `opencode::` 2.51 s, `t3::`
  1.89 s, `sessions::` 0.75 s), `tests/cli.rs` 3.24 s, `tests/ssh.rs` 4.97 s.
  After m3 fixes (5-trial medians): lib 0.81 s (`opencode::` 0.12 s, -95%;
  `t3::` 0.90 s, -53%; `sessions::` 0.25 s, -66%), `tests/cli.rs` 1.39 s
  (-57%), `tests/ssh.rs` 4.35 s (-13%; bottlenecked by the 16 MiB wire-limit
  test at 4.16 s).
- Sizes:
  - Local `profile.release` (`lto = "thin"`), `aarch64-unknown-linux-gnu` at
    `1328243`: binary 22,984,512 bytes unstripped, 18,512,856 stripped, gzip-6
    7,373,935, `xz -9e` 4,811,004. `.text` 11.15 MB, `.rodata` 5.25 MB (of which
    raw `src/prices/models.json` is 2,326,239 bytes = 44.3%; `zstd -19` shrinks
    it 23.9x to 97,358 bytes; filed as
    [kixel-ai/token-max#513](https://github.com/kixel-ai/token-max/issues/513)),
    `.symtab`+`.strtab` 4.47 MB. Sized symbols: `token_max` 6.13 MB (3.57 MB
    direct + 2.56 MB trait/generic), `core`/`alloc` 1.48 MB, `sqlite3`/`rusqlite`
    0.79 MB, `zstd` 0.70 MB, `serde`/`serde_json` 0.57 MB.
  - Published crabx `.tgz` archives (`v0.1.0` -> `v0.1.1` -> `v0.1.2` ->
    `v0.2.0`; `v0.1.1` dropped the 1.50 MB embedded `wire::build` source text
    and added 2.16 MB `models.json`):
    - `x86_64-unknown-linux-musl`: 6,385,517 -> 5,712,415 -> 6,033,230 ->
      6,595,906 (unpacked binary 19,015,616 vs `v0.0.1`'s 15,429,536 unstripped
      and 4,567,080 `.tar.xz`).
    - `aarch64-unknown-linux-musl`: 5,953,504 -> 5,314,139 -> 5,593,232 ->
      6,107,801 (vs `v0.0.1` 4,121,880 `.tar.xz`).
    - `x86_64-apple-darwin`: 6,771,294 -> 6,052,073 -> 6,354,012 -> 6,962,775.
    - `aarch64-apple-darwin`: 6,376,151 -> 5,713,417 -> 6,000,439 -> 6,571,639.
    - `x86_64-pc-windows-msvc`: 6,671,810 -> 5,986,281 -> 6,238,518 -> 6,637,984.
    - `aarch64-pc-windows-msvc`: 6,213,525 -> 5,579,527 -> 5,834,870 -> 6,427,249.
  - Crate (`token-max-0.2.0.crate`): 1,700,554 bytes (up from 1,228,231 at
    `104ec46` and 842,687 at `v0.0.1`).
  - Git source archive (`tar.gz`): 2,426,856 bytes (down from 2,616,681 at
    `104ec46`; `social.gif` is 251 KB vs retired `walk.gif`'s 986 KB).

Check first:

- Gate latency, `Source`, and Windows job times after the Kixel Quest candidate
  queue cutover ([kixel-ai/token-max#445](https://github.com/kixel-ai/token-max/issues/445),
  self-hosted `public-windows` and Linux candidate runners) and after m3's
  `PRAGMA synchronous=OFF` + build-time `BUNDLED_PROVIDERS` fixes.
- Whether `macOS` failed on `main` and filed its issue (0 failures across 130
  `main` + release runs in m3).
- Binary size, `.rodata`, and `sessions` startup latency if
  [kixel-ai/token-max#513](https://github.com/kixel-ai/token-max/issues/513)
  (compress/pre-encode `src/prices/models.json`) has landed, plus any release
  assets newer than `v0.2.0`.

Tried and rejected in m1: stripping symbols from release binaries (saves 2.6 MB
unpacked but only 330 KB of the 4.57 MB archive, and loses symbolized panic
backtraces); a Cargo cache for Check (Check never runs on main, so no run saves
a cache pull requests could read; the macOS run on main could save one, but it
is off the gate, so its build time costs no latency); a per-test time limit in
the gate (it would depend on runner wall-clock time).

Tried and rejected in m2: `debug = "line-tables-only"` locally (cold build
30.9 s against 27.0 s with no debug info, so CI drops debug info entirely);
moving `quest check` into the Plan job so a dangling link skips the platform
jobs (it would add about 20 s of Nix install to every run to save about 5 runner
minutes a week); `gifsicle -O3` on `walk.gif` (saves 11%, 106 KB, but adds a
step to every rerun of the recording); making the platform jobs wait for Source
so one compile error fails one job (adds Source's 146 s to the gate).

Tried and rejected in m3: dropping `push: branches: ['main']` from
`binaries.yml` (141 no-op `discover` runs cost only 35.9 free off-gate
`ubuntu-24.04` minutes over 23.3 days = 1.5 min/day, not worth diverging from
`crabx init`'s template); setting `[profile.dev.package.serde_json] opt-level = 3`
(adds cold compile time on every fresh CI runner when eliminating runtime
`bundled_providers()` JSON parsing already removes the `sessions` test hotspot).

## Role

- advice

## Related

- [m3](/quest/m3/README.md) - runs once per milestone

## Scheduled

- 2026-12-27 - a week after the m3 run, so a fast m3 does not rerun it at once
