# [M] Compress or pre-encode bundled prices

## Goal

Shrink the bundled price catalog's `.rodata` footprint and cut bundled startup and catalog-revision overhead while keeping `src/prices/models.json` in git as the sole human-diffable source of truth, grounded in before/after benchmarks of binary and archive size, end-to-end startup latency, and build/packaging cost.

## Plan

Current baseline (verified on `main` after PR #519):

- `src/prices/models.json` is 2,533,650 bytes (2.42 MiB; 330 providers, 11,277 models, up from 2,326,239 bytes / 10,349 models when #513 was filed) and is embedded verbatim via `include_str!("prices/models.json")` (`src/prices.rs:713`).
- `load_prices(None)` (`src/prices.rs:741-752`) parses all 2.42 MiB of JSON on a background thread beside the scan (`src/cli.rs:2730-2741`), and `Catalog::revision_under` (`src/prices.rs:367-394`, called in `src/sessions.rs:660`) rebuilds a `BTreeMap` and re-serializes all 11k+ models through `serde_json::to_vec` just to SHA-256 hash them into 16 hex digits.
- `build.rs:25,30-45` already reads `src/prices/models.json` in `write_bundled_providers` (from PR #507) to emit `OUT_DIR/bundled_providers.rs`.
- `Cargo.toml:31-32` already has `postcard` and `zstd` in `[dependencies]`, while `[build-dependencies]` (`Cargo.toml:34-35`) currently holds only `sha2`. `flake.nix:48-49` passes `pkgs.pkg-config` in `nativeBuildInputs` and `pkgs.sqlite` + `pkgs.zstd` in `buildInputs`.

Settled constraints:

- Keep `src/prices/models.json` in git as the sole human-diffable source of truth refreshed by `just prices` and `src/prices/refresh.jq`; never commit a generated binary blob that can drift or add diff noise.
- Keep embedded bytes deterministic across builds of the same commit: if `build.rs` pre-encodes parsed maps (such as `postcard`), serialize providers and models in sorted order (`BTreeMap`, matching `revision_under`) rather than foldhash `HashMap` iteration order (`src/collections.rs:4-7`), preserving reproducible builds and stable `--ssh` binary SHA-256 caches (`src/ssh.rs:247-259`).
- Fail loud on corrupt or undecodable embedded bytes; never silently fall back to raw JSON or a partial catalog.
- If `build.rs` adds `serde_json` to `[build-dependencies]`, match `[dependencies]`'s `float_roundtrip` feature (`Cargo.toml:25`), since Cargo's Edition 2024 resolver does not unify build and runtime features.
- If catalog parsing or data types move out of `src/prices.rs` into a shared module under `src/prices/` for `build.rs`, keep pricing-rule logic covered by `fingerprint::pricing_rules` (`src/fingerprint.rs:69-72`) and `build.rs`'s `cargo:rerun-if-changed` tracking.
- If the chosen encoding pre-computes a build-time bundled catalog revision constant (matching `Catalog::revision_under`'s exact hash semantics so exported `catalogRevision` values in `src/sessions.rs:660` and `docs/reference.md:1597-1605` stay consistent across builds and `--ssh` runs), only short-circuit `Catalog::revision()` for the unmodified bundled snapshot under `crate::build_info::PRICING_RULES`: synthetic or modified `Catalog` values with `bundled: true` (as in `src/prices/test.rs`) and `revision_under` calls with custom `rules` must still hash dynamically, and `Catalog` serialization over SSH (`src/wire.rs:69`) must stay consistent.

Benchmark before locking the encoding:

- Evaluate the `[build-dependencies]` trade-off before committing to an encoding: adding `zstd` (links native `libzstd` via `zstd-sys` and `pkg-config`) or `serde` + `serde_json` + `postcard` to `[build-dependencies]` affects cross-compilation (`crabx` musl/macOS/Windows targets), Nix host-vs-target `nativeBuildInputs` (`flake.nix`), Windows builds, `cargo package`, and cold/warm dev compile CPU.
- Compare candidate encodings against the raw `include_str!` baseline:
  1. `zstd`-compressed JSON emitted by `build.rs` (minimal `build.rs` logic and ~24x smaller `.rodata`, adding only `zstd` to `[build-dependencies]`, while keeping runtime JSON parsing and dynamic `Catalog::revision()` hashing).
  2. Pre-encoded `postcard` + `zstd` emitted by `build.rs`, paired with a build-time bundled `catalogRevision` constant (shrinks `.rodata` and removes runtime JSON parsing and `Catalog::revision()` re-serialization, at the cost of sharing catalog parsing plus `serde`/`serde_json`/`postcard`/`zstd` in `[build-dependencies]`).
  3. A pure-Rust compressed or pre-encoded format (with or without a build-time revision constant, charging shared parser + `serde`/`serde_json` build deps when pre-encoded) if native `zstd-sys` in `[build-dependencies]` creates cross-compilation, Nix, or build-time regressions that outweigh reusing the existing runtime `zstd` dependency.
- Measure and report before/after numbers for: release and debug binary size, `.rodata` size, compressed release archive size (`.tgz`/gzip-6, matching `quest/m4/audit-cost.md:81-101,120-122`), `load_prices(None)` and `Catalog::revision()` microbenchmarks, end-to-end `doctor` and warm-cache `sessions` wall time, and cold/warm dev build time.
- Stop condition: if the benchmarked end-to-end wall time, binary/archive size, and `--ssh` copy savings do not justify the added `[build-dependencies]` and build complexity, retire this quest and close #513 with the measurements rather than landing a change that does not earn its weight.

Verification:

- Add a parity test proving `load_prices(None)` and its `Catalog::revision()` match `parse_catalog` reading `src/prices/models.json` from `CARGO_MANIFEST_DIR` with `bundled: true` and `fetched_at: Some(BUNDLED_AT.trim().to_string())` applied (and dynamic `revision_under`) bit-for-bit, plus coverage for undecodable payload failure on the bundled decode helper.
- Run `just check`, verify `cargo package --locked` reproduces cleanly from the packaged sources, verify `nix build`, and when `[build-dependencies]` change (especially native `zstd-sys`), run the `Release` workflow with `dry-run: true` (`.github/workflows/release.yml:16-20,90-92`) to confirm every `crabx` release target builds cleanly without publishing.

## Closes

- [#513](https://github.com/kixel-ai/token-max/issues/513) - compress or pre-encode bundled src/prices/models.json

## Related

- [Audit build and CI cost](/quest/m4/audit-cost.md) - tracks the binary size, .rodata, and startup latency baseline that filed #513
