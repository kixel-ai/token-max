# [M] Provision cross-platform --ssh destinations through crabx and harden SSH

## Goal

`token-max --ssh` drops its silent, unverified remote `curl` download
(`DOWNLOAD`), provisions destinations where no local binary copy can run
through `crabx` (`crabx` then `npx`, offering an explicit interactive prompt
to install `crabx` when neither is present), keeps SHA-256 binary copy over
SSH stdin for compatible same-platform hosts, and fixes SSH transport and
shell edge cases.

## Plan

Decided 2026-11-29 (maintainer, /quest-plan after pre-release audit):

- ✅ Use `crabx` fully for cross-platform `--ssh` provisioning: try
  `crabx token-max@<version>`, then `npx -y @kixel/crabx token-max@<version>`,
  otherwise prompt on an interactive terminal whether to install `crabx` on
  that destination (or fail with the `crabx` / `cargo` install command off a
  terminal) (rejected: keep hardened `curl` `DOWNLOAD` fallback). Pinned
  `@<version>` verifies GitHub Artifact Attestations and bypasses `crabx`'s
  24-hour unpinned release-age delay.
- ✅ Place in `m1` gating [Release 0.1.1](/quest/m1/release-0.1.1.md) and
  [site promotion](/quest/m2/promote-site.md).

Implementation details:

- Keep the existing zero-internet same-platform binary copy over SSH stdin
  (`COPY` with SHA-256 verification) and the `--ssh-build` analyzer
  fingerprint check on every stand-in candidate.
- On a different platform, or on same-platform Linux when the copied binary
  fails to run (for example, newer glibc on the coordinator than on the
  destination), search `PATH` / `$CRABX_INSTALL_DIR` / XDG / Cargo bin for a
  compatible installed binary matching `--ssh-build` first, and if none is
  found:
  1. Check for `crabx` on the destination and run `crabx token-max@<version>`
     (which verifies GitHub Artifact Attestations and falls back to the
     attested static musl build on older glibc; verify `--ssh-build` matches).
  2. Otherwise check for `npx` and run `npx -y @kixel/crabx token-max@<version>`.
  3. Otherwise, when running interactively on a terminal, explicitly prompt
     the user whether to install `crabx` on that destination (via
     `curl --proto '=https' --tlsv1.2 -fsSL https://crabx.kixel.me/install.sh | sh`,
     making clear it installs `crabx` into the remote user's install dir) and
     proceed; off a terminal or on decline, fail with the `crabx` and
     `cargo install` commands.
- Delete `DOWNLOAD` and `RELEASES` from `src/ssh.rs`.
- Harden `src/ssh.rs`:
  - Pass `ConnectTimeout`, `ServerAliveInterval`, and `ServerAliveCountMax` to
    OpenSSH so a stalled destination cannot hang forever.
  - Cap `put()`'s stdout drain (`io::copy` to `io::sink()`) at 64 KiB.
  - Skip empty `PATH` segments in `RUN` instead of mapping them to `.` (avoids
    executing `./token-max` from remote `$HOME`).
  - Require `XDG_CACHE_HOME` to be an absolute path on the remote host.
  - Set `chmod 700` on cached binaries in `COPY`, and avoid deleting other
    cached `token-max-*` binaries mid-run where concurrent SSH scans can race.
  - Escape single quotes at runtime in `remote()` instead of relying on
    `debug_assert!`.
- Cross-repo follow-up to note for `kixel-ai/crabx` if needed: static musl
  builds (for Alpine destinations) or a `crabx` helper for remote execution.

## Required

- [Zero-network binary](/quest/m1/zero-network.md) - removes `upgrade::releases()` and `TOKEN_MAX_RELEASES`
