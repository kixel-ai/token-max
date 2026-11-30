# [M] Bundle public prices, remove self-upgrade and ureq, and prove zero-network in CI

## Goal

`token-max` compiles with no HTTP or TLS client (`ureq` and its transitive
crates are removed), prices requests from a bundled `models.dev` snapshot
(with `--prices-file` as override, dropping `--offline`), drops
`src/upgrade.rs` so `crabx` owns upgrades, and proves zero-network behavior in
Linux CI under `unshare -n` plus a `Cargo.lock` dependency check.

## Plan

Decided 2026-11-29 (maintainer, /quest-plan after pre-release audit):

- ✅ Bundle a committed `models.dev` price snapshot and remove `ureq`
  completely (rejected: bundle as default with opt-in `--fetch-prices` keeping
  `ureq`; keep live fetch with `--offline` proof). Zero HTTP/TLS code compiled
  into the binary is a verifiable selling point for `max.kixel.me` and cuts
  ~41 transitive crates from `Cargo.lock`.
- ✅ Remove `src/upgrade.rs` and `tests/upgrade_windows.rs` completely so
  `crabx` owns upgrades (rejected: keep `src/upgrade.rs` and harden
  `TOKEN_MAX_RELEASES`).
- ✅ Focus safety proofs on zero-network (except `--ssh`) and drop heavier
  proofs (`docs/security.md`, `#![forbid(unsafe_code)]`, canary-taint suite,
  read-only FS suite, Landlock/seccomp) as overkill.
- ✅ Place in `m1` gating [Release 0.1.1](/quest/m1/release-0.1.1.md) and
  [site promotion](/quest/m2/promote-site.md) (rejected: defer to `m2`).

Implementation details:

- Commit a filtered/compact `models.dev` price snapshot covering the providers
  and models `token-max` prices (with its fetch date recorded) and embed it in
  the binary. Keep `--prices-file <path>` for custom or newer catalogs, and
  drop `--offline`, `PRICE_URL`, and the price-cache file writes.
- Add a simple refresh script (or `just` recipe) that downloads
  `https://models.dev/api.json` and writes the filtered snapshot; the biweekly
  [harness release check](/quest/m1/releases.md) and release checklist run it
  so shipped binaries stay current.
- Delete `src/upgrade.rs`, `tests/upgrade_windows.rs`, `upgrade` checks and
  prompts in `src/cli.rs` and `src/doctor.rs`, `TOKEN_MAX_RELEASES`, and
  `ureq` from `Cargo.toml` and `Cargo.lock` (keep `VERSION` from
  `env!("CARGO_PKG_VERSION")` where needed).
- Add two CI checks in `.github/workflows/check.yml` / `tests/`:
  1. Assert `Cargo.lock` contains no HTTP or TLS client crate (`ureq`,
     `reqwest`, `hyper`, `rustls`, `native-tls`, `curl`).
  2. On Linux CI (`ubuntu-24.04`, where AppArmor blocks unprivileged
     `unshare -rn`), create the isolated empty network namespace with
     `sudo -E unshare -n`, then drop back to the runner's own UID/GID (for
     example, via `setpriv --reuid=$(id -u) --regid=$(id -g) --init-groups` or
     `sudo -u "$USER" -E`) so fixture-owner checks like `claude_local_root`
     (`src/discovery.rs:1071`) exercise the normal user path rather than
     skipping as root, and trace `token-max doctor`, `vibes`, `sessions`, and
     `audit` and their child processes (for example, with
     `strace -f -e trace=%network`) to assert zero outbound `AF_INET`/`AF_INET6`
     network attempts, including unsuccessful ones. Keep `just check` runnable
     locally without `sudo` (running the `Cargo.lock` check everywhere and the
     namespace/trace check in CI or when available).
- Update `README.md`, `docs/reference.md` (remove `Newer releases` and
  `--offline`, document bundled prices and `--prices-file`),
  `docs/semantics.md`, and `quest/m1/doctor-speed/README.md` (updating its
  `--offline --plain` re-measure note to `doctor --plain` or `--prices-file`).

## Related

- [crabx tabs and retiring run scripts](/quest/m1/crabx.md) - adds the zero-network selling-point stub on `max.kixel.me` and retires `run.sh`/`run.ps1`
- [SSH via crabx](/quest/m1/ssh-crabx.md) - removes `ssh::RELEASES` and remote `curl` download
- [Harness release check](/quest/m1/releases.md) - refreshes the bundled price snapshot every two weeks
